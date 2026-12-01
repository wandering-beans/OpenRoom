#!/usr/bin/env python3
"""Prepare the two pinned Apple Silicon runtime assets used by OpenRoom."""
import hashlib
from pathlib import Path
import shutil
import tempfile
from urllib.request import urlopen
from zipfile import ZipFile

DEST = Path(__file__).resolve().parents[1] / '.tools' / 'ai-denoise'
ASSETS = (
    ('model_bayer.onnx',
     'https://github.com/darktable-org/darktable-ai/releases/download/release-5.6.0/rawdenoise-nind.dtmodel',
     'd71b5f1e727c85a359e6f74dca9e2016c9d8fc3e2f7ac3e9b347d80ceca969af',
     'rawdenoise-nind/model_bayer.onnx',
     'da27509dab6a2915da67e988acd86cf71f9d5bbc8d1aa0ed32933578a887b901'),
    ('libonnxruntime.dylib',
     'https://files.pythonhosted.org/packages/1b/9e/f748cd64161213adeef83d0cb16cb8ace1e62fa501033acdd9f9341fff57/onnxruntime-1.23.2-cp312-cp312-macosx_13_0_arm64.whl',
     'b8f029a6b98d3cf5be564d52802bb50a8489ab73409fa9db0bf583eabb7c2321',
     'onnxruntime/capi/libonnxruntime.1.23.2.dylib',
     '92500010659b052368797e30c1841956b0efd699a8061ef8b3b25f27449c86e7'),
)


def digest(path):
    with path.open('rb') as file:
        checksum = hashlib.sha256()
        for chunk in iter(lambda: file.read(1024 * 1024), b''):
            checksum.update(chunk)
        return checksum.hexdigest()


def prepare():
    DEST.mkdir(parents=True, exist_ok=True)
    for name, url, archive_hash, member, asset_hash in ASSETS:
        destination = DEST / name
        if destination.is_file() and digest(destination) == asset_hash:
            continue
        with tempfile.TemporaryDirectory(dir=DEST) as directory:
            archive = Path(directory) / 'download.zip'
            with urlopen(url, timeout=120) as response, archive.open('wb') as output:
                shutil.copyfileobj(response, output)
            if digest(archive) != archive_hash:
                raise ValueError(f'Archive checksum mismatch for {name}')
            staged = Path(directory) / name
            with ZipFile(archive) as package, package.open(member) as source, staged.open('wb') as output:
                shutil.copyfileobj(source, output)
            if digest(staged) != asset_hash:
                raise ValueError(f'Asset checksum mismatch for {name}')
            staged.replace(destination)
        print(f'Prepared {name}')


if __name__ == '__main__':
    prepare()
