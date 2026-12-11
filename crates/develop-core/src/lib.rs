//! Non-destructive photo development with optional native processing and Metal acceleration.
mod camera_profile;
#[cfg(any(
    test,
    all(desktop_rtengine, feature = "rtengine")
))]
mod camera_saturation;
mod color;
mod curve;
pub mod film;
pub mod masks;
pub mod repair;
mod raster_tone;
mod raw_color;
pub use raw_color::raster_gray_point;
#[cfg(all(desktop_rtengine, feature = "rtengine"))]
mod rtengine;
mod settings;
pub mod timing;
#[cfg(all(target_os = "windows", feature = "direct3d"))]
mod thumbnail;
#[cfg(all(target_os = "windows", feature = "direct3d"))]
pub use thumbnail::library_thumbnail;
use anyhow::{Context, Result, ensure};
use image::{
    DynamicImage, ImageBuffer, ImageDecoder, ImageEncoder, Rgba, Rgba32FImage, RgbaImage, imageops,
};
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
pub use settings::Settings;
mod mask_space;
pub use mask_space::MaskSpace;
use mask_space::CanvasMap;

#[cfg(all(target_os = "linux", feature = "vulkan"))]
pub fn has_vulkan_gpu() -> bool {
    unsafe extern "C" {
        fn openroom_has_vulkan_gpu() -> bool;
    }
    unsafe { openroom_has_vulkan_gpu() }
}
use std::{borrow::Cow, io::Write, path::Path, time::Instant};

#[cfg(all(desktop_rtengine, feature = "rtengine"))]
pub const RENDER_VERSION: &str = "develop-rtengine-5.13-19241791-v14";
#[cfg(not(all(desktop_rtengine, feature = "rtengine")))]
pub const RENDER_VERSION: &str = "develop-v11";

#[cfg(all(desktop_rtengine, feature = "rtengine"))]
pub const RAW_RENDER_VERSION: &str = concat!("develop-rtengine-5.13-19241791-v18-", env!("OPENROOM_LENS_DB_VERSION"));
#[cfg(not(all(desktop_rtengine, feature = "rtengine")))]
pub const RAW_RENDER_VERSION: &str = RENDER_VERSION;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BaseInfo {
    #[serde(default)]
    pub grain_seed: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_ca_supported: Option<bool>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub lens_profiles: Vec<(String, u32)>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub camera_saturation: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native_source: Option<std::path::PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw: Option<advanced_explorer_media::develop_input::RawColor>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raster_wb_temperature: Option<f32>,
    pub source_width: u32,
    pub source_height: u32,
    pub width: u32,
    pub height: u32,
    pub source_kind: String,
    pub color_note: String,
}
#[derive(Clone)]
pub struct WorkingImage {
    pub pixels: Rgba32FImage,
    pub info: BaseInfo,
}

/// Owns one immutable source and reuses its native stage while Rust-only sliders change.
pub struct PreviewRenderer {
    working: WorkingImage,
    #[cfg(all(desktop_rtengine, feature = "rtengine"))]
    native_preview: Option<NativePreview>,
}

#[cfg(all(desktop_rtengine, feature = "rtengine"))]
struct NativePreview {
    adjustments: advanced_explorer_rtengine::Adjustments,
    source_size: u64,
    source_modified: std::time::SystemTime,
    working: Option<WorkingImage>,
}

impl PreviewRenderer {
    pub fn new(working: WorkingImage) -> Self {
        Self {
            working,
            #[cfg(all(desktop_rtengine, feature = "rtengine"))]
            native_preview: None,
        }
    }

    pub fn working(&self) -> &WorkingImage {
        &self.working
    }

    pub fn render(
        &mut self,
        settings: &Settings,
        cancelled: &(dyn Fn() -> bool + Sync),
    ) -> Result<RenderedImage> {
        #[cfg(all(desktop_rtengine, feature = "rtengine"))]
        if self
            .working
            .pixels
            .width()
            .max(self.working.pixels.height())
            <= 1600
            && rtengine::required(&self.working, settings)
        {
            let start = Instant::now();
            settings.validate()?;
            ensure!(!cancelled(), "現像対象が変更されました。");
            let adjustments = rtengine::preview_adjustments(&self.working, settings);
            let metadata = std::fs::metadata(self.working.info.native_source.as_ref().unwrap())?;
            let source_modified = metadata.modified()?;
            if self.native_preview.as_ref().is_none_or(|previous| {
                previous.adjustments != adjustments
                    || previous.source_size != metadata.len()
                    || previous.source_modified != source_modified
            }) {
                self.native_preview = Some(NativePreview {
                    adjustments,
                    source_size: metadata.len(),
                    source_modified,
                    working: None,
                });
                // Changing exposure/WB every frame should not pay for a cache copy with no reuse.
                return render(&self.working, settings, cancelled);
            }
            let cached = self.native_preview.as_mut().unwrap();
            if cached.working.is_none() {
                let prepared = rtengine::render(&self.working, settings)?;
                ensure!(!cancelled(), "現像対象が変更されました。");
                // Retain one 1600px RGBA32F frame (41 MB); larger images stay uncached.
                cached.working = Some(prepared);
            }
            let remaining = rtengine::remaining(settings, self.working.info.raw.is_some());
            let mut frame = render(cached.working.as_ref().unwrap(), &remaining, cancelled)?;
            frame.info.elapsed_ms = start.elapsed().as_secs_f64() * 1000.;
            return Ok(frame);
        }
        render(&self.working, settings, cancelled)
    }
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RenderInfo {
    /// Visible rectangle in mask coordinates when transparent borders were trimmed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mask_crop: Option<[f32; 4]>,
    pub width: u32,
    pub height: u32,
    pub histogram: [Vec<u32>; 3],
    pub clipped_shadows: u64,
    pub clipped_highlights: u64,
    pub elapsed_ms: f64,
}
pub struct RenderedImage {
    pub image: RgbaImage,
    pub info: RenderInfo,
}

#[cfg(all(desktop_rtengine, feature = "rtengine"))]
pub fn is_native_raw(source: &Path) -> bool {
    rtengine::is_raw(source)
}

#[cfg(all(desktop_rtengine, feature = "rtengine"))]
pub use rtengine::{RawPreviewStage, release_raw_source, render_raw_display};

/// Decode only once per source/preview size. RAW always uses sensor data.
pub fn prepare(source: &Path, bound: u32) -> Result<WorkingImage> {
    prepare_with_camera_saturation(source, bound, None)
}

pub fn prepare_with_camera_saturation(
    source: &Path,
    bound: u32,
    _camera_saturation: Option<f32>,
) -> Result<WorkingImage> {
    ensure!(bound == 0 || bound <= 4096, "Invalid working image bound");
    #[cfg(all(desktop_rtengine, feature = "rtengine"))]
    if rtengine::is_raw(source) {
        return rtengine::prepare_raw(source, bound, _camera_saturation);
    }
    let mut photo = advanced_explorer_media::develop_input::decode(source)?;
    let is_raw = advanced_explorer_media::is_raw(source);
    let (source_width, source_height) = (photo.image.width(), photo.image.height());
    let mut pixels = photo.image.into_rgba32f();
    let needs_linearization = photo.icc.is_some() || !photo.linear;
    let color_note;
    if let Some(icc) = photo.icc {
        let source_profile = moxcms::ColorProfile::new_from_slice(&icc)
            .context("Cannot parse embedded ICC profile")?;
        let transform = source_profile
            .create_transform_f32(
                moxcms::Layout::Rgba,
                &moxcms::ColorProfile::new_srgb(),
                moxcms::Layout::Rgba,
                moxcms::TransformOptions {
                    allow_extended_range_rgb_xyz: true,
                    prefer_fixed_point: false,
                    ..Default::default()
                },
            )
            .context("Unsupported ICC input profile")?;
        let mut converted = vec![0.; pixels.as_raw().len()];
        transform
            .transform(pixels.as_raw(), &mut converted)
            .context("ICC transform failed")?;
        pixels = ImageBuffer::from_raw(source_width, source_height, converted)
            .context("Invalid ICC dimensions")?;
        color_note = "ICCプロファイルから拡張線形sRGBへ変換".into();
    } else if let Some(raw) = &mut photo.raw {
        color_note = raw_color::describe(raw);
    } else if photo.linear && is_raw {
        color_note = "RAWカメラ行列・撮影時WBから線形sRGBへ変換".into();
    } else if photo.linear {
        color_note = "ICCなし・線形sRGBとして処理".into();
    } else {
        color_note = "ICCなし・sRGBとして処理".into();
    }
    pixels.as_mut().par_chunks_mut(4).for_each(|pixel| {
        for value in &mut pixel[..3] {
            let finite = if value.is_finite() { *value } else { 0. };
            *value = if !needs_linearization {
                finite
            } else {
                color::linear(finite)
            };
        }
        pixel[3] = if pixel[3].is_finite() {
            pixel[3].clamp(0., 1.)
        } else {
            0.
        };
    });
    let has_raw_color = photo.raw.is_some();
    let raster_wb_temperature = None;
    #[cfg(all(desktop_rtengine, feature = "rtengine"))]
    let raster_wb_temperature = if !is_raw {
        advanced_explorer_rtengine::raster_temperature(source).unwrap_or(None)
    } else {
        raster_wb_temperature
    };
    let mut image = WorkingImage {
        pixels,
        info: BaseInfo {
            grain_seed: film::source_seed(source)?,
            lens_profiles: Vec::new(),
            auto_ca_supported: None,
            camera_saturation: None,
            native_source: if cfg!(all(
                desktop_rtengine,
                feature = "rtengine"
            )) {
                Some(source.canonicalize()?)
            } else {
                None
            },
            raw: photo.raw,
            raster_wb_temperature,
            source_width,
            source_height,
            width: source_width,
            height: source_height,
            source_kind: if has_raw_color {
                "raw-camera-linear".into()
            } else if photo.linear && is_raw {
                "raw-sensor-linear".into()
            } else if !photo.linear {
                "raster-display-linear".into()
            } else {
                "raster-linear".into()
            },
            color_note,
        },
    };
    if bound > 0 {
        image.pixels = resize_linear(image.pixels, bound)?;
    }
    image.info.width = image.pixels.width();
    image.info.height = image.pixels.height();
    Ok(image)
}

pub fn raw_profile_is_current(info: &BaseInfo) -> bool {
    if info.source_kind == "raw-rtengine-linear" {
        return info.auto_ca_supported.is_some();
    }
    info.raw
        .as_ref()
        .is_none_or(|raw| raw.profile_signature == camera_profile::signature(&raw.camera))
}
pub fn refresh_raw_profile(info: &mut BaseInfo) {
    if info.source_kind == "raw-rtengine-linear" {
        return;
    }
    if let Some(raw) = &mut info.raw {
        info.color_note = raw_color::describe(raw);
    }
}

pub fn resize_linear(pixels: Rgba32FImage, bound: u32) -> Result<Rgba32FImage> {
    Ok(downsample_linear(&pixels, bound)?.unwrap_or(pixels))
}

/// Borrow the linear source and allocate an output only when downsampling is needed.
pub fn downsample_linear(pixels: &Rgba32FImage, bound: u32) -> Result<Option<Rgba32FImage>> {
    downsample(pixels, bound, false)
}

fn downsample(pixels: &Rgba32FImage, bound: u32, opaque_raw: bool) -> Result<Option<Rgba32FImage>> {
    ensure!((1..=4096).contains(&bound), "Invalid resize bound");
    let longest = pixels.width().max(pixels.height());
    if longest <= bound {
        return Ok(None);
    }
    let ratio = bound as f64 / longest as f64;
    let width = (pixels.width() as f64 * ratio).round().max(1.) as u32;
    let height = (pixels.height() as f64 * ratio).round().max(1.) as u32;
    let mut destination = Rgba32FImage::new(width, height);
    let options = fast_image_resize::ResizeOptions::new().resize_alg(
        fast_image_resize::ResizeAlg::Convolution(fast_image_resize::FilterType::Lanczos3),
    );
    // Native RAW alpha is exactly one. Skip the full-size premultiplied copy,
    // retaining the usual normalization by the filtered alpha after Lanczos.
    fast_image_resize::Resizer::new().resize(pixels, &mut destination, &options.use_alpha(!opaque_raw))?;
    if opaque_raw {
        fast_image_resize::MulDiv::new().divide_alpha_inplace(&mut destination)?;
    }
    Ok(Some(destination))
}

/// TIFF retains linear floating point values, including RAW highlight headroom.
pub fn write_base(path: &Path, working: &WorkingImage) -> Result<()> {
    let file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)?;
    let result = (|| -> Result<()> {
        let mut writer = std::io::BufWriter::new(file);
        working
            .pixels
            .write_to(&mut writer, image::ImageFormat::Tiff)?;
        writer.flush()?;
        Ok(())
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(path);
    }
    result
}
pub fn read_base(path: &Path, info: BaseInfo) -> Result<WorkingImage> {
    ensure!(
        info.raster_wb_temperature
            .is_none_or(|v| v.is_finite() && (2000. ..=60000.).contains(&v)),
        "Invalid raster white balance metadata"
    );
    ensure!(
        info.source_kind != "raw-rtengine-linear" || info.native_source.is_some(),
        "Native working cache is missing its source identity"
    );
    if let Some(raw) = &info.raw {
        raw.validate()?;
    }
    // Check the TIFF header before allocating its pixel buffer, even for our own cache.
    let mut decoder =
        image::codecs::tiff::TiffDecoder::new(std::io::BufReader::new(std::fs::File::open(path)?))?;
    let (width, height) = decoder.dimensions();
    ensure!(
        width > 0 && height > 0 && u64::from(width) * u64::from(height) <= 64_000_000,
        "Working cache exceeds preview limit"
    );
    ensure!(
        (width, height) == (info.width, info.height)
            && info.source_width > 0
            && info.source_height > 0,
        "Working cache dimensions changed"
    );
    ensure!(
        decoder.color_type() == image::ColorType::Rgba32F,
        "Working cache is not linear RGBA32F"
    );
    let mut limits = image::Limits::default();
    limits.max_alloc = Some(1024 * 1024 * 1024);
    decoder.set_limits(limits)?;
    let pixels = DynamicImage::from_decoder(decoder)?.into_rgba32f();
    ensure!(
        pixels.as_raw().par_chunks(4).all(|pixel| {
            pixel.iter().all(|value| value.is_finite()) && (0. ..=1.).contains(&pixel[3])
        }),
        "Working cache contains invalid floating-point samples"
    );
    Ok(WorkingImage { pixels, info })
}

fn geometry_mapping(
    settings: &Settings,
    width: f32,
    height: f32,
) -> Option<impl Fn(f32, f32) -> (f32, f32) + '_> {
    if !settings.has_geometry_transform() {
        return None;
    }
    let map = CanvasMap::new(settings.into(), width, height);
    Some(move |x, y| {
        let [sx, sy] = map.unwarp([(x + 0.5) / width, (y + 0.5) / height]);
        (sx * width - 0.5, sy * height - 0.5)
    })
}

fn crop_rect(settings: &Settings, canvas_width: u32, canvas_height: u32) -> [u32; 4] {
    if settings.crop == [0., 0., 1., 1.] { return [0, 0, canvas_width, canvas_height]; }
    let [x, y, width, height] = settings.crop;
    // Keep the same source pixels when rotation or mirroring reverses the rounded edge.
    let axis = |start: f32, extent: f32, limit: u32, from_end: bool| {
        let margin = if from_end { 1. - start - extent } else { start };
        let edge = margin * limit as f32;
        let edge = if from_end && (edge - edge.round()).abs() < limit as f32 * f32::EPSILON {
            edge.round()
        } else { edge.floor() };
        let margin = (edge as u32).min(limit - 1);
        let size = ((extent * limit as f32).round() as u32).clamp(1, limit - margin);
        (if from_end { limit - size - margin } else { margin }, size)
    };
    let (x, width) = axis(x, width, canvas_width, settings.crop_from_end[0]);
    let (y, height) = axis(y, height, canvas_height, settings.crop_from_end[1]);
    [x, y, width, height]
}

fn geometry<'a>(mut source: Cow<'a, Rgba32FImage>, settings: &Settings) -> Cow<'a, Rgba32FImage> {
    let (sw, sh) = source.dimensions();
    let (canvas_width, canvas_height) = if matches!(settings.quarter_turns, 1 | 3) {
        (sh, sw)
    } else {
        (sw, sh)
    };
    let [x, y, width, height] = crop_rect(settings, canvas_width, canvas_height);
    let mapping = geometry_mapping(settings, canvas_width as f32, canvas_height as f32);
    if mapping.is_none() && (width, height) != (canvas_width, canvas_height) {
        // Reverse the flips and integer rotation to copy just the retained source rectangle.
        let left = if settings.flip_h {
            canvas_width - x - width
        } else {
            x
        };
        let top = if settings.flip_v {
            canvas_height - y - height
        } else {
            y
        };
        let (sx, sy, w, h) = match settings.quarter_turns {
            1 => (top, sh - left - width, height, width),
            2 => (sw - left - width, sh - top - height, width, height),
            3 => (sw - top - height, left, height, width),
            _ => (left, top, width, height),
        };
        source = Cow::Owned(imageops::crop_imm(source.as_ref(), sx, sy, w, h).to_image());
    }
    let mut pixels = match settings.quarter_turns {
        1 => Cow::Owned(imageops::rotate90(source.as_ref())),
        2 => Cow::Owned(imageops::rotate180(source.as_ref())),
        3 => Cow::Owned(imageops::rotate270(source.as_ref())),
        _ => source,
    };
    if settings.flip_h {
        imageops::flip_horizontal_in_place(pixels.to_mut());
    }
    if settings.flip_v {
        imageops::flip_vertical_in_place(pixels.to_mut());
    }
    if let Some(map) = mapping {
        use imageproc::geometric_transformations::{Border, Interpolation, warp_into_with};
        let mut output = Rgba32FImage::new(width, height);
        // The inverse transform uses the full canvas, but only retained pixels need sampling.
        warp_into_with(
            pixels.as_ref(),
            |dx, dy| map(dx + x as f32, dy + y as f32),
            Interpolation::Bilinear,
            Border::Constant(Rgba([0.; 4])),
            &mut output,
        );
        return Cow::Owned(output);
    }
    pixels
}

const TEXTURE_SIGMA: f32 = 4.;
const CLARITY_SIGMA: f32 = 12.;

fn blur_halo(sigma: f32) -> u32 {
    (sigma * 4.).ceil() as u32 + 2
}

fn blur(
    image: &DynamicImage,
    sigma: f32,
    cancelled: &(dyn Fn() -> bool + Sync),
) -> Result<Rgba32FImage> {
    let pixels = image.as_rgba32f().expect("development uses RGBA32F");
    let (width, height) = pixels.dimensions();
    if u64::from(width) * u64::from(height) < 256 * 256 {
        return Ok(image.blur(sigma).into_rgba32f());
    }
    const STRIPE_ROWS: usize = 256;
    let row_len = width as usize * 4;
    // Overlap covers image 0.25's finite Gaussian support (less than 4*sigma+2).
    // Only the centers are copied, so stripe seams and image-edge clamping stay identical.
    let halo = blur_halo(sigma) as usize;
    let mut output = Rgba32FImage::new(width, height);
    // Keep at most four Gaussian scratch images alive, even in an eight-thread export.
    let rows_per_job = if rayon::current_num_threads() > 4 {
        STRIPE_ROWS * (height as usize).div_ceil(STRIPE_ROWS * 4)
    } else {
        STRIPE_ROWS
    };
    output
        .as_mut()
        .par_chunks_mut(row_len * rows_per_job)
        .enumerate()
        .try_for_each(|(job, target)| -> Result<()> {
            for (stripe, target) in target.chunks_mut(row_len * STRIPE_ROWS).enumerate() {
                ensure!(!cancelled(), "現像対象が変更されました。");
                let first = job * rows_per_job + stripe * STRIPE_ROWS;
                let rows = target.len() / row_len;
                let top = first.saturating_sub(halo);
                let bottom = (first + rows + halo).min(height as usize);
                let source = pixels.as_raw()[top * row_len..bottom * row_len].to_vec();
                let stripe = DynamicImage::ImageRgba32F(
                    Rgba32FImage::from_raw(width, (bottom - top) as u32, source).unwrap(),
                );
                let blurred = stripe.blur(sigma).into_rgba32f();
                ensure!(!cancelled(), "現像対象が変更されました。");
                let offset = (first - top) * row_len;
                target.copy_from_slice(&blurred.as_raw()[offset..offset + rows * row_len]);
            }
            Ok(())
        })?;
    Ok(output)
}

fn detail(
    pixels: Rgba32FImage,
    settings: &Settings,
    scale: f32,
    cancelled: &(dyn Fn() -> bool + Sync),
) -> Result<Rgba32FImage> {
    let mut image = DynamicImage::ImageRgba32F(pixels);
    // The typed DynamicImage path avoids two full float copies per Gaussian filter.
    // Library Gaussian filters are shared by texture, edge-aware detail and noise reduction.
    for (amount, sigma, masking, preservation) in [
        (
            settings.texture / 100. * 0.7,
            // Texture targets medium detail; subpixel kernels disappear in fit previews.
            (TEXTURE_SIGMA * scale).max(0.7),
            0.,
            0.55,
        ),
        (
            settings.clarity / 100. * 0.6,
            (CLARITY_SIGMA * scale).max(1.),
            0.,
            0.55,
        ),
        (
            settings.sharpen / 100.,
            (settings.sharpen_radius * scale).max(0.3),
            settings.sharpen_masking / 100.,
            0.4 + settings.sharpen_detail / 100. * 0.6,
        ),
    ] {
        if amount == 0. {
            continue;
        }
        ensure!(!cancelled(), "現像対象が変更されました。");
        let blurred = blur(&image, sigma, cancelled)?;
        ensure!(!cancelled(), "現像対象が変更されました。");
        image
            .as_mut_rgba32f()
            .unwrap()
            .as_mut()
            .par_chunks_mut(4)
            .zip(blurred.as_raw().par_chunks(4))
            .for_each(|(pixel, blur)| {
                let edge = (color::luma([pixel[0], pixel[1], pixel[2]])
                    - color::luma([blur[0], blur[1], blur[2]]))
                .abs();
                let weight = if masking > 0. {
                    (edge / (masking * 0.08 + 0.001)).clamp(0., 1.)
                } else {
                    1.
                };
                for channel in 0..3 {
                    pixel[channel] +=
                        (pixel[channel] - blur[channel]) * amount * weight * preservation;
                }
            });
    }
    if settings.noise_luma > 0. || settings.noise_color > 0. {
        ensure!(!cancelled(), "現像対象が変更されました。");
        let blurred = blur(&image, (1.2 * scale).max(0.5), cancelled)?;
        ensure!(!cancelled(), "現像対象が変更されました。");
        image
            .as_mut_rgba32f()
            .unwrap()
            .as_mut()
            .par_chunks_mut(4)
            .zip(blurred.as_raw().par_chunks(4))
            .for_each(|(pixel, blur)| {
                let luminance = color::luma([pixel[0], pixel[1], pixel[2]]);
                let smoothed = color::luma([blur[0], blur[1], blur[2]]);
                let edge_weight = (1. - (luminance - smoothed).abs() / 0.1).clamp(0., 1.);
                let luma_mix = settings.noise_luma / 100. * edge_weight;
                let color_mix = settings.noise_color / 100. * edge_weight;
                for channel in 0..3 {
                    pixel[channel] = pixel[channel]
                        + (smoothed - luminance) * luma_mix
                        + ((blur[channel] - smoothed) - (pixel[channel] - luminance)) * color_mix;
                }
            });
    }
    Ok(image.into_rgba32f())
}

fn needs_detail(settings: &Settings) -> bool {
    [
        settings.texture,
        settings.clarity,
        settings.sharpen,
        settings.noise_luma,
        settings.noise_color,
    ]
    .iter()
    .any(|value| *value != 0.)
}

fn spatial<'a>(
    pixels: Cow<'a, Rgba32FImage>,
    info: &BaseInfo,
    settings: &Settings,
    cancelled: &(dyn Fn() -> bool + Sync),
) -> Result<Cow<'a, Rgba32FImage>> {
    settings.validate()?;
    ensure!(!cancelled(), "現像対象が変更されました。");
    ensure!(
        pixels.width() > 0
            && pixels.height() > 0
            && info.source_width > 0
            && info.source_height > 0,
        "Empty working image"
    );
    let scale = pixels.width().max(pixels.height()) as f32
        / info.source_width.max(info.source_height) as f32;
    let mut pixels = pixels;
    for spot in settings.repairs.iter().filter(|spot| spot.opacity > 0.) {
        spot.apply(pixels.to_mut(), cancelled)?;
    }
    let pixels = geometry(pixels, settings);
    if !needs_detail(settings) {
        return Ok(pixels);
    }
    Ok(Cow::Owned(detail(
        pixels.into_owned(),
        settings,
        scale,
        cancelled,
    )?))
}

fn process(
    use_gpu: bool,
    working: Cow<'_, WorkingImage>,
    settings: &Settings,
    cancelled: &(dyn Fn() -> bool + Sync),
) -> Result<Rgba32FImage> {
    process_with(use_gpu, working, settings, cancelled, |pixels, transform, settings, info| {
        finish_color(pixels.into_owned(), transform, settings, info, use_gpu, cancelled).map(|(image, _)| image)
    })
}

fn process_with<T>(
    use_gpu: bool,
    mut working: Cow<'_, WorkingImage>,
    settings: &Settings,
    cancelled: &(dyn Fn() -> bool + Sync),
    finish: impl FnOnce(Cow<'_, Rgba32FImage>, &mut color::ColorTransform, &Settings, &BaseInfo) -> Result<T>,
) -> Result<T> {
    #[cfg(all(desktop_rtengine, feature = "rtengine"))]
    if rtengine::required(&working, settings) {
        settings.validate()?;
        ensure!(!cancelled(), "現像対象が変更されました。");
        let base = rtengine::render(&working, settings)?;
        ensure!(!cancelled(), "現像対象が変更されました。");
        return process_with(
            use_gpu,
            Cow::Owned(base),
            &rtengine::remaining(settings, working.info.raw.is_some()),
            cancelled,
            finish,
        );
    }
    let raw_transform = working
        .info
        .raw
        .as_ref()
        .map(|raw| raw_color::RawTransform::new(raw, settings));
    // Detail processing and color-range masks require RGB, not camera sensor channels.
    if let Some(transform) = raw_transform.as_ref() {
        working
            .to_mut()
            .pixels
            .as_mut()
            .par_chunks_mut(4)
            .for_each(|pixel| {
                let rgb = transform.input([pixel[0], pixel[1], pixel[2]]);
                pixel[..3].copy_from_slice(&rgb);
            });
    }
    let info = working.info.clone();
    let (width, height) = working.pixels.dimensions();
    let scale = width.max(height) as f32 / info.source_width.max(info.source_height) as f32;
    let aspect = if settings.quarter_turns.is_multiple_of(2) {
        width as f32 / height as f32
    } else {
        height as f32 / width as f32
    };
    let pixels = match working {
        Cow::Borrowed(working) => Cow::Borrowed(&working.pixels),
        Cow::Owned(working) => Cow::Owned(working.pixels),
    };
    let mut pixels = spatial(pixels, &info, settings, cancelled)?;
    for mask in settings.masks.iter().filter(|mask| mask.affects_pixels()) {
        ensure!(!cancelled(), "現像対象が変更されました。");
        let oriented = mask.oriented(settings.into(), aspect);
        let mask = oriented.as_ref();
        let pixels = pixels.to_mut();
        let local = mask.settings()?;
        let local_transform = masks::transform(&local);
        #[cfg(any(
            all(target_os = "macos", feature = "metal"),
            all(target_os = "windows", feature = "direct3d"),
            all(target_os = "linux", feature = "vulkan")
        ))]
        if use_gpu && !needs_detail(&local) && !mask.needs_projection(settings.into())
            && local_transform.apply_gpu_mask(pixels, &local, mask, settings.crop, aspect)
        {
            continue;
        }
        let detailed = if needs_detail(&local) {
            Some(detail(pixels.clone(), &local, scale, cancelled)?)
        } else {
            None
        };
        let canvas = if settings.quarter_turns % 2 == 0 { (width, height) } else { (height, width) };
        let weights = mask.canvas_weights(pixels, settings.crop, settings.into(), canvas);
        let (width, height) = pixels.dimensions();
        pixels
            .as_mut()
            .par_chunks_mut(width as usize * 4)
            .enumerate()
            .try_for_each(|(y, row)| -> Result<()> {
                ensure!(!cancelled(), "現像対象が変更されました。");
                for (x, pixel) in row.chunks_mut(4).enumerate() {
                    let nx = settings.crop[0] + (x as f32 + 0.5) / width as f32 * settings.crop[2];
                    let ny = settings.crop[1] + (y as f32 + 0.5) / height as f32 * settings.crop[3];
                    let weight = weights[y * width as usize + x];
                    if weight == 0. {
                        continue;
                    }
                    let detail_pixel = detailed.as_ref().map_or(&pixel[..], |image| {
                        let offset = (y * width as usize + x) * 4;
                        &image.as_raw()[offset..offset + 4]
                    });
                    let adjusted = local_transform
                        .apply(
                            [detail_pixel[0], detail_pixel[1], detail_pixel[2]],
                            &local,
                            nx,
                            ny,
                        )
                        .map(color::linear);
                    for channel in 0..3 {
                        pixel[channel] += (adjusted[channel] - pixel[channel]) * weight;
                    }
                }
                Ok(())
            })?;
    }
    let mut transform = if let Some(raw) = raw_transform {
        color::ColorTransform::for_raw(settings, raw)
    } else if info.source_kind == "rtengine-raw-linear" {
        color::ColorTransform::for_native_raw(settings)
    } else if info.source_kind == "raster-display-linear" {
        color::ColorTransform::for_raster(settings)
    } else {
        color::ColorTransform::new(settings)
    };
    if settings.film_base.is_none() {
        transform = transform.with_camera_saturation(info.camera_saturation.unwrap_or(1.));
    }
    finish(pixels, &mut transform, settings, &info)
}

fn finish_color(
    mut pixels: Rgba32FImage,
    transform: &color::ColorTransform,
    settings: &Settings,
    info: &BaseInfo,
    use_gpu: bool,
    cancelled: &(dyn Fn() -> bool + Sync),
) -> Result<(Rgba32FImage, Option<[f32; 4]>)> {
    let (width, height) = pixels.dimensions();
    #[cfg(any(
        all(target_os = "macos", feature = "metal"),
        all(target_os = "windows", feature = "direct3d"),
        all(target_os = "linux", feature = "vulkan")
    ))]
    let gpu_applied = use_gpu && transform.apply_gpu(&mut pixels, settings);
    #[cfg(not(any(
        all(target_os = "macos", feature = "metal"),
        all(target_os = "windows", feature = "direct3d"),
        all(target_os = "linux", feature = "vulkan")
    )))]
    let gpu_applied = {
        let _ = use_gpu;
        false
    };
    if !gpu_applied {
        let [left, top, canvas_w, canvas_h] = transform.preview_view.unwrap_or([0, 0, width, height]);
        pixels
            .as_mut()
            .par_chunks_mut(width as usize * 4)
            .enumerate()
            .try_for_each(|(y, row)| -> Result<()> {
                ensure!(!cancelled(), "現像対象が変更されました。");
                for (x, pixel) in row.chunks_mut(4).enumerate() {
                    let rgb = transform.apply(
                        [pixel[0], pixel[1], pixel[2]],
                        settings,
                        ((left + x as u32) as f32 + 0.5) / canvas_w as f32,
                        ((top + y as u32) as f32 + 0.5) / canvas_h as f32,
                    );
                    pixel[..3].copy_from_slice(&rgb);
                }
                Ok(())
            })?;
    }
    ensure!(!cancelled(), "現像対象が変更されました。");
    if let Some(look) = settings.film_look {
        look.apply(&mut pixels, info, settings, cancelled)?;
    }
    let mut mask_crop = None;
    if settings.constrain_crop && !pixels.as_raw().par_chunks_exact(4).all(|pixel| pixel[3] >= 0.999) {
        // Fit the existing aspect ratio inside each opaque rectangle, including skewed borders.
        let (width, height) = pixels.dimensions();
        let mut heights = vec![0u32; width as usize + 1];
        let mut best = (0u64, 0u32, 0u32, 0u32, 0u32);
        let mut stack = Vec::with_capacity(width as usize + 1);
        for y in 0..height {
            ensure!(!cancelled(), "現像対象が変更されました。");
            for x in 0..width {
                heights[x as usize] = if pixels.get_pixel(x, y)[3] >= 0.999 {
                    heights[x as usize] + 1
                } else {
                    0
                };
            }
            stack.clear();
            for x in 0..=width as usize {
                while stack.last().is_some_and(|&last| heights[last] > heights[x]) {
                    let h = heights[stack.pop().unwrap()];
                    let left = stack.last().map_or(0, |last| last + 1);
                    let w = (x - left) as u32;
                    let (crop_width, crop_height) =
                        if u64::from(w) * u64::from(height) > u64::from(h) * u64::from(width) {
                            (
                                (u64::from(h) * u64::from(width) / u64::from(height)) as u32,
                                h,
                            )
                        } else {
                            (
                                w,
                                (u64::from(w) * u64::from(height) / u64::from(width)) as u32,
                            )
                        };
                    let area = u64::from(crop_width) * u64::from(crop_height);
                    if area > best.0 {
                        best = (
                            area,
                            left as u32 + (w - crop_width) / 2,
                            y + 1 - h + (h - crop_height) / 2,
                            crop_width,
                            crop_height,
                        );
                    }
                }
                stack.push(x);
            }
        }
        ensure!(best.0 > 0, "変形後に有効な画像領域がありません");
        let [x, y, w, h] = settings.crop;
        mask_crop = Some([
            x + w * best.1 as f32 / width as f32,
            y + h * best.2 as f32 / height as f32,
            w * best.3 as f32 / width as f32,
            h * best.4 as f32 / height as f32,
        ]);
        pixels = imageops::crop_imm(&pixels, best.1, best.2, best.3, best.4).to_image();
    }
    ensure!(!cancelled(), "現像対象が変更されました。");
    Ok((pixels, mask_crop))
}

pub fn render(
    working: &WorkingImage,
    settings: &Settings,
    cancelled: &(dyn Fn() -> bool + Sync),
) -> Result<RenderedImage> {
    render_working(Cow::Borrowed(working), settings, cancelled, None, 0)
}

fn render_working(
    working: Cow<'_, WorkingImage>, settings: &Settings, cancelled: &(dyn Fn() -> bool + Sync), view: Option<[u32; 4]>, _input_generation: u64,
) -> Result<RenderedImage> {
    let start = Instant::now();
    // Only the unchanged pixels of an immutable resident stage have a stable identity.
    #[cfg(all(target_os = "windows", feature = "direct3d"))]
    let original = match &working {
        Cow::Borrowed(base) => Some(base.pixels.as_ptr()),
        Cow::Owned(_) => None,
    };
    let (image, histogram, mask_crop) = process_with(true, working, settings, cancelled, |pixels, transform, settings, info| {
        #[cfg(all(target_os = "windows", feature = "direct3d"))]
        if matches!(&pixels, Cow::Borrowed(p) if Some(p.as_ptr()) == original) {
            transform.input_generation = _input_generation;
        }
        transform.preview_view = view;
        finish_preview(pixels, transform, settings, info, cancelled)
    })?;
    let info = RenderInfo {
        mask_crop,
        width: image.width(),
        height: image.height(),
        clipped_shadows: histogram.iter().map(|bins| u64::from(bins[0])).sum(),
        clipped_highlights: histogram.iter().map(|bins| u64::from(bins[255])).sum(),
        histogram,
        elapsed_ms: start.elapsed().as_secs_f64() * 1000.,
    };
    Ok(RenderedImage { image, info })
}
fn finish_preview(
    pixels: Cow<'_, Rgba32FImage>,
    transform: &color::ColorTransform,
    settings: &Settings,
    info: &BaseInfo,
    cancelled: &(dyn Fn() -> bool + Sync),
) -> Result<(RgbaImage, [Vec<u32>; 3], Option<[f32; 4]>)> {
    #[cfg(any(all(target_os = "windows", feature = "direct3d"), all(target_os = "macos", feature = "metal")))]
    if settings.film_look.is_none() && !settings.constrain_crop && let Some((image, bins)) = transform.gpu_preview(&pixels, settings) {
        ensure!(!cancelled(), "現像対象が変更されました。");
        return Ok((image, bins, None));
    }
    // If the packed Direct3D/Metal pass failed, do one CPU pass directly into RGBA8.
    // Retain the explicit float benchmark and Vulkan's float-only GPU path.
    #[cfg(any(all(target_os = "windows", feature = "direct3d"), all(target_os = "macos", feature = "metal")))]
    let use_cpu = std::env::var_os("AE_BENCH_FLOAT_PREVIEW").is_none() || !transform.gpu_supported(&pixels);
    #[cfg(all(target_os = "linux", feature = "vulkan"))]
    let use_cpu = !transform.gpu_supported(&pixels);
    #[cfg(not(any(all(target_os = "windows", feature = "direct3d"), all(target_os = "macos", feature = "metal"), all(target_os = "linux", feature = "vulkan"))))]
    let use_cpu = true;
    if use_cpu && settings.film_look.is_none() && !settings.constrain_crop {
        // Write display bytes directly. The editable float source can stay borrowed.
        let (width, height) = pixels.dimensions();
        let [left, top, canvas_w, canvas_h] = transform.preview_view.unwrap_or([0, 0, width, height]);
        let stride = width as usize * 4;
        let mut image = RgbaImage::new(width, height);
        let bins = image.as_mut().par_chunks_mut(stride).enumerate().with_min_len(8)
            .try_fold(empty_histogram, |mut bins, (y, row)| -> Result<_> {
                ensure!(!cancelled(), "現像対象が変更されました。");
                let input = &pixels.as_raw()[y * stride..(y + 1) * stride];
                let ny = ((top + y as u32) as f32 + 0.5) / canvas_h as f32;
                for (x, (src, dst)) in input.chunks_exact(4).zip(row.chunks_exact_mut(4)).enumerate() {
                    let rgb = transform.apply([src[0], src[1], src[2]], settings, ((left + x as u32) as f32 + 0.5) / canvas_w as f32, ny);
                    dst[..3].copy_from_slice(&rgb.map(preview_byte));
                    dst[3] = preview_byte(src[3]);
                    if dst[3] != 0 {
                        for channel in 0..3 { bins[channel][dst[channel] as usize] += 1; }
                    }
                }
                Ok(bins)
            }).try_reduce(empty_histogram, |left, right| Ok(merge_histograms(left, right)))?;
        return Ok((image, bins, None));
    }
    let (processed, mask_crop) = finish_color(pixels.into_owned(), transform, settings, info, true, cancelled)?;
    let _stage = timing::start("preview-quantize-histogram");
    let image = preview_pixels(&processed);
    let bins = histogram(&image);
    Ok((image, bins, mask_crop))
}
// Match image's float conversion, including its treatment of NaN and rounding.
fn preview_byte(value: f32) -> u8 {
    let value = if value < 1. { value.max(0.) } else { 1. };
    (value * 255.).round() as u8
}
fn preview_pixels(processed: &Rgba32FImage) -> RgbaImage {
    let mut image = RgbaImage::new(processed.width(), processed.height());
    image
        .as_mut()
        .par_chunks_mut(4096)
        .zip(processed.as_raw().par_chunks(4096))
        .for_each(|(output, input)| {
            for (output, value) in output.iter_mut().zip(input) {
                *output = preview_byte(*value);
            }
        });
    image
}
fn empty_histogram() -> [Vec<u32>; 3] {
    std::array::from_fn(|_| vec![0; 256])
}
fn merge_histograms(mut first: [Vec<u32>; 3], second: [Vec<u32>; 3]) -> [Vec<u32>; 3] {
    for channel in 0..3 {
        for value in 0..256 {
            first[channel][value] += second[channel][value];
        }
    }
    first
}
pub fn histogram(image: &RgbaImage) -> [Vec<u32>; 3] {
    image
        .as_raw()
        .par_chunks(4)
        .fold(empty_histogram, |mut bins, pixel| {
            if pixel[3] != 0 {
                for channel in 0..3 {
                    bins[channel][pixel[channel] as usize] += 1;
                }
            }
            bins
        })
        .reduce(empty_histogram, merge_histograms)
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ExportOptions {
    pub quality: u8,
    pub long_edge: u32,
    pub max_bytes: u64,
    pub border: Option<ExportBorder>,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BorderColor {
    White,
    Black,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExportBorder {
    pub color: BorderColor,
    /// Width / height of the finished image; zero keeps the photo's aspect ratio.
    pub aspect_ratio: f64,
}
impl Default for ExportOptions {
    fn default() -> Self {
        Self {
            quality: 92,
            long_edge: 0,
            max_bytes: 0,
            border: None,
        }
    }
}
impl ExportOptions {
    pub fn validate(&self) -> Result<()> {
        ensure!(
            (1..=100).contains(&self.quality) && self.long_edge <= 65535,
            "Invalid export options"
        );
        if let Some(border) = &self.border {
            ensure!(
                border.aspect_ratio == 0. || (0.5..=2.).contains(&border.aspect_ratio),
                "Invalid border aspect ratio"
            );
        }
        Ok(())
    }
}

/// Decode and export once; native RAW stages can be released before output filtering.
pub fn export_source_with_options(
    source: &Path,
    settings: &Settings,
    destination: &Path,
    format: &str,
    options: &ExportOptions,
) -> Result<()> {
    export_source_with_calibration(source, settings, destination, format, options, None)
}

pub fn export_source_with_calibration(
    source: &Path,
    settings: &Settings,
    destination: &Path,
    format: &str,
    options: &ExportOptions,
    _camera_saturation: Option<f32>,
) -> Result<()> {
    settings.validate()?;
    options.validate()?;
    ensure!(!destination.exists(), "Destination already exists");
    #[cfg(all(desktop_rtengine, feature = "rtengine"))]
    if rtengine::is_raw(source) {
        let working = rtengine::prepare_export(source, settings, _camera_saturation)?;
        return export_working(
            Cow::Owned(working),
            &rtengine::remaining(settings, true),
            destination,
            format,
            options,
        );
    }
    let working = prepare(source, 0)?;
    export_working(Cow::Owned(working), settings, destination, format, options)
}

/// Always creates a new destination; never truncates an existing file or original.
pub fn export(
    working: &WorkingImage,
    settings: &Settings,
    destination: &Path,
    format: &str,
) -> Result<()> {
    export_with_options(
        working,
        settings,
        destination,
        format,
        &ExportOptions::default(),
    )
}
pub fn export_with_options(
    working: &WorkingImage,
    settings: &Settings,
    destination: &Path,
    format: &str,
    options: &ExportOptions,
) -> Result<()> {
    export_working(
        Cow::Borrowed(working),
        settings,
        destination,
        format,
        options,
    )
}

fn export_working(
    working: Cow<'_, WorkingImage>,
    settings: &Settings,
    destination: &Path,
    format: &str,
    options: &ExportOptions,
) -> Result<()> {
    options.validate()?;
    ensure!(
        ["jpeg", "png", "tiff"].contains(&format),
        "Unsupported export format"
    );
    ensure!(!destination.exists(), "Destination already exists");
    // Keep the high-precision CPU path for 16-bit PNG and TIFF.
    let pixels = process(format == "jpeg", working, settings, &|| false)?;
    let image = DynamicImage::ImageRgba32F(pixels);
    let image = if let Some(border) = &options.border {
        add_export_border(image, border, options.long_edge)?
    } else if options.long_edge > 0 && image.width().max(image.height()) > options.long_edge {
        image.resize(
            options.long_edge,
            options.long_edge,
            imageops::FilterType::Lanczos3,
        )
    } else {
        image
    };
    let file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(destination)?;
    let result = (|| -> Result<()> {
        let mut writer = std::io::BufWriter::new(file);
        let profile = moxcms::ColorProfile::new_srgb().encode()?;
        match format {
            "jpeg" if options.max_bytes == 0 => {
                write_jpeg(&mut writer, &image.into_rgb8(), options.quality, profile)?;
            }
            "jpeg" => {
                let pixels = image.into_rgb8();
                let encode = |quality| -> Result<Vec<u8>> {
                    let mut bytes = Vec::new();
                    write_jpeg(&mut bytes, &pixels, quality, profile.clone())?;
                    Ok(bytes)
                };
                let mut bytes = encode(options.quality)?;
                if bytes.len() as u64 > options.max_bytes {
                    drop(bytes);
                    let mut best = None;
                    let (mut low, mut high) = (1, options.quality - 1);
                    while low <= high {
                        let quality = low + (high - low) / 2;
                        let candidate = encode(quality)?;
                        if candidate.len() as u64 <= options.max_bytes {
                            best = Some(candidate);
                            low = quality + 1;
                        } else {
                            high = quality - 1;
                        }
                    }
                    bytes = best.ok_or_else(|| {
                        anyhow::anyhow!(
                            "容量上限に収まりません。上限を増やすか、長辺を小さくしてください。"
                        )
                    })?;
                }
                writer.write_all(&bytes)?;
            }
            "png" => {
                let mut encoder = image::codecs::png::PngEncoder::new(&mut writer);
                encoder.set_icc_profile(profile)?;
                DynamicImage::ImageRgba16(image.into_rgba16()).write_with_encoder(encoder)?;
            }
            "tiff" => {
                let mut encoder = image::codecs::tiff::TiffEncoder::new(&mut writer);
                encoder.set_icc_profile(profile)?;
                DynamicImage::ImageRgba16(image.into_rgba16()).write_with_encoder(encoder)?;
            }
            _ => unreachable!(),
        }
        writer.flush()?;
        ensure!(
            options.max_bytes == 0 || writer.get_ref().metadata()?.len() <= options.max_bytes,
            "容量上限に収まりません。上限を増やすか、長辺を小さくしてください。"
        );
        Ok(())
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(destination);
    }
    result
}

fn write_jpeg(
    writer: impl Write,
    pixels: &image::RgbImage,
    quality: u8,
    profile: Vec<u8>,
) -> Result<()> {
    let mut encoder = image::codecs::jpeg::JpegEncoder::new_with_quality(writer, quality);
    encoder.set_icc_profile(profile)?;
    encoder.encode_image(pixels)?;
    Ok(())
}

fn add_export_border(
    image: DynamicImage,
    border: &ExportBorder,
    long_edge: u32,
) -> Result<DynamicImage> {
    let (width, height) = (image.width() as f64, image.height() as f64);
    let margin = (width.min(height) * 0.04).ceil().max(1.);
    let ratio = if border.aspect_ratio == 0. {
        width / height
    } else {
        border.aspect_ratio
    };
    let canvas_width = (width + margin * 2.)
        .max((height + margin * 2.) * ratio)
        .ceil();
    let canvas_height = (canvas_width / ratio).ceil();
    let scale = if long_edge == 0 {
        1.
    } else {
        (long_edge as f64 / canvas_width.max(canvas_height)).min(1.)
    };
    let canvas_width = (canvas_width * scale).round().max(1.) as u32;
    let canvas_height = (canvas_height * scale).round().max(1.) as u32;
    ensure!(
        canvas_width >= 3
            && canvas_height >= 3
            && canvas_width <= 65535
            && canvas_height <= 65535
            && u64::from(canvas_width) * u64::from(canvas_height) <= 268_435_456,
        "枠を追加できない画像サイズです。長辺を3〜65535pxの範囲で調整してください。"
    );
    // Resize the photo before allocating its background, keeping full-resolution export memory bounded.
    let photo = if scale < 1. {
        image.resize(
            ((width * scale).round() as u32).clamp(1, canvas_width - 2),
            ((height * scale).round() as u32).clamp(1, canvas_height - 2),
            imageops::FilterType::Lanczos3,
        )
    } else {
        image
    };
    let value = match border.color {
        BorderColor::White => 1.,
        BorderColor::Black => 0.,
    };
    let mut canvas =
        Rgba32FImage::from_pixel(canvas_width, canvas_height, Rgba([value, value, value, 1.]));
    let left = (canvas_width - photo.width()) / 2;
    let top = (canvas_height - photo.height()) / 2;
    imageops::overlay(
        &mut canvas,
        &photo.into_rgba32f(),
        i64::from(left),
        i64::from(top),
    );
    Ok(DynamicImage::ImageRgba32F(canvas))
}

#[cfg(test)]
mod regressions {
    use super::*;

    #[test]
    fn cropped_transform_matches_full_canvas_pixels() {
        let source = Rgba32FImage::from_fn(119, 73, |x, y| {
            Rgba([
                x as f32 / 90.,
                y as f32 / 80.,
                (x ^ y) as f32 / 100.,
                (x % 4) as f32 / 3.,
            ])
        });
        for quarter_turns in 0..4 {
            for (flip_h, flip_v) in [(false, false), (true, false), (false, true), (true, true)] {
                for angle in [0., 17.3] {
                    let mut s = Settings {
                        quarter_turns,
                        flip_h,
                        flip_v,
                        angle,
                        ..Settings::default()
                    };
                    if angle != 0. {
                        s.perspective_v = -12.;
                        s.aspect = 8.;
                        s.offset_x = 19.;
                    }
                    let full = geometry(Cow::Borrowed(&source), &s).into_owned();
                    let (w, h) = full.dimensions();
                    for crop in [[0.13, 0.15, 0.61, 0.33], [0.97, 0.96, 0.03, 0.04]] {
                        s.crop = crop;
                        let x = (crop[0] * w as f32).floor() as u32;
                        let y = (crop[1] * h as f32).floor() as u32;
                        let width = ((crop[2] * w as f32).round() as u32).clamp(1, w - x);
                        let height = ((crop[3] * h as f32).round() as u32).clamp(1, h - y);
                        let expected = imageops::crop_imm(&full, x, y, width, height).to_image();
                        assert_eq!(geometry(Cow::Borrowed(&source), &s).as_ref(), &expected);
                    }
                }
            }
        }
    }

    #[test]
    fn rotation_preserves_source_pixels_at_fractional_crop_edges() {
        let source = Rgba32FImage::from_fn(119,73, |x,y| Rgba([x as f32, y as f32, 0., 1.]));
        let original = Settings {crop:[0.136,0.172,0.512,0.489], ..Default::default()};
        let [x,y,w,h] = original.crop;
        let clockwise = Settings {crop:[1.-y-h,x,h,w], quarter_turns:1,
            crop_from_end:[true,false], ..Default::default()};
        let expected = imageops::rotate90(geometry(Cow::Borrowed(&source), &original).as_ref());
        assert_eq!(geometry(Cow::Borrowed(&source), &clockwise).as_ref(), &expected);
    }

    #[test]
    fn parallel_preview_conversion_matches_image_for_extended_values_and_rounding() {
        let mut values = vec![
            f32::NAN,
            f32::INFINITY,
            f32::NEG_INFINITY,
            -1.,
            0.,
            1.,
            2.,
            -0.,
        ];
        for byte in 0..255 {
            let midpoint = (byte as f32 + 0.5) / 255.;
            values.extend([
                midpoint.next_down(),
                midpoint,
                midpoint.next_up(),
                byte as f32 / 255.,
            ]);
        }
        let values = values.repeat(17);
        let pixels = Rgba32FImage::from_raw((values.len() / 4) as u32, 1, values).unwrap();
        assert_eq!(
            preview_pixels(&pixels),
            DynamicImage::ImageRgba32F(pixels).into_rgba8()
        );
    }

    #[test]
    fn owned_processing_matches_borrowed_without_mutating_the_source() {
        let working = WorkingImage {
            pixels: Rgba32FImage::from_fn(48, 32, |x, y| {
                Rgba([x as f32 / 40., y as f32 / 30., 0.3, (x % 4) as f32 / 3.])
            }),
            info: BaseInfo {
                grain_seed: 0,
                lens_profiles: Vec::new(),
                auto_ca_supported: None,
                camera_saturation: None,
                native_source: None,
                raw: None,
                raster_wb_temperature: None,
                width: 48,
                height: 32,
                source_width: 96,
                source_height: 64,
                source_kind: "test".into(),
                color_note: String::new(),
            },
        };
        let original = working.pixels.clone();
        for settings in [
            Settings::default(),
            Settings {
                quarter_turns: 1,
                crop: [0.1, 0.2, 0.7, 0.6],
                texture: 15.,
                clarity: 10.,
                sharpen: 40.,
                noise_luma: 15.,
                exposure: 0.5,
                ..Default::default()
            },
        ] {
            let borrowed = process(false, Cow::Borrowed(&working), &settings, &|| false).unwrap();
            let owned = process(false, Cow::Owned(working.clone()), &settings, &|| false).unwrap();
            assert_eq!(owned, borrowed);
            let reference = preview_pixels(&owned);
            let frame = render(&working, &settings, &|| false).unwrap();
            assert_eq!(frame.info.histogram, histogram(&reference));
            assert_eq!(frame.image, reference);
            assert_eq!(working.pixels, original);
        }
    }

    #[test]
    fn parallel_blur_matches_generic_float_blur_including_stripe_seams() {
        let pixels = Rgba32FImage::from_fn(137, 1301, |x, y| {
            Rgba([
                x as f32 / 10. - 0.5,
                y as f32 / 10.,
                ((x * 7 + y * 13) % 47) as f32 / 47.,
                0.5,
            ])
        });
        let dynamic = DynamicImage::ImageRgba32F(pixels.clone());
        for sigma in [0.3, 0.5, 1., 3.2, 12.] {
            assert_eq!(
                blur(&dynamic, sigma, &|| false).unwrap(),
                imageops::blur(&pixels, sigma)
            );
        }
    }
}

#[cfg(test)]
mod slider_audit;
