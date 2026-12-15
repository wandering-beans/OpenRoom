#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
mod ai_denoise;
mod batch_export;
mod catalogs;
mod deferred_previews;
mod develop;
mod library;
mod library_previews;
mod preview_queue;
mod mcp;
mod media;
mod preferences;
mod updates;
mod trash;
#[cfg(desktop_rtengine)]
mod rtengine_worker;
mod workflow;
use advanced_explorer::{Annotation, Catalog, Cursor, Detail, Folder, Query, Root, ScanReport};
use media::Renderer;
use serde::{Deserialize, Serialize};
#[cfg(test)]
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use std::{
    collections::hash_map::DefaultHasher,
    hash::{Hash, Hasher},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
};
use tauri::{Emitter, Manager, State};
use tauri_plugin_dialog::DialogExt;

type Reply<T> = Result<T, String>;
struct CloseGuard(AtomicBool);
#[tauri::command]
fn arm_close_guard(guard: State<'_, CloseGuard>) {
    guard.0.store(true, Ordering::SeqCst);
}
#[tauri::command]
async fn close_window(app: tauri::AppHandle, guard: State<'_, CloseGuard>) -> Reply<()> {
    if app.try_state::<mcp::McpState>().is_some() {
        mcp::stop_for_exit(&app).await?;
    }
    guard.0.store(false, Ordering::SeqCst);
    app.exit(0);
    Ok(())
}

#[derive(Clone)]
struct AppState {
    db: PathBuf,
    cache: PathBuf,
    library: Arc<library_previews::Store>,
    renderer: Renderer,
    scanning: Arc<AtomicBool>,
    cancel: Arc<AtomicBool>,
    thumbs: Arc<tokio::sync::Semaphore>,
    previews: Arc<tokio::sync::Semaphore>,
    preview_version: Arc<AtomicUsize>,
    color_reader: Arc<std::sync::Mutex<Option<Catalog>>>,
    metadata_jobs: Arc<tokio::sync::Semaphore>,
    metadata_version: Arc<AtomicUsize>,
}
async fn work<T: Send + 'static>(
    f: impl FnOnce() -> anyhow::Result<T> + Send + 'static,
) -> Reply<T> {
    tauri::async_runtime::spawn_blocking(f)
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())
}
#[tauri::command]
async fn roots(state: State<'_, AppState>) -> Reply<Vec<Root>> {
    let db = state.db.clone();
    work(move || Catalog::open(db)?.roots()).await
}
#[tauri::command]
async fn folders(state: State<'_, AppState>) -> Reply<Vec<Folder>> {
    let db = state.db.clone();
    work(move || Catalog::open(db)?.folders()).await
}
#[tauri::command]
async fn search(
    state: State<'_, AppState>,
    query: Query,
    cursor: Option<Cursor>,
) -> Reply<library::LibraryPage> {
    let state = (*state).clone();
    work(move || state.with_search_catalog(&query, |catalog| library::photo_page(catalog, &query, cursor.as_ref()))).await
}
#[tauri::command]
async fn index_photo_colors(
    state: State<'_, AppState>,
    after: i64,
) -> Reply<library_previews::ColorBatch> {
    let db = state.db.clone();
    let store = state.library.clone();
    work(move || store.index_colors(&Catalog::open(db)?, after)).await
}
#[tauri::command]
async fn count(state: State<'_, AppState>, query: Query) -> Reply<i64> {
    let state = (*state).clone();
    work(move || state.with_search_catalog(&query, |catalog| catalog.count(&query))).await
}
#[tauri::command]
async fn detail(state: State<'_, AppState>, id: i64) -> Reply<Detail> {
    let db = state.db.clone();
    work(move || Catalog::open(db)?.detail(id)).await
}
#[tauri::command]
async fn annotate(state: State<'_, AppState>, ids: Vec<i64>, annotation: Annotation) -> Reply<()> {
    let db = state.db.clone();
    work(move || Catalog::open(db)?.annotate(&ids, &annotation)).await
}
#[tauri::command]
fn catalog_path(state: State<'_, AppState>) -> String {
    state.db.to_string_lossy().into_owned()
}
#[tauri::command]
async fn reveal_catalog(state: State<'_, AppState>) -> Reply<()> {
    let db = state.db.clone();
    work(move || {
        tauri_plugin_opener::reveal_item_in_dir(db)?;
        Ok(())
    })
    .await
}
#[tauri::command]
async fn save_catalog_copy(
    app: tauri::AppHandle,
    window: tauri::Window,
    state: State<'_, AppState>,
) -> Reply<Option<String>> {
    let db = state.db.clone();
    let library = state.library.clone();
    work(move || {
        let Some(destination) = app
            .dialog()
            .file()
            .set_parent(&window)
            .add_filter(preferences::text(&app, "OpenRoomカタログ", "OpenRoom Catalog"), &["openroom"])
            .set_file_name("catalog-copy.openroom")
            .blocking_save_file()
        else {
            return Ok(None);
        };
        let destination = destination
            .into_path()
            .map_err(|e| anyhow::anyhow!(e.to_string()))?;
        anyhow::ensure!(
            destination
                .extension()
                .is_some_and(|extension| extension.eq_ignore_ascii_case("openroom")),
            "カタログの拡張子は.openroomにしてください。"
        );
        library.backup(&db, &destination)?;
        Ok(Some(destination.to_string_lossy().into_owned()))
    })
    .await
}
#[tauri::command]
fn cancel_preview(state: State<'_, AppState>) -> usize {
    state.preview_version.fetch_add(1, Ordering::SeqCst).wrapping_add(1)
}
#[tauri::command]
async fn photo_metadata(
    state: State<'_, AppState>,
    id: i64,
) -> Reply<advanced_explorer_media::metadata::PhotoMetadata> {
    let version = state.metadata_version.fetch_add(1, Ordering::SeqCst) + 1;
    let generation = state.metadata_version.clone();
    let _permit = state
        .metadata_jobs
        .clone()
        .acquire_owned()
        .await
        .map_err(|e| e.to_string())?;
    let db = state.db.clone();
    work(move || {
        let cancelled = || generation.load(Ordering::SeqCst) != version;
        anyhow::ensure!(!cancelled(), "選択対象が変更されました。");
        Catalog::open(db)?.photo_metadata(id, |source| media::read_metadata(source, &cancelled))
    })
    .await
}
#[tauri::command]
async fn choose_folder(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
) -> Reply<Vec<advanced_explorer::FolderImport>> {
    let db = state.db.clone();
    work(move || {
        let Some(paths) = app.dialog().file().blocking_pick_folders() else {
            return Ok(Vec::new());
        };
        let paths = paths
            .into_iter()
            .map(|path| path.into_path().map_err(|e| anyhow::anyhow!(e.to_string())))
            .collect::<anyhow::Result<Vec<_>>>()?;
        Catalog::open(db)?.import_folders(&paths)
    })
    .await
}
#[tauri::command]
async fn choose_photos(
    app: tauri::AppHandle, window: tauri::Window, state: State<'_, AppState>,
) -> Reply<Option<advanced_explorer::PhotoImport>> {
    let db = state.db.clone();
    work(move || {
        let dialog = app.dialog().file().set_parent(&window)
            .add_filter(preferences::text(&app, "写真", "Photos"), advanced_explorer::SUPPORTED_EXTENSIONS);
        let Some(paths) = dialog.blocking_pick_files() else { return Ok(None); };
        let paths = paths.into_iter().map(|file| file.into_path()).collect::<Result<Vec<_>, _>>()?;
        Ok(Some(Catalog::open(db)?.import_photos(&paths)?))
    }).await
}

#[tauri::command]
async fn scan(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    root_id: Option<i64>,
    folder: Option<PathBuf>,
) -> Reply<ScanReport> {
    if state.scanning.swap(true, Ordering::SeqCst) {
        return Err("フォルダを読み込み中です。".into());
    }
    state.cancel.store(false, Ordering::SeqCst);
    let db = state.db.clone();
    let cancel = state.cancel.clone();
    let result = work(move || {
        let mut catalog = Catalog::open(db)?;
        let progress = |report: &ScanReport| {
            let _ = app.emit("scan-progress", report);
        };
        match root_id {
            Some(id) => catalog.scan_folder(id, &folder.unwrap_or_default(), &cancel, progress),
            None => catalog.scan(&cancel, progress),
        }
    })
    .await;
    state.scanning.store(false, Ordering::SeqCst);
    result
}
#[derive(Serialize)]
struct ImportReport {
    #[serde(flatten)]
    scan: ScanReport,
    previews: library_previews::Progress,
}
#[tauri::command]
async fn prepare_library_previews(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    avif_supported: bool,
    pending_only: bool,
    root_id: Option<i64>,
    ids: Option<Vec<i64>>,
) -> Reply<library_previews::Progress> {
    let generation = state.library.batch_generation.load(Ordering::SeqCst);
    let _batch = state.library.batch.clone().lock_owned().await;
    let mut copied = (*state).clone();
    copied.cancel = state.library.batch_cancel.clone();
    copied.cancel.store(false, Ordering::SeqCst);
    if generation != state.library.batch_generation.load(Ordering::SeqCst) {
        return Ok(library_previews::Progress { cancelled: true, ..Default::default() });
    }
    copied.library.set_avif_supported(avif_supported);
    work(move || {
        let publish = |report: &library_previews::Progress| {
            let _ = app.emit("preview-progress", report);
        };
        if let Some(ids) = ids {
            library_previews::prepare_batch(&copied, None, true, Some(ids), publish)
        } else if pending_only {
            library_previews::prepare_pending(&copied, publish)
        } else {
            library_previews::prepare_import(&copied, root_id, publish)
        }
    })
    .await
}
#[tauri::command]
fn cancel_scan(state: State<'_, AppState>) {
    state.cancel.store(true, Ordering::SeqCst);
    state.library.batch_generation.fetch_add(1, Ordering::SeqCst);
    state.library.batch_cancel.store(true, Ordering::SeqCst);
}
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Preview {
    path: String,
    width: usize,
    height: usize,
    render_width: usize,
    render_height: usize,
}
fn source(catalog: &Catalog, id: i64) -> anyhow::Result<PathBuf> {
    catalog.source_path(id).map_err(|error| {
        anyhow::anyhow!("原本を読み込めません。NAS接続と保存先を確認してください。\n{error:#}")
    })
}
struct RenderRequest {
    source: PathBuf,
    image: PathBuf,
    #[cfg(test)]
    metadata: PathBuf,
    #[cfg(test)]
    size: u32,
}
fn prepare_render(
    db: PathBuf,
    cache: PathBuf,
    renderer: Renderer,
    id: i64,
    size: u32,
) -> anyhow::Result<RenderRequest> {
    prepare_catalog_render(&Catalog::open(db)?, cache, renderer, id, size)
}
fn prepare_catalog_render(
    catalog: &Catalog,
    cache: PathBuf,
    renderer: Renderer,
    id: i64,
    size: u32,
) -> anyhow::Result<RenderRequest> {
    let path = source(catalog, id)?;
    let m = std::fs::metadata(&path)?;
    let mut hash = DefaultHasher::new();
    (
        &path,
        m.len(),
        advanced_explorer::unix_nanos(m.modified()?),
        size,
    )
        .hash(&mut hash);
    renderer.cache_key().hash(&mut hash);
    #[cfg(windows)]
    library_previews::file_id(&path).hash(&mut hash);
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        (m.dev(), m.ino()).hash(&mut hash);
    }
    let key = format!("{:x}", hash.finish());
    Ok(RenderRequest {
        source: path,
        image: cache.join(format!("{key}.png")),
        #[cfg(test)]
        metadata: cache.join(format!("{key}.json")),
        #[cfg(test)]
        size,
    })
}
#[cfg(test)]
fn cached_preview(request: &RenderRequest) -> Option<Preview> {
    let value: Preview = serde_json::from_slice(&std::fs::read(&request.metadata).ok()?).ok()?;
    if !request.image.is_file() {
        return None;
    }
    for path in [&request.image, &request.metadata] {
        let _ = std::fs::File::options().write(true).open(path).and_then(|f| f.set_modified(SystemTime::now()));
    }
    Some(Preview {
        path: request.image.to_string_lossy().into_owned(),
        ..value
    })
}
#[cfg(test)]
fn finish_render(
    request: &RenderRequest,
    renderer: &Renderer,
    cancelled: &dyn Fn() -> bool,
) -> anyhow::Result<Preview> {
    anyhow::ensure!(!cancelled(), "表示対象が変更されました。");
    if let Some(preview) = cached_preview(request) {
        return Ok(preview);
    }
    let nonce = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
    let temp = request.image.with_extension(format!("{nonce}.tmp"));
    let result = (|| -> anyhow::Result<Preview> {
        let mut preview = renderer.render(&request.source, &temp, request.size, cancelled)?;
        anyhow::ensure!(!cancelled(), "表示対象が変更されました。");
        preview.path = request.image.to_string_lossy().into_owned();
        std::fs::rename(&temp, &request.image)?;
        std::fs::write(&request.metadata, serde_json::to_vec(&preview)?)?;
        Ok(preview)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(temp);
    }
    result
}
#[cfg(test)]
fn render(
    db: PathBuf,
    cache: PathBuf,
    renderer: Renderer,
    id: i64,
    large: bool,
) -> anyhow::Result<Preview> {
    let request = prepare_render(
        db,
        cache,
        renderer.clone(),
        id,
        if large { 4096 } else { 384 },
    )?;
    finish_render(&request, &renderer, &|| false)
}
#[tauri::command]
async fn preview(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    id: i64,
    large: bool,
    bound: Option<u32>,
    camera_first: Option<bool>,
    view_version: Option<usize>,
) -> Reply<serde_json::Value> {
    let size = if large { bound.unwrap_or(1600) } else { 384 };
    if ![384, 1600].contains(&size) {
        return Err("Invalid preview size".into());
    }
    let version = large.then(|| view_version.unwrap_or_else(|| state.preview_version.load(Ordering::SeqCst)));
    let request = preview_inner(&state, id, large, bound, view_version);
    tokio::pin!(request);
    let notification = state.library.subscribe(id, size);
    let mut camera_first = !large && camera_first == Some(true);
    let result = loop {
        let ready = notification.notified();
        tokio::pin!(ready);
        ready.as_mut().enable();
        // Also accept pixels published before this request joined an existing job.
        let copied = (*state).clone();
        let try_camera = std::mem::take(&mut camera_first);
        if (size == 384 || state.library.has_early_image(id)) && let Some(image) = work(move || {
            let catalog = Catalog::open(&copied.db)?;
            if let Some(hit) = copied.library.early_preview(&catalog, id, size == 1600)? {
                return Ok(Some(hit));
            }
            if try_camera && let Ok(_permit) = copied.thumbs.try_acquire()
                && !copied.library.updates.rendering()
                && catalog.is_raw_photo(id)?
                && catalog.develop_recipe(id)? == (None, 0)
                && let Ok(source) = catalog.source_path(id)
                && let Some(identity) = library_previews::file_id(&source)
            {
                let stamp = catalog.preview_stamp(id)?;
                let mut command = std::process::Command::new(media::worker_executable()?);
                command.arg("--camera-thumbnail").arg(&source);
                // A slow or damaged embedded JPEG must give the regular renderer its slot back.
                let start = std::time::Instant::now();
                if let Ok(image) = media::run_worker(command, None, &|| start.elapsed() > std::time::Duration::from_millis(750))
                    && library_previews::file_id(&source).as_ref() == Some(&identity)
                    && catalog.preview_stamp(id)? == stamp && catalog.develop_recipe(id)? == (None, 0)
                {
                    return Ok(Some(image));
                }
            }
            Ok(None)
        }).await? {
            return Ok(image);
        }
        tokio::select! {
            result = &mut request => break result?,
            _ = &mut ready => {}
        }
    };
    // Source validation must never delay showing an already saved library image.
    if let Some(version) = version {
        let copied = (*state).clone();
        tauri::async_runtime::spawn(async move {
            let Ok(permit) = copied.previews.clone().acquire_owned().await else { return };
            if copied.preview_version.load(Ordering::SeqCst) != version {
                return;
            }
            let updated = tauri::async_runtime::spawn_blocking(move || {
                let _permit = permit;
                copied.library.refresh_viewed(&copied, id, &|| {
                    copied.preview_version.load(Ordering::SeqCst) != version
                })
            }).await;
            if matches!(updated, Ok(Ok(true))) {
                let _ = app.emit("library-preview-updated", id);
            }
        });
    }
    serde_json::to_value(result).map_err(|error| error.to_string())
}
async fn preview_inner(
    state: &AppState,
    id: i64,
    large: bool,
    bound: Option<u32>,
    view_version: Option<usize>,
) -> Reply<Preview> {
    let size = if large { bound.unwrap_or(1600) } else { 384 };
    if ![384, 1600].contains(&size) {
        return Err("Invalid preview size".into());
    }
    let copied = state.clone();
    let hit = work(move || copied.library.lookup(&Catalog::open(&copied.db)?, id, size)).await?;
    let current_view = || view_version.is_none_or(|v| state.preview_version.load(Ordering::SeqCst) == v);
    if let Some(hit) = hit {
        if large && current_view() {
            state.library.protect(&hit);
        }
        return Ok(hit);
    }
    let permits = if large {
        state.previews.clone()
    } else {
        state.thumbs.clone()
    };
    let permit = permits.acquire_owned().await.map_err(|e| e.to_string())?;
    // Drop stale waiters before opening the catalog or scheduling a decoder thread.
    if !current_view() { return Err("表示対象が変更されました。".into()); }
    let copied = state.clone();
    let result = work(move || {
        let _permit = permit;
        let catalog = Catalog::open(&copied.db)?;
        if let Some(hit) = copied.library.lookup(&catalog, id, size)? {
            return Ok(hit);
        }
        copied.library.generate_visible(&copied, id, large, view_version)?;
        copied
            .library
            .lookup(&catalog, id, size)?
            .ok_or_else(|| anyhow::anyhow!("プレビューを準備できませんでした。"))
    })
    .await?;
    if large && current_view() {
        state.library.protect(&result);
    }
    Ok(result)
}
#[tauri::command]
async fn refresh_library_preview(state: State<'_, AppState>, id: i64) -> Reply<()> {
    let copied = (*state).clone();
    work(move || {
        let _foreground = copied.library.updates.foreground();
        let catalog = Catalog::open(&copied.db)?;
        copied.library.generate_explicit(&copied, id)?;
        anyhow::ensure!(catalog.library_preview(id)?.is_some_and(|record|
            catalog.preview_stamp(id).is_ok_and(|stamp| record.stamp == stamp)),
            "一覧画像を更新できませんでした。");
        Ok(())
    }).await
}
#[tauri::command]
async fn invalidate_library_preview(state: State<'_, AppState>, id: i64, bound: u32) -> Reply<()> {
    let copied = (*state).clone();
    work(move || {
        copied
            .library
            .invalidate(&Catalog::open(&copied.db)?, id, bound)
    })
    .await
}
#[tauri::command]
async fn reveal(state: State<'_, AppState>, id: i64) -> Reply<()> {
    let db = state.db.clone();
    work(move || {
        let path = source(&Catalog::open(db)?, id)?;
        tauri_plugin_opener::reveal_item_in_dir(path)?;
        Ok(())
    })
    .await
}
#[derive(Default)]
struct WorkspaceStart(std::sync::Mutex<()>);

#[tauri::command]
fn start_workspace(app: tauri::AppHandle, start: State<'_, WorkspaceStart>) -> Reply<bool> {
    let _lock = start.0.lock().map_err(|error| error.to_string())?;
    let data = preferences::directory(&app).map_err(|error| error.to_string())?;
    if !preferences::terms_accepted(&data).map_err(|error| error.to_string())? {
        return Ok(false);
    }
    if app.try_state::<AppState>().is_none() {
        initialize_workspace(&app, data).map_err(|error| error.to_string())?;
    }
    Ok(true)
}

fn initialize_workspace(app: &tauri::AppHandle, data: PathBuf) -> anyhow::Result<()> {
    std::fs::create_dir_all(&data)?;
    let (db, temporary) = catalogs::workspace_catalog(&data, |error| {
        let message = preferences::text(app, "選択したカタログを開けませんでした。別のカタログを選択するか、新規作成してください。", "Could not open the selected catalog. Select another catalog or create a new one.");
        app.dialog().message(format!("{message}\n{error}")).show(|_| {});
    })?;
    let library = Arc::new(library_previews::Store::new(&db)?);
    let cache = library.directory.join("working");
    std::fs::create_dir_all(&cache)?;
    let renderer = Renderer::new(&cache)?;
    app.asset_protocol_scope().allow_directory(&library.directory,true)?;
    let develop = develop::DevelopState::new()?;
    app.manage(mcp::McpState::new(data.clone()));
    app.manage(catalogs::CatalogSelection { data, temporary });
    app.manage(develop);
    app.manage(ai_denoise::DenoiseState::default());
    #[cfg(all(ai_denoise, target_os = "macos"))]
    tauri::async_runtime::spawn_blocking(ai_denoise::coreml_cache::cleanup);
    app.manage(batch_export::ExportState::default());
    app.manage(AppState {
        db,
        cache,
        library,
        renderer,
        scanning: Arc::new(AtomicBool::new(false)),
        cancel: Arc::new(AtomicBool::new(false)),
        thumbs: Arc::new(tokio::sync::Semaphore::new(3)),
        previews: Arc::new(tokio::sync::Semaphore::new(1)),
        preview_version: Arc::new(AtomicUsize::new(0)),
        color_reader: Default::default(),
        metadata_jobs: Arc::new(tokio::sync::Semaphore::new(1)),
        metadata_version: Arc::new(AtomicUsize::new(0)),
    });
    Ok(())
}

fn main() {
    #[cfg(target_os = "linux")]
    let _codecs = advanced_explorer_media::load_bundled_heif_plugins()
        .expect("Could not initialize bundled HEIF/AVIF codecs");
    if develop::run_worker() {
        return;
    }
    if std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("--camera-thumbnail")) {
        let result = (|| -> anyhow::Result<()> {
            use base64::Engine;
            let source = std::env::args_os().nth(2).ok_or_else(|| anyhow::anyhow!("Missing RAW source"))?;
            let pixels = advanced_explorer_media::camera_thumbnail(Path::new(&source))?;
            let mut png = Vec::new();
            advanced_explorer_media::encode_preview(&mut png, &pixels)?;
            println!("{}", serde_json::json!({
                "path": "", "width": pixels.width(), "height": pixels.height(),
                "render_width": pixels.width(), "render_height": pixels.height(),
                "inline_image": format!("data:image/png;base64,{}", base64::engine::general_purpose::STANDARD.encode(png)),
            }));
            Ok(())
        })();
        if let Err(error) = result { eprintln!("{error:#}"); std::process::exit(1); }
        return;
    }
    if std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("--photo-metadata")) {
        let result = (|| -> anyhow::Result<()> {
            let args: Vec<_> = std::env::args_os().skip(2).collect();
            anyhow::ensure!(args.len() == 1, "Invalid metadata arguments");
            println!(
                "{}",
                serde_json::to_string(&advanced_explorer_media::metadata::read(Path::new(
                    &args[0]
                ))?)?
            );
            Ok(())
        })();
        if let Err(error) = result {
            eprintln!("{error:#}");
            std::process::exit(1);
        }
        return;
    }

    if std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("--render-media")) {
        let args: Vec<_> = std::env::args_os().skip(2).collect();
        let result = (|| -> anyhow::Result<()> {
            anyhow::ensure!(args.len() == 3, "Invalid render arguments");
            let size = args[2].to_str().unwrap_or("").parse()?;
            let info =
                advanced_explorer_media::render(Path::new(&args[0]), Path::new(&args[1]), size)?;
            println!("{}", serde_json::to_string(&info)?);
            Ok(())
        })();
        if let Err(error) = result {
            eprintln!("{error:#}");
            std::process::exit(1);
        }
        return;
    }

    let context = tauri::generate_context!();
    #[cfg(target_os = "windows")]
    let context = {
        let mut context = context;
        // Wry also gates WebView2 pinch input on this setting. The photo viewer handles Ctrl+wheel.
        for window in &mut context.config_mut().app.windows {
            window.zoom_hotkeys_enabled = true;
        }
        context
    };
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_updater::Builder::new().build())
        .manage(updates::UpdateState::default())
        .manage(CloseGuard(AtomicBool::new(false)))
        .menu(|app| {
            let menu = tauri::menu::Menu::default(app)?;
            if let Some(item) = menu.items()?.first()
                && let Some(submenu) = item.as_submenu()
            {
                submenu.insert(&tauri::menu::MenuItem::with_id(
                    app, "preferences", preferences::text(app, "環境設定…", "Settings…"), true, Some("CmdOrCtrl+,"),
                )?, 0)?;
            }
            #[cfg(target_os = "macos")]
            {
                // Native Quit bypasses Tauri's ExitRequested on macOS. Keep the standard
                // menus, replacing only its final app-menu item with an ordinary event.
                if let Some(item) = menu.items()?.first()
                    && let Some(submenu) = item.as_submenu()
                {
                    let position = submenu.items()?.len() - 1;
                    submenu.remove_at(position)?;
                    submenu.insert(
                        &tauri::menu::MenuItem::with_id(
                            app,
                            "quit-guarded",
                            preferences::text(app, "OpenRoomを終了", "Quit OpenRoom"),
                            true,
                            Some("CmdOrCtrl+Q"),
                        )?,
                        position,
                    )?;
                }
            }
            Ok(menu)
        })
        .on_menu_event(|app, event| {
            if event.id().as_ref() == "preferences" {
                let _ = app.emit("open-preferences", ());
            }
            if event.id().as_ref() == "quit-guarded" {
                if app.state::<CloseGuard>().0.load(Ordering::SeqCst) {
                    let _ = app.emit("close-requested", ());
                } else {
                    app.exit(0);
                }
            }
        })
        .on_window_event(|window, event| {
            if let tauri::WindowEvent::CloseRequested { api, .. } = event
                && window.state::<CloseGuard>().0.load(Ordering::SeqCst)
            {
                api.prevent_close();
                let _ = window.emit("close-requested", ());
            }
        })
        .manage(WorkspaceStart::default())
        .manage(library::IndexState::default())
        .invoke_handler(tauri::generate_handler![
            start_workspace, preferences::accept_terms,
            mcp::mcp_ready, mcp::mcp_status, mcp::mcp_configure, mcp::mcp_token, mcp::mcp_rotate,
            mcp::mcp_claim, mcp::mcp_execute, mcp::mcp_complete,
            library::set_photo_attributes, library::metadata_facets, library::index_metadata_batch, library::cancel_metadata_index,
            library::remove_from_catalog, library::plan_disk_removal, library::trash_photos,
            library::relink_folder,
            preferences::get_language, preferences::set_language,
            preferences::get_auto_update, preferences::set_auto_update, updates::take_startup_update_check,
            updates::app_version, updates::check_app_update, updates::install_app_update,
            arm_close_guard,
            close_window,
            batch_export::export_develop_batch,
            batch_export::choose_export_folder,
            batch_export::cancel_batch_export,
            workflow::develop_workflow,
            workflow::preset_file,
            deferred_previews::set_preview_photo,
            ai_denoise::preview_ai_denoise,
            ai_denoise::accept_ai_denoise,
            ai_denoise::discard_ai_denoise,
            develop::get_develop,
            develop::save_develop,
            refresh_library_preview,
            develop::develop_history,
            develop::history_settings,
            catalogs::choose_catalog,
            catalogs::select_picked_catalog,
            catalogs::catalog_needs_creation,
            catalogs::restart_catalog,
            develop::develop_preview,
            develop::recipe_thumbnail,
            develop::gray_point::gray_point_balance,
            develop::gray_point::gray_point_patch,
            develop::warm_develop_preview,
            develop::stored_develop_preview,
            develop::cancel_develop_preview,
            develop::prefetch::set_develop_prefetch,
            develop::export_develop,
            roots,
            folders,
            search,
            count,
            index_photo_colors,
            detail,
            annotate,
            catalog_path,
            reveal_catalog,
            save_catalog_copy,
            photo_metadata,
            cancel_preview,
            choose_folder,
            choose_photos,
            scan,
            prepare_library_previews,
            invalidate_library_preview,
            cancel_scan,
            preview,
            reveal
        ])
        .build(context)
        .expect("desktop app failed")
        .run(|app, event| {
            #[cfg(windows)]
            if matches!(event, tauri::RunEvent::Ready) {
                updates::clean_installed_update(app);
            }
            if matches!(event, tauri::RunEvent::Exit) {
                if let Some(state) = app.try_state::<mcp::McpState>() { state.shutdown(); }
                if let Some(state) = app.try_state::<develop::DevelopState>() { state.shutdown(); }
                if let Some(state) = app.try_state::<ai_denoise::DenoiseState>() { state.shutdown(); }
            }
            if let tauri::RunEvent::ExitRequested { api, .. } = event
                && app.state::<CloseGuard>().0.load(Ordering::SeqCst)
            {
                api.prevent_exit();
                let _ = app.emit("close-requested", ());
            }
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn startup_removes_abandoned_work_files_and_directories() {
        let dir = tempfile::tempdir().unwrap();
        for index in 0..4 {
            std::fs::File::create(dir.path().join(format!("develop-{index}.png")))
                .unwrap()
                .set_len(300_000_000)
                .unwrap();
        }
        Renderer::new(dir.path()).unwrap();
        let old_renderer = dir.path().join("renderer-obsolete");
        std::fs::write(&old_renderer, b"old renderer").unwrap();
        let abandoned = dir.path().join("develop-prefetch-abandoned");
        std::fs::create_dir(&abandoned).unwrap();
        std::fs::write(abandoned.join("base.tif"), b"abandoned decode").unwrap();
        library_previews::clear_work_space(dir.path()).unwrap();
        assert!(!abandoned.exists());
        assert!(!old_renderer.exists());
        let remaining: Vec<_> = std::fs::read_dir(dir.path()).unwrap()
            .map(|entry| entry.unwrap().file_name()).collect();
        assert_eq!(remaining, Renderer::helper_name().into_iter().collect::<Vec<_>>());
    }
    #[test]
    #[ignore = "requires AE_FORMAT_ASSETS or AE_RAW_ASSETS"]
    fn media_cache_and_catalog() {
        let assets = PathBuf::from(
            std::env::var("AE_FORMAT_ASSETS")
                .or_else(|_| std::env::var("AE_RAW_ASSETS"))
                .unwrap(),
        );
        let temp = tempfile::tempdir().unwrap();
        let db = temp.path().join("catalog.db");
        let cache = temp.path().join("cache");
        std::fs::create_dir(&cache).unwrap();
        let renderer = Renderer::new(&cache).unwrap();
        let mut catalog = Catalog::open(&db).unwrap();
        catalog.add_root(&assets).unwrap();
        catalog.scan(&AtomicBool::new(false), |_| {}).unwrap();
        let items = catalog.page(&Query::default(), 100, None).unwrap().items;
        assert!(items.len() >= 8);
        for item in items {
            let first =
                render(db.clone(), cache.clone(), renderer.clone(), item.id, false).unwrap();
            let before = std::fs::read(&first.path).unwrap();
            let mut timings = Vec::new();
            for _ in 0..30 {
                let started = std::time::Instant::now();
                let second =
                    render(db.clone(), cache.clone(), renderer.clone(), item.id, false).unwrap();
                timings.push(started.elapsed().as_secs_f64() * 1000.);
                assert_eq!(first.path, second.path);
            }
            timings.sort_by(f64::total_cmp);
            println!("cached {} p95={:.3}ms", item.name, timings[28]);
            assert_eq!(before, std::fs::read(first.path).unwrap());
        }
    }
    #[cfg(target_os = "macos")]
    #[test]
    #[ignore = "requires AE_TEST_ASSETS from the native fixture generator"]
    fn rendering_cache_and_source_boundary() {
        let assets =
            PathBuf::from(std::env::var("AE_TEST_ASSETS").expect("fixture directory required"));
        let temp = tempfile::tempdir().unwrap();
        let db = temp.path().join("catalog.db");
        let cache = temp.path().join("cache");
        std::fs::create_dir(&cache).unwrap();
        let renderer = Renderer::new(&cache).unwrap();
        let mut catalog = Catalog::open(&db).unwrap();
        catalog.add_root(&assets).unwrap();
        catalog.scan(&AtomicBool::new(false), |_| {}).unwrap();
        let mut results = Vec::new();
        for ext in ["dng", "png", "jpeg"] {
            let item = catalog
                .page(
                    &Query {
                        extensions: vec![ext.into()],
                        ..Default::default()
                    },
                    1,
                    None,
                )
                .unwrap()
                .items
                .remove(0);
            let start = std::time::Instant::now();
            let first =
                render(db.clone(), cache.clone(), renderer.clone(), item.id, false).unwrap();
            let uncached_ms = start.elapsed().as_secs_f64() * 1000.0;
            let bytes_before = std::fs::read(&first.path).unwrap();
            let start = std::time::Instant::now();
            let second =
                render(db.clone(), cache.clone(), renderer.clone(), item.id, false).unwrap();
            let cached_ms = start.elapsed().as_secs_f64() * 1000.0;
            assert_eq!(first.path, second.path);
            assert_eq!(bytes_before, std::fs::read(&second.path).unwrap());
            results.push(serde_json::json!({"format":ext,"first_thumbnail_ms":uncached_ms,"cached_thumbnail_ms":cached_ms}));
        }
        println!("{}", serde_json::to_string_pretty(&results).unwrap());
        // A file replaced by an out-of-root symlink must not expose the target.
        let root = temp.path().join("root");
        std::fs::create_dir(&root).unwrap();
        let path = root.join("safe.png");
        std::fs::copy(assets.join("風景-00.png"), &path).unwrap();
        catalog.add_root(&root).unwrap();
        catalog.scan(&AtomicBool::new(false), |_| {}).unwrap();
        let item = catalog
            .page(
                &Query {
                    text: "safe".into(),
                    ..Default::default()
                },
                1,
                None,
            )
            .unwrap()
            .items
            .remove(0);
        let cached = render(db.clone(), cache.clone(), renderer.clone(), item.id, false).unwrap();
        std::fs::File::options().write(true).open(&path)
            .unwrap()
            .set_modified(SystemTime::now() + Duration::from_secs(1))
            .unwrap();
        let updated = render(db.clone(), cache.clone(), renderer.clone(), item.id, false).unwrap();
        assert_ne!(cached.path, updated.path);
        std::fs::remove_file(&path).unwrap();
        std::os::unix::fs::symlink(&db, &path).unwrap();
        assert!(source(&catalog, item.id).is_err());
    }
}

#[cfg(test)]
mod performance_tests {
    use super::*;
    #[test]
    fn catalog_and_decoders_accept_the_same_raw_formats() {
        assert_eq!(
            advanced_explorer::RAW_EXTENSIONS,
            advanced_explorer_media::RAW_EXTENSIONS
        );
        for ext in advanced_explorer::RAW_EXTENSIONS {
            assert!(advanced_explorer::supported(ext));
            assert!(advanced_explorer_media::is_raw(Path::new(&format!(
                "camera.{}",
                ext.to_ascii_uppercase()
            ))));
        }
    }
    #[test]
    #[ignore = "30,000 file desktop query benchmark"]
    fn desktop_queries_at_30000() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("assets");
        std::fs::create_dir(&root).unwrap();
        for i in 0..30000 {
            let ext = advanced_explorer::SUPPORTED_EXTENSIONS
                [i % advanced_explorer::SUPPORTED_EXTENSIONS.len()];
            std::fs::write(root.join(format!("日本素材-{i:05}.{ext}")), b"fixture").unwrap();
        }
        let mut catalog = Catalog::open(temp.path().join("catalog.db")).unwrap();
        catalog.add_root(root).unwrap();
        catalog.scan(&AtomicBool::new(false), |_| {}).unwrap();
        for (name, q, budget) in [
            ("list", Query::default(), 50.0),
            (
                "japanese_short",
                Query {
                    text: "日本".into(),
                    ..Default::default()
                },
                200.0,
            ),
            (
                "dng_filter",
                Query {
                    extensions: vec!["dng".into()],
                    ..Default::default()
                },
                50.0,
            ),
            (
                "no_match",
                Query {
                    text: "龍".into(),
                    ..Default::default()
                },
                200.0,
            ),
        ] {
            let mut timings = Vec::new();
            for i in 0..110 {
                let start = std::time::Instant::now();
                std::hint::black_box(catalog.page(&q, 200, None).unwrap());
                if i >= 10 {
                    timings.push(start.elapsed().as_secs_f64() * 1000.0)
                }
            }
            timings.sort_by(f64::total_cmp);
            println!(
                "desktop {name}: p95={:.3}ms max={:.3}ms",
                timings[94], timings[99]
            );
            assert!(timings[94] < budget);
        }
    }
}

#[cfg(test)]
mod display_regressions {
    use super::*;
    #[test]
    fn imported_preview_bypasses_busy_decoder_and_survives_offline_source() {
        let temp = tempfile::tempdir().unwrap();
        let assets = temp.path().join("assets");
        std::fs::create_dir(&assets).unwrap();
        let path = assets.join("photo.png");
        image::RgbImage::from_pixel(100, 80, image::Rgb([1, 2, 3]))
            .save(&path)
            .unwrap();
        let db = temp.path().join("catalog.db");
        let cache = temp.path().join("cache");
        std::fs::create_dir(&cache).unwrap();
        let mut catalog = Catalog::open(&db).unwrap();
        catalog.add_root(&assets).unwrap();
        catalog.scan(&AtomicBool::new(false), |_| {}).unwrap();
        let id = catalog.page(&Query::default(), 1, None).unwrap().items[0].id;
        let renderer = Renderer::new(&cache).unwrap();
        let state = Arc::new(AppState {
            library: Arc::new(crate::library_previews::Store::new(&db).unwrap()),
            db,
            cache,
            renderer,
            scanning: Arc::new(AtomicBool::new(false)),
            cancel: Arc::new(AtomicBool::new(false)),
            thumbs: Arc::new(tokio::sync::Semaphore::new(0)),
            previews: Arc::new(tokio::sync::Semaphore::new(1)),
            preview_version: Arc::new(AtomicUsize::new(0)),
            color_reader: Default::default(),
            metadata_jobs: Arc::new(tokio::sync::Semaphore::new(1)),
            metadata_version: Arc::new(AtomicUsize::new(0)),
        });
        state
            .library
            .generate(&state, id, &|| false, false)
            .unwrap();
        let warm = state.library.lookup(&catalog, id, 384).unwrap().unwrap();
        let (send, receive) = std::sync::mpsc::channel();
        let copied = state.clone();
        std::thread::spawn(move || {
            let result = tauri::async_runtime::block_on(preview_inner(&copied, id, false, None, None));
            let _ = send.send(result);
        });
        let result = receive.recv_timeout(Duration::from_secs(2));
        state.thumbs.add_permits(1); // Release a regressed waiter even on assertion failure.
        assert_eq!(
            result
                .expect("warm image queued behind cold RAW decoder")
                .unwrap()
                .path,
            warm.path
        );
        std::fs::remove_file(path).unwrap();
        assert_eq!(
            tauri::async_runtime::block_on(preview_inner(&state, id, false, None, None))
                .unwrap()
                .path,
            warm.path
        );
        let mut timings = Vec::new();
        for _ in 0..32 {
            let start = std::time::Instant::now();
            tauri::async_runtime::block_on(preview_inner(&state, id, true, Some(1600), None)).unwrap();
            timings.push(start.elapsed().as_secs_f64() * 1000.);
        }
        timings.sort_by(f64::total_cmp);
        println!("offline stored library preview p95={:.3}ms", timings[30]);
        assert!(timings[30] < 150., "cached backend reply exceeds 150ms");
        assert!(
            tauri::async_runtime::block_on(preview_inner(&state, id, true, Some(4096), None)).is_err()
        );
        assert!(
            tauri::async_runtime::block_on(preview_inner(&state, id, true, Some(999999), None)).is_err()
        );
    }
    #[cfg(unix)]
    #[test]
    fn obsolete_worker_is_killed_promptly() {
        let mut command = std::process::Command::new("/bin/sleep");
        command.arg("10");
        let start = std::time::Instant::now();
        let result: anyhow::Result<serde_json::Value> = media::run_worker(command, None, &|| {
            start.elapsed() > Duration::from_millis(30)
        });
        assert!(result.is_err());
        assert!(start.elapsed() < Duration::from_secs(2));
    }
}
