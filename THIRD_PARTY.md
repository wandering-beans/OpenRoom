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

The default desktop builds for macOS, Windows and Linux use the pinned rtengine described below. Builds without rtengine can use rawler and the Rust camera-profile processing. No Adobe profiles, algorithms, models, icons, or logos are bundled. The UI reference and official documentation describe intended behavior; the processing results differ from Lightroom Classic.

- Catalog recipe and Photoshop composite ZIP compression: flate2 https://github.com/rust-lang/flate2-rs (MIT/Apache-2.0). Development reads precision-preserving RGB/grayscale saved composites separately from ag-psd.

RAW color conversion implements the public DNG matrix, ForwardMatrix and HSV-table model in Rust. Installed DCP files are read locally and are not redistributed. The measured default RAW tone table contains only numeric responses to a synthetic neutral ramp.

Robertson (1968) isotemperature data: Wyszecki & Stiles, *Color Science*, table 1(3.11), as tabulated by Colour (https://github.com/colour-science/colour/blob/develop/colour/temperature/robertson1968.py), Copyright 2013 Colour Developers, BSD-3-Clause:

Redistribution and use in source and binary forms, with or without modification, are permitted provided that the following conditions are met:

1. Redistributions of source code must retain the above copyright notice, this list of conditions and the following disclaimer.
2. Redistributions in binary form must reproduce the above copyright notice, this list of conditions and the following disclaimer in the documentation and/or other materials provided with the distribution.
3. Neither the name of the copyright holder nor the names of its contributors may be used to endorse or promote products derived from this software without specific prior written permission.

THIS SOFTWARE IS PROVIDED BY THE COPYRIGHT HOLDERS AND CONTRIBUTORS "AS IS" AND ANY EXPRESS OR IMPLIED WARRANTIES, INCLUDING, BUT NOT LIMITED TO, THE IMPLIED WARRANTIES OF MERCHANTABILITY AND FITNESS FOR A PARTICULAR PURPOSE ARE DISCLAIMED. IN NO EVENT SHALL THE COPYRIGHT HOLDER OR CONTRIBUTORS BE LIABLE FOR ANY DIRECT, INDIRECT, INCIDENTAL, SPECIAL, EXEMPLARY, OR CONSEQUENTIAL DAMAGES (INCLUDING, BUT NOT LIMITED TO, PROCUREMENT OF SUBSTITUTE GOODS OR SERVICES; LOSS OF USE, DATA, OR PROFITS; OR BUSINESS INTERRUPTION) HOWEVER CAUSED AND ON ANY THEORY OF LIABILITY, WHETHER IN CONTRACT, STRICT LIABILITY, OR TORT (INCLUDING NEGLIGENCE OR OTHERWISE) ARISING IN ANY WAY OUT OF THE USE OF THIS SOFTWARE, EVEN IF ADVISED OF THE POSSIBILITY OF SUCH DAMAGE.

## Lens correction profiles

OpenRoom bundles the Lensfun project's calibration XML on Windows, macOS and Linux.
The [database attribution and license](licenses/native/lensfun-database/NOTICE.txt)
apply to the profiles. The reviewed snapshot is pinned in `native/rtengine/lensfun/`.
Before tagging a release, run `python scripts/check-lensfun-release.py`.
If the upstream data have changed, run it with `--update`, test the profiles and commit the new pin.

## Desktop rtengine integration

RawTherapee 5.13, commit `1924179107995b01b73cdc7f4fe91e44fc8227a7`:
[upstream source](https://github.com/RawTherapee/RawTherapee/tree/1924179107995b01b73cdc7f4fe91e44fc8227a7),
[engine license notice](https://github.com/RawTherapee/RawTherapee/blob/1924179107995b01b73cdc7f4fe91e44fc8227a7/rtengine/rtengine.h).
The engine is GPL-3.0-or-later. The unmodified license text is retained in
[native/rtengine/COPYING.GPL-3.0](native/rtengine/COPYING.GPL-3.0).
The C ABI and Rust FFI crate are part of this GPL-covered integration.

`native/rtengine/source.json` pins the upstream revision.
`native/rtengine/float-preview.patch` records the engine-only CMake target,
scene-linear float access without unused display stages or buffers, explicit preview scale,
extended-color retention, initialized X-Trans homogeneity-map halos, and ordered
accumulation of overlapping denoise tiles with serial per-tile reductions.
The bridge processes up to four noise-reduction tiles at a time to bound scratch memory.
Linear projection uses up to eight threads in the editor and four per import worker.
When an idle import worker for the selected RAW moves to the editor it adopts
the editor's thread and cache limits without reopening the sensor.
Full-size filters and settled color edits use up to eight threads. Reduced draft
filters use up to four.
The editor can reuse sensor-channel sums from the first high-quality projection
for white balance edits. It retains at most 48 MiB for the display and 3 MiB
for a draft. One-shot imports skip this allocation.
`native/rtengine/fit-preview.patch` caches whole rows up to that same limit for
larger previews. It fits more distortion coordinates in the 96 MiB lens map by
storing exact differences between neighboring float coordinates. Unrepresentable
runs are recomputed with Lensfun. The patch also specializes common sampling
strides, vectorizes the logarithmic lens input on ARM64 and shortens AMaZE's
interpolation dependency chain without changing the order of the pixel sums.
`native/rtengine/preview-region.patch` limits projections to the requested viewport.
`native/rtengine/sensor-preview.patch` batches Bayer and X-Trans white balance
samples and decodes pairs of 12-bit or 14-bit lossless Nikon samples using the
engine's Huffman tables. The 14-bit lossless X-Trans path reads bounded strips
directly from the mapped RAF and reuses the engine's predictors. LibRaw still
identifies the file and handles unsupported layouts, non-identity curves and
failed decodes.
`native/rtengine/zoom-preview.patch` computes full-quality AMaZE and three-pass
X-Trans tiles on demand for native zoom. Panning and returning to Fit reuse
completed tiles on the original sensor grid. X-Trans scaling reuses the
coefficients for each six-column pattern. The X-Trans homogeneity filters
sum rows and columns separately and keep the original direction order
when averaging samples. Shortened AMaZE tiles reset the
interpolation buffers that would otherwise expose samples from a preceding
tile at the bottom and right edges. The patch also batches DCP
conversions and passes mapped Lensfun coordinates directly to the sampler.
The Lensfun database loads alongside the first sensor decode and finishes
before any profile lookup. The bridge reads the histogram reference in parallel.
Luminance denoising uses a fixed 64×64 FFTW plan so timing noise cannot
select different transforms for preview and export. It reuses the overlap
weights, including the right edge, and skips transforms for discarded blocks.
`native/rtengine/linear-preview.patch` excludes upstream scheduling, display,
profile management and export jobs from the engine target. For compatible
single-frame mosaics it reads LibRaw samples directly, avoiding the four-channel
intermediate image. Special decoder corrections still use LibRaw's normal path.
Single-frame Bayer and X-Trans previews can reuse a prepared mosaic when
switching from a fast draft to the final demosaic. With automatic sensor CA
disabled, the final demosaic releases that temporary plane. The original
samples remain available if a sensor correction changes.
The patch also batches independent Bayer interpolation steps on ARM64 with Clang,
inlines DCP profile interpolation and sums reduced samples in scanline order.
The luminance denoiser skips blocks outside the output while retaining the
edge weights and padded transforms used to reconstruct visible samples.
The Lensfun integration uses all three channel positions from each correction lookup.
`native/rtengine/lens-map.patch` reuses losslessly representable coordinates for
repeated projections and measures the extra source pixels required for interpolation.
The editor retains up to 96 MiB of coordinates starting with the first fitted
view and up to 6 MiB for repeated whole-photo drafts. Panning to a new region
or changing the lens profile or chromatic aberration settings invalidates the map.
`native/rtengine/lens-batch.patch` processes adjacent Lensfun samples together.
Its four-lane exponential follows the scalar routine in RawTherapee's `sleef.h`
(Naoki Shibata and contributors, Boost Software License 1.0).
`native/rtengine/lens-rgb.patch` shares the interpolation coordinates across
RGB channels when the lens profile only corrects distortion and the scalar
exponential matches the platform's three-channel sampler.
`native/rtengine/denoise-region.patch` limits manual noise reduction to overlapping
tiles that contribute to a zoomed preview, keeping the full photo’s tile grid.
`native/rtengine/decoded-thumbnail.patch` samples the decoded single-frame Bayer
or X-Trans mosaic for tone matching when its layout allows exact reuse.
`native/rtengine/mosaic-prepare.patch` reuses automatic camera multipliers and
scales eligible sensor data directly from the original mosaic.
`native/rtengine/amaze-tiles.patch` resets two reused AMaZE interpolation buffers
so tile borders do not depend on which tile a thread processed previously.
`native/rtengine/portrait-preview.patch` transposes short strips for quarter
turns and lets a pending viewport interrupt a background RAW projection.
`native/rtengine/preview-sharpen.h` adapts the standard unsharp mask from
`rtengine/ipsharpen.cc` (Gabor Horvath, GPL-3.0-or-later) to reuse the Lab
projection and the blur and contrast planes across viewport edits.
`native/rtengine/bridge.cc` calls the image source synchronously on the worker,
allocates the requested view, and reuses eligible sensor preprocessing from
the draft for the final demosaic. It tracks changes to shared sensor data
across sessions. The bridge runs manual detail processing and fits the initial
RAW tone to the embedded camera JPEG using the upstream auto-matched curve.
It keeps the fitted curve monotonic and preserves
extended highlight values when applying it. Missing reference curves fall back
to the existing default RAW tone.
`native/rtengine/preview-resize.h` combines the output copy and Lanczos3
reduction for opaque RAW previews up to a factor of two. It retains double
precision weights and float rounding between passes, using at most twelve
filtered rows per thread. Calibration and full-resolution export keep the
original projection.
Camera constants and upstream ICC/DCP data are copied from the same pinned source.
No Adobe installation profiles are copied into the package.

The local app includes the license, pin and patch in `Contents/Resources/licenses`,
and data in `Contents/Resources/rtengine`. It dynamically links the native bridge
and its required dependencies from `Contents/Frameworks`. Dependencies include
GLib/GLibmm/Gio (LGPL), Little CMS 2 (MIT), FFTW (GPL), LibRaw (LGPL/CDDL),
Exiv2 (GPL), libiptcdata (LGPL), libomp (Apache-2.0 with LLVM exceptions),
and the codecs selected by the installed Homebrew builds.
Upstream notices remain authoritative: [FFTW](https://www.fftw.org/),
[LibRaw](https://www.libraw.org/), [Exiv2](https://exiv2.org/),
[Little CMS](https://www.littlecms.com/), [LLVM OpenMP](https://openmp.llvm.org/).
GTK build dependencies support upstream common code; no RawTherapee GUI target is built.

Before distributing the linked application, provide its complete corresponding source
and the covered libraries' corresponding source, exact revisions, local modifications,
build/install scripts, notices and applicable relinking materials. The bundled pin,
patch and notice inventory alone are not complete corresponding source.

## AI denoise

OpenRoom uses Benoit Brummer's RawNIND UtNet2 Bayer model under GPL-3.0. The model and Microsoft ONNX Runtime 1.23.2 are downloaded and verified during the macOS arm64, Windows x64 and Ubuntu x86_64 builds. The Windows and Ubuntu builds use the native libraries from Microsoft’s onnxruntime-node 1.23.2 package. Windows also ships DirectML 1.15.4 and the app-local Microsoft Visual C++ runtime required by ONNX Runtime. [DirectML notices](licenses/native/directml-1.15.4/) · [Native runtime package](https://www.npmjs.com/package/onnxruntime-node/v/1.23.2). Inference runs locally. The installer pins both the archive and extracted file hashes. [RawNIND](https://github.com/trougnouf/rawnind_jddc) · [darktable ONNX export](https://github.com/darktable-org/darktable-ai/tree/release-5.6.0/models/rawdenoise-nind) · [ONNX Runtime notices](licenses/native/onnxruntime-1.23.2/ThirdPartyNotices.txt)
