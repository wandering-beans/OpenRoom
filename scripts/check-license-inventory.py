#!/usr/bin/env python3
"""Reject stale dependency notices before packaging the macOS app."""
import hashlib
import json
from pathlib import Path
import subprocess
import sys

from camera_data import verify as check_camera_data


def main():
    root = Path(__file__).resolve().parents[1]
    licenses = root / 'licenses'
    manifest = json.loads((licenses / 'manifest.json').read_text())
    profiles = json.loads((licenses / 'profile-notices.json').read_text())
    engine = json.loads((root / 'native/camera/source.json').read_text())
    if profiles['source_commit'] != engine['commit']:
        raise ValueError('Profile license inventory does not match the pinned camera data')
    for name, expected in manifest['inputs'].items():
        if hashlib.sha256((root / name).read_bytes().replace(b'\r\n', b'\n')).hexdigest() != expected:
            raise ValueError(f'License inventory is stale: {name}; update licenses/manifest.json and notices')

    libraries = {}
    for name in manifest.get('supporting_notices', []):
        path = (licenses / name).resolve()
        if not path.is_relative_to(licenses.resolve()) or not path.is_file():
            raise ValueError(f'Missing supporting notice: {name}')
    for package in manifest['packages']:
        for name in package['notices']:
            path = (licenses / name).resolve()
            if not path.is_relative_to(licenses.resolve()) or not path.is_file():
                raise ValueError(f'Missing license notice: {name}')
        for patch in package.get('build_patches', []):
            path = (licenses / patch['file']).resolve()
            if not path.is_relative_to(licenses.resolve()) or not path.is_file():
                raise ValueError(f"Missing build patch: {patch['file']}")
            if hashlib.sha256(path.read_bytes()).hexdigest() != patch['sha256']:
                raise ValueError(f"Build patch changed: {patch['file']}")
        for library in package.get('libraries', []):
            libraries[library['name']] = library['uuid']

    if len(sys.argv) > 1:
        check_camera_data(Path(sys.argv[1]) / 'Contents/Resources/camera.zip')
        frameworks = Path(sys.argv[1]) / 'Contents/Frameworks'
        if (Path(sys.argv[1]) / 'Contents/Resources/ai-denoise').exists():
            raise ValueError('Unexpected legacy denoise assets')
        actual = {path.name: path for path in frameworks.glob('*.dylib')}
        if set(actual) != set(libraries):
            raise ValueError('Bundled libraries changed; update the license inventory')
        for name, path in actual.items():
            uuid = subprocess.check_output(['dwarfdump', '--uuid', str(path)], text=True).split()[1]
            if uuid != libraries[name]:
                raise ValueError(f'Bundled library changed: {name}; update its license and source record')

    print(f"License inventory: {len(manifest['packages'])} packages, notices and input hashes match")
    print(f"Camera data inventory: {len(profiles['profiles'])} profiles and {len(profiles['data_files'])} data files")
    for issue in manifest['unresolved']:
        print(f"Unresolved license notice: {issue['component']}")
    print('This checks inventory consistency, not distribution readiness.')


if __name__ == '__main__':
    main()
