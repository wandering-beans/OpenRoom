//! Both methods produce unbalanced, camera-linear RGB for the same DNG writer.
use anyhow::{Context, Result, bail, ensure};
use openroom_develop::timing;
use ort::{
    session::{Session, builder::GraphOptimizationLevel},
    value::TensorRef,
};
use rayon::prelude::*;
use rawler::{
    RawImage, RawImageData,
    cfa::{CFA, PlaneColor},
    decoders::{RawDecodeParams, RawMetadata},
    dng::{
        CropMode, DNG_VERSION_V1_4, DngCompression, DngPhotometricConversion, writer::DngWriter,
    },
    imgop::{
        Dim2, Point, Rect,
        sensor::{Demosaic, bayer::ppg::PPGDemosaic, xtrans::markesteijn::XTransMarkesteijnDemosaic},
    },
    pixarray::PixF32,
    rawimage::{BlackLevel, RawPhotometricInterpretation, WhiteLevel},
    rawsource::RawSource,
    tags::ExifTag,
};
use std::{
    fs::File,
    io::{BufWriter, Read, Write},
    path::{Path, PathBuf},
};

const TILE: usize = 512; // packed pixels
const RGB_TILE: usize = 2 * TILE;
const BORDER: usize = 2 * 64;
const STEP: usize = RGB_TILE - 2 * BORDER;

#[cfg(target_os = "macos")]
pub const GPU_PROVIDER: &str = "coreml";
#[cfg(target_os = "windows")]
pub const GPU_PROVIDER: &str = "directml";
#[cfg(target_os = "linux")]
pub const GPU_PROVIDER: &str = "webgpu";

fn load_runtime() -> Result<PathBuf> {
    let exe = std::env::current_exe()?;
    let bin = exe.parent().context("Invalid executable path")?;
    #[cfg(target_os = "macos")]
    let (bundled, library_name) = (bin.join("../Resources/ai-denoise"), "libonnxruntime.dylib");
    #[cfg(target_os = "windows")]
    let (bundled, library_name) = (bin.join("ai-denoise"), "onnxruntime.dll");
    #[cfg(target_os = "linux")]
    let (bundled, library_name) = (
        bin.join("../share/openroom/ai-denoise"),
        "libonnxruntime.so.1",
    );

    let (model, library) = if bundled.is_dir() {
        #[cfg(target_os = "macos")]
        let library = bin.join("../Frameworks").join(library_name);
        #[cfg(not(target_os = "macos"))]
        let library = bundled.join(library_name);
        (bundled.join("model_bayer.onnx"), library)
    } else {
        let dir = exe
            .ancestors()
            .find(|dir| dir.join("desktop/Cargo.toml").is_file())
            .context("Cannot locate OpenRoom development assets")?
            .join(".tools/ai-denoise");
        (dir.join("model_bayer.onnx"), dir.join(library_name))
    };
    ensure!(
        model.is_file() && library.is_file(),
        "AIノイズ除去のモデルまたは推論ライブラリが見つかりません。開発環境では scripts/prepare-ai-denoise.py を実行してください。"
    );
    #[cfg(target_os = "windows")]
    {
        use windows::{Win32::System::LibraryLoader::SetDllDirectoryW, core::HSTRING};
        // Only this worker needs the AI directory for delay-loaded DirectML.
        let directory = library.parent().context("Missing runtime directory")?;
        unsafe { SetDllDirectoryW(&HSTRING::from(directory.as_os_str())) }?;
    }
    ort::init_from(library)?.with_telemetry(false).commit();
    Ok(model)
}

fn session(provider: &str, model: &Path) -> Result<Session> {
    let options = Session::builder()?
        .with_intra_threads(4)?
        .with_optimization_level(GraphOptimizationLevel::Level1)?;
    let options = match provider {
        "cpu" => options,
        #[cfg(target_os = "macos")]
        GPU_PROVIDER => {
            use ort::ep::{
                CoreML,
                coreml::{ComputeUnits, ModelFormat},
            };
            // The Bayer model's intermediate values can exceed the FP16 range.
            let ep = CoreML::default()
                .with_model_format(ModelFormat::MLProgram)
                .with_compute_units(ComputeUnits::CPUAndGPU)
                .with_low_precision_accumulation_on_gpu(false)
                .with_static_input_shapes(true);
            let cache = super::coreml_cache::prepare(model).ok();
            let ep = match &cache {
                Some((directory, _lock)) => ep.with_model_cache_dir(directory.to_string_lossy()),
                None => ep,
            };
            return Ok(options.with_config_entry("session.disable_cpu_ep_fallback", "1")?
                .with_execution_providers([ep.build().error_on_failure()])?
                .commit_from_file(model)?);
        }
        #[cfg(target_os = "windows")]
        GPU_PROVIDER => return directml_session(options, model),
        #[cfg(target_os = "linux")]
        GPU_PROVIDER => options
            .with_execution_providers([ort::ep::WebGPU::default().build().error_on_failure()])?,
        _ => bail!("Unknown inference provider"),
    };
    Ok(options.commit_from_file(model)?)
}

#[cfg(target_os = "windows")]
fn directml_session(
    options: ort::session::builder::SessionBuilder,
    model: &Path,
) -> Result<Session> {
    use windows::Win32::Graphics::Dxgi::{
        CreateDXGIFactory1, DXGI_ADAPTER_FLAG_SOFTWARE, IDXGIFactory1,
    };
    let factory: IDXGIFactory1 = unsafe { CreateDXGIFactory1() }?;
    let mut adapters = Vec::new();
    for index in 0.. {
        let Ok(adapter) = (unsafe { factory.EnumAdapters1(index) }) else {
            break;
        };
        if let Ok(desc) = unsafe { adapter.GetDesc1() }
            && desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 == 0
        {
            adapters.push((std::cmp::Reverse(desc.DedicatedVideoMemory), index));
        }
    }
    adapters.sort_unstable();
    let options = options
        .with_memory_pattern(false)?
        .with_parallel_execution(false)?;
    let mut last_error = anyhow::anyhow!("No DirectML hardware adapter");
    for (_, index) in adapters {
        let ep = ort::ep::DirectML::default().with_device_id(index as i32);
        match options
            .clone()
            .with_execution_providers([ep.build().error_on_failure()])
            .and_then(|session| session.commit_from_file(model))
        {
            Ok(session) => return Ok(session),
            Err(error) => last_error = error.into(),
        }
    }
    Err(last_error)
}

fn infer_with_provider<T>(provider: &str, mut infer: impl FnMut(&str) -> Result<T>) -> Result<T> {
    if provider != "auto" {
        return infer(provider);
    }
    infer(GPU_PROVIDER).or_else(|gpu_error| {
        // Start the image over on CPU so tiles from a failed run cannot be retained.
        infer("cpu").with_context(|| {
            format!("{GPU_PROVIDER} inference failed ({gpu_error:#}); CPU retry failed")
        })
    })
}

fn reflect(position: isize, length: usize) -> usize {
    let last = length as isize - 1;
    let offset = position.rem_euclid(last * 2);
    offset.min(last * 2 - offset) as usize
}

struct Mosaic {
    pixels: Vec<f32>,
    width: usize,
    height: usize,
    red: Option<[isize; 2]>, // Only Bayer has a single red offset.
}

// Some files declare a much larger odd/even black-level difference than
// the sensor's shielded columns show. Check each half of the strip separately
// and use only its middle columns, away from readout and image boundaries.
fn masked_row_offset(
    pixels: &[u16], width: usize, strip: &Rect, black: &[f32], white: f32,
) -> f32 {
    let &[a, b, c, d] = black else { return 0.0 };
    let gap = 0.5 * (a + b - c - d);
    let mean = 0.25 * (a + b + c + d);
    let range = white - mean;
    if gap.abs() <= 2.0 * (a - b).abs().max((c - d).abs()).max(2.0)
        || gap.abs() > 0.01 * range
        || strip.width() < 32 || strip.height() < 256
        || strip.x().saturating_add(strip.width()) > width
        || strip.y().saturating_add(strip.height()) > pixels.len() / width
    {
        return 0.0;
    }
    let left = strip.x() + strip.width() / 4;
    let span = strip.width() / 4 * 2;
    let rows = strip.height() / 4 * 2;
    for start in [strip.y(), strip.y() + rows] {
        let mut sums = [0u64; 2];
        for y in start..start + rows {
            let i = y * width + left;
            sums[y % 2] += pixels[i..i + span].iter().map(|&v| u64::from(v)).sum::<u64>();
        }
        let [even, odd] = sums.map(|s| s as f32 / (rows / 2 * span) as f32);
        if (even - odd).abs() > 0.5 * gap.abs()
            || (0.5 * (even + odd) - mean).abs() > 2.0 * gap.abs()
        {
            return 0.0;
        }
    }
    // Halve the disputed row difference without changing the shared black.
    gap / (4.0 * range)
}

fn row_offset(raw: &RawImage, area: Rect) -> f32 {
    let (RawImageData::Integer(data), Some(active), &[white]) =
        (&raw.data, raw.active_area, raw.whitelevel.0.as_slice())
    else { return 0.0 };
    if (raw.blacklevel.width, raw.blacklevel.height) != (2, 2) {
        return 0.0;
    }
    let Some(strip) = raw.blackareas.iter().find(|r| r.x().saturating_add(r.width()) <= active.x())
    else { return 0.0 };
    let offset = masked_row_offset(data, raw.width, strip, &raw.blacklevel.as_vec(), white as f32);
    if area.y().is_multiple_of(2) { offset } else { -offset }
}

// The demosaicer assumes the X-Trans neighborhood geometry. A 6×6
// repeat alone is insufficient. Active-area offsets can shift the pattern.
fn is_xtrans(cfa: &CFA) -> bool {
    (cfa.width, cfa.height) == (6, 6) && openroom_noise_reduction::is_xtrans(&cfa.name)
}

impl Mosaic {
    fn from_raw(raw: &RawImage, area: Rect, preserve_shadows: bool) -> Result<Self> {
        let RawPhotometricInterpretation::Cfa(config) = &raw.photometric else {
            bail!("ノイズ除去にはBayerまたはX-Trans配列のRAWが必要です。");
        };
        let cfa = config.cfa.shift(area.x(), area.y());
        let red = match cfa.name.as_str() {
            "RGGB" => Some([0, 0]),
            "GRBG" => Some([1, 0]),
            "GBRG" => Some([0, 1]),
            "BGGR" => Some([1, 1]),
            _ if is_xtrans(&cfa) => None,
            _ => bail!("ノイズ除去にはBayerまたはX-Trans配列のRAWが必要です。"),
        };
        let black = &raw.blacklevel;
        let levels = black.as_vec();
        ensure!(
            raw.whitelevel.0.len() == 1 || (red.is_some() && raw.whitelevel.0.len() == 4),
            "Unsupported RAW white levels"
        );
        let white = raw.whitelevel.as_bayer_array();
        ensure!(
            black.width > 0
                && black.height > 0
                && black.cpp == 1
                && levels.len() == black.width * black.height
                && levels
                    .iter()
                    .all(|b| b.is_finite() && white.iter().all(|w| w > b)),
            "Invalid RAW black/white levels"
        );
        // The mathematical model estimates read noise on both sides of black.
        // Keep the established nonnegative input for the AI and the comparison.
        let floor = if preserve_shadows { -1.0 } else { 0.0 };
        let mut pixels = Vec::with_capacity(area.width() * area.height());
        for y in area.y()..area.y() + area.height() {
            for x in area.x()..area.x() + area.width() {
                let i = y * raw.width + x;
                let sample = match &raw.data {
                    RawImageData::Integer(data) => f32::from(data[i]),
                    RawImageData::Float(data) => data[i],
                };
                ensure!(sample.is_finite(), "Invalid RAW sample");
                let b = levels[(y % black.height) * black.width + x % black.width];
                pixels.push(((sample - b) / (white[(y % 2) * 2 + x % 2] - b)).clamp(floor, 1.));
            }
        }
        Ok(Self {
            pixels,
            width: area.width(),
            height: area.height(),
            red,
        })
    }

    fn pack(&self, left: isize, top: isize, tile: &mut [f32]) {
        // Reflect in sensor coordinates so Bayer phase also holds at odd image edges.
        let columns: [_; RGB_TILE] =
            std::array::from_fn(|x| reflect(left + x as isize, self.width));
        for (channel, plane) in tile.as_chunks_mut::<{ TILE * TILE }>().0.iter_mut().enumerate() {
            for (y, row) in plane.as_chunks_mut::<TILE>().0.iter_mut().enumerate() {
                let sy = reflect(top + (2 * y + channel / 2) as isize, self.height);
                for (x, value) in row.iter_mut().enumerate() {
                    *value = self.pixels[sy * self.width + columns[2 * x + channel % 2]];
                }
            }
        }
    }

    fn blend_with_original(
        self,
        cfa: &CFA,
        colors: &PlaneColor,
        pixels: &mut [u16],
        strength: u8,
        analytic: bool,
        reference: Option<&mut Vec<u16>>,
    ) {
        let width = self.width.max(7);
        let height = self.height.max(7);
        // PPG needs a three-pixel border, including for miniature crops.
        let input = if width == self.width && height == self.height {
            self.pixels
        } else {
            (0..height)
                .flat_map(|y| (0..width).map(move |x| (x, y)))
                .map(|(x, y)| {
                    self.pixels[reflect(y as isize, self.height) * self.width
                        + reflect(x as isize, self.width)]
                })
                .collect()
        };
        let input = PixF32::new_with(input, width, height);
        let roi = Rect::new(Point::zero(), input.dim());
        let baseline = if self.red.is_some() {
            PPGDemosaic::new().demosaic(&input, cfa, colors, roi)
        } else {
            XTransMarkesteijnDemosaic::new_pass_1().demosaic(&input, cfa, colors, roi)
        };
        drop(input);
        let stride = self.width * 3;
        let rows = pixels.par_chunks_exact_mut(stride).zip(baseline.pixels().par_chunks_exact(width));
        let mix = |(row, originals): (&mut [u16], &[[f32; 3]]), mut reference: Option<&mut [u16]>| {
            for (i, (pixel, original)) in row.as_chunks_mut::<3>().0.iter_mut().zip(originals).enumerate() {
                let base = original.map(|v| (v.clamp(0., 1.) * 65535.).round() as u16);
                if let Some(before) = reference.as_deref_mut() {
                    before[3 * i..3 * i + 3].copy_from_slice(&base);
                }
                if strength == 0 {
                    *pixel = base;
                } else if strength < 100 {
                    *pixel = if analytic {
                        openroom_noise_reduction::blend(base, *pixel, strength)
                    } else {
                        let amount = u32::from(strength);
                        std::array::from_fn(|j| {
                            ((u32::from(base[j]) * (100 - amount) + u32::from(pixel[j]) * amount + 50) / 100) as u16
                        })
                    };
                }
            }
        };
        if let Some(before) = reference {
            before.resize(self.width * self.height * 3, 0);
            rows.zip(before.par_chunks_exact_mut(stride)).for_each(|(row, dst)| mix(row, Some(dst)));
        } else {
            rows.for_each(|row| mix(row, None));
        }
    }

    fn infer(&self, session: &mut Session) -> Result<(Vec<u16>, usize)> {
        let red = self.red.context("AI denoise requires Bayer data")?;
        let mut rgb = vec![0f32; self.width * self.height * 3];
        let mut tile = vec![0.; 4 * TILE * TILE];
        let mut count = 0;
        for y in (-red[1]..self.height as isize).step_by(STEP) {
            for x in (-red[0]..self.width as isize).step_by(STEP) {
                self.pack(x - BORDER as isize, y - BORDER as isize, &mut tile);
                let input = TensorRef::from_array_view(([1, 4, TILE, TILE], tile.as_slice()))?;
                let output = session.run(ort::inputs!["input" => input])?;
                let (shape, samples) = output
                    .get("output")
                    .context("Missing Bayer output")?
                    .try_extract_tensor::<f32>()?;
                ensure!(
                    **shape == [1, 3, RGB_TILE as i64, RGB_TILE as i64],
                    "Unexpected Bayer output size"
                );
                ensure!(
                    samples.iter().all(|v| v.is_finite()),
                    "推論結果に無効な画素値があります。"
                );
                for row in y.max(0)..(y + STEP as isize).min(self.height as isize) {
                    for col in x.max(0)..(x + STEP as isize).min(self.width as isize) {
                        let src =
                            ((row - y) as usize + BORDER) * RGB_TILE + (col - x) as usize + BORDER;
                        let dst = (row as usize * self.width + col as usize) * 3;
                        for c in 0..3 {
                            rgb[dst + c] = samples[c * RGB_TILE * RGB_TILE + src];
                        }
                    }
                }
                count += 1;
            }
        }
        // Match gain once over the whole image. Per-tile gains leave exposure steps at seams.
        let input_sum: f64 = self.pixels.iter().map(|&v| f64::from(v)).sum();
        // Compare each original sensor sample with the same output color at that site.
        let mut output_sum = 0.;
        for (y, row) in rgb.chunks_exact(self.width * 3).enumerate() {
            for (x, pixel) in row.as_chunks::<3>().0.iter().enumerate() {
                let channel = ((x + red[0] as usize) % 2) + ((y + red[1] as usize) % 2);
                output_sum += f64::from(pixel[channel]);
            }
        }
        ensure!(
            input_sum == 0. || output_sum > 1e-12,
            "Invalid Bayer output gain"
        );
        let scale = if input_sum == 0. {
            0.
        } else {
            (input_sum / output_sum) as f32
        };
        ensure!(scale.is_finite(), "Invalid Bayer output gain");
        Ok((
            rgb.into_iter()
                .map(|v| ((v * scale).clamp(0., 1.) * 65535.).round() as u16)
                .collect(),
            count,
        ))
    }

    fn infer_onnx(&self, provider: &str) -> Result<(Vec<u16>, usize, String)> {
        let model = load_runtime()?;
        #[cfg(target_os = "linux")]
        let provider = if provider == "auto" && !openroom_develop::has_vulkan_gpu() {
            "cpu"
        } else {
            provider
        };
        infer_with_provider(provider, |ep| {
            // The compiled model can still be in use after session creation releases the compiler lock.
            #[cfg(target_os = "macos")]
            let _cache_use = (ep == GPU_PROVIDER).then(|| super::coreml_cache::in_use().ok());
            let (pixels, tiles) = self.infer(&mut session(ep, &model)?)?;
            Ok((pixels, tiles, ep.to_owned()))
        })
    }

    fn analytic(&self, cfa: &CFA, colors: &PlaneColor, offset: f32) -> Result<Vec<u16>> {
        use openroom_noise_reduction::denoise_rgb;
        let mut stage = timing::start("denoise-analytic");
        denoise_rgb(&self.pixels, self.width, self.height, &cfa.name, |mut pixels| {
            // Correct only the estimate, never the original used for comparison.
            if offset != 0.0 {
                for (y, row) in pixels.chunks_exact_mut(self.width).enumerate() {
                    let shift = if y % 2 == 0 { offset } else { -offset };
                    for v in row {
                        *v = (*v + (1.0 - *v) * shift).clamp(0.0, 1.0);
                    }
                }
            }
            drop(stage.take());
            let interpolation = timing::start("denoise-demosaic");
            let filtered = Self { pixels, ..*self };
            // Use the same interpolation and rounding as the untreated reference.
            let mut rgb = vec![0; self.width * self.height * 3];
            filtered.blend_with_original(cfa, colors, &mut rgb, 0, true, None);
            drop(interpolation);
            stage = timing::start("denoise-color");
            rgb
        })
    }
}

// This file belongs to one dialog and is shared only between trials of the same source.
fn cached_inference(path: &Path, samples: usize) -> Option<Vec<u16>> {
    let mut file = File::open(path).ok()?;
    if file.metadata().ok()?.len() != (samples * 2) as u64 { return None; }
    let mut pixels = Vec::with_capacity(samples);
    let mut bytes = [0u8; 64 * 1024];
    while pixels.len() < samples {
        let count = ((samples - pixels.len()) * 2).min(bytes.len());
        file.read_exact(&mut bytes[..count]).ok()?;
        pixels.extend(bytes[..count].as_chunks::<2>().0.iter().copied().map(u16::from_ne_bytes));
    }
    Some(pixels)
}

pub(super) fn denoise(
    source: &Path,
    destination: &Path,
    provider: &str,
    crop: bool,
    strength: u8,
    cache: Option<&Path>,
    reference_dng: Option<(&Path, &openroom_develop::Settings)>,
) -> Result<(usize, String, Option<tempfile::TempPath>)> {
    ensure!(strength <= 100, "Invalid denoise strength");
    let decode = timing::start("denoise-decode");
    ensure!(
        source.metadata()?.len() <= 1024 * 1024 * 1024,
        "Photo exceeds 1 GiB"
    );
    let input = RawSource::new(source)?;
    let decoder = rawler::get_decoder(&input)?;
    let params = RawDecodeParams::default();
    let header = decoder.raw_image(&input, &params, true)?;
    ensure!(
        header
            .width
            .checked_mul(header.height)
            .is_some_and(|n| n > 0 && n <= openroom_media::MAX_DEVELOP_PIXELS as usize),
        "Development input exceeds 120 megapixels or is empty"
    );
    let xtrans = matches!(&header.photometric, RawPhotometricInterpretation::Cfa(c) if is_xtrans(&c.cfa));
    ensure!(!xtrans || provider == "analytic", "X-TransのRAWには「数理モデル（試験版）」を選んでください。");
    ensure!(
        header.cpp == 1 && (xtrans
            || matches!(&header.photometric, RawPhotometricInterpretation::Cfa(c) if c.cfa.width == 2 && c.cfa.height == 2)),
        "ノイズ除去にはBayerまたはX-Trans配列のRAWが必要です。"
    );
    let mut raw = decoder.raw_image(&input, &params, false)?;
    ensure!(
        raw.dim() == header.dim() && raw.cpp == 1,
        "RAW dimensions changed"
    );
    ensure!(
        raw.wb_coeffs[..3].iter().all(|v| v.is_finite() && *v > 0.)
            && !raw.color_matrix.is_empty()
            && raw
                .color_matrix
                .values()
                .all(|m| m.len() == 9 && m.iter().all(|v| v.is_finite())),
        "Missing three-channel camera color calibration"
    );
    let metadata = decoder.raw_metadata(&input, &params)?;
    let mut area = raw
        .active_area
        .unwrap_or(Rect::new(Point::zero(), raw.dim()));
    ensure!(
        area.width() >= 2
            && area.height() >= 2
            && area.x() + area.width() <= raw.width
            && area.y() + area.height() <= raw.height,
        "Invalid active sensor area"
    );
    if crop {
        let side = (STEP - 2).min(area.width()).min(area.height());
        area.p.x += (area.width() - side) / 2;
        area.p.y += (area.height() - side) / 2;
        area.d = Dim2::new(side, side);
    }
    let analytic = provider == "analytic";
    let mut mosaic = Mosaic::from_raw(&raw, area, analytic && strength > 0)?;
    ensure!(mosaic.red.is_none() == xtrans, "RAW sensor pattern changed");
    ensure!(!xtrans || area.width().min(area.height()) >= 64, "X-Trans active area too small");
    let offset = if analytic && !xtrans && strength > 0 { row_offset(&raw, area) } else { 0.0 };
    raw.data = RawImageData::Integer(Vec::new());
    let RawPhotometricInterpretation::Cfa(config) = &raw.photometric else {
        bail!("Expected a RAW mosaic");
    };
    let cfa = config.cfa.shift(area.x(), area.y());
    drop(decode);
    let (mut pixels, tiles, provider) = if strength == 0 {
        (
            vec![0; area.width() * area.height() * 3],
            0,
            "none".to_owned(),
        )
    } else if let Some(pixels) = cache.and_then(|p| cached_inference(p, area.width() * area.height() * 3)) {
        (pixels, 0, "cached".into())
    } else {
        let inference = if analytic {
            (mosaic.analytic(&cfa, &config.colors, offset)?, 0, provider.to_owned())
        } else {
            let _inference = timing::start("denoise-ai");
            mosaic.infer_onnx(provider)?
        };
        if let Some(path) = cache && let Ok(mut file) = File::create_new(path) {
            use image::EncodableLayout;
            if file.write_all(inference.0.as_slice().as_bytes()).is_err() {
                drop(file);
                let _ = std::fs::remove_file(path);
            }
        }
        inference
    };
    let mut reference_pixels = reference_dng.map(|_| Vec::with_capacity(pixels.len()));
    if strength < 100 || reference_pixels.is_some() {
        let _blend = timing::start("denoise-reference-blend");
        if analytic && strength > 0 {
            for sample in &mut mosaic.pixels {
                *sample = sample.max(0.0);
            }
        }
        // Mix in camera-linear space before white balance, tone curves and display conversion.
        mosaic.blend_with_original(
            &cfa, &config.colors, &mut pixels, strength, analytic, reference_pixels.as_mut(),
        );
    } else {
        drop(mosaic);
    }
    let _encode = timing::start("denoise-dng");
    raw.width = area.width();
    raw.height = area.height();
    raw.cpp = 3;
    raw.bps = 16;
    raw.blackareas.clear();
    raw.active_area = None;
    raw.crop_area = raw
        .crop_area
        .filter(|rect| {
            !crop
                && rect.x() >= area.x()
                && rect.y() >= area.y()
                && rect.x() + rect.width() <= area.x() + area.width()
                && rect.y() + rect.height() <= area.y() + area.height()
        })
        .map(|rect| rect.adapt(&area));
    raw.blacklevel = BlackLevel::zero(1, 1, 3);
    raw.whitelevel = WhiteLevel::new(vec![65535; 3]);
    raw.photometric = RawPhotometricInterpretation::LinearRaw;
    // The development engine fits its tone curve to the camera's embedded JPEG.
    // Keep a small unrotated reference; the DNG orientation applies to every frame.
    let reference = if crop {
        None
    } else {
        decoder
            .preview_image(&input, &params)
            .ok()
            .flatten()
            .or_else(|| decoder.full_image(&input, &params).ok().flatten())
            .map(|image| image.thumbnail(1024, 1024))
    };
    if let Some(((path, settings), original)) = reference_dng.zip(reference_pixels) {
        raw.data = RawImageData::Integer(original);
        // Film grain depends on the file bytes. Use the same encoding as a
        // zero-strength save so the cached original has the same grain.
        let grain = settings.film_look.is_some() && settings.film_grain > 0.;
        let compression = if analytic && !grain { DngCompression::Uncompressed } else { DngCompression::Lossless };
        write_linear_dng(File::create_new(path)?, &raw, &metadata, reference.as_ref(), compression)?;
    }
    raw.data = RawImageData::Integer(pixels);
    write_linear_dng(File::create_new(destination)?, &raw, &metadata, reference.as_ref(), DngCompression::Lossless)?;
    // A session immediately reopens the image for both camera matching and
    // full-size rendering. Keep the saved DNG compressed, and use a disposable
    // linear copy for those reads. Missing scratch space must not block a save.
    let preview = if analytic && !crop && strength > 0 && cache.is_some() {
        destination.parent().and_then(|dir| {
            let (file, path) = tempfile::Builder::new().suffix(".dng").tempfile_in(dir).ok()?.into_parts();
            write_linear_dng(file, &raw, &metadata, reference.as_ref(), DngCompression::Uncompressed).ok()?;
            Some(path)
        })
    } else {
        None
    };
    Ok((tiles, provider, preview))
}

fn write_linear_dng(
    file: File,
    raw: &RawImage,
    metadata: &RawMetadata,
    reference: Option<&image::DynamicImage>,
    compression: DngCompression,
) -> Result<()> {
    let mut writer = BufWriter::new(file);
    let mut dng = DngWriter::new(&mut writer, DNG_VERSION_V1_4)?;
    dng.load_base_tags(raw)?;
    dng.load_metadata(metadata)?;
    let orientation = metadata.exif.orientation
        .filter(|value| (1..=8).contains(value))
        .unwrap_or_else(|| raw.orientation.to_u16().max(1));
    dng.root_ifd_mut().add_tag(ExifTag::Orientation, orientation);
    let mut frame = if let Some(reference) = reference {
        dng.thumbnail(reference)?;
        dng.subframe(0)
    } else {
        dng.subframe_on_root(0)
    };
    frame.raw_image(
        raw,
        CropMode::Best,
        compression,
        DngPhotometricConversion::Original,
        1,
    )?;
    frame.finalize()?;
    if let Some(reference) = reference {
        let mut preview = dng.subframe(1);
        preview.preview(reference, 0.92)?;
        preview.finalize()?;
    }
    dng.close()?;
    writer.flush()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn denoise_row_offset_requires_two_consistent_masked_sections() {
        let strip = Rect::new(Point::new(4, 1), Dim2::new(32, 256));
        let levels = [2032., 2032., 2064., 2064.];
        let mut data = vec![2048; 40 * 257];
        let offset = |data: &[u16], levels: &[f32]| masked_row_offset(data, 40, &strip, levels, 10240.);
        assert_eq!(offset(&data, &levels), -8.0 / 8192.0);
        assert_eq!(offset(&data, &[2032., 2064., 2064., 2064.]), 0.0);
        assert_eq!(offset(&data[..40 * 256], &levels), 0.0);
        for row in data.chunks_exact_mut(40).skip(129).step_by(2) {
            row.fill(2080);
        }
        assert_eq!(offset(&data, &levels), 0.0);
        data.fill(0);
        assert_eq!(offset(&data, &levels), 0.0);
    }

    #[test]
    fn xtrans_requires_the_sensor_pattern_even_after_cropping() {
        let cfa = CFA::new("GGRGGBGGBGGRBRGRBGGGBGGRGGRGGBRBGBRG");
        for y in 0..6 {
            for x in 0..6 {
                assert!(is_xtrans(&cfa.shift(x, y)));
            }
        }
        assert!(!is_xtrans(&CFA::new("RGGB")));
        assert!(!is_xtrans(&CFA::new("GRGGGBGGBGGRBRGRBGGGBGGRGGRGGBRBGBRG")));
    }

    #[test]
    fn auto_prefers_gpu_and_retries_only_failed_inference() {
        for (mode, failure, expected) in [
            ("auto", false, vec![GPU_PROVIDER]),
            ("auto", true, vec![GPU_PROVIDER, "cpu"]),
            (GPU_PROVIDER, true, vec![GPU_PROVIDER]),
            ("cpu", false, vec!["cpu"]),
        ] {
            let mut calls = Vec::new();
            let result = infer_with_provider(mode, |ep| {
                calls.push(ep.to_owned());
                ensure!(!(failure && ep == GPU_PROVIDER), "inference failed");
                Ok(())
            });
            assert_eq!(calls, expected);
            assert_eq!(result.is_ok(), !(mode == GPU_PROVIDER && failure));
        }
        assert!(infer_with_provider::<()>("auto", |_| bail!("unavailable")).is_err());
    }

    #[test]
    fn strength_mixes_linear_channels_for_every_bayer_phase() {
        for pattern in ["RGGB", "GRBG", "GBRG", "BGGR"] {
            let cfa = CFA::new(pattern);
            for (width, height) in [(3, 2), (15, 9)] {
                let values = [0.2, 0.4, 0.6];
                for amount in [0, 50, 100] {
                    let samples = (0..width * height)
                        .map(|i| values[cfa.color_at(i / width, i % width)])
                        .collect();
                    let mosaic = Mosaic {
                        pixels: samples,
                        width,
                        height,
                        red: Some([0, 0]),
                    };
                    let mut output = vec![65535; width * height * 3];
                    let mut reference = Vec::new();
                    mosaic.blend_with_original(
                        &cfa, &PlaneColor::default(), &mut output, amount, false, Some(&mut reference),
                    );
                    assert_eq!(reference.len(), output.len());
                    for (sample, value) in reference.iter().zip(values.into_iter().cycle()) {
                        assert!((f32::from(*sample) - value * 65535.).abs() <= 1.);
                    }
                    for pixel in output.as_chunks::<3>().0 {
                        for (value, channel) in pixel.iter().zip(values) {
                            let expected = channel + (1. - channel) * f32::from(amount) / 100.;
                            assert!((f32::from(*value) - expected * 65535.).abs() <= 1.);
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn mirrored_tiles_preserve_all_four_phases_on_odd_edges() {
        for red in [[0, 0], [1, 0], [0, 1], [1, 1]] {
            let mosaic = Mosaic {
                width: 7,
                height: 5,
                red: Some(red),
                pixels: (0..35)
                    .map(|p| (((p / 7 + red[1]) % 2) * 2 + (p % 7 + red[0]) % 2) as f32)
                    .collect(),
            };
            let mut tile = vec![0.; 4 * TILE * TILE];
            mosaic.pack(
                -red[0] - BORDER as isize,
                -red[1] - BORDER as isize,
                &mut tile,
            );
            for (plane, values) in tile.as_chunks::<{ TILE * TILE }>().0.iter().enumerate() {
                assert!(values.iter().all(|&v| v == plane as f32));
            }
        }
    }
}
