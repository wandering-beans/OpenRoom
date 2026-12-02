#!/usr/bin/env python3
"""Prepare pinned, offline inference assets for the host desktop build."""
from contextlib import ExitStack
import hashlib
from pathlib import Path
import platform
import shutil
import tarfile
import tempfile
from urllib.request import urlopen
from zipfile import ZipFile

DEST = Path(__file__).resolve().parents[1] / '.tools' / 'ai-denoise'
MODEL = (
    'https://github.com/darktable-org/darktable-ai/releases/download/release-5.6.0/rawdenoise-nind.dtmodel',
    'd71b5f1e727c85a359e6f74dca9e2016c9d8fc3e2f7ac3e9b347d80ceca969af',
    [('model_bayer.onnx', 'rawdenoise-nind/model_bayer.onnx',
      'da27509dab6a2915da67e988acd86cf71f9d5bbc8d1aa0ed32933578a887b901')],
)
MAC = (
    'https://files.pythonhosted.org/packages/1b/9e/f748cd64161213adeef83d0cb16cb8ace1e62fa501033acdd9f9341fff57/onnxruntime-1.23.2-cp312-cp312-macosx_13_0_arm64.whl',
    'b8f029a6b98d3cf5be564d52802bb50a8489ab73409fa9db0bf583eabb7c2321',
    [('libonnxruntime.dylib', 'onnxruntime/capi/libonnxruntime.1.23.2.dylib',
      '92500010659b052368797e30c1841956b0efd699a8061ef8b3b25f27449c86e7')],
)
# Use Microsoft's native libraries only. Inference does not require Node.js.
NPM = ('https://registry.npmjs.org/onnxruntime-node/-/onnxruntime-node-1.23.2.tgz',
       'fe70e8de46560c57c2dfb7170770da32dbb21684504a5c904346c44a56e154f2')
RUNTIMES = {
    ('Darwin', 'arm64'): MAC,
    ('Linux', 'x86_64'): (*NPM, [
        ('libonnxruntime.so.1', 'package/bin/napi-v6/linux/x64/libonnxruntime.so.1',
         '733854c3d7ce45256cc1c22cd4a30373247e1f7b7de8f40beab24211ef8e2a76')]),
    ('Windows', 'amd64'): (*NPM, [
        ('onnxruntime.dll', 'package/bin/napi-v6/win32/x64/onnxruntime.dll',
         '63168d83986667a1d3b3af081dffe4afc3f3ffbc6235e5862c4bae51b411adaf'),
        ('DirectML.dll', 'package/bin/napi-v6/win32/x64/DirectML.dll',
         'ba79721bd112f10269ccd5ce7e93fc2cded1383632076d666f8239c4484ad16f')]),
}


def digest(path):
    with path.open('rb') as file:
        checksum = hashlib.sha256()
        for chunk in iter(lambda: file.read(1024 * 1024), b''):
            checksum.update(chunk)
        return checksum.hexdigest()


def prepare():
    target = (platform.system(), platform.machine().lower())
    if target not in RUNTIMES:
        raise SystemExit(f'Unsupported denoise build target: {target}')
    DEST.mkdir(parents=True, exist_ok=True)
    for url, archive_hash, members in (MODEL, RUNTIMES[target]):
        missing = [(name, member, checksum) for name, member, checksum in members
                   if not (DEST / name).is_file() or digest(DEST / name) != checksum]
        if not missing:
            continue
        with tempfile.TemporaryDirectory(dir=DEST) as directory, ExitStack() as stack:
            archive = Path(directory) / 'download'
            with urlopen(url, timeout=120) as response, archive.open('wb') as output:
                shutil.copyfileobj(response, output)
            if digest(archive) != archive_hash:
                raise ValueError(f'Archive checksum mismatch for {url}')
            if url.endswith('.tgz'):
                package = stack.enter_context(tarfile.open(archive, 'r:gz'))
                open_member = package.extractfile
            else:
                package = stack.enter_context(ZipFile(archive))
                open_member = package.open
            for name, member, checksum in missing:
                staged = Path(directory) / name
                with open_member(member) as source, staged.open('wb') as output:
                    shutil.copyfileobj(source, output)
                if digest(staged) != checksum:
                    raise ValueError(f'Asset checksum mismatch for {name}')
                staged.replace(DEST / name)
                print(f'Prepared {name}')


if __name__ == '__main__':
    prepare()
