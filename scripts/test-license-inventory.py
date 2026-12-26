#!/usr/bin/env python3
"""Check the camera data as it will be shipped inside the application."""
import hashlib
from pathlib import Path
import stat
import tempfile
import unittest
from unittest.mock import patch
import zipfile

import camera_data


class CameraInventoryTests(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.archive = Path(temp.name) / 'camera.zip'
        self.data = {'camera.icm': b'icc', 'camera.dcp': b'dcp', 'camconst.json': b'{}'}
        self.inventory = {'source_commit': camera_data.PIN['commit'], 'profiles': [], 'data_files': []}
        for name, data in self.data.items():
            group = 'data_files' if name.endswith('.json') else 'profiles'
            self.inventory[group].append({'file': name, 'sha256': hashlib.sha256(data).hexdigest()})

    def check(self, symlink=None):
        with zipfile.ZipFile(self.archive, 'w') as archive:
            archive.comment = camera_data.FORMAT
            archive.writestr(camera_data.INDEX, b'{}')
            for name, data in self.data.items():
                entry = zipfile.ZipInfo(name)
                if name == symlink:
                    entry.external_attr = (stat.S_IFLNK | 0o777) << 16
                archive.writestr(entry, data)
        with patch.object(camera_data, 'FILES', camera_data.index(self.inventory)):
            camera_data.verify(self.archive)

    def test_complete_inventory_passes(self):
        self.check()

    def test_unrecorded_icm_is_rejected(self):
        self.inventory['profiles'].pop(0)
        with self.assertRaisesRegex(ValueError, 'camera.icm'):
            self.check()

    def test_missing_profile_is_rejected(self):
        del self.data['camera.dcp']
        with self.assertRaisesRegex(ValueError, 'camera.dcp'):
            self.check()

    def test_changed_camera_data_is_rejected(self):
        self.data['camconst.json'] = b'changed'
        with self.assertRaisesRegex(ValueError, 'Camera data changed'):
            self.check()

    def test_duplicate_record_is_rejected(self):
        self.inventory['profiles'].append(self.inventory['profiles'][0])
        with self.assertRaisesRegex(ValueError, 'Duplicate'):
            self.check()

    def test_symlink_is_rejected_even_when_contents_match(self):
        with self.assertRaisesRegex(ValueError, 'symlink'):
            self.check(symlink='camera.icm')


if __name__ == '__main__':
    unittest.main()
