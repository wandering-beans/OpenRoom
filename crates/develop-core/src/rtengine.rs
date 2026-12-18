//! Single ownership of native settings; the remaining pipeline never applies them twice.
mod viewport;
use crate::{BaseInfo, Settings, WorkingImage, resize_linear};
use openroom_media::develop_input::RawColor;
use openroom_rtengine::{Adjustments, Rendered, Session};
use anyhow::{Context, Result, ensure};
use std::{
    path::{Path, PathBuf},
    sync::{Mutex, OnceLock},
};

struct CachedSession {
    key: (PathBuf, u64, std::time::SystemTime, u32, usize),
    session: Session,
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
    // The camera JPEG and the sensor are independent. Open the sensor while
    // extracting the JPEG, but skip the calibration render when no JPEG exists.
    let read_camera = || openroom_media::embedded_raw_preview(source);
    let camera = if can_reuse_raw(source) && SESSION.lock().is_ok_and(|s| s.is_none()) {
        let (opened, camera) = rayon::join(
            || native_session(source, None, 384, false).map(drop),
            read_camera,
        );
        opened?;
        camera
    } else {
        read_camera()
    };
    let (gain, reference) = if let Ok(camera) = camera {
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

pub use openroom_media::is_raw;

fn native(
    source: &Path,
    pixels: Option<&image::Rgba32FImage>,
    bound: u32,
    adjustments: &Adjustments,
) -> Result<Rendered> {
    // Calibration compares the original projection with the embedded JPEG.
    native_view(source, pixels, bound, false, |session| session.render_view(adjustments, bound, None))
}

fn native_session(
    source: &Path, pixels: Option<&image::Rgba32FImage>, bound: u32, shared_draft: bool,
) -> Result<std::sync::MutexGuard<'static, Option<CachedSession>>> {
    let mut cached = SESSION
        .lock()
        .map_err(|_| anyhow::anyhow!("rtengine session failed"))?;
    INITIALIZED
        .get_or_init(|| openroom_rtengine::init().map_err(|e| e.to_string()))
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
        && bound >= hit.session.source_size().0.max(hit.session.source_size().1)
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
            high_quality,
        });
    }
    Ok(cached)
}

fn native_view(
    source: &Path, pixels: Option<&image::Rgba32FImage>, bound: u32, shared_draft: bool,
    render: impl FnOnce(&mut Session) -> Result<Rendered>,
) -> Result<Rendered> {
    let mut session = native_session(source, pixels, bound, shared_draft)?;
    let cached = session.as_mut().unwrap();
    let _render = crate::timing::start("native-render");
    let rendered = render(&mut cached.session)?;
    if cached.key.3 >= rendered.source_width.max(rendered.source_height) {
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
    let frame = crate::render_working(std::borrow::Cow::Owned(base), &remaining(settings, true), &|| false, None, 0, None)?;
    Ok((frame, info))
}

#[derive(Default)]
struct PreviewScratch {
    first_blur: Option<(f32, image::Rgba32FImage)>,
    local: Option<LocalPreview>,
}

// All native controls and the source rectangle are part of the owning stage.
// After native processing, only these edits change pixels before global color.
struct LocalPreview {
    settings: Settings,
    generation: u64,
    pixels: Option<image::Rgba32FImage>,
}
impl LocalPreview {
    fn matches(&self, s: &Settings) -> bool {
        let old = &self.settings;
        crate::MaskSpace::from(old) == crate::MaskSpace::from(s)
            && old.crop == s.crop && old.crop_from_end == s.crop_from_end
            && old.texture == s.texture && old.clarity == s.clarity
            && old.repairs == s.repairs && old.masks == s.masks
    }
}

/// Keep the adjusted linear stage for the active RAW. The first edit can build it
/// directly, exactly as library rendering does, without first rendering a neutral frame.
pub struct RawPreviewStage {
    generation: u64,
    scratch: PreviewScratch,
    output_region: Option<([u32; 4], crate::MaskSpace, [u32; 4])>,
    projected_repairs: Vec<crate::repair::Spot>,
    key: (PathBuf, u64, std::time::SystemTime, u32),
    adjustments: Adjustments,
    base: WorkingImage,
    info: BaseInfo,
    region: Option<[u32; 4]>,
    shared_draft: bool,
}

impl RawPreviewStage {
    // A second resolution must never pin an original-size float image. Bound the extra
    // projection to 64 MiB and discard its scratch when leaving that view.
    pub fn retain_for_zoom_switch(&mut self) -> bool {
        self.scratch = PreviewScratch::default();
        self.base.pixels.as_raw().len() <= 16 * 1024 * 1024
    }

    fn pan(&mut self, next: [u32; 4], project: impl Fn([u32; 4]) -> Result<WorkingImage>) -> Result<bool> {
        use image::{GenericImage, math::Rect};
        let Some([left, top, ow, oh]) = self.region else { return Ok(false) };
        let [x, y, w, h] = next;
        if w > ow || h > oh { return Ok(false); }
        // The first pan can leave a larger prefetched frame. Select its
        // closest same-size window so we only project newly exposed pixels.
        let ox = x.clamp(left, left + ow - w);
        let oy = y.clamp(top, top + oh - h);
        let dx = x.abs_diff(ox);
        let dy = y.abs_diff(oy);
        if (dx == 0 && dy == 0) || dx > w / 2 || dy > h / 2
            || u64::from(w - dx) * u64::from(h - dy) * 2 < u64::from(w) * u64::from(h) {
            return Ok(false);
        }
        // On diagonal pans the vertical strip owns the corner. Finish both renders
        // before touching the old frame so a failed render leaves it usable.
        let strips = [
            [if x > ox { ox + w } else { x }, y, dx, h],
            [x.max(ox), if y > oy { oy + h } else { y }, w - dx, dy],
        ];
        let mut edges = Vec::with_capacity(2);
        for strip in strips {
            if strip[2] == 0 || strip[3] == 0 { continue; }
            let edge = project(strip)?;
            ensure!(edge.pixels.dimensions() == (strip[2], strip[3]), "Invalid RAW pan dimensions");
            edges.push((edge.pixels, strip[0] - x, strip[1] - y));
        }
        if (w, h) != (ow, oh) {
            self.base.pixels = crate::crop_pixels(&self.base.pixels, [ox - left, oy - top, w, h]);
            (self.info.width, self.info.height) = (w, h);
            (self.base.info.width, self.base.info.height) = (w, h);
        }
        let overlap = Rect { x: x.saturating_sub(ox), y: y.saturating_sub(oy), width: w - dx, height: h - dy };
        self.base.pixels.copy_within(overlap, ox.saturating_sub(x), oy.saturating_sub(y));
        for (edge, x, y) in edges {
            self.base.pixels.copy_from(&edge, x, y)?;
        }
        self.scratch = PreviewScratch::default();
        self.region = Some(next);
        Ok(true)
    }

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
        ensure!(region.is_none() || (bound == 0 && settings.can_render_region())
            || (bound == 384 && settings.can_render_draft_region()), "Invalid RAW preview region");
        let metadata = source.metadata()?;
        let key = (source.to_owned(), metadata.len(), metadata.modified()?, bound);
        // Native RAW detail scale is calculated from sensor dimensions inside the engine.
        let adjustments = adjustments(settings, true, 1.);
        // Requests use oriented source pixels. Spatial filters need neighboring pixels
        // inside the real crop, with the same edge clamping as a full render.
        // A full-size preview of a crop is also a viewport. Keep the original
        // sensor dimensions in its public metadata, just like an uncropped render.
        let project_crop = bound == 0 && region.is_none() && settings.crop != [0., 0., 1., 1.]
            && settings.can_render_region();
        let mut requested = region;
        let draft_tile = requested.is_some() && bound == 384;
        let halo = texture_halo(settings);
        let margin = if requested.is_some() && !draft_tile { viewport_margin(settings)? } else { halo };
        let mut source_size = None;
        let region = if project_crop || (requested.is_some() &&
            (settings.has_orientation() || !settings.can_render_draft_region() || (margin > 0 && !draft_tile))) {
            let dimensions = cached.as_ref().filter(|s| (s.key.0.as_path(), s.key.1, s.key.2) == (source, key.1, key.2))
                .map(|s| (s.info.source_width, s.info.source_height))
                .or_else(|| SESSION.lock().ok()?.as_ref()
                    .filter(|s| (s.key.0.as_path(), s.key.1, s.key.2, s.key.4) == (source, key.1, key.2, 0))
                    .map(|s| s.session.source_size()));
            let (width, height) = match dimensions {
                Some(size) => size,
                None => {
                    // A cold zoom can precede the first Fit frame. Opening the sensor
                    // already gives us the size, without a throwaway demosaic or filter.
                    let path = source.canonicalize()?;
                    if !gain.is_some_and(|v| (0.75..=1.8).contains(&v)) {
                        camera_saturation(&path)?;
                    }
                    let session = native_session(&path, None, bound, shared_draft)?;
                    session.as_ref().unwrap().session.source_size()
                }
            };
            source_size = Some((width, height));
            let [cx, cy, cw, ch] = settings.native_crop(width, height);
            let rect = *requested.get_or_insert([cx, cy, cw, ch]);
            Some(padded_region(rect, [cx,cy,cw,ch], if draft_tile { 0 } else { margin })?)
        } else { requested };
        let output_region = requested.zip(region).map(|(r, padded)| (r, crate::MaskSpace::from(settings), padded));
        // Reprojecting the same RAW (including both strips of a pan) needs no file sample for grain.
        let grain_seed = cached.as_ref()
            .filter(|stage| stage.key == key && stage.info.native_source.as_deref() == Some(source))
            .map(|stage| stage.info.grain_seed);
        let project = |rect| viewport::project(settings, source_size, rect, |sensor| {
            prepare_raw_view(source, bound, &adjustments, gain, Some(sensor), shared_draft, grain_seed)
        });
        static NEXT_GENERATION: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let new_generation = || NEXT_GENERATION.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        // A slice of the same full projection also has stable pixels until the view moves.
        let repairs = if requested.is_some() { settings.repairs.as_slice() } else { &[] };
        if let Some(stage) = cached.as_ref() && stage.region.is_some()
            && (stage.output_region.map(|r| r.1) != output_region.map(|r| r.1) || stage.projected_repairs != repairs)
        {
            *cached = None;
        }
        let projection = projection_key(adjustments);
        let mut matching = cached.as_mut().filter(|stage| stage.key == key && stage.adjustments == projection
            && stage.shared_draft == shared_draft && gain.is_none_or(|g| stage.info.camera_saturation == Some(g)));
        let finish = |stage: &mut Self| -> Result<_> {
            use std::borrow::Cow;
            // Invalidate only the stage we actually render. A temporary border
            // must leave the center's local edits and blur cache intact.
            if stage.output_region != output_region || stage.projected_repairs != repairs {
                stage.scratch = PreviewScratch::default();
                stage.output_region = output_region;
                stage.projected_repairs = repairs.to_vec();
                stage.generation = new_generation();
            }
            let (base, info, scratch) = (&stage.base, stage.info.clone(), &mut stage.scratch);
            let mut downstream = remaining(settings, true);
            let mut view = None;
            let slice = region.filter(|_| stage.region != region);
            let samples = slice.map_or(base.pixels.as_raw().len(), |[_, _, w, h]| w as usize * h as usize * 4);
            let cacheable = samples <= 16 * 1024 * 1024;
            let first_blur = &mut scratch.first_blur;
            // Never retain more than 64 MiB of scratch per projection, including
            // the Gaussian image. Plain tone edits already borrow the base.
            let prefilter = halo > 0 && (requested.is_some() || (cacheable && !settings.has_orientation()
                && settings.can_render_draft_region() && settings.crop == [0., 0., 1., 1.]));
            if !prefilter { *first_blur = None; }
            let keep_local = cacheable && (slice.is_some() || halo > 0 || settings.masks.iter().any(|mask| mask.affects_pixels())
                || (requested.is_none() && (settings.has_orientation() || settings.has_geometry_transform()
                    || settings.crop != [0., 0., 1., 1.] || settings.repairs.iter().any(|s| s.opacity > 0.))));
            let same_local = scratch.local.as_ref().is_some_and(|input| input.matches(settings));
            if !keep_local {
                scratch.local = None;
            } else if !same_local {
                scratch.local = Some(LocalPreview { settings: settings.clone(), generation: new_generation(), pixels: None });
            }
            let cached_local = scratch.local.as_ref().is_some_and(|input| input.pixels.is_some());
            // Large projections have room for just one intermediate. While detail is
            // changing retain the blur. On a repeated input retain the finished pixels.
            let share_slot = prefilter && samples > 8 * 1024 * 1024;
            if let Some(rect @ [x, y, w, h]) = requested {
                let crop = settings.native_crop(info.source_width, info.source_height);
                validate_region(rect, crop)?;
                let [left, top, _, _] = region.unwrap();
                let mut skip = if draft_tile { w.max(h).div_ceil(384) } else { 1 };
                if draft_tile && base.pixels.dimensions() != (w.div_ceil(skip), h.div_ceil(skip)) {
                    skip = skip.max(info.source_width.max(info.source_height).div_ceil(1600));
                }
                let scale = 1. / skip as f32;
                view = Some(crate::PreviewTile {
                    view: [(left - crop[0]) / skip, (top - crop[1]) / skip, crop[2].div_ceil(skip), crop[3].div_ceil(skip)],
                    output: [x - left, y - top, w.div_ceil(skip), h.div_ceil(skip)],
                    scale,
                });
            }
            let mut working = match slice {
                Some(rect) if !cached_local => Cow::Owned(viewport::slice(base, stage.region, settings, source_size, rect)?),
                _ => Cow::Borrowed(base),
            };
            if prefilter && !cached_local {
                let scale = view.map_or_else(
                    || base.pixels.width().max(base.pixels.height()) as f32
                        / info.source_width.max(info.source_height) as f32,
                    |tile| tile.scale,
                );
                let mut input = working.into_owned();
                input.pixels = crate::detail_with_cache(
                    input.pixels, &downstream, scale, &|| false, cacheable.then_some(&mut *first_blur),
                )?;
                working = Cow::Owned(input);
                downstream.texture = 0.;
                downstream.clarity = 0.;
            }
            if share_slot && same_local { *first_blur = None; }
            let local = scratch.local.as_mut().filter(|_| !share_slot || same_local);
            let generation = local.as_ref().map_or(stage.generation, |cache| cache.generation);
            let local = local.map(|cache| &mut cache.pixels);
            let mut frame = crate::render_working(working, &downstream, &|| false, view, generation, local)?;
            frame.info.elapsed_ms = start.elapsed().as_secs_f64() * 1000.;
            let info = if project_crop {
                BaseInfo { width: info.source_width, height: info.source_height, ..info }
            } else if requested.is_some() {
                BaseInfo { width: frame.info.width, height: frame.info.height, ..info }
            } else { info };
            Ok((frame, info))
        };
        // Keep the wider projection while zoomed in. The visible slice and its
        // local edits share the existing scratch budget across global edits.
        if !draft_tile && let Some(rect) = region && let Some(stage) = matching.as_deref_mut()
            && stage.region != region && stage.region.is_none_or(|outer| validate_region(rect, outer).is_ok())
        {
            return finish(stage);
        }
        if let Some(stage) = matching.as_deref_mut() && stage.region == region { return finish(stage); }
        let mut keep_center = false;
        if bound == 0 && let Some(next) = region && let Some(stage) = matching {
            let (w, h) = settings.canvas_size(stage.info.source_width, stage.info.source_height);
            validate_region(next, [0, 0, w, h])?;
            // A narrow border sent to the loupe should not evict the working
            // pixels under the sliders. Bound its temporary float buffer to 32 MiB.
            if let Some([_, _, ow, oh]) = stage.region {
                let [_, _, pw, ph] = next;
                keep_center = u64::from(pw) * u64::from(ph) <= 2 * 1024 * 1024
                    && ((pw <= ow / 2 && ph >= oh) || (ph <= oh / 2 && pw >= ow));
            }
            if !keep_center && stage.pan(next, |strip| project(strip).map(|(base, _)| base))? {
                return finish(stage);
            }
        }
        if !keep_center { *cached = None; }
        let (mut base, matched) = if let Some(rect) = region {
            project(rect)?
        } else {
            prepare_raw_view(source, bound, &adjustments, gain, None, shared_draft, grain_seed)?
        };
        let info = base.info.clone();
        finish_raw_stage(&mut base, matched);
        let mut stage = Self { generation: new_generation(), scratch: PreviewScratch::default(), output_region,
            projected_repairs: repairs.to_vec(), key, adjustments: projection, base, info, region, shared_draft };
        if keep_center { return finish(&mut stage); }
        finish(cached.insert(stage))
    }
}

fn texture_halo(settings: &Settings) -> u32 {
    u32::from(settings.texture != 0.) * crate::blur_halo(crate::TEXTURE_SIGMA)
        + u32::from(settings.clarity != 0.) * crate::blur_halo(crate::CLARITY_SIGMA)
}

fn viewport_margin(settings: &Settings) -> Result<u32> {
    // Each mask may sample the preceding filter's output.
    let mut margin = texture_halo(settings);
    for mask in settings.masks.iter().filter(|m| m.affects_pixels()) {
        let local = mask.settings()?;
        margin += texture_halo(&local)
            + u32::from(local.sharpen != 0.) * crate::blur_halo(local.sharpen_radius)
            + u32::from(local.noise_luma > 0. || local.noise_color > 0.) * crate::blur_halo(1.2);
    }
    Ok(margin)
}

fn padded_region(rect: [u32;4], crop: [u32;4], pad: u32) -> Result<[u32;4]> {
    validate_region(rect, crop)?;
    let [x,y,w,h] = rect;
    let [cx,cy,cw,ch] = crop;
    let left = x.saturating_sub(pad).max(cx);
    let top = y.saturating_sub(pad).max(cy);
    Ok([left, top, (x + w + pad).min(cx + cw) - left, (y + h + pad).min(cy + ch) - top])
}

// The raster decoder has already oriented and colour-managed the original.
// Reuse the RAW viewport's crop, warp, repair, filter and mask coordinates.
pub fn render_raster_region(base: &WorkingImage, settings: &Settings, rect: [u32;4]) -> Result<crate::RenderedImage> {
    settings.validate()?;
    let size = (base.info.source_width, base.info.source_height);
    ensure!(base.info.raw.is_none() && base.pixels.dimensions() == size && settings.can_render_raster_region(),
        "Invalid raster viewport");
    let crop @ [cx,cy,cw,ch] = settings.native_crop(size.0, size.1);
    let padded @ [left,top,..] = padded_region(rect, crop, viewport_margin(settings)?)?;
    let mut tile = viewport::slice(base, None, settings, Some(size), padded)?;
    let mut downstream = settings.clone();
    if texture_halo(settings) > 0 {
        tile.pixels = crate::detail(tile.pixels, settings, 1., &|| false)?;
        downstream.texture = 0.;
        downstream.clarity = 0.;
    }
    let [x,y,w,h] = rect;
    let view = crate::PreviewTile { view: [left-cx, top-cy, cw, ch], output: [x-left, y-top, w, h], scale: 1. };
    crate::render_working(std::borrow::Cow::Owned(tile), &downstream, &|| false, Some(view), 0, None)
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
    prepare_raw_view(source, bound, adjustments, gain, None, false, None)
}

fn prepare_raw_view(source: &Path, bound: u32, adjustments: &Adjustments, gain: Option<f32>,
    region: Option<[u32; 4]>, shared_draft: bool, grain_seed: Option<u32>) -> Result<(WorkingImage, bool)> {
    let source = source.canonicalize()?;
    let (camera_saturation, reference) = match gain.filter(|v| (0.75..=1.8).contains(v)) {
        Some(gain) => (Some(gain), None),
        None => camera_saturation(&source)?,
    };
    let rendered = match reference.filter(|_| {
        bound == 384 && region.is_none() && !shared_draft && *adjustments == Adjustments::default() && can_reuse_raw(&source)
    }) {
        Some(frame) => frame,
        None => native_view(&source, None, bound, shared_draft, |session| {
            session.render_preview(adjustments, bound, region)
        })?,
    };
    let mut pixels = rendered.pixels;
    if bound > 0 && pixels.width().max(pixels.height()) > bound {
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
        profile_signature: openroom_rtengine::VERSION.into(),
    };
    Ok((
        WorkingImage {
            info: BaseInfo {
                grain_seed: grain_seed.map_or_else(|| crate::film::source_seed(&source), Ok)?,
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
        && (working.info.raw.is_some() || settings.needs_native_detail())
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

// Keep all controls in the recipe and in the native request. Only the
// cache key may ignore controls that have no effect on the current pixels.
pub(crate) fn projection_key(mut edit: Adjustments) -> Adjustments {
    let inactive = Adjustments::default();
    if edit.sharpen == 0. {
        edit.sharpen_radius = inactive.sharpen_radius;
        edit.sharpen_detail = inactive.sharpen_detail;
        edit.sharpen_masking = inactive.sharpen_masking;
    }
    if edit.defringe == 0 {
        edit.defringe_radius = inactive.defringe_radius;
        edit.defringe_threshold = inactive.defringe_threshold;
    }
    if edit.raw_temperature > 0. {
        edit.temperature = 0.;
        edit.tint = 0.;
    } else {
        edit.raw_tint = 0.;
    }
    if edit.lens_profile == 0 { edit.lens_model = inactive.lens_model; }
    edit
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
    fn inactive_controls_only_change_the_projection_when_enabled() {
        let key_for = |s: &Settings, raw, scale| projection_key(adjustments(s, raw, scale));
        let base = Settings { lens_profile: false, ..Default::default() };
        let pending = Settings {
            sharpen_radius: 2., sharpen_detail: 62., sharpen_masking: 45.,
            defringe_radius: 4., defringe_threshold: 22., raw_tint: 15.,
            lens_model: Some("Custom lens".into()), ..base.clone()
        };
        for raw in [false, true] {
            assert_eq!(key_for(&base, raw, 1.), key_for(&pending, raw, 1.));
        }
        let active = Settings {
            sharpen: 36., defringe: true, raw_temperature: Some(4900.), lens_profile: true, ..pending
        };
        let key = key_for(&active, true, 1.);
        assert_eq!((key.sharpen_radius, key.sharpen_detail, key.sharpen_masking), (2., 62., 45.));
        assert_eq!((key.defringe_radius, key.defringe_threshold, key.raw_tint), (4., 22., 15.));
        assert!(key.lens_model.starts_with(b"Custom lens\0"));
        let relative = Settings { temperature: 12., tint: -8., ..active };
        assert_eq!(key, key_for(&relative, true, 1.));
        assert_ne!(key, key_for(&Settings { raw_temperature: None, ..relative }, true, 1.));
    }

    #[test]
    fn tone_edits_reuse_local_pixels_until_an_input_changes() {
        let source = std::env::current_exe().unwrap();
        let metadata = source.metadata().unwrap();
        let info: BaseInfo = serde_json::from_value(serde_json::json!({
            "width":151, "height":99, "source_width":151, "source_height":99,
            "source_kind":"rtengine-raw-linear", "color_note":""
        })).unwrap();
        let base = WorkingImage {
            pixels: image::Rgba32FImage::from_fn(151, 99, |x, y| {
                image::Rgba([x as f32 / 151., y as f32 / 99., ((x + y) % 9) as f32 / 9., 1.])
            }),
            info: info.clone(),
        };
        let mut s: Settings = serde_json::from_value(serde_json::json!({
            "texture":17, "masks":[{"name":"Local","enabled":true,"invert":false,"amount":0.7,
                "adjustments":{"contrast":51},"shapes":[{"kind":"linear","operation":"add",
                "start":[0.2,0.4],"end":[0.65,0.6],"radius":0.1,"feather":0.5,"opacity":1.0,
                "points":[],"color":[0.5,0.5,0.5],"range":[0.1,0.8]}]}]
        })).unwrap();
        // Seed the immutable native stage without requiring a camera fixture or a decoder.
        let mut stage = Some(RawPreviewStage {
            key: (source.clone(), metadata.len(), metadata.modified().unwrap(), 1600),
            base: base.clone(), info, generation: 0, adjustments: adjustments(&s, true, 1.),
            scratch: PreviewScratch::default(), output_region: None, projected_repairs: vec![], region: None, shared_draft: false,
        });
        let mut previous = None;
        for edit in 0..9 {
            match edit {
                1 => s.shadows = 21.,
                2 => s.grading[0] = [110., 45., 9.],
                3 => s.texture = -28.,
                4 => s.masks[0].invert = true,
                5 => s.masks[0].shapes[0].end[0] = 0.54,
                6 => s.crop = [0.13, 0.14, 0.7, 0.79],
                7 => s.quarter_turns = 1,
                8 => s.repairs.push(crate::repair::Spot {
                    mode: crate::repair::Mode::Clone, source: [0.2, 0.3], target: [0.35, 0.61],
                    radius: 0.11, opacity: 1., feather: 0.3, stroke: vec![],
                }),
                _ => {}
            }
            let (actual, _) = RawPreviewStage::render(&mut stage, &source, 1600, &s, None).unwrap();
            let expected = crate::render(&base, &s, &|| false).unwrap();
            assert!(actual.image == expected.image, "edit {edit}");
            assert_eq!(actual.info.histogram, expected.info.histogram);
            let input = stage.as_ref().unwrap().scratch.local.as_ref().unwrap();
            assert!(input.pixels.is_some());
            assert_eq!(previous == Some(input.generation), matches!(edit, 1 | 2));
            previous = Some(input.generation);
        }
        let stage = stage.as_mut().unwrap();
        assert!(stage.retain_for_zoom_switch());
        assert!(stage.scratch.first_blur.is_none() && stage.scratch.local.is_none());
    }

    #[test]
    #[ignore = "requires AE_PREVIEW_PHOTO pointing to a supported RAW"]
    fn border_requests_preserve_the_zoomed_working_image() {
        let source = PathBuf::from(std::env::var_os("AE_PREVIEW_PHOTO").unwrap());
        let center = [400, 300, 900, 700];
        let mut stage = None;
        let settings = Settings { vignette: -42., texture: 12., ..Default::default() };
        let render = |stage: &mut Option<RawPreviewStage>, rect, settings: &Settings| {
            RawPreviewStage::render_view(stage, &source, 0, settings, Some(1.), Some(rect), false).unwrap().0
        };
        let _ = render(&mut stage, center, &settings);
        let identity = |s: &RawPreviewStage| (s.generation, s.base.pixels.as_ptr(), s.scratch.local.as_ref().unwrap().generation);
        let original = identity(stage.as_ref().unwrap());
        for rect in [[1298,300,386,700], [400,998,1284,130], [16,300,386,828], [16,172,1668,130], center] {
            let edit = Settings { shadows: if rect == center { 25. } else { 0. }, ..settings.clone() };
            let actual = render(&mut stage, rect, &edit);
            assert_eq!(identity(stage.as_ref().unwrap()), original);
            let fresh = render(&mut None, rect, &edit);
            assert!(actual.image == fresh.image, "edge mismatch at {rect:?}");
            assert_eq!(actual.info.histogram, fresh.info.histogram);
        }
    }

    #[test]
    #[ignore = "requires AE_PREVIEW_PHOTO pointing to a supported RAW"]
    fn overlapping_pans_and_detail_changes_match_fresh_regions() {
        let source = PathBuf::from(std::env::var_os("AE_PREVIEW_PHOTO").unwrap());
        let mut stage = None;
        let mut reference = None;
        let settings = Settings { vignette: -42., ..Default::default() };
        for rect in [[400, 300, 900, 700], [846, 612, 505, 411], [805, 601, 445, 357]] {
            let (frame, _) = RawPreviewStage::render_view(&mut stage, &source, 0, &settings, Some(1.), Some(rect), false).unwrap();
            let (fresh, _) = RawPreviewStage::render_view(&mut None, &source, 0, &settings, Some(1.), Some(rect), false).unwrap();
            assert!(frame.image == fresh.image, "resized pan mismatch at {rect:?}");
            assert_eq!(frame.info.histogram, fresh.info.histogram);
        }
        let mut storage = None;
        for (x, y, clarity) in [(150, 150, 11.), (180, 150, 25.), (180, 170, 25.), (100, 170, 35.),
                                  (100, 120, 21.), (100, 120, -21.), (131, 153, 20.), (112, 166, 12.),
                                  (143, 115, -21.), (100, 100, 7.)] {
            let settings = Settings { clarity, ..settings.clone() };
            let rect = Some([x, y, 411, 303]);
            let (frame, _) = RawPreviewStage::render_view(&mut stage, &source, 0, &settings, Some(1.), rect, false).unwrap();
            let current = stage.as_ref().unwrap();
            let data = current.base.pixels.as_ptr();
            assert_eq!(*storage.get_or_insert(data), data);
            let (expected, _) = RawPreviewStage::render_view(&mut None, &source, 0, &settings, Some(1.), rect, false).unwrap();
            assert!(frame.image == expected.image, "pan mismatch at {x},{y} clarity={clarity}");
            assert_eq!(frame.info.histogram, expected.info.histogram);
            reference = Some(current.generation);
        }
        let settings = Settings { raw_temperature: Some(4600.), ..settings };
        let rect = Some([100, 120, 411, 303]);
        let _ = RawPreviewStage::render_view(&mut stage, &source, 0, &settings, Some(1.), rect, false).unwrap();
        assert_ne!(Some(stage.unwrap().generation), reference);
    }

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
        // Compare the cropped preview against a separate, unsliced full-sensor
        // projection, including the cases where rotation is followed by a warp.
        let (mut original, matched) = prepare_raw_adjusted(&source, 0, &adjustments(&cropped, true, 1.), base.camera_saturation).unwrap();
        finish_raw_stage(&mut original, matched);
        let mut fresh = None;
        for (quarter_turns, flip_h, flip_v, detail) in [
            (0, false, false, false), (0, false, false, true),
            (1, false, true, true), (2, true, false, false), (3, true, true, false),
            (1, false, false, true), (0, true, false, false),
        ] {
            let mut settings = Settings { quarter_turns, flip_h, flip_v,
                clarity: if detail { 37. } else { 0. }, texture: if detail { -23. } else { 0. }, ..cropped.clone() };
            if (quarter_turns == 1 && !flip_v) || (quarter_turns == 0 && flip_h) {
                settings.angle = -7.31;
                settings.perspective_h = 11.;
                settings.distortion = -14.;
                settings.repairs.push(crate::repair::Spot {
                    mode: crate::repair::Mode::Heal, source: [0.52, 0.37], target: [0.69, 0.32],
                    radius: 0.081, opacity: 0.94, feather: 0.23, stroke: vec![[0.01, 0.07]],
                });
            }
            if quarter_turns == 1 || quarter_turns == 2 {
                // Distinct kernels in successive masks need the sum of their margins.
                for adjustments in [serde_json::json!({"exposure":0.75,"texture":-32,"sharpen":30}),
                                    serde_json::json!({"clarity":42,"noise_luma":35,"noise_color":13})] {
                    let mask = serde_json::from_value(serde_json::json!({
                        "name":"Local", "enabled":true, "invert":false, "amount":0.8, "adjustments":adjustments,
                        "shapes":[{"kind":"radial","operation":"add","start":[0.38,0.31],"end":[0.58,0.46],
                            "radius":0.12,"feather":0.55,"opacity":0.9,"points":[],
                            "color":[0.5,0.65,0.5],"range":[0.2,0.8]}]
                    })).unwrap();
                    settings.masks.push(mask);
                }
            }
            let (w,h) = settings.canvas_size(base.source_width, base.source_height);
            let [left,top,cw,ch] = crate::crop_rect(&settings, w, h);
            let (full, meta) = RawPreviewStage::render(&mut stage, &source, 0, &settings, base.camera_saturation).unwrap();
            assert_eq!(full.image.dimensions(), (cw,ch));
            assert_eq!((meta.width, meta.height), (base.source_width, base.source_height));
            assert_eq!(stage.as_ref().unwrap().region, Some([left,top,cw,ch]));
            let reference = crate::render(&original, &remaining(&settings, true), &|| false).unwrap();
            assert!(reference.image == full.image, "full crop mismatch turns={quarter_turns} detail={detail}");
            assert_eq!(reference.info.histogram, full.info.histogram);
            let tw = 201.min(cw/2).max(1);
            let th = 151.min(ch/2).max(1);
            for (x,y) in [(0,0), (cw/3,ch/3), (cw/3+tw/7,ch/3+th/9), (cw-tw,ch-th)] {
                let rect = Some([left+x,top+y,tw,th]);
                let expected = image::imageops::crop_imm(&full.image,x,y,tw,th).to_image();
                for cache in [&mut stage, &mut fresh] {
                    let (tile, _) = RawPreviewStage::render_view(cache, &source, 0, &settings, base.camera_saturation, rect, false).unwrap();
                    assert!(tile.image == expected, "cropped tile at ({x},{y}), turns={quarter_turns}, detail={detail}");
                    assert_eq!(tile.info.histogram, crate::histogram(&expected));
                }
                let visible = &stage.as_ref().unwrap().scratch.local.as_ref().unwrap().pixels;
                let cached_pixels = visible.as_ref().unwrap().as_ptr();
                let edit = Settings { shadows: 22., highlights: -18., ..settings.clone() };
                let (tile, _) = RawPreviewStage::render_view(&mut stage, &source, 0, &edit, base.camera_saturation, rect, false).unwrap();
                let (direct, _) = RawPreviewStage::render_view(&mut fresh, &source, 0, &edit, base.camera_saturation, rect, false).unwrap();
                assert!(tile.image == direct.image);
                assert_eq!(tile.info.histogram, direct.info.histogram);
                let reused = &stage.as_ref().unwrap().scratch.local.as_ref().unwrap().pixels;
                assert_eq!(reused.as_ref().unwrap().as_ptr(), cached_pixels);
                assert_eq!(stage.as_ref().unwrap().region, Some([left,top,cw,ch]));
            }
        }
        assert!(!Settings { angle: 1., ..neutral.clone() }.can_render_draft_region());
        assert!(!Settings { constrain_crop: true, ..neutral }.can_render_region());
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
    fn streaming_preview_matches_lanczos_at_edges_and_after_scale_changes() {
        for (w, h, edge) in [
            (103, 79, 99), (103, 79, 52), (389, 703, 352), (590, 522, 295),
            (383, 255, 382), (731, 411, 591), (195, 95, 100),
        ] {
            let input = image::Rgba32FImage::from_fn(w, h, |x, y| {
                let v = ((x * 43 + y * 97) % 1021) as f32 / 117.;
                image::Rgba([v - 1.2, 2. / (v + 0.1), x as f32 * y as f32 / 1024., 1.])
            });
            let mut session = Session::open(Path::new(""), Some(&input), edge).unwrap();
            let edit = Adjustments::default();
            for bound in [edge, w.max(h) - 1, edge] {
                let source = session.render_view(&edit, bound, None).unwrap().pixels;
                let actual = session.render_preview(&edit, bound, None).unwrap().pixels;
                let Some(expected) = crate::downsample(&source, bound, true).unwrap() else {
                    assert!(actual == source);
                    continue;
                };
                if expected.width() < source.width() && expected.height() < source.height() {
                    assert!(actual == expected, "different pixels at {w}x{h} -> {bound}");
                } else {
                    assert!(actual == source);
                    assert!(crate::downsample(&actual, bound, true).unwrap().unwrap() == expected);
                }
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
