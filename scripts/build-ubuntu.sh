#!/usr/bin/env bash
# Build from the repository root with the dependencies in ubuntu-release-build.yml.
set -euo pipefail
cd "$(dirname "$0")/.."
[[ $(uname -sm) == 'Linux x86_64' ]]
python3 scripts/check-lensfun-release.py
python3 scripts/camera_data.py
notices=.tools/linux-notices
mkdir -p "$notices" dist/ubuntu
mkdir -p .tools/linux-heif "$notices/ubuntu"
# Vulkan-Hpp is compiled into the color renderer; the loader and driver come from the host.
cp -L /usr/share/doc/libvulkan-dev/copyright "$notices/ubuntu/libvulkan-dev-copyright"
for pkg in libheif-plugin-aomenc libheif-plugin-dav1d libheif-plugin-libde265; do
  plugin=$(dpkg-query -L "$pkg" | grep -E '/libheif/plugins/[^/]+\.so$')
  cp "$plugin" .tools/linux-heif/
  cp -L "/usr/share/doc/$pkg/copyright" "$notices/ubuntu/$pkg-copyright"
done
cp LICENSE COPYRIGHT.md DISCLAIMER.md TERMS.md THIRD_PARTY.md "$notices/"
cp -R licenses "$notices/"
cp native/camera/{COPYING.GPL-3.0,source.json} "$notices/"
cp native/rawler/{OPENROOM_PATCH.txt,*.patch} "$notices/"
cp native/rawler/LICENSE "$notices/Rawler-LGPL-2.1.txt"
for pkg in react react-dom scheduler; do
  cp "desktop/node_modules/$pkg/LICENSE" "$notices/$pkg-LICENSE.txt"
done
target=$(cargo metadata --manifest-path desktop/Cargo.toml --no-deps --format-version 1 | jq -r .target_directory)
python3 scripts/cargo-release.py build --manifest-path desktop/cli/Cargo.toml --release --locked
cp "$target/release/openroomctl" dist/ubuntu/openroomctl
(cd desktop && npm run tauri -- build --bundles appimage -- --locked)
version=$(node -p "require('./desktop/tauri.conf.json').version")
cp "$target/release/bundle/appimage/OpenRoom_${version}_amd64.AppImage" "dist/ubuntu/OpenRoom-$version-linux-x86_64.AppImage"
(cd dist/ubuntu && sha256sum "OpenRoom-$version-linux-x86_64.AppImage" openroomctl > SHA256SUMS.txt)
