#!/usr/bin/env python3
"""Package only the pinned camera calibration files. Cargo builds work offline."""
import hashlib
import json
import os
import re
import struct
from pathlib import Path
import stat
import sys
import tarfile
import tempfile
import urllib.request
import zipfile

ROOT = Path(__file__).resolve().parents[1]
PIN = json.loads((ROOT / 'native/camera/source.json').read_text())
INVENTORY = json.loads((ROOT / 'licenses/profile-notices.json').read_text())
MAX_FILE = 4 * 1024 * 1024
FORMAT = b'OpenRoom camera data 2'
INDEX = 'calibration.json'


def index(inventory):
    if PIN['commit'] != inventory['source_commit']:
        raise ValueError('Camera profile inventory does not match the pinned commit')
    files = {}
    for entry in inventory['profiles'] + inventory['data_files']:
        name = entry['file']
        if name in files or Path(name).is_absolute() or '..' in Path(name).parts:
            raise ValueError(f'Duplicate or invalid camera record: {name}')
        files[name] = entry['sha256']
    return files


FILES = index(INVENTORY)


def source_files():
    paths = {('rtengine/' if name == 'camconst.json' else 'rtdata/') + name: name for name in FILES}
    local = os.environ.get('OPENROOM_CAMERA_SOURCE') or os.environ.get('OPENROOM_RTENGINE_SOURCE')
    if local:
        for path, name in paths.items():
            source = Path(local) / path
            if source.is_symlink():
                raise ValueError(f'Unexpected symlink: {name}')
            with source.open('rb') as stream:
                yield name, stream.read(MAX_FILE + 1)
        return
    url = f"https://codeload.github.com/RawTherapee/RawTherapee/tar.gz/{PIN['commit']}"
    # Never extract the source tree. Only regular files in the reviewed inventory are read.
    with urllib.request.urlopen(url, timeout=120) as response, tarfile.open(fileobj=response, mode='r|gz') as archive:
        for member in archive:
            name = paths.get(member.name.partition('/')[2])
            if name and member.isfile() and member.size <= MAX_FILE:
                yield name, archive.extractfile(member).read()


def check(name, data):
    if len(data) > MAX_FILE or hashlib.sha256(data).hexdigest() != FILES[name]:
        raise ValueError(f'Camera data changed: {name}. Review the source and license inventory.')


def write(archive, name, data, comment=b''):
    entry = zipfile.ZipInfo(name)
    entry.comment = comment
    archive.writestr(entry, data, compress_type=zipfile.ZIP_DEFLATED)


def store_profile(archive, name, data):
    # Many cameras share byte-identical DCP tone curves and look tables. Store
    # each table once and record its original position in the ZIP entry comment.
    parts = []
    if name.endswith('.dcp') and data[:2] in (b'II', b'MM'):
        order = '<' if data[:2] == b'II' else '>'
        offset, = struct.unpack_from(order + 'I', data, 4)
        count, = struct.unpack_from(order + 'H', data, offset)
        data = bytearray(data)
        for i in range(count):
            tag, kind, length, start = struct.unpack_from(order + 'HHII', data, offset + 2 + 12*i)
            if tag not in (50940, 50982) or kind != 11 or length < 1024:
                continue
            end = start + length * 4
            if end > len(data):
                raise ValueError(f'Invalid calibration table: {name}')
            block = data[start:end]
            digest = hashlib.sha256(block).hexdigest()
            key = f'tables/{digest}'
            if key not in archive.namelist():
                write(archive, key, block)
            parts.append((start, digest))
            data[start:end] = bytes(len(block))
    write(archive, name, data, json.dumps(parts).encode() if parts else b'')


def calibration_index(data):
    # camconst is JSON with comments and trailing commas. Keep the reviewed
    # source bytes and prepare just the readout and color records used by Rust.
    text = re.sub(r'("(?:[^"\\]|\\.)*")|/\*.*?\*/|//[^\n]*',
                  lambda match: match[1] or '', data.decode(), flags=re.S)
    cameras = json.loads(re.sub(r',\s*([}\]])', r'\1', text)).get('camera_constants', [])
    result = {}
    for camera in cameras:
        name = camera['make_model']
        area = camera.get('raw_crop', [])
        matrix = camera.get('dcraw_matrix')
        if area and isinstance(area[0], int):
            area = [dict(frame=[0, 0], crop=area)]
        if area or matrix:
            for model in [name] if isinstance(name, str) else name:
                result[''.join(model.upper().split())] = dict(area=area, matrix=matrix)
    return json.dumps(result, separators=(',', ':'), sort_keys=True).encode()


def verify(path):
    with zipfile.ZipFile(path) as archive:
        if archive.comment != FORMAT:
            raise ValueError('Unknown camera archive format')

        def read(name):
            entry = archive.getinfo(name)
            if stat.S_ISLNK(entry.external_attr >> 16):
                raise ValueError(f'Unexpected symlink: {name}')
            if entry.file_size > MAX_FILE:
                raise ValueError(f'Oversized camera data: {name}')
            return archive.read(entry)

        names = archive.namelist()
        expected = set(FILES)
        if len(names) != len(set(names)) or expected.difference(names):
            raise ValueError(f'Missing or duplicate camera data: {sorted(expected.difference(names))}')
        for name in FILES:
            data = bytearray(read(name))
            parts = json.loads(archive.getinfo(name).comment or b'[]')
            if not isinstance(parts, list) or len(parts) > 2:
                raise ValueError(f'Invalid calibration tables: {name}')
            for offset, digest in parts:
                key = f'tables/{digest}'
                if key not in names:
                    raise ValueError(f'Missing calibration table: {name}')
                block = read(key)
                if hashlib.sha256(block).hexdigest() != digest or not 0 <= offset <= len(data) - len(block):
                    raise ValueError(f'Invalid calibration table: {name}')
                expected.add(key)
                data[offset:offset+len(block)] = block
            check(name, data)
            if name == 'camconst.json':
                if INDEX not in names or read(INDEX) != calibration_index(data):
                    raise ValueError('Camera calibration index changed')
                expected.add(INDEX)
        if expected != set(names):
            raise ValueError(f'Unexpected camera data: {sorted(set(names) - expected)}')


def build(target):
    if target.is_file():
        try:
            verify(target)
            return
        except (ValueError, zipfile.BadZipFile):
            pass
    target.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=target.parent) as temp:
        path = Path(temp) / 'camera.zip'
        with zipfile.ZipFile(path, 'w') as archive:
            archive.comment = FORMAT
            for name, data in source_files():
                check(name, data)
                store_profile(archive, name, data)
                if name == 'camconst.json':
                    write(archive, INDEX, calibration_index(data))
        verify(path)
        path.replace(target)


if __name__ == '__main__':
    build(Path(sys.argv[1]) if len(sys.argv) > 1 else ROOT / '.tools/camera.zip')
