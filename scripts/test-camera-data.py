#!/usr/bin/env python3
"""Reject altered camera files, missing calibrations and ambiguous lens aliases."""
import hashlib
import json
from pathlib import Path
import struct
import tempfile
import unittest
from unittest.mock import patch
import zipfile

import camera_data


class BuildTests(unittest.TestCase):
    def test_shared_tables_round_trip_and_reject_corruption(self):
        table = struct.pack('<1024f', *range(1024))
        header = struct.pack('<2sHIHHHIII', b'II', 42, 8, 1, 50982, 11, 1024, 26, 0)
        files = {'a.dcp': header + table, 'b.dcp': header + table + b'b'}
        hashes = {name: hashlib.sha256(data).hexdigest() for name, data in files.items()}
        with tempfile.TemporaryDirectory() as tmp, patch.object(camera_data, 'FILES', hashes):
            target = Path(tmp) / 'camera.zip'
            with patch.object(camera_data, 'source_files', return_value=files.items()):
                camera_data.build(target)
            with zipfile.ZipFile(target) as archive:
                key, = [key for key in archive.namelist() if key.startswith('tables/')]
                self.assertEqual(archive.read(key), table)
                for name in files:
                    parts = json.loads(archive.getinfo(name).comment)
                    self.assertEqual(parts, [[26, key.split('/')[1]]])
                    self.assertEqual(archive.read(name)[26:26+len(table)], bytes(len(table)))
            with zipfile.ZipFile(target, 'w') as archive:
                archive.comment = camera_data.FORMAT
                camera_data.write(archive, key, b'corrupt')
                for name, data in files.items():
                    camera_data.store_profile(archive, name, data)
            with self.assertRaisesRegex(ValueError, 'Invalid calibration table'):
                camera_data.verify(target)

    def test_index_and_format_are_required_and_verified(self):
        data = b'{"camera_constants":[/* note */{"make_model":["ABC","A B C"],"raw_crop":[0,0,-1,-2],},]}'
        expected = {'ABC': {'area': [{'crop': [0, 0, -1, -2], 'frame': [0, 0]}], 'matrix': None}}
        self.assertEqual(json.loads(camera_data.calibration_index(data)), expected)
        files = {'camconst.json': hashlib.sha256(data).hexdigest()}
        with tempfile.TemporaryDirectory() as tmp, patch.object(camera_data, 'FILES', files):
            target = Path(tmp) / 'camera.zip'
            for version, message in [(b'old', 'format'), (camera_data.FORMAT, 'index changed')]:
                with zipfile.ZipFile(target, 'w') as archive:
                    archive.comment = version
                    archive.writestr('camconst.json', data)
                    archive.writestr(camera_data.INDEX, b'{}')
                with self.assertRaisesRegex(ValueError, message):
                    camera_data.verify(target)

    def test_lens_index_keeps_generations_and_rejects_new_alias_collisions(self):
        from lensfun_data import name_index, profiles
        files = profiles()
        entries = name_index(files).decode().splitlines()
        self.assertEqual(entries, sorted(set(entries)))
        self.assertIn('af-szoom-nikkor24-85mmf/3.5-4.5gif-edvr\tnikon\tNikon\t'
                      'Nikon AF-S Nikkor 24-85 mm f/3.5-4.5G ED VR', entries)
        for generation in ('', ' II'):
            key = ('ef24-105mmf/4lis' + generation.strip().lower() + 'usm')
            self.assertIn(f'{key}\t\tCanon\tCanon EF 24-105mm f/4L IS{generation} USM', entries)
        files['new.xml'] = b'<lensdatabase><lens><maker>Other</maker><model>E 60mm F2.8</model><mount>Sony E</mount></lens></lensdatabase>'
        with self.assertRaisesRegex(ValueError, 'ambiguous Lensfun alias'):
            name_index(files)

    def test_failed_rebuild_preserves_previous_archive(self):
        with tempfile.TemporaryDirectory() as directory:
            target = Path(directory) / 'camera.zip'
            files = {'sample.dcp': hashlib.sha256(b'predefined').hexdigest()}
            with patch.object(camera_data, 'FILES', files):
                with patch.object(camera_data, 'source_files', return_value=[('sample.dcp', b'predefined')]):
                    camera_data.build(target)
                camera_data.verify(target)
                with zipfile.ZipFile(target, 'a') as archive:
                    archive.writestr('unexpected', b'')
                previous = target.read_bytes()
                with self.assertRaisesRegex(ValueError, 'Unexpected'):
                    camera_data.verify(target)
                with patch.object(camera_data, 'source_files', return_value=[('sample.dcp', b'changed')]):
                    with self.assertRaisesRegex(ValueError, 'changed'):
                        camera_data.build(target)
                self.assertEqual(target.read_bytes(), previous)

    def test_tables_cover_the_reviewed_database(self):
        from lensfun_data import compile_profiles
        db = compile_profiles()
        self.assertGreater(len(db['lenses']), 1000)
        self.assertGreater(len(db['cameras']), 500)
        self.assertTrue(all(row['mounts'] and row['crop'] > 0 for row in db['lenses']))


if __name__ == '__main__':
    unittest.main()
