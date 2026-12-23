#!/usr/bin/env python3
"""Build the Windows x64 NSIS installer with the exact native runtime closure."""
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile


def vc_runtime():
    # The desktop app, CLI and ONNX Runtime share the release MSVC runtime.
    if os.environ.get('VCToolsRedistDir'):
        root = Path(os.environ['VCToolsRedistDir'])
    else:
        vswhere = Path(os.environ['ProgramFiles(x86)']) / 'Microsoft Visual Studio/Installer/vswhere.exe'
        installation = subprocess.check_output([str(vswhere), '-latest', '-products', '*', '-requires',
                                                'Microsoft.VisualStudio.Component.VC.Tools.x86.x64',
                                                '-property', 'installationPath', '-utf8'], encoding='utf-8').strip()
        root = Path(installation) / 'VC/Redist/MSVC'
        versions = [p for p in root.iterdir() if all(part.isdigit() for part in p.name.split('.'))]
        root = max(versions, key=lambda p: tuple(map(int, p.name.split('.'))))
    return next(root.glob('x64/Microsoft.VC*.CRT'))


def main():
    if os.name != 'nt':
        raise SystemExit('Build this installer on Windows with scripts/windows-dev.ps1 loaded.')
    root = Path(__file__).resolve().parents[1]
    subprocess.run([sys.executable, str(root / "scripts/check-lensfun-release.py")], check=True)
    subprocess.run([sys.executable, str(root / 'scripts/prepare-ai-denoise.py')], check=True)
    result = subprocess.check_output([sys.executable, str(root / 'scripts/build-rtengine.py')], cwd=root)
    native = json.loads(result)
    target = root / '.tools/windows-bundle'
    target.parent.mkdir(exist_ok=True)
    cli_manifest = str(root / 'desktop/cli/Cargo.toml')
    subprocess.run([sys.executable, str(root / 'scripts/cargo-release.py'), 'build',
                    '--manifest-path', cli_manifest, '--release', '--locked'], cwd=root, check=True)
    metadata = json.loads(subprocess.check_output(['cargo', 'metadata', '--manifest-path', cli_manifest,
                                                   '--no-deps', '--format-version', '1'], cwd=root))
    with tempfile.TemporaryDirectory(prefix='windows-bundle-', dir=target.parent) as temporary:
        staging = Path(temporary) / 'resources'
        assets = staging / 'ai-denoise'
        assets.mkdir(parents=True)
        for name in ['model_bayer.onnx', 'onnxruntime.dll', 'DirectML.dll']:
            shutil.copy2(root / '.tools/ai-denoise' / name, assets / name)
        # Windows resolves the desktop executable's imports before the AI worker runs.
        crt = vc_runtime()
        for name in ['msvcp140.dll', 'msvcp140_1.dll', 'vcruntime140.dll', 'vcruntime140_1.dll']:
            shutil.copy2(crt / name, staging / name)
        shutil.copy2(Path(metadata['target_directory']) / 'release/openroomctl.exe', staging)
        for dll in [native['library'], *native['runtime']]:
            shutil.copy2(dll, staging / Path(dll).name)
        shutil.copytree(native['data'], staging / 'rtengine')
        notices = staging / 'licenses'
        shutil.copytree(root / 'licenses', notices / 'third-party')
        for name in ['LICENSE', 'COPYRIGHT.md', 'THIRD_PARTY.md', 'DISCLAIMER.md', 'TERMS.md']:
            shutil.copy2(root / name, notices / name)
        rawler = root / 'native/rawler'
        shutil.copy2(rawler / 'LICENSE', notices / 'Rawler-LGPL-2.1.txt')
        for source in [rawler / 'OPENROOM_PATCH.txt', *rawler.glob('*.patch')]:
            shutil.copy2(source, notices / source.name)
        for name in ['source.json', 'float-preview.patch', 'metadata-time.patch', 'lens-candidates.patch',
                     'preview-region.patch', 'lens-map.patch', 'lens-batch.patch', 'denoise-region.patch',
                     'decoded-thumbnail.patch', 'mosaic-prepare.patch', 'amaze-tiles.patch',
                     'lens-rgb.patch', 'portrait-preview.patch', 'nikon-he.patch', 'linear-preview.patch',
                     'fit-preview.patch', 'sensor-preview.patch', 'zoom-preview.patch',
                     'COPYING.GPL-3.0']:
            shutil.copy2(root / 'native/rtengine' / name, notices / name)
        prefix = Path(os.environ['OPENROOM_MSYS2_PREFIX'])
        shutil.copytree(prefix / 'share/licenses', notices / 'msys2')
        vcpkg = Path(os.environ['VCPKG_ROOT']) / 'installed/x64-windows-static-md/share'
        for copyright in vcpkg.glob('*/copyright'):
            destination = notices / 'vcpkg' / copyright.parent.name
            destination.mkdir(parents=True)
            shutil.copy2(copyright, destination / 'copyright')
        identifier = json.loads((root / 'desktop/tauri.conf.json').read_text(encoding='utf-8'))['identifier']
        (staging / 'openroom-install-target').write_text(
            f'{identifier}/windows-x86_64/nsis\n', encoding='utf-8')
        # Replace only this generated resource directory, never the installed app or user data.
        if target.exists():
            if target.is_symlink() or target.resolve().parent != (root / '.tools').resolve():
                raise RuntimeError('Unexpected bundle staging path')
            shutil.rmtree(target)
        staging.rename(target)
    env = os.environ.copy()
    env['CARGO_ENCODED_RUSTFLAGS'] = '\x1f'.join([
        env.get('CARGO_ENCODED_RUSTFLAGS', ''),
        f'--remap-path-prefix={Path.home()}=/build/home',
        f'--remap-path-prefix={root}=/source/OpenRoom',
    ]).lstrip('\x1f')
    env.pop('RUSTFLAGS', None)
    resources = json.dumps({'bundle': {'resources': {'../.tools/windows-bundle/': ''}}})
    subprocess.run(['node', 'node_modules/@tauri-apps/cli/tauri.js', 'build', '--bundles', 'nsis',
                    '--config', resources],
                   cwd=root / 'desktop', env=env, check=True)
    installers = list((root / 'target/release/bundle/nsis').glob('*-setup.exe'))
    version = json.loads((root / 'desktop/tauri.conf.json').read_text(encoding='utf-8'))['version']
    installer = root / f'target/release/bundle/nsis/OpenRoom_{version}_x64-setup.exe'
    if installer not in installers:
        raise RuntimeError('The expected x64 NSIS installer was not produced')
    output = root / 'dist' / f'OpenRoom-{version}-windows-x64-setup.exe'
    output.parent.mkdir(exist_ok=True)
    shutil.copy2(installer, output)
    checksum = hashlib.sha256(output.read_bytes()).hexdigest()
    Path(str(output) + '.sha256').write_text(f'{checksum}  {output.name}\n', encoding='utf-8')
    print(json.dumps({'installer': str(output), 'sha256': checksum}))


if __name__ == '__main__':
    main()
