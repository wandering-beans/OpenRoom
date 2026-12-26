#!/bin/sh
set -eu
cd "$(dirname "$0")/.."
destination=${1:-dist/OpenRoom.app}
if [ "$(uname -s)" != Darwin ]; then
  cat >&2 <<'EOF'
This helper packages macOS only.
On Windows x64, follow the prerequisites in DEVELOPMENT.md and run these commands in PowerShell.
  . ./scripts/windows-dev.ps1
  npm ci --prefix desktop
  & $env:OPENROOM_PYTHON scripts/build-windows.py
On Ubuntu x86_64, install the dependencies in .github/workflows/ubuntu-release-build.yml first.
  npm ci --prefix desktop
  bash scripts/build-ubuntu.sh
EOF
  exit 1
fi
python3 scripts/check-lensfun-release.py
export MACOSX_DEPLOYMENT_TARGET=14.0
mkdir -p "$(dirname "$destination")"
npm --prefix desktop run build
python3 scripts/cargo-release.py build --release --locked -p openroom-desktop -p openroomctl \
  --features openroom-desktop/custom-protocol
target_dir=$(./scripts/cargo-local.sh metadata --manifest-path desktop/Cargo.toml --format-version 1 --no-deps --locked | python3 -c 'import json, sys; print(json.load(sys.stdin)["target_directory"])')
mkdir -p dist
staging=$(mktemp -d dist/.openroom-build.XXXXXX)
# Preserve the previous bundle if installation is interrupted during replacement.
trap 'if [ ! -d "$staging/previous.app" ]; then rm -rf "$staging"; fi' EXIT
app="$staging/OpenRoom.app"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
cp "$target_dir/release/openroom-desktop" "$app/Contents/MacOS/OpenRoom"
cp "$target_dir/release/openroomctl" "$app/Contents/MacOS/openroomctl"
codesign --force --sign - "$app/Contents/MacOS/openroomctl"
python3 - "$app" <<'PYTHON'
import json
from pathlib import Path
import plistlib
import sys
import tomllib

config = json.loads(Path('desktop/tauri.conf.json').read_text())
version = config['version']
assert version == tomllib.loads(Path('desktop/Cargo.toml').read_text())['package']['version']
assert version == json.loads(Path('desktop/package.json').read_text())['version']
plist = {
    'CFBundleExecutable': 'OpenRoom', 'CFBundleIdentifier': config['identifier'],
    'CFBundleName': 'OpenRoom', 'CFBundleDisplayName': 'OpenRoom',
    'CFBundleVersion': config['bundle']['macOS']['bundleVersion'], 'CFBundleShortVersionString': version,
    'CFBundlePackageType': 'APPL', 'NSHighResolutionCapable': True,
    'LSMinimumSystemVersion': config['bundle']['macOS']['minimumSystemVersion'],
    'CFBundleIconFile': 'AppIcon', 'CFBundleIconName': 'AppIcon',
}
(Path(sys.argv[1]) / 'Contents/Info.plist').write_bytes(plistlib.dumps(plist))
PYTHON
cp desktop/icons/icon.icns "$app/Contents/Resources/AppIcon.icns"
cp desktop/icons/Assets.car "$app/Contents/Resources/Assets.car"
python3 scripts/camera_data.py
cp .tools/camera.zip "$app/Contents/Resources/"
python3 scripts/bundle-macos-libs.py "$app"
python3 scripts/check-license-inventory.py "$app"
mkdir -p "$app/Contents/Resources/licenses"
cp LICENSE COPYRIGHT.md DISCLAIMER.md TERMS.md "$app/Contents/Resources/licenses/"
cp -R licenses "$app/Contents/Resources/licenses/third-party"
cp desktop/node_modules/react/LICENSE "$app/Contents/Resources/licenses/React-MIT.txt"
cp desktop/node_modules/react-dom/LICENSE "$app/Contents/Resources/licenses/ReactDOM-MIT.txt"
cp desktop/node_modules/scheduler/LICENSE "$app/Contents/Resources/licenses/ReactScheduler-MIT.txt"
cp native/rawler/LICENSE "$app/Contents/Resources/licenses/Rawler-LGPL-2.1.txt"
cp native/rawler/OPENROOM_PATCH.txt native/rawler/*.patch "$app/Contents/Resources/licenses/"
cp THIRD_PARTY.md "$app/Contents/Resources/licenses/"
cp native/camera/COPYING.GPL-3.0 "$app/Contents/Resources/licenses/RawTherapee-GPL-3.0.txt"
cp native/camera/source.json "$app/Contents/Resources/licenses/"
codesign --force --sign - "$app"
# Refresh the bundle timestamp so macOS invalidates its cached app icon.
touch "$app"
codesign --verify --deep --strict "$app"
python3 scripts/install-macos-app.py "$app" "$destination"
printf 'Built %s\n' "$destination"
