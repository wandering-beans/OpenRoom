//! Desktop boundary for the portable development engine and its isolated decoder.
use crate::{AppState, Catalog, Preview, RenderRequest, Reply, media, work};
use openroom_catalog::{HistoryEdit, HistoryEntry};
use openroom_develop::{self as engine, BaseInfo, RenderInfo, Settings, WorkingImage};
use anyhow::{Context, Result, ensure};
use base64::Engine;
use serde::Serialize;
use std::{
    hash::{Hash, Hasher},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::{SystemTime, UNIX_EPOCH},
};
use tauri::State;
use tauri_plugin_dialog::DialogExt;

pub mod gray_point;
pub mod prefetch;

struct Resident {
    key: PathBuf,
    source_key: PathBuf,
    bound: u32,
    image: Arc<WorkingImage>,
    interactive: Option<Arc<WorkingImage>>,
}

fn render_frame(
    base: &WorkingImage,
    settings: &Settings,
    bound: u32,
    cancelled: &(dyn Fn() -> bool + Sync),
) -> Result<engine::RenderedImage> {
    #[cfg(desktop_rtengine)]
    {
        crate::rtengine_worker::render(base, settings, bound, cancelled)
    }
    #[cfg(not(desktop_rtengine))]
    {
        let _ = bound;
        engine::render(base, settings, cancelled)
    }
}
pub struct DevelopState {
    prefetch: Arc<prefetch::Prefetch>,
    generation: Arc<AtomicUsize>,
    selection_generation: Arc<AtomicUsize>,
    draft_generation: Arc<AtomicUsize>,
    reference_generation: Arc<AtomicUsize>,
    jobs: Arc<tokio::sync::Semaphore>,
    resident: Arc<Mutex<Option<Resident>>>,
    pool: Arc<rayon::ThreadPool>,
}
impl DevelopState {
    fn cancel(&self) {
        self.selection_generation.fetch_add(1, Ordering::SeqCst);
        self.cancel_pending();
    }
    fn cancel_pending(&self) {
        self.generation.fetch_add(1, Ordering::SeqCst);
        self.draft_generation.fetch_add(1, Ordering::SeqCst);
        self.reference_generation.fetch_add(1, Ordering::SeqCst);
    }
    pub async fn discard_previews(&self) {
        self.cancel();
        self.prefetch.shutdown().await;
        let _permit = self.jobs.acquire().await;
        *self.resident.lock().unwrap() = None;
    }
    pub fn shutdown(&self) {
        self.cancel();
        tauri::async_runtime::block_on(self.prefetch.shutdown());
    }
    pub fn new() -> Result<Self> {
        Ok(Self {
            prefetch: Arc::new(prefetch::Prefetch::default()),
            generation: Arc::new(AtomicUsize::new(0)),
            selection_generation: Arc::new(AtomicUsize::new(0)),
            draft_generation: Arc::new(AtomicUsize::new(0)),
            reference_generation: Arc::new(AtomicUsize::new(0)),
            jobs: Arc::new(tokio::sync::Semaphore::new(1)),
            resident: Arc::new(Mutex::new(None)),
            pool: Arc::new(rayon::ThreadPoolBuilder::new().num_threads(4).build()?),
        })
    }
}
#[derive(Serialize)]
pub struct Recipe {
    ai_denoise: bool,
    settings: Settings,
    revision: i64,
    defaults: Settings,
    undo: Vec<Settings>,
}
#[tauri::command]
pub async fn get_develop(state: State<'_, AppState>, id: i64) -> Reply<Recipe> {
    state.catalog_work(move |catalog| {
        let snapshot = catalog.develop_snapshot(id, Settings::for_edit)?;
        Ok(Recipe {
            ai_denoise: crate::ai_denoise::SUPPORTED && snapshot.raw,
            undo: snapshot.undo,
            settings: snapshot.settings,
            revision: snapshot.revision,
            defaults: Settings::default(),
        })
    })
    .await
}
#[tauri::command]
pub async fn save_develop(
    state: State<'_, AppState>,
    id: i64,
    settings: Settings,
    expected_revision: i64,
    steps: Vec<EditStep>,
    undo: Option<Vec<Settings>>,
) -> Reply<i64> {
    let state = (*state).clone();
    work(move || save_inner(&state, id, settings, expected_revision, steps, undo)).await
}
fn save_inner(
    state: &AppState,
    id: i64,
    settings: Settings,
    expected_revision: i64,
    steps: Vec<EditStep>,
    undo: Option<Vec<Settings>>,
) -> Result<i64> {
    ensure!(!steps.is_empty() && steps.len() <= 100, "Invalid history batch");
    ensure!(steps.last().unwrap().settings == settings, "History does not match current settings");
    let edit = |step: EditStep| -> Result<HistoryEdit> {
        Ok(HistoryEdit { recipe: step.settings.catalog_recipe()?, label: step.label })
    };
    if let Some(undo) = undo {
        ensure!(undo.len() <= 10, "Invalid undo history");
        // A replacement already supplies all earlier states. Validate superseded inputs
        // without serializing a second history that would immediately be discarded.
        let mut steps = steps;
        let current = steps.pop().unwrap();
        for step in steps {
            step.settings.validate()?;
        }
        let mut states = undo.into_iter()
            .map(|settings| edit(EditStep { settings, label: "現像設定".into() }))
            .collect::<Result<Vec<_>>>()?;
        states.push(edit(current)?);
        state.with_catalog(|catalog| catalog.save_develop_undo(id, &states, expected_revision))
    } else {
        let edits = steps.into_iter().map(edit).collect::<Result<Vec<_>>>()?;
        state.with_catalog(|catalog| catalog.save_develop_steps(id, &edits, expected_revision))
    }
}
#[derive(serde::Deserialize)]
pub struct EditStep {
    settings: Settings,
    label: String,
}
#[tauri::command]
pub async fn develop_history(
    state: State<'_, AppState>,
    id: i64,
    before: Option<i64>,
) -> Reply<Vec<HistoryEntry>> {
    state.catalog_work(move |catalog| catalog.develop_history(id, before)).await
}
#[tauri::command]
pub async fn history_settings(
    state: State<'_, AppState>,
    id: i64,
    history_id: i64,
) -> Reply<Settings> {
    state.catalog_work(move |catalog| {
        Settings::for_edit(&catalog.history_recipe(id, history_id)?)
    }).await
}
#[tauri::command]
pub fn cancel_develop_preview(develop: State<'_, DevelopState>, gesture: Option<bool>, reference_only: Option<bool>) {
    if reference_only == Some(true) {
        develop.reference_generation.fetch_add(1, Ordering::SeqCst);
    } else if gesture == Some(true) {
        develop.cancel_pending();
    } else {
        develop.cancel();
    }
}
#[derive(Clone, Copy, PartialEq)]
enum PreviewEncoding { Legacy, Png, Bitmap }

impl PreviewEncoding {
    fn display(binary: bool, accepts_bitmap: bool) -> Self {
        if !binary { Self::Legacy }
        else if cfg!(target_os = "macos") && accepts_bitmap { Self::Bitmap }
        else { Self::Png }
    }
}

// WebKit decodes an opaque, top-down DIB faster than an uncompressed PNG.
// Write directly into the IPC buffer, including DWORD padding on odd-width rows.
fn display_bitmap(image: &image::RgbaImage, bytes: &mut Vec<u8>) -> bool {
    use rayon::prelude::*;
    let (width, height) = image.dimensions();
    debug_assert!(bytes.is_empty());
    if width == 0 || height == 0 { return false; }
    let stride = (width as usize * 3).next_multiple_of(4);
    let size = 54 + stride * height as usize;
    bytes.reserve(size + 16 * 1024);
    bytes.resize(size, 0);
    bytes[..2].copy_from_slice(b"BM");
    bytes[2..6].copy_from_slice(&(size as u32).to_le_bytes());
    bytes[10] = 54; // File header plus BITMAPINFOHEADER
    bytes[14] = 40;
    bytes[18..22].copy_from_slice(&width.to_le_bytes());
    bytes[22..26].copy_from_slice(&(-(height as i32)).to_le_bytes());
    bytes[26] = 1;
    bytes[28] = 24;
    let opaque = bytes[54..].par_chunks_mut(stride)
        .zip(image.as_raw().par_chunks(width as usize * 4))
        .all(|(out, row)| {
            let mut opaque = true;
            for (dst, src) in out.as_chunks_mut::<3>().0.iter_mut().zip(row.as_chunks::<4>().0) {
                dst.copy_from_slice(&[src[2], src[1], src[0]]);
                opaque &= src[3] == 255;
            }
            opaque
        });
    if !opaque { bytes.clear(); }
    opaque
}

#[derive(Clone, Serialize, serde::Deserialize)]
pub struct DevelopedPreview {
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    region: Option<[u32; 4]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    crop_size: Option<[u32; 2]>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    source_version: String,
    #[serde(skip)]
    encoded: Vec<u8>,
    #[serde(default)]
    pub image_bytes: u64,
    pub info: RenderInfo,
    pub base: BaseInfo,
}

impl DevelopedPreview {
    fn response(mut self, binary: bool) -> Result<tauri::ipc::InvokeResponseBody> {
        if self.encoded.is_empty() {
            return Ok(serde_json::to_string(&self)?.into());
        }
        let mut encoded = std::mem::take(&mut self.encoded);
        if !binary {
            // Older callers expect an ordinary JSON frame with a data URL.
            ensure!(!encoded.starts_with(b"BM"), "Unexpected bitmap for legacy preview");
            #[derive(Serialize)]
            struct InlinePreview {
                #[serde(flatten)]
                frame: DevelopedPreview,
                inline_image: String,
            }
            let mut inline_image = String::from("data:image/png;base64,");
            base64::engine::general_purpose::STANDARD.encode_string(encoded, &mut inline_image);
            return Ok(serde_json::to_string(&InlinePreview {
                frame: self,
                inline_image,
            })?
            .into());
        }
        // Keep the image allocation. The trailing length locates the small JSON metadata.
        let meta = serde_json::to_vec(&self)?;
        let len = u32::try_from(meta.len())?;
        encoded.reserve_exact(meta.len() + 4);
        encoded.extend_from_slice(&meta);
        encoded.extend_from_slice(&len.to_le_bytes());
        Ok(encoded.into())
    }
}

#[derive(Clone)]
pub(super) struct Request {
    db: PathBuf,
    id: i64,
    source: PathBuf,
    source_key: PathBuf,
    calibration: Option<Arc<crate::library_previews::CameraMatch>>,
    base: PathBuf,
    base_info: PathBuf,
    image: PathBuf,
    metadata: PathBuf,
}
fn request(state: &AppState, id: i64, settings: &Settings, bound: u32) -> Result<Request> {
    state.with_catalog(|catalog| catalog_request(state, catalog, id, settings, bound))
}

pub(super) fn catalog_request(
    state: &AppState,
    catalog: &Catalog,
    id: i64,
    settings: &Settings,
    bound: u32,
) -> Result<Request> {
    let original = state.original(catalog, id)?;
    request_for_source(state, catalog, id, settings, bound, original)
}

pub(super) fn request_for_source(
    state: &AppState,
    catalog: &Catalog,
    id: i64,
    settings: &Settings,
    bound: u32,
    original: RenderRequest,
) -> Result<Request> {
    settings.validate()?;
    ensure!(
        matches!(bound, 0 | 384 | 1600..=4096),
        "Invalid preview size"
    );
    // v6 also preserves extended ICC colors and scene-linear floating-point rasters.
    let (version, calibration) = if openroom_media::is_raw(&original.source) {
        // Resolve the camera calibration on the same connection as the photo.
        let matched = crate::library_previews::CameraMatch::from_catalog(catalog, id, &original.source);
        (engine::RAW_RENDER_VERSION, matched.map(Arc::new))
    } else {
        (engine::RENDER_VERSION, None)
    };
    let base = original
        .image
        .with_extension(format!("{version}-{bound}.tif"));
    let mut hash = std::collections::hash_map::DefaultHasher::new();
    if settings.constrain_crop {
        // Older frames did not record which transparent borders were trimmed.
        "mask-crop-v1".hash(&mut hash);
    }
    // Render changes must invalidate thumbnails and previews, while retaining decoded bases.
    (
        version,
        &base,
        bound,
        settings.preview_cache_recipe()?,
    )
        .hash(&mut hash);
    let image = state.cache.join(format!("develop-{:x}.png", hash.finish()));
    let metadata = image.with_extension("json");
    Ok(Request {
        db: state.db.clone(),
        id,
        source: original.source,
        source_key: original.image,
        calibration,
        base_info: base.with_extension("json"),
        base,
        image,
        metadata,
    })
}
impl Request {
    fn source_version(&self) -> String {
        self.source_key.file_stem().unwrap_or_default().to_string_lossy().into_owned()
    }
    fn camera_match(&self) -> Option<&crate::library_previews::CameraMatch> {
        self.calibration.as_deref().filter(|m| m.matches(&self.source))
    }
}
fn cached(request: &Request) -> Option<DevelopedPreview> {
    if std::fs::metadata(&request.metadata).ok()?.len() > 8 * 1024 * 1024 {
        return None;
    }
    let mut result: DevelopedPreview =
        serde_json::from_slice(&std::fs::read(&request.metadata).ok()?).ok()?;
    result.path = request.image.to_string_lossy().into_owned();
    result.source_version = request.source_version();
    if result.image_bytes == 0
        || std::fs::metadata(&request.image).ok()?.len() != result.image_bytes
        || image::image_dimensions(&request.image).ok()? != (result.info.width, result.info.height)
    {
        return None;
    }
    if !engine::raw_profile_is_current(&result.base) {
        return None;
    }
    Some(result)
}
fn nonce() -> Result<u128> {
    Ok(SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos())
}
fn read_cached_base(request: &Request) -> Option<WorkingImage> {
    if std::fs::metadata(&request.base_info).ok()?.len() > 8 * 1024 * 1024 {
        return None;
    }
    let info = serde_json::from_slice::<BaseInfo>(&std::fs::read(&request.base_info).ok()?).ok()?;
    if !engine::raw_profile_is_current(&info) {
        return None;
    }
    if info
        .native_source
        .as_ref()
        .is_some_and(|source| request.source.canonicalize().ok().as_ref() != Some(source))
    {
        return None;
    }
    // A truncated or mismatched cache is disposable; retry from the unchanged original.
    engine::read_base(&request.base, info).ok()
}
fn cached_base(
    request: &Request,
    bound: u32,
    resident: &Mutex<Option<Resident>>,
    retain: bool,
    cancelled: &(dyn Fn() -> bool + Sync),
) -> Result<Option<Arc<WorkingImage>>> {
    ensure!(!cancelled(), "現像対象が変更されました。");
    {
        let mut cached = resident.lock().unwrap();
        if let Some(hit) = cached
            .as_mut()
            .filter(|entry| entry.source_key == request.source_key)
        {
            if hit.key == request.base && hit.bound == bound {
                return Ok(Some(hit.image.clone()));
            }
            if bound == 384 && (hit.bound == 0 || hit.bound > bound) {
                if let Some(draft) = &hit.interactive { return Ok(Some(draft.clone())); }
                let draft = if let Some(pixels) = engine::downsample_linear(&hit.image.pixels, bound)? {
                    let mut info = hit.image.info.clone();
                    info.width = pixels.width();
                    info.height = pixels.height();
                    Arc::new(WorkingImage { pixels, info })
                } else { hit.image.clone() };
                ensure!(!cancelled(), "現像対象が変更されました。");
                hit.interactive = Some(draft.clone());
                return Ok(Some(draft));
            }
        }
    }
    let Some(image) = read_cached_base(request) else {
        return Ok(None);
    };
    remember_base(image, request, bound, resident, retain, cancelled).map(Some)
}
fn remember_base(
    mut image: WorkingImage,
    request: &Request,
    bound: u32,
    resident: &Mutex<Option<Resident>>,
    retain: bool,
    cancelled: &(dyn Fn() -> bool + Sync),
) -> Result<Arc<WorkingImage>> {
    ensure!(!cancelled(), "現像対象が変更されました。");
    if bound > 0 {
        image.pixels = engine::resize_linear(image.pixels, bound)?;
    }
    image.info.width = image.pixels.width();
    image.info.height = image.pixels.height();
    let image = Arc::new(image);
    if retain {
        let mut resident = resident.lock().unwrap();
        ensure!(!cancelled(), "現像対象が変更されました。");
        if bound == 384 && let Some(larger) = resident.as_mut().filter(|entry|
            entry.source_key == request.source_key && (entry.bound == 0 || entry.bound > bound)
        ) {
            larger.interactive = Some(image.clone());
            return Ok(image);
        }
        let interactive = resident
            .as_ref()
            .filter(|previous| previous.source_key == request.source_key)
            .and_then(|previous| if previous.bound == 384 {
                Some(previous.image.clone())
            } else {
                previous.interactive.clone()
            });
        *resident = Some(Resident {
            key: request.base.clone(),
            source_key: request.source_key.clone(),
            bound,
            image: image.clone(),
            interactive,
        });
    }
    Ok(image)
}
#[cfg(test)]
fn load_base(
    request: &Request,
    bound: u32,
    resident: &Mutex<Option<Resident>>,
    retain: bool,
    cancelled: &(dyn Fn() -> bool + Sync),
) -> Result<Arc<WorkingImage>> {
    load_base_into(request, &request.base, bound, resident, retain, cancelled)
}

fn load_base_into(
    request: &Request,
    output: &Path,
    bound: u32,
    resident: &Mutex<Option<Resident>>,
    retain: bool,
    cancelled: &(dyn Fn() -> bool + Sync),
) -> Result<Arc<WorkingImage>> {
    if let Some(image) = cached_base(request, bound, resident, retain, cancelled)? {
        return Ok(image);
    }
    #[cfg(desktop_rtengine)]
    if engine::is_native_raw(&request.source) {
        let matched = request.camera_match();
        let image = crate::rtengine_worker::prepare(
            &request.source, bound, matched.as_ref().and_then(|m| m.gain), cancelled,
        )?;
        if let Some(matched) = matched {
            matched.remember(&request.db, request.id, &request.source, image.info.camera_saturation);
        }
        return remember_base(image, request, bound, resident, retain, cancelled);
    }
    let temp = output.with_extension(format!("{}.tmp", nonce()?));
    let result = (|| -> Result<WorkingImage> {
        let mut command = std::process::Command::new(media::worker_executable()?);
        command
            .arg("--develop-base")
            .arg(&request.source)
            .arg(&temp)
            .arg(bound.to_string());
        let info: BaseInfo = media::run_worker(command, Some(&temp), cancelled)?;
        ensure!(!cancelled(), "現像対象が変更されました。");
        // Validate the complete replacement before publishing over a damaged cache.
        let image = engine::read_base(&temp, info.clone())?;
        std::fs::rename(&temp, output)?;
        std::fs::write(output.with_extension("json"), serde_json::to_vec(&info)?)?;
        Ok(image)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&temp);
    }
    remember_base(result?, request, bound, resident, retain, cancelled)
}
#[cfg(desktop_rtengine)]
fn uses_raw_worker(source: &Path) -> bool {
    engine::is_native_raw(source)
        && (!cfg!(test) || std::env::var_os("AE_TEST_EXECUTABLE").is_some())
}

#[cfg(desktop_rtengine)]
fn raw_frame(
    request: &Request,
    settings: &Settings,
    bound: u32,
    region: Option<[u32; 4]>,
    interactive: bool,
    cancelled: &(dyn Fn() -> bool + Sync),
    interrupt: &(dyn Fn() -> bool + Sync),
) -> Result<(engine::RenderedImage, BaseInfo)> {
    let matched = request.camera_match();
    let (frame, base) = crate::rtengine_worker::raw_view(
        &request.source, bound, matched.as_ref().and_then(|m| m.gain), settings, region, interactive, cancelled, interrupt,
    )?;
    if let Some(matched) = matched {
        matched.remember(&request.db, request.id, &request.source, base.camera_saturation);
    }
    Ok((frame, base))
}

fn ready_frame(
    request: &Request,
    settings: &Settings,
    bound: u32,
    region: Option<[u32; 4]>,
    interactive: bool,
    resident: &Mutex<Option<Resident>>,
    cancelled: &(dyn Fn() -> bool + Sync),
    _interrupt: &(dyn Fn() -> bool + Sync),
) -> Result<Option<(engine::RenderedImage, BaseInfo)>> {
    #[cfg(desktop_rtengine)]
    if region.is_some() || uses_raw_worker(&request.source) {
        if bound == 1600 && !crate::rtengine_worker::display_ready(&request.source, cancelled)? {
            return Ok(None);
        }
        return raw_frame(request, settings, bound, region, interactive, cancelled, _interrupt).map(Some);
    }
    let Some(base) = cached_base(request, bound, resident, true, cancelled)? else {
        return Ok(None);
    };
    Ok(Some((render_frame(&base, settings, bound, cancelled)?, base.info.clone())))
}

enum PreviewTarget {
    Display(u32),
    Viewport(u32, [u32; 4]),
    WarmViewport([u32; 4]),
    RecipePreview(u32),
    LibraryOriginal(usize, Option<[u32; 4]>),
}

impl PreviewTarget {
    // Matches maxViewportPixels in the UI. Leave room for metadata within 128 MiB.
    const MAX_VIEWPORT_PIXELS: u64 = 32_000_000;

    fn valid_region([_, _, w, h]: [u32; 4]) -> bool {
        w != 0 && h != 0 && u64::from(w) * u64::from(h) <= Self::MAX_VIEWPORT_PIXELS
    }

    fn display(
        state: &AppState, id: i64, settings: &Settings, bound: u32, region: Option<[u32; 4]>, idle: bool,
    ) -> Reply<Self> {
        let region = region.filter(|&rect| Self::valid_region(rect));
        if idle {
            let (0, Some(rect)) = (bound, region) else { return Err("Invalid viewport".into()) };
            if !can_warm_viewport(state, id, true, settings, rect) {
                return Err("Viewport prefetch skipped".into());
            }
            return Ok(Self::WarmViewport(rect));
        }
        Ok(match (bound, region) {
            (0 | 384, Some(rect)) => Self::Viewport(bound, rect),
            _ => Self::Display(bound),
        })
    }
}

async fn render_preview(
    state: &AppState,
    develop: &DevelopState,
    id: i64,
    settings: Settings,
    target: PreviewTarget,
    encoding: PreviewEncoding,
) -> Reply<DevelopedPreview> {
    let binary = encoding != PreviewEncoding::Legacy;
    let _foreground = state.library.updates.foreground();
    // Releasing a slider can start the final frame while its last draft is still rendering.
    let bound = match target {
        PreviewTarget::Display(bound) | PreviewTarget::RecipePreview(bound) | PreviewTarget::Viewport(bound, _) => bound,
        PreviewTarget::LibraryOriginal(..) | PreviewTarget::WarmViewport(_) => 0,
    };
    let library_original = matches!(target, PreviewTarget::LibraryOriginal(..));
    let selection = develop.selection_generation.clone();
    let selected_version = selection.load(Ordering::SeqCst);
    let generation = match target {
        PreviewTarget::LibraryOriginal(..) => &state.preview_version,
        PreviewTarget::RecipePreview(1600) => &develop.reference_generation,
        _ if bound == 384 => &develop.draft_generation,
        _ => &develop.generation,
    }.clone();
    // A thumbnail yields to the next slider draft without superseding one already in flight.
    let version = match target {
        // The two linked Compare panes share a view. Neither supersedes the other.
        PreviewTarget::LibraryOriginal(version, _) => version,
        PreviewTarget::RecipePreview(384) | PreviewTarget::WarmViewport(_) => generation.load(Ordering::SeqCst),
        _ => generation.fetch_add(1, Ordering::SeqCst) + 1,
    };
    let viewport_request = matches!(target, PreviewTarget::Viewport(..) | PreviewTarget::WarmViewport(_) | PreviewTarget::LibraryOriginal(_, Some(_)));
    let (request, hit) = work({
        let settings = settings.clone();
        let state = state.clone();
        move || {
            let request = request(&state, id, &settings, bound)?;
            let hit = if bound == 384 || viewport_request { None } else {
                state.library.read_displayed_work([&request.image, &request.base], || cached(&request))
            };
            Ok((request, hit))
        }
    })
    .await?;
    // Prefetch and foreground consumers serialize only identical develop requests.
    let _flight = if bound == 1600 {
        let flight = develop.prefetch.flight(id, &request);
        let lock = flight.lock.clone().lock_owned();
        tokio::pin!(lock);
        let guard = loop {
            tokio::select! {
                guard = &mut lock => break guard,
                _ = tokio::time::sleep(std::time::Duration::from_millis(20)) => {
                    if generation.load(Ordering::SeqCst) != version { return Err("Preview cancelled".into()); }
                }
            }
        };
        if hit.is_none() && let Some(error) = flight.error.lock().unwrap().clone() {
            return Err(error);
        }
        Some((flight, guard))
    } else {
        None
    };
    if generation.load(Ordering::SeqCst) != version {
        return Err("Preview cancelled".into());
    }
    if matches!(target, PreviewTarget::Display(1600)) {
        let entry = develop.prefetch.get(id, &request);
        if let Some(entry) = entry {
            let resident = develop.resident.clone();
            let generation = generation.clone();
            let request = request.clone();
            let display = entry.clone();
            if let Ok(mut frame) = work(move || display.preview()).await {
                frame.source_version = request.source_version();
                if entry.has_editable_tiff()
                    && let Ok(owner) = develop.prefetch.base_job.clone().try_lock_owned() {
                    tauri::async_runtime::spawn_blocking(move || {
                        let _owner = owner;
                        let cancelled = || generation.load(Ordering::SeqCst) != version;
                        if !cancelled() {
                            let _ = entry.load_base(&request, &resident, &cancelled);
                        }
                    });
                }
                return Ok(frame);
            }
        }
    }
    if let Some(hit) = hit {
        if library_original { return Ok(hit); }
        // A cached display still needs a resident linear base for the first slider gesture.
        if let Ok(permit) = develop.jobs.clone().try_acquire_owned() {
            let resident = develop.resident.clone();
            let pool = develop.pool.clone();
            #[cfg(desktop_rtengine)]
            let selection = develop.prefetch.clone();
            tauri::async_runtime::spawn_blocking(move || {
                let _permit = permit;
                let cancelled = || generation.load(Ordering::SeqCst) != version;
                #[cfg(desktop_rtengine)]
                if uses_raw_worker(&request.source) {
                    let obsolete = || !selection.selected(id);
                    if bound == 1600 && !obsolete() && !crate::rtengine_worker::display_loaded(&request.source) {
                        let gain = request.camera_match().and_then(|m| m.gain);
                        let _ = crate::rtengine_worker::try_prefetch_selected(&request.source, gain, &settings, &obsolete);
                    }
                    return;
                }
                let _ = pool.install(|| cached_base(&request, bound, &resident, true, &cancelled));
            });
        }
        return Ok(hit);
    }
    #[cfg(desktop_rtengine)]
    let region = match target {
        PreviewTarget::WarmViewport(rect) if uses_raw_worker(&request.source)
            && crate::rtengine_worker::display_loaded(&request.source) => Some(rect),
        PreviewTarget::Viewport(0, rect) | PreviewTarget::LibraryOriginal(_, Some(rect))
            if (uses_raw_worker(&request.source) && settings.can_render_region())
                || (!openroom_media::is_raw(&request.source) && settings.can_render_raster_region()
                    && (!cfg!(test) || std::env::var_os("AE_TEST_EXECUTABLE").is_some())) => Some(rect),
        PreviewTarget::Viewport(384, rect) if uses_raw_worker(&request.source) && settings.can_render_draft_region() => Some(rect),
        _ => None,
    };
    #[cfg(not(desktop_rtengine))]
    let region = None;
    if (library_original && viewport_request || matches!(target, PreviewTarget::WarmViewport(_))) && region.is_none() {
        return Err("Viewport unavailable".into());
    }
    // An obsolete small display frame can finish in its worker, keeping the decoded RAW
    // for the next edit. Full-image and reference renders still yield immediately.
    let (interrupt_generation, interrupt_version) = if matches!(target, PreviewTarget::Display(384 | 1600..=4096))
        || (region.is_some() && !library_original) {
        (selection, selected_version)
    } else {
        (generation.clone(), version)
    };
    // Only transient Fit frames can skip the working cache. The WebKit bitmap
    // path also avoids writing and decoding a PNG at higher display scales.
    #[cfg(desktop_rtengine)]
    let inline_fit = binary
        && matches!(target, PreviewTarget::Display(1601..=4096))
        && (bound <= 2048 || encoding == PreviewEncoding::Bitmap)
        && uses_raw_worker(&request.source);
    #[cfg(not(desktop_rtengine))]
    let inline_fit = false;
    if matches!(bound, 384 | 1600) || region.is_some() || inline_fit {
        let resident = develop.resident.clone();
        let pool = develop.pool.clone();
        let request = request.clone();
        let generation = generation.clone();
        let settings = settings.clone();
        let library = state.library.clone();
        let interrupt_generation = interrupt_generation.clone();
        let frame = work(move || {
            pool.install(|| {
                let cancelled = || generation.load(Ordering::SeqCst) != version;
                let interrupt = || interrupt_generation.load(Ordering::SeqCst) != interrupt_version;
                let Some((rendered, mut info)) = ready_frame(&request, &settings, bound, region,
                    matches!(target, PreviewTarget::Display(384) | PreviewTarget::Viewport(384, _)), &resident, &cancelled, &interrupt)? else {
                    return Ok(None);
                };
                ensure!(!cancelled(), "現像対象が変更されました。");
                let mut encoded = Vec::new();
                let handoff = if encoding == PreviewEncoding::Bitmap && display_bitmap(&rendered.image, &mut encoded) {
                    matches!(target, PreviewTarget::Display(1600)).then_some(rendered.image)
                } else if binary && (inline_fit || (bound == 0 && region.is_some())) {
                    // Large transient frames cross the webview bridge once. Drop the
                    // unused alpha plane when opaque, preserving warped edges.
                    let image = &rendered.image;
                    encoded.reserve(image.as_raw().len() / 4 * 3 + image.height() as usize + 16 * 1024);
                    openroom_media::encode_display_preview(&mut encoded, rendered.image)?;
                    None
                } else {
                    if binary {
                        use image::ImageEncoder;
                        use image::codecs::png::{CompressionType, FilterType, PngEncoder};
                        let image = &rendered.image;
                        encoded.reserve(image.as_raw().len() + image.height() as usize + 16 * 1024);
                        let encoder = PngEncoder::new_with_quality(
                            &mut encoded, CompressionType::Uncompressed, FilterType::NoFilter,
                        );
                        encoder.write_image(image, image.width(), image.height(), image::ExtendedColorType::Rgba8)?;
                    } else {
                        openroom_media::encode_preview(&mut encoded, &rendered.image)?;
                    }
                    matches!(target, PreviewTarget::Display(1600)).then_some(rendered.image)
                };
                ensure!(!cancelled(), "現像対象が変更されました。");
                engine::refresh_raw_profile(&mut info);
                let source_version = request.source_version();
                if let Some(image) = handoff {
                    *library.last_develop.lock().unwrap() = Some(DisplayHandoff {
                        id, key: request.image, image, base: info.clone(),
                    });
                }
                Ok(Some(DevelopedPreview {
                    region,
                    crop_size: None,
                    path: String::new(),
                    source_version,
                    image_bytes: encoded.len() as u64,
                    encoded,
                    info: rendered.info,
                    base: info,
                }))
            })
        })
        .await?;
        if let Some(frame) = frame {
            return Ok(frame);
        }
    }
    let jobs = &develop.jobs;
    let _permit = jobs
        .clone()
        .acquire_owned()
        .await
        .map_err(|e| e.to_string())?;
    let resident = develop.resident.clone();
    let pool = develop.pool.clone();
    let copied = state.clone();
    work(move || {
        let cancelled = || generation.load(Ordering::SeqCst) != version;
        copied.library.with_private_workspace(|| {
            pool.install(|| {
                ensure!(!cancelled(), "現像対象が変更されました。");
                // A queued job can outlive a relink. Check the source key before returning
                // a late cache hit and again before publishing newly rendered pixels.
                let check_source = || -> Result<()> {
                    let current = copied.with_catalog(|catalog| copied.original(catalog, id))?;
                    ensure!(current.image == request.source_key, "生成中に原本が変更されました。");
                    Ok(())
                };
                if let Some(hit) = copied.library.read_displayed_work([&request.image, &request.base], || cached(&request)) {
                    check_source()?;
                    return Ok(hit);
                }
                let job = tempfile::Builder::new()
                    .prefix("develop-render-")
                    .tempdir_in(&copied.cache)?;
                let staged_base = job.path().join("base.tif");
                let from_base = || -> Result<_> {
                    let base = load_base_into(&request, &staged_base, bound, &resident, !library_original, &cancelled)?;
                    Ok((render_frame(&base, &settings, bound, &cancelled)?, base.info.clone()))
                };
                let png = job.path().join("preview.png");
                let write_frame = |(rendered, info): (engine::RenderedImage, BaseInfo)| -> Result<_> {
                    ensure!(!cancelled(), "現像対象が変更されました。");
                    if binary && matches!(bound, 0 | 1601..=4096) && info.raw.is_some() {
                        openroom_media::write_display_preview(&png, rendered.image)?;
                    } else {
                        openroom_media::write_preview(&png, &rendered.image)?;
                    }
                    Ok((rendered.info, info))
                };
                #[cfg(desktop_rtengine)]
                let (frame_info, mut info) = if matches!(bound, 0 | 1600..=4096) && uses_raw_worker(&request.source) {
                    let interrupt = || interrupt_generation.load(Ordering::SeqCst) != interrupt_version;
                    if binary && matches!(bound, 0 | 1601..=4096) {
                        let matched = request.camera_match();
                        let result = crate::rtengine_worker::write_raw_display(&request.source, bound,
                            matched.as_ref().and_then(|m| m.gain), &settings, png.clone(), &cancelled, &interrupt)?;
                        if let Some(matched) = matched {
                            matched.remember(&request.db, request.id, &request.source, result.1.camera_saturation);
                        }
                        result
                    } else {
                        write_frame(raw_frame(&request, &settings, bound, None, false, &cancelled, &interrupt)?)?
                    }
                } else {
                    write_frame(from_base()?)?
                };
                #[cfg(not(desktop_rtengine))]
                let (frame_info, mut info) = write_frame(from_base()?)?;
                engine::refresh_raw_profile(&mut info);
                let frame = DevelopedPreview {
                    region: None,
                    crop_size: None,
                    path: request.image.to_string_lossy().into_owned(),
                    source_version: request.source_version(),
                    encoded: Vec::new(),
                    image_bytes: std::fs::metadata(&png)?.len(),
                    info: frame_info,
                    base: info,
                };
                let metadata = job.path().join("preview.json");
                std::fs::write(&metadata, serde_json::to_vec(&frame)?)?;
                check_source()?;
                copied.library.publish_work(&copied, Some([&request.image, &request.base]), || {
                    ensure!(!cancelled(), "現像対象が変更されました。");
                    if !library_original && staged_base.exists() {
                        std::fs::rename(staged_base.with_extension("json"), &request.base_info)?;
                        std::fs::rename(&staged_base, &request.base)?;
                    }
                    std::fs::rename(&png, &request.image)?;
                    std::fs::rename(&metadata, &request.metadata)?;
                    Ok(frame)
                })
            })
        })
    })
    .await
}
async fn library_settings(state: &AppState, id: i64, version: usize) -> Reply<Settings> {
    let settings = state.catalog_work(move |catalog| {
        let (recipe, _) = catalog.develop_recipe(id)?;
        Settings::for_edit(recipe.as_deref().unwrap_or("{}"))
    }).await?;
    if state.preview_version.load(Ordering::SeqCst) != version { return Err("表示対象が変更されました。".into()); }
    Ok(settings)
}

fn can_warm_viewport(state: &AppState, id: i64, editor: bool, settings: &Settings, rect: [u32; 4]) -> bool {
    let updates = &state.library.updates;
    updates.active.load(Ordering::SeqCst) == id && updates.editor.load(Ordering::SeqCst) == if editor { id } else { 0 }
        && !updates.rendering() && state.library.batch.try_lock().is_ok() && settings.can_render_region()
        && !settings.ca_auto && settings.sharpen == 0. && !settings.defringe && settings.noise_luma == 0. && settings.noise_color == 0.
        // A single selected viewport can fill a 4K screen.
        && u64::from(rect[2]) * u64::from(rect[3]) <= 8_000_000
}

// The loupe only knows the rounded dimensions of a reduced preview. Resolve
// its coordinates against the saved crop, including rotations and reversed edges.
async fn library_tile(
    state: &AppState, develop: &DevelopState, id: i64, source_size: [u32; 2], region: [u32; 4], idle: bool,
) -> Reply<DevelopedPreview> {
    let version = state.preview_version.load(Ordering::SeqCst);
    let settings = library_settings(state, id, version).await?;
    if idle && !can_warm_viewport(state, id, false, &settings, region) {
        return Err("Viewport prefetch skipped".into());
    }
    let [sw, sh] = source_size;
    if sw == 0 || sh == 0 || u64::from(sw) * u64::from(sh) > openroom_media::MAX_DEVELOP_PIXELS
        || !settings.can_render_region() {
        return Err("Viewport unavailable".into());
    }
    let [cx, cy, cw, ch] = settings.native_crop(sw, sh);
    let [x, y, w, h] = region;
    if x >= cw || y >= ch || !PreviewTarget::valid_region(region) {
        return Err("Invalid viewport".into());
    }
    let rect = [cx + x, cy + y, w.min(cw - x), h.min(ch - y)];
    let mut frame = render_preview(state, develop, id, settings,
        PreviewTarget::LibraryOriginal(version, Some(rect)), PreviewEncoding::display(true, true)).await?;
    if [frame.base.source_width, frame.base.source_height] != source_size || frame.region != Some(rect) {
        return Err("Viewport dimensions changed".into());
    }
    frame.region = Some([x, y, rect[2], rect[3]]);
    frame.crop_size = Some([cw, ch]);
    Ok(frame)
}

#[tauri::command]
pub async fn library_region(
    state: State<'_, AppState>, develop: State<'_, DevelopState>, id: i64, source_size: [u32; 2], region: [u32; 4],
    idle: Option<bool>,
) -> Reply<tauri::ipc::InvokeResponseBody> {
    library_tile(&state, &develop, id, source_size, region, idle.unwrap_or(false)).await?.response(true).map_err(|e| e.to_string())
}

pub(super) async fn library_original(
    state: &AppState, develop: &DevelopState, id: i64, view_version: Option<usize>,
) -> Reply<Preview> {
    let version = view_version.unwrap_or_else(|| state.preview_version.load(Ordering::SeqCst));
    let settings = library_settings(state, id, version).await?;
    let frame = render_preview(state, develop, id, settings,
        PreviewTarget::LibraryOriginal(version, None), PreviewEncoding::Png).await?;
    Ok(Preview {
        path: frame.path,
        width: frame.base.source_width as usize,
        height: frame.base.source_height as usize,
        render_width: frame.info.width as usize,
        render_height: frame.info.height as usize,
    })
}

#[tauri::command]
pub async fn stored_develop_preview(state: State<'_, AppState>, id: i64, revision: i64, navigation: Option<bool>) -> Reply<Option<Preview>> {
    let library = state.library.clone();
    state.catalog_work(move |catalog| {
        library.lookup_recipe(catalog, id, 1600, Some(revision), navigation.unwrap_or(false))
    }).await
}

async fn warm_draft(state: &AppState, develop: &DevelopState, id: i64, settings: Settings) -> Reply<()> {
    let state = state.clone();
    let resident = develop.resident.clone();
    let pool = develop.pool.clone();
    let generation = develop.generation.clone();
    let version = generation.load(Ordering::SeqCst);
    work(move || {
        let cancelled = || generation.load(Ordering::SeqCst) != version
            || state.library.updates.active.load(Ordering::SeqCst) != id;
        if cancelled() { return Ok(()); }
        let request = request(&state, id, &settings, 384)?;
        #[cfg(desktop_rtengine)]
        if uses_raw_worker(&request.source) {
            return crate::rtengine_worker::warm_interactive(&request.source, &settings, None,
                || request.camera_match().and_then(|m| m.gain), &cancelled);
        }
        // Only prime an available base. A speculative warmup must not decode the original again.
        let base = pool.install(|| cached_base(&request, 384, &resident, true, &cancelled))?;
        #[cfg(desktop_rtengine)]
        if let Some(base) = base && let Some(source) = &base.info.native_source {
            crate::rtengine_worker::warm_interactive(source, &settings, Some(&base),
                || base.info.camera_saturation, &cancelled)?;
        }
        Ok(())
    }).await
}

#[tauri::command]
pub async fn warm_develop_preview(
    state: State<'_, AppState>, develop: State<'_, DevelopState>, id: i64, settings: Settings,
) -> Reply<()> {
    warm_draft(&state, &develop, id, settings).await
}

#[tauri::command]
pub async fn develop_preview(
    state: State<'_, AppState>,
    develop: State<'_, DevelopState>,
    id: i64,
    settings: Settings,
    bound: u32,
    binary: Option<bool>,
    accepts_bitmap: Option<bool>,
    region: Option<[u32; 4]>,
    idle: Option<bool>,
) -> Reply<tauri::ipc::InvokeResponseBody> {
    let binary = binary.unwrap_or(false);
    let encoding = PreviewEncoding::display(binary, accepts_bitmap.unwrap_or(false));
    let target = PreviewTarget::display(&state, id, &settings, bound, region, idle.unwrap_or(false))?;
    render_preview(&state, &develop, id, settings, target, encoding)
        .await?
        .response(binary)
        .map_err(|e| e.to_string())
}
#[tauri::command]
pub async fn recipe_thumbnail(
    state: State<'_, AppState>, develop: State<'_, DevelopState>, id: i64, settings: Settings, bound: Option<u32>,
) -> Reply<tauri::ipc::InvokeResponseBody> {
    let bound = bound.unwrap_or(384);
    if !matches!(bound, 384 | 1600) { return Err("Invalid recipe preview size".into()); }
    render_preview(&state, &develop, id, settings, PreviewTarget::RecipePreview(bound), PreviewEncoding::Png)
        .await?.response(true).map_err(|e| e.to_string())
}
#[cfg(test)]
async fn preview_inner(
    state: &AppState,
    develop: &DevelopState,
    id: i64,
    settings: Settings,
    bound: u32,
) -> Reply<DevelopedPreview> {
    render_preview(state, develop, id, settings, PreviewTarget::Display(bound), PreviewEncoding::Png).await
}
// One finished full-display frame can pass to the library without a PNG round-trip.
pub(super) struct DisplayHandoff {
    id: i64,
    key: PathBuf,
    image: image::RgbaImage,
    base: BaseInfo,
}

fn library_image(rgb: image::RgbImage, base: &BaseInfo) -> (image::RgbImage, Preview, Option<f32>) {
    let preview = Preview {
        path: String::new(), width: base.source_width as usize, height: base.source_height as usize,
        render_width: rgb.width() as usize, render_height: rgb.height() as usize,
    };
    (rgb, preview, base.camera_saturation)
}

// Only lossless Develop output for this exact source, recipe and render version qualifies.
fn cached_library_pixels(request: &Request) -> Option<(image::RgbImage, Preview, Option<f32>)> {
    let hit = cached(request)?;
    // Volumes without stable file IDs cannot prove this disposable frame belongs to the original.
    crate::library_previews::file_id(&request.source)?;
    let png = image::codecs::png::PngDecoder::new(std::io::BufReader::new(
        std::fs::File::open(&request.image).ok()?,
    )).ok()?;
    use image::ImageDecoder;
    let (w, h) = png.dimensions();
    if w.max(h) > 1600 || (w, h) != (hit.info.width, hit.info.height) { return None; }
    let rgb = image::DynamicImage::from_decoder(png).ok()?.into_rgb8();
    Some(library_image(rgb, &hit.base))
}

pub(super) fn library_pixels(
    state: &AppState,
    request: &Request,
    settings: &Settings,
    cancelled: &(dyn Fn() -> bool + Sync),
) -> Result<(image::RgbImage, Preview, Option<f32>)> {
    let id = request.id;
    ensure!(!cancelled(), "Library preview cancelled");
    let handoff = {
        let mut last = state.library.last_develop.lock().unwrap();
        if last.as_ref().is_some_and(|frame| frame.id == id && frame.key == request.image) {
            last.take()
        } else { None }
    };
    if let Some(frame) = handoff && crate::library_previews::file_id(&request.source).is_some() {
        let rgb = openroom_media::into_preview_rgb(frame.image)?;
        return Ok(library_image(rgb, &frame.base));
    }
    if let Some(result) = cached_library_pixels(request) {
        ensure!(!cancelled(), "Library preview cancelled");
        return Ok(result);
    }
    let gain = request.camera_match().and_then(|matched| matched.gain);
    #[cfg(desktop_rtengine)]
    if let Some(result) = crate::rtengine_worker::library(&request.source, settings, gain, cancelled,
        &|| state.library.updates.editor.load(Ordering::SeqCst) == id) {
        return result;
    }
    let temporary = tempfile::tempdir_in(&state.cache)?;
    let recipe = temporary.path().join("settings.json");
    // Pass at most 1600 × 1600 RGB pixels to the parent. Encoding a temporary
    // PNG here only to decode it again before making the two library sizes is redundant.
    let output = temporary.path().join("library.rgb");
    std::fs::write(&recipe, serde_json::to_vec(settings)?)?;
    // A cancellable short-lived worker cannot evict or block the editor's resident RAW session.
    let worker = engine::timing::start("worker-round-trip");
    let result =
        agent_preview_with_source(&request.source, &output, &recipe, 1600, true, gain, cancelled)?;
    drop(worker);
    let _read = engine::timing::start("pixel-read");
    let info = result.info;
    ensure!(
        info.width > 0 && info.height > 0 && info.width.max(info.height) <= 1600,
        "Invalid library preview dimensions"
    );
    let length = u64::from(info.width) * u64::from(info.height) * 3;
    ensure!(std::fs::metadata(&output)?.len() == length, "Incomplete library preview");
    let pixels = image::RgbImage::from_raw(info.width, info.height, std::fs::read(output)?)
        .context("Invalid library pixel buffer")?;
    Ok((
        pixels,
        Preview {
            path: String::new(),
            width: result.source_width as usize,
            height: result.source_height as usize,
            render_width: info.width as usize,
            render_height: info.height as usize,
        },
        result.camera_saturation,
    ))
}
#[tauri::command]
pub async fn export_develop(
    app: tauri::AppHandle,
    window: tauri::Window,
    state: State<'_, AppState>,
    id: i64,
    settings: Settings,
    format: String,
    options: Option<engine::ExportOptions>,
) -> Reply<Option<String>> {
    let db = state.db.clone();
    work(move || {
        settings.validate()?;
        let options = options.unwrap_or_default();
        options.validate()?;
        let extension = match format.as_str() {
            "jpeg" => "jpg",
            "png" => "png",
            "tiff" => "tif",
            _ => anyhow::bail!("Unsupported export format"),
        };
        let source = Catalog::open(&db)?.source_path(id)?;
        let name = format!(
            "{}-edited.{extension}",
            source.file_stem().unwrap_or_default().to_string_lossy()
        );
        let Some(destination) = app
            .dialog()
            .file()
            .set_parent(&window)
            .add_filter(
                crate::preferences::text(&app, "写真", "Photos"),
                &[extension],
            )
            .set_file_name(name)
            .blocking_save_file()
        else {
            return Ok(None);
        };
        let destination = destination
            .into_path()
            .map_err(|e| anyhow::anyhow!(e.to_string()))?;
        ensure!(
            !destination.exists(),
            "既存ファイルは上書きしません。別の名前を指定してください。"
        );
        crate::batch_export::export_to(
            (&db, id), &source,
            &settings,
            &format,
            &options,
            &destination,
            &|| false,
        )?;
        Ok(Some(destination.to_string_lossy().into_owned()))
    })
    .await
}
/// Worker flags are handled before initializing Tauri, on every supported OS.
pub fn agent_preview(
    source: &Path,
    output: &Path,
    recipe: &Path,
    bound: u32,
    cancelled: &(dyn Fn() -> bool + Sync),
) -> Result<RenderInfo> {
    Ok(agent_preview_with_source(source, output, recipe, bound, false, None, cancelled)?.info)
}
#[derive(serde::Serialize, serde::Deserialize)]
struct AgentPreview {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    camera_saturation: Option<f32>,
    #[serde(flatten)]
    info: RenderInfo,
    source_width: u32,
    source_height: u32,
}
fn agent_preview_with_source(
    source: &Path,
    output: &Path,
    recipe: &Path,
    bound: u32,
    library: bool,
    gain: Option<f32>,
    cancelled: &(dyn Fn() -> bool + Sync),
) -> Result<AgentPreview> {
    ensure!(!cancelled(), "Preview cancelled");
    if !cfg!(test) || std::env::var_os("AE_TEST_EXECUTABLE").is_some() {
        let mut command = std::process::Command::new(media::worker_executable()?);
        command
            .arg(if library {
                "--develop-library-preview"
            } else {
                "--develop-agent-preview"
            })
            .arg(source)
            .arg(output)
            .arg(recipe)
            .arg(bound.to_string());
        if let Some(gain) = gain { command.arg(gain.to_string()); }
        media::run_worker(command, Some(output), cancelled)
    } else {
        let settings: Settings = serde_json::from_slice(&std::fs::read(recipe)?)?;
        let (rendered, base) = render_source_preview(source, bound, &settings, gain, cancelled)?;
        write_worker_pixels(output, rendered.image, library)?;
        Ok(AgentPreview {
            camera_saturation: base.camera_saturation,
            info: rendered.info,
            source_width: base.source_width,
            source_height: base.source_height,
        })
    }
}

pub(super) fn render_source_preview(
    source: &Path, bound: u32, settings: &Settings, gain: Option<f32>,
    cancelled: &(dyn Fn() -> bool + Sync),
) -> Result<(engine::RenderedImage, BaseInfo)> {
    #[cfg(desktop_rtengine)]
    if bound == 1600 && engine::is_native_raw(source) {
        ensure!(!cancelled(), "Preview cancelled");
        let result = engine::render_raw_display(source, settings, gain)?;
        ensure!(!cancelled(), "Preview cancelled");
        return Ok(result);
    }
    let prepare = engine::timing::start("prepare");
    let base = engine::prepare_with_camera_saturation(source, bound, gain)?;
    drop(prepare);
    let _render = engine::timing::start("develop");
    Ok((engine::render(&base, settings, cancelled)?, base.info))
}

fn write_worker_pixels(path: &Path, image: image::RgbaImage, library: bool) -> Result<()> {
    let rgb = openroom_media::into_preview_rgb(image)?;
    if library {
        std::fs::write(path, rgb.as_raw())?;
    } else {
        rgb.save_with_format(path, image::ImageFormat::from_path(path)?)?;
    }
    Ok(())
}

pub fn run_worker() -> bool {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    let Some(flag) = args.first().and_then(|value| value.to_str()) else {
        return false;
    };
    #[cfg(desktop_rtengine)]
    if matches!(flag, "--rtengine-resident" | "--rtengine-import") {
        if let Err(error) = crate::rtengine_worker::run(flag == "--rtengine-import") {
            eprintln!("{error:#}");
            std::process::exit(1);
        }
        return true;
    }
    #[cfg(ai_denoise)]
    if matches!(flag, "--ai-denoise" | "--ai-denoise-session") {
        let result = (|| -> Result<()> {
            let crop = args.last().is_some_and(|arg| arg == "--crop");
            let positional = &args[..args.len() - usize::from(crop)];
            ensure!((4..=5).contains(&positional.len()), "Invalid denoise arguments");
            let strength = positional.get(4).map(|arg| arg.to_str().context("Invalid denoise strength")?.parse::<u8>().context("Invalid denoise strength")).transpose()?.unwrap_or(100);
            let provider = args[3].to_str().context("Invalid provider")?;
            ensure!(matches!(provider, "auto" | "cpu" | "analytic" | crate::ai_denoise::GPU_PROVIDER), "Invalid provider");
            crate::ai_denoise::run_worker(Path::new(&args[1]), Path::new(&args[2]), provider, crop, strength, flag == "--ai-denoise-session" && !crop)
        })();
        if let Err(error) = result { eprintln!("{error:#}"); std::process::exit(1); }
        return true;
    }
    if ![
        "--develop-base",
        "--develop-export",
        "--develop-agent-preview",
        "--develop-library-preview",
        "--develop-prefetch",
    ]
    .contains(&flag)
    {
        return false;
    }
    let result = (|| -> Result<()> {
        let threads = if cfg!(desktop_rtengine)
            && flag == "--develop-export"
        {
            std::thread::available_parallelism().map_or(4, |n| n.get().min(8))
        } else {
            4
        };
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(threads)
            .build()?;
        pool.install(|| -> Result<()> {
            match flag {
                "--develop-prefetch" => {
                    ensure!((4..=5).contains(&args.len()), "Invalid prefetch arguments");
                    let settings: Settings = serde_json::from_slice(&std::fs::read(&args[3])?)?;
                    let preview = prefetch::render_worker(
                        Path::new(&args[1]),
                        Path::new(&args[2]),
                        &settings,
                        args.get(4).and_then(|arg| arg.to_str()?.parse().ok()),
                    )?;
                    println!("{}", serde_json::to_string(&preview)?);
                }
                "--develop-base" => {
                    ensure!(
                        (3..=4).contains(&args.len()),
                        "Invalid development arguments"
                    );
                    let bound = args
                        .get(3)
                        .map(|value| value.to_str().unwrap_or("").parse::<u32>())
                        .transpose()?
                        .unwrap_or(4096);
                    let base = engine::prepare(Path::new(&args[1]), bound)?;
                    engine::write_base(Path::new(&args[2]), &base)?;
                    println!("{}", serde_json::to_string(&base.info)?);
                }
                "--develop-agent-preview" | "--develop-library-preview" => {
                    ensure!((5..=6).contains(&args.len()), "Invalid preview arguments");
                    let bound: u32 = args[4].to_str().unwrap_or("").parse()?;
                    ensure!([384, 1600].contains(&bound), "Invalid preview size");
                    let settings: Settings = serde_json::from_slice(&std::fs::read(&args[3])?)?;
                    let gain = args.get(5).map(|arg| arg.to_str().unwrap_or("").parse()).transpose()?;
                    let (rendered, base) = render_source_preview(Path::new(&args[1]), bound, &settings, gain, &|| false)?;
                    let _handoff = engine::timing::start("pixel-write");
                    write_worker_pixels(
                        Path::new(&args[2]),
                        rendered.image,
                        flag == "--develop-library-preview",
                    )?;
                    println!(
                        "{}",
                        serde_json::to_string(&AgentPreview {
                            camera_saturation: base.camera_saturation,
                            info: rendered.info,
                            source_width: base.source_width,
                            source_height: base.source_height
                        })?
                    );
                }
                _ => {
                    ensure!((5..=7).contains(&args.len()), "Invalid export arguments");
                    let settings: Settings = serde_json::from_slice(&std::fs::read(&args[3])?)?;
                    settings.validate()?;
                    let options = args
                        .get(5)
                        .map(|value| serde_json::from_str(value.to_str().unwrap_or("")))
                        .transpose()?
                        .unwrap_or_default();
                    let gain = args.get(6).map(|arg| arg.to_str().unwrap_or("").parse()).transpose()?;
                    engine::export_source_with_calibration(
                        Path::new(&args[1]),
                        &settings,
                        Path::new(&args[2]),
                        args[4].to_str().unwrap_or(""),
                        &options,
                        gain,
                    )?;
                    println!("{{\"ok\":true}}");
                }
            }
            Ok(())
        })
    })();
    if let Err(error) = result {
        eprintln!("{error:#}");
        std::process::exit(1);
    }
    true
}

#[cfg(test)]
mod tests {
    include!("develop_benchmark.rs");
    use super::*;
    use std::sync::atomic::AtomicBool;

    #[test]
    fn explicit_library_rotation_updates_active_photo_without_releasing_other_edits() {
        let (_directory, state, id) = fixture();
        let mut catalog = Catalog::open(&state.db).unwrap();
        let source = catalog.source_path(id).unwrap();
        let original = std::fs::read(&source).unwrap();
        state.library.generate(&state, id, &|| false, true).unwrap();
        state.library.updates.active.store(id, Ordering::SeqCst);
        for (revision, turns, dimensions) in [(0, 1, (37, 67)), (1, 0, (67, 37)), (2, 3, (37, 67))]
        {
            let settings = Settings {
                quarter_turns: turns,
                ..Settings::default()
            };
            catalog
                .save_develop_recipe(id, &settings.catalog_recipe().unwrap(), revision)
                .unwrap();
            assert!(!state.library.generate(&state, id, &|| false, true).unwrap());
            assert!(state.library.generate_explicit(&state, id).unwrap());
            let preview = state.library.lookup(&catalog, id, 1600).unwrap().unwrap();
            assert_eq!((preview.render_width, preview.render_height), dimensions);
            assert_eq!(
                catalog.library_preview(id).unwrap().unwrap().stamp,
                catalog.preview_stamp(id).unwrap()
            );
            assert_eq!(
                catalog.preview_update(id).unwrap(),
                Some((revision + 1, false))
            );
            assert!(!catalog.has_pending_preview_updates().unwrap());
        }
        assert_eq!(
            std::fs::read(source).unwrap(),
            original,
            "rotation must not modify the original"
        );
    }

    #[test]
    fn saving_keeps_library_images_until_another_photo_is_selected() {
        let (_directory, state, id) = fixture();
        state.library.generate(&state, id, &|| false, true).unwrap();
        let catalog = Catalog::open(&state.db).unwrap();
        let old = state.library.lookup(&catalog, id, 1600).unwrap().unwrap();
        let old_pixels = std::fs::read(&old.path).unwrap();
        let settings = Settings {
            exposure: 1.,
            ..Settings::default()
        };
        // Saving must finish even while preview generation owns its workspace lock.
        let saved = state
            .library
            .with_work_space(&state, || {
                let (send, receive) = std::sync::mpsc::channel();
                let state = state.clone();
                let settings = settings.clone();
                std::thread::spawn(move || {
                    let result = save_inner(
                        &state,
                        id,
                        settings.clone(),
                        0,
                        vec![EditStep {
                            settings,
                            label: "露光".into(),
                        }],
                        Some(vec![Settings::default()]),
                    );
                    let _ = send.send(result);
                });
                Ok(receive.recv_timeout(std::time::Duration::from_secs(2)))
            })
            .unwrap()
            .expect("autosave waited for the image worker")
            .unwrap();
        assert_eq!(saved, 1);
        assert_eq!(catalog.preview_update(id).unwrap(), Some((1, false)));
        assert_eq!(
            state
                .library
                .lookup(&catalog, id, 1600)
                .unwrap()
                .unwrap()
                .path,
            old.path
        );
        assert_eq!(std::fs::read(&old.path).unwrap(), old_pixels);
        assert!(!state.library.generate(&state, id, &|| false, true).unwrap());
        catalog.release_preview_updates(id + 1).unwrap();
        assert!(state.library.generate(&state, id, &|| true, true).is_err());
        assert_eq!(
            state
                .library
                .lookup(&catalog, id, 1600)
                .unwrap()
                .unwrap()
                .path,
            old.path
        );
        let updated = std::sync::Mutex::new(Vec::new());
        crate::deferred_previews::drain(&state, |id| updated.lock().unwrap().push(id)).unwrap();
        assert_eq!(*updated.lock().unwrap(), vec![id]);
        assert!(catalog.preview_update(id).unwrap().is_none());
        let new = state.library.lookup(&catalog, id, 1600).unwrap().unwrap();
        assert_ne!(std::fs::read(&new.path).unwrap(), old_pixels);
        assert_eq!((new.width, new.height), (67, 37));
        let source = catalog.source_path(id).unwrap();
        let moved = source.with_extension("offline");
        let other_source = source.with_file_name("second.png");
        std::fs::copy(&source, &other_source).unwrap();
        let mut writer = Catalog::open(&state.db).unwrap();
        writer.scan(&AtomicBool::new(false), |_| {}).unwrap();
        let other = writer.page(&Default::default(), 2, None).unwrap().items.into_iter()
            .find(|item| item.id != id).unwrap().id;
        std::fs::rename(&source, &moved).unwrap();
        writer.save_develop_recipe(id, "{\"version\":1,\"exposure\":2}", 1).unwrap();
        writer.save_develop_recipe(other, "{\"version\":1,\"exposure\":2}", 0).unwrap();
        catalog.release_preview_updates(0).unwrap();
        updated.lock().unwrap().clear();
        let warning = crate::deferred_previews::drain(&state, |id| updated.lock().unwrap().push(id)).unwrap_err();
        assert!(warning.to_string().contains("photo.png"));
        crate::deferred_previews::drain(&state, |_| panic!("original is still offline")).unwrap();
        assert_eq!(*updated.lock().unwrap(), vec![other]);
        assert!(catalog.preview_update(other).unwrap().is_none());
        assert_eq!(catalog.preview_update(id).unwrap(), Some((2, true)));
        assert_eq!(
            state
                .library
                .lookup(&catalog, id, 1600)
                .unwrap()
                .unwrap()
                .path,
            new.path
        );
        std::fs::rename(moved, source).unwrap();
        crate::deferred_previews::drain(&state, |_| {}).unwrap();
        assert!(catalog.preview_update(id).unwrap().is_none());
        assert_eq!(catalog.library_preview(id).unwrap().unwrap().stamp, catalog.preview_stamp(id).unwrap());
    }

    #[test]
    fn deferred_preview_recovers_when_local_file_returns_during_the_batch() {
        let (_directory, state, id) = fixture();
        let mut catalog = Catalog::open(&state.db).unwrap();
        let source = catalog.source_path(id).unwrap();
        let moved = source.with_extension("offline");
        std::fs::copy(&source, source.with_file_name("second.png")).unwrap();
        catalog.scan(&AtomicBool::new(false), |_| {}).unwrap();
        let other = catalog.preview_items(None, id).unwrap()[0];
        state.library.generate(&state, id, &|| false, true).unwrap();
        for photo in [id, other] {
            catalog.save_develop_recipe(photo, r#"{"version":1,"exposure":1}"#, 0).unwrap();
        }
        catalog.release_preview_updates(0).unwrap();
        std::fs::rename(&source, &moved).unwrap();
        let updated = std::cell::RefCell::new(Vec::new());
        crate::deferred_previews::drain(&state, |photo| {
            updated.borrow_mut().push(photo);
            if photo == other {
                std::fs::rename(&moved, &source).unwrap();
            }
        }).unwrap();
        assert_eq!(updated.into_inner(), [other, id]);
        assert!(!catalog.has_pending_preview_updates().unwrap());
        assert_eq!(catalog.library_preview(id).unwrap().unwrap().stamp, catalog.preview_stamp(id).unwrap());
    }

    #[test]
    fn deferred_preview_does_not_treat_decode_errors_as_missing_originals() {
        let (_directory, state, id) = fixture();
        let mut catalog = Catalog::open(&state.db).unwrap();
        std::fs::write(catalog.source_path(id).unwrap(), b"invalid png").unwrap();
        catalog.save_develop_recipe(id, r#"{"version":1,"exposure":1}"#, 0).unwrap();
        catalog.release_preview_updates(0).unwrap();
        let failure = crate::deferred_previews::drain(&state, |_| panic!("invalid image")).unwrap_err();
        assert!(!failure.to_string().contains("保存場所とアクセス権"));
        assert_eq!(catalog.preview_update(id).unwrap(), Some((1, true)));
    }

    fn preview_bytes(preview: &DevelopedPreview) -> Vec<u8> {
        if preview.encoded.is_empty() {
            std::fs::read(&preview.path).unwrap()
        } else {
            preview.encoded.clone()
        }
    }

    #[test]
    fn display_bitmap_preserves_colours_and_rejects_transparency() {
        for width in [1, 2, 3, 4, 513] {
            let mut image = image::RgbaImage::from_fn(width, 263, |x, y| {
                image::Rgba([x as u8, y as u8, (x ^ y) as u8, 255])
            });
            let mut bytes = Vec::new();
            assert!(display_bitmap(&image, &mut bytes));
            assert!(image::load_from_memory(&bytes).unwrap().to_rgba8() == image);
            image.get_pixel_mut(width - 1, 262)[3] = 254;
            bytes.clear();
            assert!(!display_bitmap(&image, &mut bytes));
            assert!(bytes.is_empty());
        }
    }

    #[test]
    fn bitmap_delivery_is_opt_in_and_matches_png() {
        assert!(PreviewEncoding::display(false, true) == PreviewEncoding::Legacy);
        assert!(PreviewEncoding::display(true, false) == PreviewEncoding::Png);
        let (_dir, state, id) = fixture();
        let develop = DevelopState::new().unwrap();
        let render = |encoding| tauri::async_runtime::block_on(render_preview(
            &state, &develop, id, Settings::default(), PreviewTarget::Display(1600), encoding,
        )).unwrap();
        let bitmap = render(PreviewEncoding::Bitmap);
        let png = render(PreviewEncoding::Png);
        assert!(bitmap.encoded.starts_with(b"BM"));
        assert_eq!(bitmap.image_bytes, bitmap.encoded.len() as u64);
        assert_eq!(png.info.histogram, bitmap.info.histogram);
        assert!(image::load_from_memory(&bitmap.encoded).unwrap().to_rgba8()
            == image::load_from_memory(&png.encoded).unwrap().to_rgba8());
    }

    #[test]
    fn binary_and_legacy_preview_responses_preserve_the_frame() {
        use tauri::ipc::InvokeResponseBody::{Json, Raw};
        let (_dir, state, id) = fixture();
        let develop = DevelopState::new().unwrap();
        let frame = tauri::async_runtime::block_on(preview_inner(
            &state,
            &develop,
            id,
            Settings::default(),
            1600,
        ))
        .unwrap();
        assert!(!frame.encoded.is_empty());
        let Raw(bytes) = frame.clone().response(true).unwrap() else {
            panic!("expected PNG packet")
        };
        let end = bytes.len() - 4;
        let length = u32::from_le_bytes(bytes[end..].try_into().unwrap()) as usize;
        let (png, metadata) = bytes[..end].split_at(end - length);
        assert_eq!(png, frame.encoded);
        assert_eq!(metadata, serde_json::to_vec(&frame).unwrap());
        let metadata: serde_json::Value = serde_json::from_slice(metadata).unwrap();
        let Json(json) = frame.response(false).unwrap() else {
            panic!("expected JSON")
        };
        let mut legacy: serde_json::Value = serde_json::from_str(&json).unwrap();
        let data = legacy
            .as_object_mut()
            .unwrap()
            .remove("inline_image")
            .unwrap();
        let base64 = data
            .as_str()
            .unwrap()
            .strip_prefix("data:image/png;base64,")
            .unwrap();
        assert_eq!(
            base64::engine::general_purpose::STANDARD
                .decode(base64)
                .unwrap(),
            png
        );
        assert_eq!(legacy, metadata);
    }

    pub(super) fn fixture() -> (tempfile::TempDir, Arc<AppState>, i64) {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().join("photos");
        let cache = directory.path().join("cache");
        std::fs::create_dir(&root).unwrap();
        std::fs::create_dir(&cache).unwrap();
        image::RgbaImage::from_pixel(67, 37, image::Rgba([80, 120, 160, 255]))
            .save(root.join("photo.png"))
            .unwrap();
        let db = directory.path().join("catalog.db");
        let mut catalog = Catalog::open(&db).unwrap();
        catalog.add_root(&root).unwrap();
        catalog.scan(&AtomicBool::new(false), |_| {}).unwrap();
        let id = catalog.page(&Default::default(), 1, None).unwrap().items[0].id;
        let state = Arc::new(AppState {
            library: Arc::new(crate::library_previews::Store::new(&db).unwrap()),
            db,
            renderer: media::Renderer::new(&cache).unwrap(),
            cache,
            scanning: Arc::new(AtomicBool::new(false)),
            cancel: Arc::new(AtomicBool::new(false)),
            thumbs: Arc::new(tokio::sync::Semaphore::new(1)),
            previews: Arc::new(tokio::sync::Semaphore::new(1)),
            preview_version: Arc::new(AtomicUsize::new(0)),
            catalogs: Default::default(),
            metadata_jobs: Arc::new(tokio::sync::Semaphore::new(1)),
            metadata_version: Arc::new(AtomicUsize::new(0)),
        });
        let request = request(&state, id, &Settings::default(), 1600).unwrap();
        let base = engine::prepare(&request.source, 4096).unwrap();
        engine::write_base(&request.base, &base).unwrap();
        std::fs::write(&request.base_info, serde_json::to_vec(&base.info).unwrap()).unwrap();
        (directory, state, id)
    }

    #[test]
    fn library_original_uses_saved_crop_and_full_pixels_without_warming_develop() -> Result<()> {
        let (dir, state, id) = fixture();
        let source = dir.path().join("photos/photo.png");
        image::RgbaImage::from_pixel(2400, 480, image::Rgba([80, 120, 160, 255])).save(&source)?;
        let settings = Settings { exposure: 0.5, crop: [0.125, 0., 0.75, 1.], ..Default::default() };
        let mut catalog = Catalog::open(&state.db)?;
        catalog.save_develop_recipe(id, &settings.catalog_recipe()?, 0)?;
        let request = request(&state, id, &settings, 0)?;
        let base = engine::prepare(&source, 0)?;
        engine::write_base(&request.base, &base)?;
        std::fs::write(&request.base_info, serde_json::to_vec(&base.info)?)?;

        let develop = DevelopState::new()?;
        let read = || tauri::async_runtime::block_on(library_original(&state, &develop, id, Some(0)));
        let frame = read().unwrap();
        assert_eq!((frame.width, frame.height), (2400, 480));
        assert_eq!((frame.render_width, frame.render_height), (1800, 480));
        assert_eq!(image::image_dimensions(&frame.path)?, (1800, 480));
        assert_eq!(Path::new(&frame.path), request.image);
        assert_eq!(read().unwrap().path, frame.path);
        assert!(develop.resident.lock().unwrap().is_none());
        assert_eq!(develop.generation.load(Ordering::SeqCst), 0);
        state.preview_version.fetch_add(1, Ordering::SeqCst);
        assert!(read().is_err(), "a stale view must not get even a cached frame");
        Ok(())
    }

    #[test]
    fn repeated_preview_requests_revalidate_replaced_and_missing_originals() -> Result<()> {
        let (_root, state, id) = fixture();
        let make_request = || request(&state, id, &Settings::default(), 1600);
        let first = make_request()?;
        let modified = std::fs::metadata(&first.source)?.modified()?;
        assert_eq!(first.image, make_request()?.image);
        let moved = first.source.with_extension("old");
        std::fs::rename(&first.source, &moved)?;
        assert!(make_request().is_err());
        std::fs::copy(&moved, &first.source)?;
        std::fs::File::options().write(true).open(&first.source)?.set_modified(modified)?;
        if crate::library_previews::file_id(&first.source).is_some() {
            assert_ne!(first.image, make_request()?.image);
        }
        Ok(())
    }

    #[test]
    fn library_reuses_only_complete_develop_pixels_for_the_current_recipe() {
        let (_dir, state, id) = fixture();
        let settings = Settings { exposure: 0.5, ..Default::default() };
        let key = |recipe: &Settings| request(&state, id, recipe, 1600).unwrap();
        let original = key(&settings);
        let develop = DevelopState::new().unwrap();
        let frame = tauri::async_runtime::block_on(preview_inner(&state, &develop, id, settings.clone(), 1600)).unwrap();
        let bytes = preview_bytes(&frame);
        let expected = image::load_from_memory(&bytes).unwrap().into_rgb8();
        assert!(!frame.encoded.is_empty());
        let reference = Settings { film_base: Some([255; 3]), ..Default::default() };
        let generation = develop.generation.load(Ordering::SeqCst);
        let sample = tauri::async_runtime::block_on(render_preview(&state, &develop, id, reference, PreviewTarget::RecipePreview(1600), PreviewEncoding::Png)).unwrap();
        let rgb = image::load_from_memory(&preview_bytes(&sample)).unwrap().into_rgb8();
        assert_eq!(rgb.get_pixel(10, 10).0, [80, 120, 160]);
        assert_eq!(develop.generation.load(Ordering::SeqCst), generation);
        assert_eq!(state.library.last_develop.lock().unwrap().as_ref().unwrap().key, original.image);
        assert_eq!(library_pixels(&state, &original, &settings, &|| false).unwrap().0, expected);
        assert!(state.library.last_develop.lock().unwrap().is_none());
        // The renderer can deliver the foreground frame inline; exercise its on-disk form.
        std::fs::write(&original.image, &bytes).unwrap();
        std::fs::write(&original.metadata, serde_json::to_vec(&frame).unwrap()).unwrap();
        assert_eq!(cached_library_pixels(&original).unwrap().0, expected);
        assert_eq!(library_pixels(&state, &original, &settings, &|| false).unwrap().0, expected);
        assert!(cached_library_pixels(&key(&Settings::default())).is_none());
        let mut damaged = bytes;
        let data = damaged.windows(4).position(|kind| kind == b"IDAT").unwrap() + 4;
        damaged[data] ^= 0xff;
        std::fs::write(&original.image, damaged).unwrap();
        assert!(cached_library_pixels(&original).is_none());
        assert_eq!(library_pixels(&state, &original, &settings, &|| false).unwrap().0, expected);
    }

    fn import_preview_photo(state: &AppState) -> (Catalog, PathBuf, i64) {
        let original = PathBuf::from(std::env::var_os("AE_PREVIEW_PHOTO").unwrap());
        let source = state
            .db
            .parent()
            .unwrap()
            .join("photos")
            .join(original.file_name().unwrap());
        std::fs::copy(&original, &source).unwrap();
        let mut catalog = Catalog::open(&state.db).unwrap();
        catalog.scan(&AtomicBool::new(false), |_| {}).unwrap();
        let id = catalog
            .page(
                &openroom_catalog::Query {
                    text: original.file_name().unwrap().to_string_lossy().into_owned(),
                    ..Default::default()
                },
                1,
                None,
            )
            .unwrap()
            .items[0]
            .id;
        (catalog, source, id)
    }

    #[test]
    #[ignore = "requires AE_PREVIEW_PHOTO and packaged AE_TEST_EXECUTABLE"]
    fn library_tiles_match_saved_full_resolution_edits() -> Result<()> {
        let (_directory, state, _) = fixture();
        let (mut catalog, _, id) = import_preview_photo(&state);
        state.library.generate_explicit(&state, id)?;
        let fit = state.library.lookup(&catalog, id, 1600)?.unwrap();
        let size = [fit.width as u32, fit.height as u32];
        let settings = Settings {
            exposure: 0.45, raw_temperature: Some(5050.), quarter_turns: 1, flip_h: true,
            crop: [0.12331, 0.17411, 0.6, 0.55], crop_from_end: [true, true], ..Default::default()
        };
        catalog.save_develop_recipe(id, &settings.catalog_recipe()?, 0)?;
        let request = catalog_request(&state, &catalog, id, &settings, 0)?;
        let develop = DevelopState::new()?;
        let [_, _, w, h] = settings.native_crop(size[0], size[1]);
        let tile = |rect, idle| tauri::async_runtime::block_on(library_tile(&state, &develop, id, size, rect, idle));
        assert!(tile([0,0,320,240], true).is_err(), "never prefetch an unselected photo");
        state.library.updates.active.store(id, Ordering::SeqCst);
        assert!(tile([u32::MAX,0,320,240], false).is_err());
        assert!(tile([0,0,u32::MAX,u32::MAX], false).is_err());
        let mut tiles = Vec::new();
        for (i, rect) in [[0,0,511,373], [128,9,511,373], [w-377,h-327,380,330]].into_iter().enumerate() {
            let frame = tile(rect, i == 0).unwrap();
            assert_eq!(frame.crop_size, Some([w,h]));
            assert!(frame.path.is_empty());
            tiles.push((frame.region.unwrap(), image::load_from_memory(&frame.encoded)?.into_rgba8()));
        }
        assert!(!request.image.exists() && !request.base.exists());
        assert_eq!(develop.generation.load(Ordering::SeqCst), 0);
        let full = tauri::async_runtime::block_on(library_original(&state, &develop, id, None)).unwrap();
        let original = image::open(full.path)?.into_rgba8();
        assert_eq!(original.dimensions(), (w,h));
        for ([x,y,w,h], pixels) in tiles {
            assert!(image::imageops::crop_imm(&original, x,y,w,h).to_image() == pixels, "tile at {x},{y}");
        }
        Ok(())
    }

    #[test]
    #[ignore = "requires AE_PREVIEW_PHOTO and packaged AE_TEST_EXECUTABLE"]
    fn library_original_loads_full_photo_on_demand() {
        let (_directory, state, _) = fixture();
        let (catalog, _, id) = import_preview_photo(&state);
        let request = catalog_request(&state, &catalog, id, &Settings::default(), 0).unwrap();
        state.library.generate_explicit(&state, id).unwrap();
        let fit = state.library.lookup(&catalog, id, 1600).unwrap().unwrap();
        assert!(fit.render_width.max(fit.render_height) <= 1600);
        assert!(!request.image.exists());
        let develop = DevelopState::new().unwrap();
        let original = tauri::async_runtime::block_on(library_original(&state, &develop, id, None)).unwrap();
        let (w, h) = image::image_dimensions(&original.path).unwrap();
        assert_eq!((w as usize, h as usize), (original.render_width, original.render_height));
        assert!(w.max(h) > 1600);
        assert!(!request.base.exists() && develop.resident.lock().unwrap().is_none());
        assert_eq!(state.library.lookup(&catalog, id, 1600).unwrap().unwrap().path, fit.path);
        assert_eq!(catalog.develop_recipe(id).unwrap(), (None, 0));
        eprintln!("library fit {}x{} -> original {w}x{h}", fit.render_width, fit.render_height);
    }

    #[test]
    #[ignore = "requires AE_PREVIEW_PHOTO and packaged AE_TEST_EXECUTABLE"]
    fn raw_library_pixels_match_editor() {
        let (_directory, state, _) = fixture();
        let (catalog, source, id) = import_preview_photo(&state);
        let settings = Settings::default();
        let request = catalog_request(&state, &catalog, id, &settings, 1600).unwrap();
        let (library, _, gain) = library_pixels(&state, &request, &settings, &|| false).unwrap();
        state.library.generate_explicit(&state, id).unwrap();
        let matched = crate::library_previews::CameraMatch::lookup(&state.db, id, &source).unwrap();
        assert_eq!(matched.gain, gain);
        let editor = tauri::async_runtime::block_on(preview_inner(
            &state,
            &DevelopState::new().unwrap(),
            id,
            settings,
            1600,
        ))
        .unwrap();
        let editor = image::load_from_memory(&preview_bytes(&editor))
            .unwrap()
            .into_rgb8();
        assert_eq!(library.dimensions(), editor.dimensions());
        let error: u64 = library
            .as_raw()
            .iter()
            .zip(editor.as_raw())
            .map(|(a, b)| a.abs_diff(*b) as u64)
            .sum();
        assert_eq!(
            error, 0,
            "Library and editor must use identical developed pixels before AVIF encoding"
        );
        #[cfg(desktop_rtengine)]
        {
            let settings = Settings { exposure: 0.5, ..Default::default() };
            let develop = DevelopState::new().unwrap();
            // A recipe thumbnail has its own fast demosaic. The live slider instead
            // downsamples the already corrected 1600px projection when it is resident.
            let frame = tauri::async_runtime::block_on(render_preview(
                &state, &develop, id, settings.clone(), PreviewTarget::RecipePreview(384), PreviewEncoding::Png,
            )).unwrap();
            let base = engine::prepare_with_camera_saturation(&source, 384, gain).unwrap();
            let expected = engine::render(&base, &settings, &|| false).unwrap();
            assert_eq!(image::load_from_memory(&preview_bytes(&frame)).unwrap().to_rgba8(), expected.image);
            assert_eq!(frame.info.histogram, expected.info.histogram);
            if uses_raw_worker(&source) {
                let draft = tauri::async_runtime::block_on(preview_inner(
                    &state, &develop, id, settings.clone(), 384,
                )).unwrap();
                let mut stage = None;
                engine::RawPreviewStage::render(&mut stage, &source, 1600, &Settings::default(), gain).unwrap();
                let (expected, _) = engine::RawPreviewStage::render_view(
                    &mut stage, &source, 384, &settings, gain, None, true,
                ).unwrap();
                assert!(image::load_from_memory(&preview_bytes(&draft)).unwrap().to_rgba8() == expected.image);
                assert_eq!(draft.info.histogram, expected.info.histogram);
                let fit = |binary| tauri::async_runtime::block_on(render_preview(
                    &state, &develop, id, settings.clone(), PreviewTarget::Display(1920), PreviewEncoding::display(binary, true),
                )).unwrap();
                let inline = fit(true);
                assert!(inline.path.is_empty() && !inline.encoded.is_empty());
                let stored = fit(false);
                assert!(!stored.path.is_empty());
                assert_eq!(inline.info.histogram, stored.info.histogram);
                assert!(image::load_from_memory(&inline.encoded).unwrap().to_rgba8()
                    == image::open(&stored.path).unwrap().to_rgba8());
            }
        }
        assert_eq!(catalog.develop_recipe(id).unwrap(), (None, 0));
        if gain.is_some() {
            let dest = state.db.with_extension("export.png");
            let started = AtomicBool::new(false);
            let changed = || {
                if started.swap(true, Ordering::SeqCst) {
                    std::fs::rename(&source, source.with_extension("offline")).unwrap();
                }
                false
            };
            let error = crate::batch_export::export_to(
                (&state.db, id), &source, &Settings::default(), "png",
                &engine::ExportOptions { long_edge: 100, ..Default::default() }, &dest, &changed,
            ).unwrap_err();
            assert!(error.to_string().contains("原本が変更"));
            assert!(!dest.exists());
        }
    }

    #[test]
    #[ignore = "requires AE_PREVIEW_PHOTO; measures the complete desktop preview path"]
    fn slider_preview_latency() {
        let (_directory, state, _) = fixture();
        let source = PathBuf::from(std::env::var("AE_PREVIEW_PHOTO").unwrap());
        let mut catalog = Catalog::open(&state.db).unwrap();
        catalog.add_root(source.parent().unwrap()).unwrap();
        catalog.scan(&AtomicBool::new(false), |_| {}).unwrap();
        let id = catalog
            .page(
                &openroom_catalog::Query {
                    text: source.file_name().unwrap().to_string_lossy().into_owned(),
                    ..Default::default()
                },
                1,
                None,
            )
            .unwrap()
            .items[0]
            .id;
        assert_eq!(catalog.source_path(id).unwrap(), source);
        let develop = DevelopState::new().unwrap();
        let mut measurements = Vec::new();
        for bound in [1600, 0, 384] {
            let request = request(&state, id, &Settings::default(), bound)
            .unwrap();
            if bound != 384 {
                let base = engine::prepare(&source, bound).unwrap();
                engine::write_base(&request.base, &base).unwrap();
                std::fs::write(&request.base_info, serde_json::to_vec(&base.info).unwrap())
                    .unwrap();
            }
            tauri::async_runtime::block_on(preview_inner(
                &state,
                &develop,
                id,
                Settings::default(),
                bound,
            ))
            .unwrap();
            let mut elapsed = Vec::new();
            let mut render_times = Vec::new();
            for index in 0..20 {
                let settings = Settings {
                    exposure: index as f32 * 0.05,
                    contrast: 12.,
                    temperature: 20.,
                    ..Default::default()
                };
                let started = std::time::Instant::now();
                let preview = tauri::async_runtime::block_on(preview_inner(
                    &state, &develop, id, settings, bound,
                ))
                .unwrap();
                elapsed.push(started.elapsed().as_secs_f64() * 1000.);
                render_times.push(preview.info.elapsed_ms);
            }
            elapsed.sort_by(f64::total_cmp);
            render_times.sort_by(f64::total_cmp);
            measurements.push(serde_json::json!({"bound":bound, "median_ms":elapsed[10], "p95_ms":elapsed[18], "render_median_ms":render_times[10]}));
        }
        let report = serde_json::to_string_pretty(&measurements).unwrap();
        println!("{report}");
        if let Some(path) = std::env::var_os("AE_LATENCY_REPORT") {
            std::fs::write(path, report).unwrap();
        }
    }

    #[test]
    #[ignore = "real PNG render soak and concurrent cancellation under cache pressure"]
    fn development_soak_keeps_cache_bounded_and_recovers_after_cancellation_and_restart() {
        let (_directory, state, id) = fixture();
        let source = Catalog::open(&state.db).unwrap().source_path(id).unwrap();
        let full = std::env::var_os("AE_STRESS_FULL").is_some();
        let (width, height, renders, reserved_bytes) = if full {
            (1536, 1024, 320, 0)
        } else {
            (512, 256, 200, 1_100_000_000)
        };
        image::RgbaImage::from_fn(width, height, |x, y| {
            let value =
                (x.wrapping_mul(374761393) ^ y.wrapping_mul(668265263)).wrapping_mul(1274126177);
            image::Rgba([value as u8, (value >> 8) as u8, (value >> 16) as u8, 255])
        })
        .save(&source)
        .unwrap();
        let original = std::fs::read(&source).unwrap();
        let mut photo_ids = vec![id];
        if full {
            for index in 1..4 {
                std::fs::copy(&source, source.with_file_name(format!("soak-{index}.png"))).unwrap();
            }
            let mut catalog = Catalog::open(&state.db).unwrap();
            catalog.scan(&AtomicBool::new(false), |_| {}).unwrap();
            photo_ids = catalog
                .page(&Default::default(), 10, None)
                .unwrap()
                .items
                .into_iter()
                .map(|photo| photo.id)
                .collect();
        }
        let minimum_seconds = std::env::var("AE_STRESS_SECONDS")
            .map(|value| value.parse::<u64>().unwrap())
            .unwrap_or(0);
        let request = request(&state, id, &Settings::default(), 1600).unwrap();
        let base = engine::prepare(&source, 1600).unwrap();
        engine::write_base(&request.base, &base).unwrap();
        std::fs::write(&request.base_info, serde_json::to_vec(&base.info).unwrap()).unwrap();
        // The quick mode reserves space sparsely; full mode fills the cache with real PNGs.
        let reserved = state.cache.join("renderer-reserved-test-space");
        std::fs::File::create(&reserved)
            .unwrap()
            .set_len(reserved_bytes)
            .unwrap();
        let develop = Arc::new(DevelopState::new().unwrap());
        let start = std::time::Instant::now();
        let mut peak = 0;
        let mut index = 0;
        let mut library_updates = 0;
        while index < renders || start.elapsed().as_secs() < minimum_seconds {
            let photo_id = photo_ids[(index / 25) % photo_ids.len()];
            let settings = Settings {
                contrast: (index % 100_000) as f32 / 100_000. * 80. - 40.,
                ..Default::default()
            };
            let preview = tauri::async_runtime::block_on(preview_inner(
                &state, &develop, photo_id, settings, 1600,
            ))
            .unwrap();
            assert_eq!(
                image::load_from_memory(&preview_bytes(&preview))
                    .unwrap()
                    .into_rgba8()
                    .dimensions(),
                (width, height)
            );
            if full && index % 25 == 24 {
                let catalog = Catalog::open(&state.db).unwrap();
                if let Some(preview) = state.library.lookup(&catalog, photo_id, 1600).unwrap() {
                    std::fs::remove_file(preview.path).unwrap();
                }
                assert!(
                    state
                        .library
                        .generate(&state, photo_id, &|| false, true)
                        .unwrap()
                );
                library_updates += 1;
            }
            let bytes = std::fs::read_dir(&state.cache)
                .unwrap()
                .map(|entry| entry.unwrap().metadata().unwrap().len())
                .sum::<u64>();
            peak = peak.max(bytes);
            let outputs = std::fs::read_dir(&state.cache)
                .unwrap()
                .filter_map(Result::ok)
                .filter(|entry| {
                    entry.file_name().to_string_lossy().starts_with("develop-")
                        && entry.path().extension().is_some_and(|ext| ext == "png")
                })
                .count();
            assert!(outputs <= 2, "unused render outputs grew to {outputs}");
            index += 1;
            if index % 100 == 0 {
                println!(
                    "soak: {index} renders, {:.1}s, {bytes} working bytes",
                    start.elapsed().as_secs_f64()
                );
            }
        }
        let renders = index;
        let mut jobs = Vec::new();
        for index in 0..20 {
            let (copy_state, copy_develop) = (state.clone(), develop.clone());
            jobs.push(tauri::async_runtime::spawn(async move {
                preview_inner(
                    &copy_state,
                    &copy_develop,
                    id,
                    Settings {
                        exposure: index as f32 / 20.,
                        ..Default::default()
                    },
                    1600,
                )
                .await
            }));
        }
        tauri::async_runtime::block_on(async {
            for job in jobs {
                let _ = job.await.unwrap();
            }
        });
        let final_preview = tauri::async_runtime::block_on(preview_inner(
            &state,
            &develop,
            id,
            Settings::default(),
            1600,
        ))
        .unwrap();
        let expected = preview_bytes(&final_preview);
        let restarted = DevelopState::new().unwrap();
        let mut reopened = (*state).clone();
        reopened.library = Arc::new(crate::library_previews::Store::new(&state.db).unwrap());
        let again = tauri::async_runtime::block_on(preview_inner(
            &reopened,
            &restarted,
            id,
            Settings::default(),
            1600,
        ))
        .unwrap();
        assert_eq!(expected, preview_bytes(&again));
        for photo_id in &photo_ids {
            let catalog = Catalog::open(&state.db).unwrap();
            assert_eq!(
                original,
                std::fs::read(catalog.source_path(*photo_id).unwrap()).unwrap()
            );
            assert_eq!(catalog.develop_recipe(*photo_id).unwrap().1, 0);
        }
        assert_eq!(
            Catalog::open(&state.db)
                .unwrap()
                .develop_recipe(id)
                .unwrap()
                .1,
            0
        );
        let files = std::fs::read_dir(&state.cache)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .collect::<Vec<_>>();
        assert!(
            files
                .iter()
                .all(|path| path.extension().is_none_or(|extension| extension != "tmp"))
        );
        let rendered = files
            .iter()
            .filter(|path| {
                path.file_name()
                    .unwrap()
                    .to_string_lossy()
                    .starts_with("develop-")
                    && path.extension().is_some_and(|extension| extension == "png")
            })
            .count();
        assert!(rendered < renders, "old outputs were never evicted");
        let report = serde_json::json!({"renders":renders,"photos":photo_ids.len(),"library_updates":library_updates,"dimensions":[width,height],"reserved_sparse_bytes":reserved_bytes,"concurrent_requests":20,"seconds":start.elapsed().as_secs_f64(),"peak_working_bytes":peak,"retained_pngs":rendered,"original_unchanged":true,"recipe_unchanged":true,"restart_pixels_identical":true,"temporary_files":0});
        println!("{report}");
        if let Some(path) = std::env::var_os("AE_STRESS_REPORT") {
            std::fs::write(path, serde_json::to_vec_pretty(&report).unwrap()).unwrap();
        }
    }

    #[test]
    fn truncated_render_cache_is_rebuilt_without_changing_saved_settings() {
        let (_directory, state, id) = fixture();
        let request = request(&state, id, &Settings::default(), 4096)
        .unwrap();
        let base = engine::prepare(&request.source, 4096).unwrap();
        engine::write_base(&request.base, &base).unwrap();
        std::fs::write(&request.base_info, serde_json::to_vec(&base.info).unwrap()).unwrap();
        let develop = DevelopState::new().unwrap();
        let first = tauri::async_runtime::block_on(preview_inner(
            &state,
            &develop,
            id,
            Settings::default(),
            4096,
        ))
        .unwrap();
        let expected = std::fs::read(&first.path).unwrap();
        std::fs::write(&first.path, b"broken PNG").unwrap();
        let rebuilt = tauri::async_runtime::block_on(preview_inner(
            &state,
            &develop,
            id,
            Settings::default(),
            4096,
        ))
        .unwrap();
        assert_eq!(rebuilt.path, first.path);
        assert_eq!(std::fs::read(rebuilt.path).unwrap(), expected);
        assert_eq!(
            Catalog::open(&state.db)
                .unwrap()
                .develop_recipe(id)
                .unwrap()
                .1,
            0
        );
    }

    #[test]
    fn full_size_edits_reuse_a_recent_base_above_the_old_workspace_limit() {
        let (_directory, state, id) = fixture();
        let source = Catalog::open(&state.db).unwrap().source_path(id).unwrap();
        let original = std::fs::read(&source).unwrap();
        let request = request(&state, id, &Settings::default(), 0)
        .unwrap();
        let base = engine::prepare(&source, 0).unwrap();
        engine::write_base(&request.base, &base).unwrap();
        std::fs::write(&request.base_info, serde_json::to_vec(&base.info).unwrap()).unwrap();
        // Match the disk footprint of an 18 MP original without allocating that image in the test.
        std::fs::OpenOptions::new()
            .write(true)
            .open(&request.base)
            .unwrap()
            .set_len(286_000_000)
            .unwrap();
        let develop = DevelopState::new().unwrap();
        let mut previous = None;
        for exposure in [0., 0.5, 1.] {
            let result = tauri::async_runtime::block_on(preview_inner(
                &state,
                &develop,
                id,
                Settings {
                    exposure,
                    ..Default::default()
                },
                0,
            ))
            .unwrap();
            let pixels = image::open(&result.path).unwrap().into_rgba8();
            assert_eq!(pixels.dimensions(), (67, 37));
            assert_ne!(previous.as_ref(), Some(pixels.as_raw()));
            previous = Some(pixels.into_raw());
            assert!(request.base.exists());
        }
        let occupied = state.cache.join("recent-other-preview.png");
        std::fs::File::create(&occupied)
            .unwrap()
            .set_len(999_500_000)
            .unwrap();
        let result = tauri::async_runtime::block_on(preview_inner(
            &state,
            &develop,
            id,
            Settings {
                exposure: 2.,
                ..Default::default()
            },
            0,
        ))
        .expect("working files over 1 GB must not block development");
        assert_eq!(image::image_dimensions(&result.path).unwrap(), (67, 37));
        assert!(request.base.exists());
        assert_eq!(original, std::fs::read(&source).unwrap());
        assert_eq!(
            Catalog::open(&state.db)
                .unwrap()
                .develop_recipe(id)
                .unwrap()
                .1,
            0
        );
    }

    #[test]
    fn idle_viewports_only_run_for_the_active_editor_and_yield_to_visible_work() {
        let (_directory, state, id) = fixture();
        let updates = &state.library.updates;
        updates.active.store(id, Ordering::SeqCst);
        let settings = Settings::default();
        let target = |rect, idle| PreviewTarget::display(&state, id, &settings, 0, rect, idle);
        let strip = Some([1500, 180, 386, 1922]);
        assert!(target(strip, true).is_err());
        updates.editor.store(id, Ordering::SeqCst);
        assert!(matches!(target(strip, true), Ok(PreviewTarget::WarmViewport(_))));
        assert!(target(None, true).is_err());
        assert!(target(Some([0, 0, 4000, 2001]), true).is_err());
        let _guard = updates.foreground();
        assert!(target(strip, true).is_err());
        assert!(matches!(target(strip, false), Ok(PreviewTarget::Viewport(0, _))));
    }

    #[test]
    fn warmup_only_uses_an_existing_base_for_the_selected_photo() {
        let (_directory, state, id) = fixture();
        let develop = DevelopState::new().unwrap();
        state.library.updates.active.store(id, Ordering::SeqCst);
        let warm = |id| tauri::async_runtime::block_on(warm_draft(&state, &develop, id, Settings::default())).unwrap();
        warm(id + 1); // A late command for a previous selection must not even open its source.
        warm(id);
        assert!(develop.resident.lock().unwrap().is_none());
        let large = request(&state, id, &Settings::default(), 1600).unwrap();
        let full = load_base(&large, 1600, &develop.resident, true, &|| false).unwrap();
        warm(id);
        let resident = develop.resident.lock().unwrap();
        let entry = resident.as_ref().unwrap();
        assert!(Arc::ptr_eq(&full, &entry.image) && entry.interactive.is_some());
    }

    #[test]
    fn interactive_base_is_reused_without_evicting_the_full_preview() {
        let (_directory, state, id) = fixture();
        let make_request = |bound| {
            request(&state, id, &Settings::default(), bound)
            .unwrap()
        };
        let full_request = make_request(1600);
        let draft_request = make_request(384);
        let resident = Mutex::new(None);
        let full = load_base(&full_request, 1600, &resident, true, &|| false).unwrap();
        let draft = load_base(&draft_request, 384, &resident, true, &|| false).unwrap();
        assert!(Arc::ptr_eq(&full, &draft), "a small source needs no second pixel buffer");
        assert!(draft.info.width.max(draft.info.height) <= 384);
        assert!(
            !draft_request.base.exists(),
            "the draft must reuse the decoded original"
        );
        let again = load_base(&draft_request, 384, &resident, true, &|| false).unwrap();
        assert!(Arc::ptr_eq(&draft, &again));
        assert!(Arc::ptr_eq(
            &full,
            &load_base(&full_request, 1600, &resident, true, &|| false).unwrap()
        ));
        let mut changed_source = draft_request;
        changed_source.source_key = PathBuf::from("different-original");
        assert!(load_base(&changed_source, 384, &resident, true, &|| true).is_err());
    }

    #[test]
    fn interactive_frames_are_lossless_and_do_not_wait_for_disk_cache() {
        let (_directory, state, id) = fixture();
        let develop = Arc::new(DevelopState::new().unwrap());
        let request = request(&state, id, &Settings::default(), 1600).unwrap();
        load_base(&request, 1600, &develop.resident, true, &|| false).unwrap();
        let files = || {
            let mut entries: Vec<_> = std::fs::read_dir(&state.cache)
                .unwrap()
                .map(|entry| {
                    let entry = entry.unwrap();
                    (entry.path(), entry.metadata().unwrap().len())
                })
                .collect();
            entries.sort();
            entries
        };
        let before = files();
        let _busy_full_render =
            tauri::async_runtime::block_on(develop.jobs.clone().acquire_owned()).unwrap();
        let (locked_send, locked_receive) = std::sync::mpsc::channel();
        let (release_send, release_receive) = std::sync::mpsc::channel();
        let copy = state.clone();
        let writer = std::thread::spawn(move || {
            copy.library
                .with_work_space(&copy, || {
                    locked_send.send(()).unwrap();
                    release_receive.recv().unwrap();
                    Ok(())
                })
                .unwrap()
        });
        locked_receive.recv().unwrap();
        let (send, receive) = std::sync::mpsc::channel();
        let copy = state.clone();
        let copied_develop = develop.clone();
        let renderer = std::thread::spawn(move || {
            for index in 0..24 {
                let result = (|| -> Result<()> {
                    let bound = if index % 2 == 0 { 1600 } else { 384 };
                    let settings = Settings {
                        exposure: index as f32 * 0.05,
                        ..Default::default()
                    };
                    let frame = tauri::async_runtime::block_on(preview_inner(
                        &copy,
                        &copied_develop,
                        id,
                        settings.clone(),
                        bound,
                    ))
                    .map_err(anyhow::Error::msg)?;
                    let pixels = image::load_from_memory(&frame.encoded)?.into_rgba8();
                    let resident = copied_develop.resident.lock().unwrap();
                    let resident = resident.as_ref().unwrap();
                    let base = if bound == 384 {
                        resident.interactive.as_ref().unwrap()
                    } else {
                        &resident.image
                    };
                    assert_eq!(pixels, engine::render(base, &settings, &|| false)?.image);
                    Ok(())
                })();
                let failed = result.is_err();
                if send.send(result).is_err() || failed { break; }
            }
        });
        // Detect a blocked frame while the writer owns the lock. Reference rendering and
        // decoding all 24 frames also takes CPU time on a busy test runner.
        let result = (0..24).try_for_each(|_| {
            receive.recv_timeout(std::time::Duration::from_secs(5))
                .context("interactive frame waited for the disk cache lock")?
        });
        drop(receive);
        release_send.send(()).unwrap();
        writer.join().unwrap();
        renderer.join().unwrap();
        result.unwrap();
        assert_eq!(files(), before, "drag frames must not grow the disk cache");
        std::fs::remove_file(&request.source).unwrap();
        assert!(
            tauri::async_runtime::block_on(preview_inner(
                &state,
                &develop,
                id,
                Settings::default(),
                384
            ))
            .is_err()
        );
    }

    #[test]
    fn background_thumbnail_keeps_foreground_resident_and_corrupt_base_is_a_miss() {
        let (_directory, state, id) = fixture();
        let request = request(&state, id, &Settings::default(), 1600).unwrap();
        let resident = Mutex::new(None);
        let foreground = load_base(&request, 1600, &resident, true, &|| false).unwrap();
        load_base(&request, 384, &resident, false, &|| false).unwrap();
        std::fs::write(&request.base, b"interrupted cache write").unwrap();
        assert!(read_cached_base(&request).is_none());
        let hit = load_base(&request, 1600, &resident, true, &|| false).unwrap();
        assert!(Arc::ptr_eq(&foreground, &hit));
    }

    #[test]
    fn foreground_preview_does_not_wait_for_thumbnail_slot() {
        let (_directory, state, id) = fixture();
        let develop = DevelopState::new().unwrap();
        // A closed thumbnail queue makes any dependency on its permit fail immediately.
        state.thumbs.close();
        tauri::async_runtime::block_on(preview_inner(&state, &develop, id, Settings::default(), 1600))
            .expect("foreground preview must render independently of thumbnail permits");
    }

    #[test]
    fn warm_development_preview_bypasses_busy_jobs_and_revalidates_source() {
        let (_directory, state, id) = fixture();
        let develop = Arc::new(DevelopState::new().unwrap());
        let first = tauri::async_runtime::block_on(preview_inner(
            &state,
            &develop,
            id,
            Settings::default(),
            1600,
        ))
        .unwrap();
        let cold = DevelopState::new().unwrap();
        tauri::async_runtime::block_on(preview_inner(&state, &cold, id, Settings::default(), 1600))
            .unwrap();
        let resident = cold.resident.lock().unwrap();
        assert_eq!(resident.as_ref().unwrap().bound, 1600);
        assert!(
            resident.as_ref().unwrap().interactive.is_none(),
            "display-size editing must not preallocate a draft"
        );
        drop(resident);
        let permit = tauri::async_runtime::block_on(develop.jobs.clone().acquire_owned()).unwrap();
        let (send, receive) = std::sync::mpsc::channel();
        let (copy_state, copy_develop) = (state.clone(), develop.clone());
        let worker = std::thread::spawn(move || {
            let _ = send.send(tauri::async_runtime::block_on(preview_inner(
                &copy_state,
                &copy_develop,
                id,
                Settings::default(),
                1600,
            )));
        });
        let result = receive.recv_timeout(std::time::Duration::from_secs(2));
        drop(permit);
        worker.join().unwrap();
        assert_eq!(
            preview_bytes(
                &result
                    .expect("warm preview queued behind image work")
                    .unwrap()
            ),
            preview_bytes(&first)
        );
        std::fs::remove_file(Catalog::open(&state.db).unwrap().source_path(id).unwrap()).unwrap();
        assert!(
            tauri::async_runtime::block_on(preview_inner(
                &state,
                &develop,
                id,
                Settings::default(),
                1600,
            ))
            .is_err()
        );
    }

    #[test]
    #[ignore = "requires AE_TEST_EXECUTABLE pointing to the built desktop worker"]
    fn original_worker_is_used_after_import_and_edits_refresh_library_images() {
        let (_dir, state, id) = fixture();
        assert!(std::env::var_os("AE_TEST_EXECUTABLE").is_some());
        let source = Catalog::open(&state.db).unwrap().source_path(id).unwrap();
        let original = std::fs::read(&source).unwrap();
        let report = crate::library_previews::prepare(&state, None, |_| {}).unwrap();
        assert_eq!(report.generated, 1);
        let catalog = Catalog::open(&state.db).unwrap();
        let library = state.library.lookup(&catalog, id, 1600).unwrap().unwrap();
        std::fs::write(&library.path, b"not development input").unwrap();
        let develop = DevelopState::new().unwrap();
        tauri::async_runtime::block_on(preview_inner(
            &state,
            &develop,
            id,
            Settings::default(),
            1600,
        ))
        .unwrap();
        std::fs::File::create(state.cache.join("recent-other-preview.png"))
            .unwrap()
            .set_len(200_000_000)
            .unwrap();
        let full = tauri::async_runtime::block_on(preview_inner(
            &state,
            &develop,
            id,
            Settings::default(),
            0,
        ))
        .unwrap();
        assert!(full.path.ends_with(".png"));
        assert_ne!(full.path, library.path);
        assert_eq!((full.base.source_width, full.base.source_height), (67, 37));
        assert_eq!((full.info.width, full.info.height), (67, 37));
        let settings = Settings {
            exposure: 1.,
            ..Default::default()
        };
        let mut catalog = Catalog::open(&state.db).unwrap();
        catalog
            .save_develop_recipe(id, &settings.catalog_recipe().unwrap(), 0)
            .unwrap();
        assert!(!state.library.generate(&state, id, &|| false, true).unwrap());
        assert!(state.library.generate_explicit(&state, id).unwrap());
        let edited = state.library.lookup(&catalog, id, 1600).unwrap().unwrap();
        assert_ne!(edited.path, library.path);
        assert_eq!(original, std::fs::read(&source).unwrap());
        std::fs::remove_file(&source).unwrap();
        assert!(state.library.lookup(&catalog, id, 1600).unwrap().is_some());
        assert!(
            tauri::async_runtime::block_on(preview_inner(&state, &develop, id, settings, 0))
                .is_err()
        );
    }
}
