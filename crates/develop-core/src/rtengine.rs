//! Single ownership of native settings; the remaining pipeline never applies them twice.
use crate::{BaseInfo, Settings, WorkingImage, resize_linear};
use advanced_explorer_media::develop_input::RawColor;
use advanced_explorer_rtengine::{Adjustments, Rendered, Session};
use anyhow::{Context, Result, ensure};
use std::{
    path::{Path, PathBuf},
    sync::{Mutex, OnceLock},
};

struct CachedSession {
    key: (PathBuf, u64, std::time::SystemTime, u32, usize),
    session: Session,
    source_edge: u32,
    high_quality: bool,
}
static SESSION: Mutex<Option<CachedSession>> = Mutex::new(None);
static INITIALIZED: OnceLock<Result<(), String>> = OnceLock::new();

struct CameraSaturation {
    key: (PathBuf, u64, std::time::SystemTime),
    gain: Option<f32>,
}
static CAMERA_SATURATION: Mutex<Option<CameraSaturation>> = Mutex::new(None);

fn camera_saturation(source: &Path) -> Result<(Option<f32>, Option<Rendered>)> {
    let metadata = std::fs::metadata(source)?;
    ensure!(metadata.len() <= 1024 * 1024 * 1024, "Photo exceeds 1 GiB");
    let key = (source.to_path_buf(), metadata.len(), metadata.modified()?);
    let mut cache = CAMERA_SATURATION
        .lock()
        .map_err(|_| anyhow::anyhow!("Camera color cache failed"))?;
    if let Some(cached) = cache.as_ref().filter(|cached| cached.key == key) {
        return Ok((cached.gain, None));
    }
    let _match_color = crate::timing::start("camera-match");
    let (gain, reference) = if let Ok(camera) = advanced_explorer_media::embedded_raw_preview(source) {
        // Fix the calibration size and settings so editor, library and full-size exports agree.
        let reference = native(source, None, 384, &Adjustments::default()).ok();
        let gain = reference.as_ref().filter(|frame| frame.camera_matched).map(|frame| {
            crate::camera_saturation::estimate(&frame.pixels, &camera.into_rgb8())
        });
        (gain, reference)
    } else {
        (None, None)
    };
    *cache = Some(CameraSaturation { key, gain });
    Ok((gain, reference))
}

/// A resident worker is moving to another photo. No native input from the old path is reusable.
pub fn release_raw_source() -> Result<()> {
    #[cfg(all(target_os = "windows", feature = "direct3d"))]
    crate::color::release_input();
    *CAMERA_SATURATION.lock().map_err(|_| anyhow::anyhow!("Camera color cache failed"))? = None;
    *SESSION.lock().map_err(|_| anyhow::anyhow!("rtengine session failed"))? = None;
    Ok(())
}

pub use advanced_explorer_media::is_raw;

fn native(
    source: &Path,
    pixels: Option<&image::Rgba32FImage>,
    bound: u32,
    adjustments: &Adjustments,
) -> Result<Rendered> {
    native_view(source, pixels, bound, adjustments, None, false)
}

fn native_view(
    source: &Path, pixels: Option<&image::Rgba32FImage>, bound: u32, adjustments: &Adjustments,
    region: Option<[u32; 4]>, shared_draft: bool,
) -> Result<Rendered> {
    let mut cached = SESSION
        .lock()
        .map_err(|_| anyhow::anyhow!("rtengine session failed"))?;
    INITIALIZED
        .get_or_init(|| advanced_explorer_rtengine::init().map_err(|e| e.to_string()))
        .as_ref()
        .map_err(|e| anyhow::anyhow!("{e}"))?;
    let metadata = std::fs::metadata(source)?;
    ensure!(metadata.len() <= 1024 * 1024 * 1024, "Photo exceeds 1 GiB");
    let mut key = (
        source.to_path_buf(),
        metadata.len(),
        metadata.modified()?,
        bound,
        pixels.map_or(0, |p| p.as_raw().as_ptr() as usize),
    );
    if let Some(hit) = cached.as_ref()
        && key.0 == hit.key.0
        && key.1 == hit.key.1
        && key.2 == hit.key.2
        && bound >= hit.source_edge
    {
        key.3 = 0;
    }
    let high_quality = bound != 384 || shared_draft;
    let same_sensor = |hit: &CachedSession| pixels.is_none() && hit.key.4 == 0 && can_reuse_raw(source)
        && hit.key.0 == key.0 && hit.key.1 == key.1 && hit.key.2 == key.2;
    let reuse_projection = cached.as_ref().is_some_and(|hit| same_sensor(hit) && hit.high_quality && high_quality);
    if !reuse_projection && cached.as_ref().is_none_or(|hit| hit.key != key || hit.high_quality != high_quality) {
        let previous = cached.take();
        let _load = crate::timing::start("native-open");
        let open_bound = if shared_draft { 1600 } else { bound };
        let session = if let Some(mut previous) = previous.filter(same_sensor) {
            previous.session.at_preview_size(open_bound)?
        } else {
            Session::open(source, pixels, open_bound)?
        };
        *cached = Some(CachedSession {
            key,
            session,
            source_edge: u32::MAX,
            high_quality,
        });
    }
    let cached = cached.as_mut().unwrap();
    let _render = crate::timing::start("native-render");
    let rendered = cached.session.render_view(adjustments, bound, region)?;
    cached.source_edge = rendered.source_width.max(rendered.source_height);
    if cached.key.3 >= cached.source_edge {
        cached.key.3 = 0;
    }
    Ok(rendered)
}

pub fn prepare_raw(source: &Path, bound: u32, gain: Option<f32>) -> Result<WorkingImage> {
    prepare_raw_adjusted(source, bound, &Adjustments::default(), gain).map(|(working, _)| working)
}

/// Apply native adjustments once before the downstream display controls.
pub fn render_raw_display(
    source: &Path,
    settings: &Settings,
    gain: Option<f32>,
) -> Result<(crate::RenderedImage, BaseInfo)> {
    settings.validate()?;
    let (mut base, matched) = prepare_raw_adjusted(source, 1600, &adjustments(settings, true, 1.), gain)?;
    let info = base.info.clone();
    finish_raw_stage(&mut base, matched);
    let frame = crate::render_working(std::borrow::Cow::Owned(base), &remaining(settings, true), &|| false, None, 0)?;
    Ok((frame, info))
}

/// Keep the adjusted linear stage for the active RAW. The first edit can build it
/// directly, exactly as library rendering does, without first rendering a neutral frame.
pub struct RawPreviewStage {
    generation: u64,
    output_region: Option<[u32; 4]>,
    key: (PathBuf, u64, std::time::SystemTime, u32),
    adjustments: Adjustments,
    base: WorkingImage,
    info: BaseInfo,
    region: Option<[u32; 4]>,
    shared_draft: bool,
}

impl RawPreviewStage {
    pub fn render(
        cached: &mut Option<Self>, source: &Path, bound: u32, settings: &Settings, gain: Option<f32>,
    ) -> Result<(crate::RenderedImage, BaseInfo)> {
        Self::render_view(cached, source, bound, settings, gain, None, false)
    }

    pub fn render_view(
        cached: &mut Option<Self>, source: &Path, bound: u32, settings: &Settings, gain: Option<f32>,
        region: Option<[u32; 4]>, shared_draft: bool,
    ) -> Result<(crate::RenderedImage, BaseInfo)> {
        let start = std::time::Instant::now();
        ensure!(matches!(bound, 0 | 384 | 1600..=4096), "Invalid RAW preview size");
        settings.validate()?;
        ensure!(!shared_draft || bound == 384, "Invalid interactive RAW preview size");
        ensure!(region.is_none() || (matches!(bound, 0 | 384) && settings.can_render_region()), "Invalid RAW preview region");
        let metadata = source.metadata()?;
        let key = (source.to_owned(), metadata.len(), metadata.modified()?, bound);
        // Native RAW detail scale is calculated from sensor dimensions inside the engine.
        let adjustments = adjustments(settings, true, 1.);
        // Requests use oriented source pixels. Spatial filters need neighboring pixels
        // inside the real crop, with the same edge clamping as a full render.
        let requested = region;
        let draft_tile = requested.is_some() && bound == 384;
        let halo = u32::from(settings.texture != 0.) * crate::blur_halo(crate::TEXTURE_SIGMA)
            + u32::from(settings.clarity != 0.) * crate::blur_halo(crate::CLARITY_SIGMA);
        let region = if let Some(rect) = requested.filter(|_| halo > 0 && !draft_tile) {
            let dimensions = cached.as_ref().filter(|s| (s.key.0.as_path(), s.key.1, s.key.2) == (source, key.1, key.2))
                .map(|s| (s.info.source_width, s.info.source_height));
            let (width, height) = match dimensions {
                Some(size) => size,
                None => {
                    let (sample, _) = prepare_raw_view(source, 0, &adjustments, gain, Some([rect[0], rect[1], 1, 1]), false)?;
                    (sample.info.source_width, sample.info.source_height)
                }
            };
            let [cx, cy, cw, ch] = crate::crop_rect(settings, width, height);
            validate_region(rect, [cx, cy, cw, ch])?;
            let [x, y, w, h] = rect;
            let left = x.saturating_sub(halo).max(cx);
            let top = y.saturating_sub(halo).max(cy);
            Some([left, top, (x + w + halo).min(cx + cw) - left, (y + h + halo).min(cy + ch) - top])
        } else { requested };
        static NEXT_GENERATION: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let new_generation = || NEXT_GENERATION.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        // A slice of the same full projection also has stable pixels until the view moves.
        if let Some(stage) = cached.as_mut() && stage.output_region != requested {
            stage.output_region = requested;
            stage.generation = new_generation();
        }
        let matching = cached.as_ref().filter(|stage| stage.key == key && stage.adjustments == adjustments
            && stage.shared_draft == shared_draft && gain.is_none_or(|g| stage.info.camera_saturation == Some(g)));
        let finish = |base: &WorkingImage, info: BaseInfo, generation: u64| -> Result<_> {
            use std::borrow::Cow;
            let mut downstream = remaining(settings, true);
            let mut working = Cow::Borrowed(base);
            let mut view = None;
            if let Some(rect @ [x, y, w, h]) = requested {
                let crop = crate::crop_rect(settings, info.source_width, info.source_height);
                validate_region(rect, crop)?;
                view = Some([x - crop[0], y - crop[1], crop[2], crop[3]]);
                downstream.crop = [0., 0., 1., 1.];
                if draft_tile {
                    let mut skip = w.max(h).div_ceil(384);
                    if base.pixels.dimensions() != (w.div_ceil(skip), h.div_ceil(skip)) {
                        skip = skip.max(info.source_width.max(info.source_height).div_ceil(1600));
                    }
                    view = Some([(x - crop[0]) / skip, (y - crop[1]) / skip, crop[2].div_ceil(skip), crop[3].div_ceil(skip)]);
                    if halo > 0 {
                        let pixels = crate::detail(base.pixels.clone(), &downstream, 1. / skip as f32, &|| false)?;
                        working = Cow::Owned(WorkingImage { pixels, info: base.info.clone() });
                        downstream.texture = 0.;
                        downstream.clarity = 0.;
                    }
                } else if halo > 0 {
                    let [left, top, _, _] = region.unwrap();
                    let detail = crate::detail(base.pixels.clone(), &downstream, 1., &|| false)?;
                    working = Cow::Owned(WorkingImage {
                        pixels: image::imageops::crop_imm(&detail, x - left, y - top, w, h).to_image(),
                        info: BaseInfo { width: w, height: h, ..base.info.clone() },
                    });
                    downstream.texture = 0.;
                    downstream.clarity = 0.;
                }
            }
            let mut frame = crate::render_working(working, &downstream, &|| false, view, generation)?;
            frame.info.elapsed_ms = start.elapsed().as_secs_f64() * 1000.;
            let info = if requested.is_some() { BaseInfo { width: frame.info.width, height: frame.info.height, ..info } } else { info };
            Ok((frame, info))
        };
        // A viewport followed by a full render is common at 100%. Keep the full linear
        // stage for the next frame when only downstream controls (tone, grading) changed.
        if !draft_tile && let Some([x, y, w, h]) = region
            && let Some(full) = matching.filter(|s| s.region.is_none())
        {
            let (width, height) = full.base.pixels.dimensions();
            ensure!(w > 0 && h > 0 && w <= width && h <= height && x <= width - w && y <= height - h,
                "Invalid RAW preview region");
            let mut info = full.info.clone();
            info.width = w;
            info.height = h;
            let base = WorkingImage {
                pixels: image::imageops::crop_imm(&full.base.pixels, x, y, w, h).to_image(),
                info: BaseInfo { width: w, height: h, ..full.base.info.clone() },
            };
            return finish(&base, info, full.generation);
        }
        if matching.is_none_or(|stage| stage.region != region) {
            *cached = None;
            let (mut base, matched) = prepare_raw_view(source, bound, &adjustments, gain, region, shared_draft)?;
            let info = base.info.clone();
            finish_raw_stage(&mut base, matched);
            *cached = Some(Self { generation: new_generation(), output_region: requested, key, adjustments, base, info, region, shared_draft });
        }
        let stage = cached.as_ref().unwrap();
        finish(&stage.base, stage.info.clone(), stage.generation)
    }
}

fn validate_region([x, y, w, h]: [u32; 4], [left, top, width, height]: [u32; 4]) -> Result<()> {
    ensure!(w > 0 && h > 0 && w <= width && h <= height && x >= left && y >= top
        && x - left <= width - w && y - top <= height - h, "Invalid RAW preview region");
    Ok(())
}

pub fn prepare_export(source: &Path, settings: &Settings, gain: Option<f32>) -> Result<WorkingImage> {
    let (mut working, camera_matched) =
        prepare_raw_adjusted(source, 0, &adjustments(settings, true, 1.), gain)?;
    // An export never reuses native stages; release them before Rust's full-size filters.
    *SESSION
        .lock()
        .map_err(|_| anyhow::anyhow!("rtengine session failed"))? = None;
    finish_raw_stage(&mut working, camera_matched);
    Ok(working)
}

fn finish_raw_stage(working: &mut WorkingImage, camera_matched: bool) {
    working.info.native_source = None;
    working.info.raw = None;
    working.info.source_kind = if camera_matched {
        "rtengine-raw-camera"
    } else {
        "rtengine-raw-linear"
    }
    .into();
}

fn can_reuse_raw(source: &Path) -> bool {
    // The four-colour Sony SRF fixture varies between independent reference renders.
    !source.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("srf"))
        && std::env::var_os("AE_BENCH_FRESH_RAW").is_none()
}

fn prepare_raw_adjusted(
    source: &Path,
    bound: u32,
    adjustments: &Adjustments,
    gain: Option<f32>,
) -> Result<(WorkingImage, bool)> {
    prepare_raw_view(source, bound, adjustments, gain, None, false)
}

fn prepare_raw_view(source: &Path, bound: u32, adjustments: &Adjustments, gain: Option<f32>,
    region: Option<[u32; 4]>, shared_draft: bool) -> Result<(WorkingImage, bool)> {
    let source = source.canonicalize()?;
    let (camera_saturation, reference) = match gain.filter(|v| (0.75..=1.8).contains(v)) {
        Some(gain) => (Some(gain), None),
        None => camera_saturation(&source)?,
    };
    let rendered = match reference.filter(|_| {
        bound == 384 && region.is_none() && !shared_draft && *adjustments == Adjustments::default() && can_reuse_raw(&source)
    }) {
        Some(frame) => frame,
        None => native_view(&source, None, bound, adjustments, region, shared_draft)?,
    };
    let mut pixels = rendered.pixels;
    if bound > 0 {
        pixels = crate::downsample(&pixels, bound, true)?.unwrap_or(pixels);
    }
    let identity = [[1., 0., 0.], [0., 1., 0.], [0., 0., 1.]];
    let camera_matched = rendered.camera_matched;
    let tone_note = if camera_matched {
        "撮影時JPEGに階調を合わせたRAW"
    } else {
        "RawTherapeeカメラ標準"
    };
    let color_note = format!("{} / {tone_note}", rendered.camera);
    // The UI only uses as-shot WB here. Camera conversion belongs entirely to rtengine.
    let raw = RawColor {
        camera: rendered.camera,
        neutral: [1.; 3],
        xyz_to_camera: identity,
        baseline_exposure: 0.,
        calibration: [identity; 2],
        calibration_signature: String::new(),
        analog_balance: [1.; 3],
        as_shot: [
            rendered.temperature,
            -rendered.green.max(0.02).log2() * 150.,
        ],
        profile_signature: advanced_explorer_rtengine::VERSION.into(),
    };
    Ok((
        WorkingImage {
            info: BaseInfo {
                grain_seed: crate::film::source_seed(&source)?,
                lens_profiles: rendered.lens_profiles,
                auto_ca_supported: Some(rendered.auto_ca_supported),
                camera_saturation,
                native_source: Some(source),
                raw: Some(raw),
                raster_wb_temperature: None,
                source_width: rendered.source_width,
                source_height: rendered.source_height,
                width: pixels.width(),
                height: pixels.height(),
                source_kind: "raw-rtengine-linear".into(),
                color_note,
            },
            pixels,
        },
        camera_matched,
    ))
}

pub fn render(working: &WorkingImage, settings: &Settings) -> Result<WorkingImage> {
    let source = working
        .info
        .native_source
        .as_deref()
        .context("Missing rtengine source")?;
    let bound = working.info.width.max(working.info.height);
    let is_raw = working.info.source_kind == "raw-rtengine-linear";
    let adjustments = preview_adjustments(working, settings);
    let mut rendered = native(
        source,
        (!is_raw).then_some(&working.pixels),
        if bound >= working.info.source_width.max(working.info.source_height) {
            0
        } else {
            bound
        },
        &adjustments,
    )?;
    if rendered.pixels.dimensions() != working.pixels.dimensions() {
        rendered.pixels = resize_linear(rendered.pixels, bound)?;
    }
    ensure!(
        rendered.pixels.dimensions() == working.pixels.dimensions(),
        "rtengine preview dimensions changed"
    );
    if !is_raw {
        for (pixel, input) in rendered.pixels.pixels_mut().zip(working.pixels.pixels()) {
            pixel[3] = input[3];
        }
    }
    let mut info = working.info.clone();
    info.native_source = None;
    info.raw = None;
    if is_raw {
        info.source_kind = if rendered.camera_matched {
            "rtengine-raw-camera"
        } else {
            "rtengine-raw-linear"
        }
        .into();
    }
    Ok(WorkingImage {
        pixels: rendered.pixels,
        info,
    })
}

pub(crate) fn required(working: &WorkingImage, settings: &Settings) -> bool {
    working.info.native_source.is_some()
        && (working.info.raw.is_some()
            || settings.sharpen > 0.
            || settings.noise_luma > 0.
            || settings.noise_color > 0.
            || settings.ca_red != 0.
            || settings.ca_blue != 0.
            || settings.defringe)
}

pub(crate) fn preview_adjustments(working: &WorkingImage, settings: &Settings) -> Adjustments {
    adjustments(
        settings,
        working.info.source_kind == "raw-rtengine-linear",
        working.info.width.max(working.info.height) as f32
            / working.info.source_width.max(working.info.source_height) as f32,
    )
}

fn adjustments(settings: &Settings, is_raw: bool, scale: f32) -> Adjustments {
    let mut lens_model = [0; 256];
    if let Some(name) = settings.lens_model.as_ref().filter(|s| s.len() < lens_model.len()) {
        lens_model[..name.len()].copy_from_slice(name.as_bytes());
    }
    Adjustments {
        lens_profile: u32::from(is_raw && settings.lens_profile),
        lens_model,
        // Raster tone/WB stays with Rust's calibrated display and linear input paths.
        exposure: if is_raw { settings.exposure } else { 0. },
        temperature: if is_raw { settings.temperature } else { 0. },
        tint: if is_raw { settings.tint } else { 0. },
        raw_temperature: if is_raw {
            settings.raw_temperature.unwrap_or(0.)
        } else {
            0.
        },
        raw_tint: if is_raw { settings.raw_tint } else { 0. },
        sharpen: settings.sharpen,
        sharpen_radius: settings.sharpen_radius,
        sharpen_detail: settings.sharpen_detail,
        sharpen_masking: settings.sharpen_masking,
        noise_luma: settings.noise_luma,
        noise_color: settings.noise_color,
        ca_auto: u32::from(settings.ca_auto),
        ca_red: settings.ca_red,
        ca_blue: settings.ca_blue,
        defringe: u32::from(settings.defringe),
        defringe_radius: settings.defringe_radius,
        defringe_threshold: settings.defringe_threshold,
        scale,
    }
}

pub fn remaining(settings: &Settings, is_raw: bool) -> Settings {
    Settings {
        exposure: if is_raw { 0. } else { settings.exposure },
        temperature: if is_raw { 0. } else { settings.temperature },
        tint: if is_raw { 0. } else { settings.tint },
        raw_temperature: None,
        raw_tint: 0.,
        raster_temperature: if is_raw {
            None
        } else {
            settings.raster_temperature
        },
        sharpen: 0.,
        noise_luma: 0.,
        noise_color: 0.,
        ca_auto: false,
        ca_red: 0.,
        ca_blue: 0.,
        defringe: false,
        ..settings.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "requires AE_PREVIEW_PHOTO pointing to a supported RAW"]
    fn viewport_matches_full_pixels_after_switching_preview_scales() {
        let source = PathBuf::from(std::env::var_os("AE_PREVIEW_PHOTO").unwrap());
        let mut stage = None;
        let neutral = Settings::default();
        let (_, base) = RawPreviewStage::render(&mut stage, &source, 1600, &neutral, None).unwrap();
        let edited = Settings { exposure: 0.65, raw_temperature: Some(5000.), ..neutral.clone() };
        let (_, _) = RawPreviewStage::render_view(&mut None, &source, 384, &edited, base.camera_saturation, None, true).unwrap();
        let w = (base.source_width / 3).max(1);
        let h = (base.source_height / 3).max(1);
        for (x, y, lens_profile) in [(0, 0, false), (base.source_width - w, base.source_height - h, true)] {
            let settings = Settings { lens_profile, raw_temperature: Some(5500. + x as f32 / 10.), ..edited.clone() };
            let rect = Some([x, y, w, h]);
            let (draft, _) = RawPreviewStage::render_view(&mut stage, &source, 384, &settings, base.camera_saturation, rect, true).unwrap();
            let skip = w.max(h).div_ceil(384);
            let capped = skip.max(base.source_width.max(base.source_height).div_ceil(1600));
            assert!([skip, capped].iter().any(|&n| draft.image.dimensions() == (w.div_ceil(n), h.div_ceil(n))));
            let (tile, _) = RawPreviewStage::render_view(&mut stage, &source, 0, &settings, base.camera_saturation, rect, false).unwrap();
            let (full, _) = RawPreviewStage::render(&mut stage, &source, 0, &settings, base.camera_saturation).unwrap();
            assert!(tile.image == image::imageops::crop_imm(&full.image, x, y, w, h).to_image());
            assert_eq!(full.info.histogram, crate::histogram(&full.image));
            let full_stage = stage.as_ref().unwrap().base.pixels.as_ptr();
            let changed = Settings { shadows: -25., highlights: 30., ..settings };
            let (cached_tile, _) = RawPreviewStage::render_view(&mut stage, &source, 0, &changed, base.camera_saturation, Some([x,y,w,h]), false).unwrap();
            assert_eq!(stage.as_ref().unwrap().base.pixels.as_ptr(), full_stage);
            assert!(stage.as_ref().unwrap().region.is_none());
            assert!(RawPreviewStage::render_view(&mut stage, &source, 0, &changed, base.camera_saturation, Some([u32::MAX,y,w,h]), false).is_err());
            let (native_tile, _) = RawPreviewStage::render_view(&mut None, &source, 0, &changed, base.camera_saturation, Some([x,y,w,h]), false).unwrap();
            assert!(native_tile.image == cached_tile.image);
            assert_eq!(native_tile.info.histogram, cached_tile.info.histogram);
        }
        // Sharpening needs surrounding pixels. A small drag at the sensor edge still
        // uses a bounded projection, including the partial sample at its far edge.
        let sharp = Settings { sharpen: 25., ..neutral.clone() };
        let w = base.source_width.min(303);
        let h = base.source_height.min(199);
        let rect = [base.source_width - w, base.source_height - h, w, h];
        let (draft, _) = RawPreviewStage::render_view(&mut stage, &source, 384, &sharp, base.camera_saturation, Some(rect), true).unwrap();
        let skip = base.source_width.max(base.source_height).div_ceil(1600);
        assert_eq!(draft.image.dimensions(), (w.div_ceil(skip), h.div_ceil(skip)));
        let cropped = Settings { crop: [0.23,0.17,0.31,0.28], crop_from_end: [true, true], vignette: -53., raw_temperature: Some(5000.), ..neutral.clone() };
        let [left,top,cw,ch] = crate::crop_rect(&cropped, base.source_width, base.source_height);
        for detail in [false,true] {
            let settings = Settings { clarity: if detail { 37. } else { 0. }, texture: if detail { -23. } else { 0. }, ..cropped.clone() };
            let (full, _) = RawPreviewStage::render(&mut stage, &source, 0, &settings, base.camera_saturation).unwrap();
            assert_eq!(full.image.dimensions(), (cw,ch));
            for (x,y) in [(0,0), (cw/3,ch/3), (cw-201,ch-151)] {
                let rect = Some([left+x,top+y,201,151]);
                let expected = image::imageops::crop_imm(&full.image,x,y,201,151).to_image();
                for cache in [&mut stage, &mut None] {
                    let (tile, _) = RawPreviewStage::render_view(cache, &source, 0, &settings, base.camera_saturation, rect, false).unwrap();
                    assert!(tile.image == expected, "cropped tile at ({x},{y}), detail={detail}");
                    assert_eq!(tile.info.histogram, crate::histogram(&expected));
                }
            }
        }
        assert!(!Settings { flip_h: true, ..neutral }.can_render_region());
    }

    #[test]
    #[ignore = "requires AE_PREVIEW_PHOTO pointing to a supported RAW"]
    fn cold_and_reused_raw_stages_match_the_edit_pipeline() {
        let source = PathBuf::from(std::env::var_os("AE_PREVIEW_PHOTO").unwrap());
        for bound in [384, 1600, 1920, 4096, 0] {
            let mut stage = None;
            let mut settings = Settings { exposure: 0.5, lens_profile: false, ..Default::default() };
            let working = prepare_raw(&source, bound, None).unwrap();
            let gain = working.info.camera_saturation;
            release_raw_source().unwrap();
            if bound == 384 && can_reuse_raw(&source) {
                let independent = native(&source.canonicalize().unwrap(), None, bound, &Adjustments::default()).unwrap();
                assert!(working.pixels == resize_linear(independent.pixels, bound).unwrap());
                release_raw_source().unwrap();
            }
            for contrast in [0., 15., -10.] {
                settings.contrast = contrast;
                let (frame, info) = RawPreviewStage::render(&mut stage, &source, bound, &settings, gain).unwrap();
                let expected = crate::render(&working, &settings, &|| false).unwrap();
                assert!(frame.image == expected.image, "changed pixels at {bound}px");
                assert_eq!(frame.info.histogram, expected.info.histogram);
                assert_eq!(info.camera_saturation, gain);
            }
        }
    }

    #[test]
    fn opaque_raw_resize_matches_the_alpha_aware_path() {
        let pixels = image::Rgba32FImage::from_fn(103, 79, |x, y| {
            let v = (x * 7 + y * 11) as f32 / 600.;
            image::Rgba([v - 0.2, v * 1.5, 1. - v, 1.])
        });
        for bound in [1, 19, 82, 102] {
            let expected = crate::downsample_linear(&pixels, bound).unwrap().unwrap();
            let actual = crate::downsample(&pixels, bound, true).unwrap().unwrap();
            assert!(actual == expected, "RAW resize changed at bound {bound}");
        }
    }

    #[test]
    fn native_ownership_preserves_local_and_rust_adjustments() {
        let settings: Settings = serde_json::from_str(
            r#"{
            "exposure":1,"temperature":30,"tint":-20,"raw_temperature":5200,"raw_tint":15,
            "raster_temperature":8000,"raster_reference_temperature":5200,"raster_tint":10,
            "sharpen":40,"sharpen_radius":2,"sharpen_detail":70,"sharpen_masking":30,
            "noise_luma":15,"noise_color":20,"texture":25,"clarity":10,"contrast":12,
            "ca_auto":true,"ca_red":12,"ca_blue":-20,"defringe":true,"defringe_radius":3,
            "highlights":-60,"crop":[0.1,0.1,0.8,0.8],"quarter_turns":1,
            "masks":[{"name":"Local","enabled":true,"invert":false,"amount":1,
              "adjustments":{"exposure":0.5,"sharpen":25,"noise_luma":10},
              "shapes":[{"kind":"linear","operation":"add","start":[0,0],"end":[0,0.5],
                "radius":0.1,"feather":0.5,"opacity":1,"points":[],"color":[0.5,0.5,0.5],"range":[0,1]}]}]
        }"#,
        )
        .unwrap();
        for is_raw in [true, false] {
            let native = adjustments(&settings, is_raw, 0.5);
            let rust = remaining(&settings, is_raw);
            assert_eq!(native.exposure + rust.exposure, settings.exposure);
            assert_eq!(native.temperature + rust.temperature, settings.temperature);
            assert_eq!(native.tint + rust.tint, settings.tint);
            assert_eq!(native.sharpen, settings.sharpen);
            assert_eq!(native.noise_luma, settings.noise_luma);
            assert_eq!(native.noise_color, settings.noise_color);
            assert_eq!(native.ca_auto, 1);
            assert_eq!(native.ca_red, settings.ca_red);
            assert_eq!(native.ca_blue, settings.ca_blue);
            assert_eq!(native.defringe, 1);
            let mut expected = settings.clone();
            expected.sharpen = 0.;
            expected.noise_luma = 0.;
            expected.noise_color = 0.;
            expected.ca_auto = false;
            expected.ca_red = 0.;
            expected.ca_blue = 0.;
            expected.defringe = false;
            expected.raw_temperature = None;
            expected.raw_tint = 0.;
            if is_raw {
                expected.exposure = 0.;
                expected.temperature = 0.;
                expected.tint = 0.;
                expected.raster_temperature = None;
            }
            assert_eq!(rust, expected);
        }
    }
}
