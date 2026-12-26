# Third-party software and data

OpenRoom's original code is licensed under GPL-3.0-or-later; see [COPYRIGHT.md](COPYRIGHT.md)
and [LICENSE](LICENSE). Third-party code and data retain their original terms and notices.
The macOS package inventory and collected verbatim notices are in [licenses/](licenses/README.md).
The inventory includes build and test dependencies as well as runtime dependencies; it is
not a claim that every listed dependency is shipped in executable form.

## Desktop frontend

- React, React DOM and Scheduler: https://github.com/facebook/react (MIT). Versions are pinned in `desktop/package-lock.json`; the macOS bundle includes their license texts in `Contents/Resources/licenses/`.
- Vite (MIT), TypeScript (Apache-2.0), and Playwright (Apache-2.0) are development and test tools. They are not shipped as application runtimes.

- rawler 0.8.0 (source in `native/rawler`, local changes in `OPENROOM_PATCH.txt` and the accompanying `.patch` files): https://github.com/dnglab/dnglab/tree/main/rawler — LGPL-2.1 (see upstream LICENSE).
- ticoraw 0.2.0 decodes Nikon High Efficiency NEFs for regular development and denoising. See [upstream notes](https://github.com/lukaj99/ticoraw#patent-notice) and [license texts](licenses/rust/ticoraw-0.2.0).
- libheif / libheif-rs: https://github.com/strukturag/libheif and https://github.com/Cykooz/libheif-rs . Rust wrapper uses the system libheif API (minimum 1.17).
- HEVC decode: libde265 https://github.com/strukturag/libde265 .

macOS local packages copy libheif and its linked dependencies into Contents/Frameworks. The exact libraries depend on the installed libheif build. Homebrew's build can also link encoders and additional codecs (x265, libaom, libsharpyuv). Upstream sources and licenses: https://bitbucket.org/multicoreware/x265_git/ , https://aomedia.googlesource.com/aom/ , https://chromium.googlesource.com/webm/libwebp/ .

Cargo.lock files pin Rust dependency versions. Dependency notices are listed in
[licenses/manifest.json](licenses/manifest.json), and source archives are listed in
[licenses/source-archives.json](licenses/source-archives.json).

- MCP protocol and Streamable HTTP: rmcp 3.6.0 https://github.com/modelcontextprotocol/rust-sdk/ (Apache-2.0).
- Local HTTP routing: Axum https://github.com/tokio-rs/axum (MIT).
- OS credential storage: keyring 3.6.3 https://github.com/hwchen/keyring-rs (MIT/Apache-2.0).

- Raster image decoding: image https://github.com/image-rs/image (MIT/Apache-2.0), with PNG/JPEG/TIFF features.
- Library PSD/PSB previews: ag-psd 0.3 https://github.com/Vasyanator/ag-psd-rs (MIT).
- AVIF decode: libheif with AV1 decoder libaom; same packaged native dependency boundary as HEIF.

- Development resize: fast_image_resize 6.1.0 https://github.com/Cykooz/fast_image_resize (MIT/Apache-2.0).
- ICC conversion: moxcms 0.8.1 https://github.com/awxkee/moxcms (BSD-3-Clause/Apache-2.0).
- Geometric interpolation: imageproc 0.27.0 https://github.com/image-rs/imageproc (MIT).
- Parallel development: Rayon https://github.com/rayon-rs/rayon (MIT/Apache-2.0).

The desktop app uses rawler and OpenRoom’s Rust development pipeline on macOS, Windows and Linux. No Adobe profiles, algorithms, models, icons, or logos are bundled. The UI reference and official documentation describe intended behavior; the processing results differ from Lightroom Classic.

- Catalog recipe and Photoshop composite ZIP compression: flate2 https://github.com/rust-lang/flate2-rs (MIT/Apache-2.0). Development reads precision-preserving RGB/grayscale saved composites separately from ag-psd.

RAW color conversion implements the public DNG matrix, ForwardMatrix and HSV-table model in Rust. User-installed DCP files are read locally. Distributed camera profiles are listed below. The measured default RAW tone table contains only numeric responses to a synthetic neutral ramp.

Robertson (1968) isotemperature data: Wyszecki & Stiles, *Color Science*, table 1(3.11), as tabulated by Colour (https://github.com/colour-science/colour/blob/develop/colour/temperature/robertson1968.py), Copyright 2013 Colour Developers, BSD-3-Clause:

Redistribution and use in source and binary forms, with or without modification, are permitted provided that the following conditions are met:

1. Redistributions of source code must retain the above copyright notice, this list of conditions and the following disclaimer.
2. Redistributions in binary form must reproduce the above copyright notice, this list of conditions and the following disclaimer in the documentation and/or other materials provided with the distribution.
3. Neither the name of the copyright holder nor the names of its contributors may be used to endorse or promote products derived from this software without specific prior written permission.

THIS SOFTWARE IS PROVIDED BY THE COPYRIGHT HOLDERS AND CONTRIBUTORS "AS IS" AND ANY EXPRESS OR IMPLIED WARRANTIES, INCLUDING, BUT NOT LIMITED TO, THE IMPLIED WARRANTIES OF MERCHANTABILITY AND FITNESS FOR A PARTICULAR PURPOSE ARE DISCLAIMED. IN NO EVENT SHALL THE COPYRIGHT HOLDER OR CONTRIBUTORS BE LIABLE FOR ANY DIRECT, INDIRECT, INCIDENTAL, SPECIAL, EXEMPLARY, OR CONSEQUENTIAL DAMAGES (INCLUDING, BUT NOT LIMITED TO, PROCUREMENT OF SUBSTITUTE GOODS OR SERVICES; LOSS OF USE, DATA, OR PROFITS; OR BUSINESS INTERRUPTION) HOWEVER CAUSED AND ON ANY THEORY OF LIABILITY, WHETHER IN CONTRACT, STRICT LIABILITY, OR TORT (INCLUDING NEGLIGENCE OR OTHERWISE) ARISING IN ANY WAY OUT OF THE USE OF THIS SOFTWARE, EVEN IF ADVISED OF THE POSSIBILITY OF SUCH DAMAGE.

## Lens correction profiles

OpenRoom compiles the Lensfun project's calibration XML into a compressed table for Windows, macOS and Linux.
The [database attribution and license](licenses/native/lensfun-database/NOTICE.txt)
apply to the profiles. The reviewed snapshot is pinned in `native/camera/lensfun/`.
Before tagging a release, run `python scripts/check-lensfun-release.py`.
If the upstream data have changed, run it with `--update`, test the profiles and commit the new pin.

## Camera data

[RawTherapee 5.13](https://github.com/RawTherapee/RawTherapee/tree/1924179107995b01b73cdc7f4fe91e44fc8227a7)
supplies camera data at the revision in [source.json](native/camera/source.json).
The package builder copies only the files in the [profile inventory](licenses/profile-notices.json)
into `camera.zip`. Each entry records the source digest and available rights information.
See the [upstream notices](licenses/native/RawTherapee-5.13/) and
[GPL text](native/camera/COPYING.GPL-3.0). No RawTherapee executable or library is linked.

The rawler entries for Canon EOS R1 and Ra and Nikon D1H and D810A use D65
coefficients from [LibRaw 0.22.2's color table](https://github.com/RawTherapee/RawTherapee/blob/1924179107995b01b73cdc7f4fe91e44fc8227a7/rtengine/libraw/src/tables/colordata.cpp),
scaled by 1/10000. LibRaw credits Adobe DNG Converter for these measurements.
See the [copyright notice](licenses/native/libraw-0.22.3/COPYRIGHT) and
[LGPL 2.1](licenses/native/libraw-0.22.3/LICENSE.LGPL). The files are identical in both releases.
The Nikon sensor patterns and levels match rawler's D1 and D810 entries and were
checked against [RawSpeed's camera database](https://github.com/darktable-org/rawspeed/blob/e45d1091f5ed56d8a1485a29d49cc5300af1cfe6/data/cameras.xml)
(RawSpeed contributors, CC BY-SA 3.0).

The Rust [zip crate](https://github.com/zip-rs/zip2) reads individual profiles on demand.
See its [MIT license](licenses/rust/zip-4.6.1/LICENSE).
