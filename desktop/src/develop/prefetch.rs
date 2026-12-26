//! Prepare the selected display before its neighbors. Its RAW worker can also serve slider drafts.
use super::*;
use std::{
    collections::HashMap,
    sync::{Weak, atomic::AtomicBool},
    time::Duration,
};

#[derive(Default)]
pub(super) struct Flight {
    pub(super) lock: Arc<tokio::sync::Mutex<()>>,
    removed: AtomicBool,
    pub(super) error: Mutex<Option<String>>,
}

#[derive(Default)]
pub struct Prefetch {
    generation: AtomicUsize,
    selection: Mutex<Selection>,
    job: tokio::sync::Mutex<()>,
    pub(super) base_job: Arc<tokio::sync::Mutex<()>>,
}

#[derive(Default)]
struct Selection {
    ids: Vec<i64>,
    ready: HashMap<i64, Arc<Entry>>,
    flights: HashMap<(i64, PathBuf), Weak<Flight>>,
}

pub(super) struct Entry {
    key: PathBuf,
    store: Arc<crate::library_previews::Store>,
    directory: tempfile::TempDir,
    frame: DevelopedPreview,
}

impl Drop for Entry {
    fn drop(&mut self) {
        self.store.discard_work_directory(self.directory.path());
    }
}

impl Prefetch {
    pub(super) fn selected(&self, id: i64) -> bool {
        self.selection.lock().unwrap().ids.first() == Some(&id)
    }
    pub(super) async fn shutdown(&self) {
        self.generation.fetch_add(1, Ordering::SeqCst);
        self.replace(Vec::new());
        let _job = self.job.lock().await;
        let _base = self.base_job.lock().await;
        self.replace(Vec::new());
    }

    fn replace(&self, ids: Vec<i64>) -> Option<usize> {
        let mut selection = self.selection.lock().unwrap();
        if selection.ids == ids {
            return None;
        }
        let version = self.generation.fetch_add(1, Ordering::SeqCst) + 1;
        // Entry cleanup takes a workspace lock. A render holding it can be checking selected().
        let discarded: Vec<_> = selection.ready.extract_if(|id, _| !ids.contains(id)).collect();
        selection.flights.retain(|(id, _), flight| {
            let Some(flight) = flight.upgrade() else {
                return false;
            };
            if ids.contains(id) {
                return true;
            }
            flight.removed.store(true, Ordering::SeqCst);
            false
        });
        selection.ids = ids;
        drop(selection);
        drop(discarded);
        Some(version)
    }

    pub(super) fn flight(&self, id: i64, request: &Request) -> Arc<Flight> {
        let mut selection = self.selection.lock().unwrap();
        selection.flights.retain(|_, weak| weak.strong_count() > 0);
        let weak = selection
            .flights
            .entry((id, request.image.clone()))
            .or_default();
        if let Some(existing) = weak.upgrade() {
            return existing;
        }
        let flight = Arc::new(Flight::default());
        *weak = Arc::downgrade(&flight);
        flight
    }

    pub(super) fn get(&self, id: i64, request: &Request) -> Option<Arc<Entry>> {
        let mut selection = self.selection.lock().unwrap();
        if selection
            .ready
            .get(&id)
            .is_some_and(|entry| entry.key != request.image || !engine::raw_profile_is_current(&entry.frame.base))
        {
            let discarded = selection.ready.remove(&id);
            drop(selection);
            drop(discarded);
            return None;
        }
        selection.ready.get(&id).cloned()
    }

    fn publish(&self, id: i64, flight: &Flight, entry: Entry) {
        let mut selection = self.selection.lock().unwrap();
        if !flight.removed.load(Ordering::SeqCst) && selection.ids.contains(&id) {
            let previous = selection.ready.insert(id, Arc::new(entry));
            drop(selection);
            drop(previous);
        }
        // Dropping an obsolete entry also removes its complete temporary directory.
    }
}

impl Entry {
    pub(super) fn has_editable_tiff(&self) -> bool {
        self.frame.base.source_kind != "raw-fast-linear"
    }

    pub(super) fn load_base(
        &self,
        request: &Request,
        resident: &Mutex<Option<Resident>>,
        cancelled: &(dyn Fn() -> bool + Sync),
    ) -> Result<()> {
        if resident.lock().unwrap().as_ref().is_some_and(|entry| entry.key == request.base) {
            return Ok(());
        }
        let base = engine::read_base(
            &self.directory.path().join("base.tif"),
            self.frame.base.clone(),
        )?;
        remember_base(base, request, 1600, resident, true, cancelled)?;
        Ok(())
    }

    pub(super) fn preview(&self) -> Result<DevelopedPreview> {
        let mut frame = self.frame.clone();
        let path = self.directory.path().join("preview.png");
        ensure!(
            self.frame.image_bytes > 0
                && std::fs::metadata(&path)?.len() == self.frame.image_bytes
                && image::image_dimensions(&path)?
                    == (self.frame.info.width, self.frame.info.height),
            "Invalid prefetched image"
        );
        // The UI may finish loading after navigation has already deleted this entry.
        frame.path.clear();
        frame.encoded = std::fs::read(path)?;
        Ok(frame)
    }
}

#[tauri::command]
pub async fn set_develop_prefetch(
    state: State<'_, AppState>,
    develop: State<'_, DevelopState>,
    ids: Vec<i64>,
) -> Reply<()> {
    if ids.is_empty() {
        develop.resident.lock().unwrap().take();
    }
    start((*state).clone(), develop.prefetch.clone(), ids)
}

fn start(state: AppState, prefetch: Arc<Prefetch>, ids: Vec<i64>) -> Reply<()> {
    if ids.len() > 7
        || ids.iter().any(|id| *id <= 0)
        || ids.iter().enumerate().any(|(i, id)| ids[..i].contains(id))
    {
        return Err("Invalid development prefetch selection".into());
    }
    state.library.updates.editor.store(ids.first().copied().unwrap_or(0), Ordering::SeqCst);
    let Some(version) = prefetch.replace(ids.clone()) else {
        return Ok(());
    };
    if ids.is_empty() { return Ok(()); }
    tauri::async_runtime::spawn(async move {
        let _job = prefetch.job.lock().await;
        let selected = ids.first().copied();
        for id in ids {
            // Prepare the selection as soon as navigation settles. Neighbors can wait.
            let quiet = if Some(id) == selected {
                Duration::from_millis(40)
            } else {
                Duration::from_secs(1)
            };
            loop {
                if prefetch.generation.load(Ordering::SeqCst) != version {
                    return;
                }
                // Debounce navigation and give foreground renders/sliders priority.
                if state.library.updates.busy_for(quiet)
                    || (Some(id) != selected && state.library.batch.try_lock().is_err())
                {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                    continue;
                }
                let foreground = state.library.updates.generation.load(Ordering::SeqCst);
                let copied = state.clone();
                let cache = prefetch.clone();
                let _ = work(move || {
                    let (settings, request) = copied.with_catalog(|catalog| {
                        let (recipe, _) = catalog.develop_recipe(id)?;
                        let settings = recipe
                            .map(|json| serde_json::from_str::<Settings>(&json))
                            .transpose()?
                            .unwrap_or_default();
                        let request = catalog_request(&copied, catalog, id, &settings, 1600)?;
                        Ok((settings, request))
                    })?;
                    let flight = cache.flight(id, &request);
                    // Don't pin the background queue behind a foreground render during navigation.
                    let Ok(_owner) = flight.lock.try_lock() else { return Ok(()) };
                    if cache.generation.load(Ordering::SeqCst) != version {
                        return Ok(());
                    }
                    let is_selected = Some(id) == selected;
                    let cancelled = || flight.removed.load(Ordering::SeqCst)
                        || (is_selected && !cache.selected(id));
                    // Let the current import finish the same display-size photo.
                    let display_needed = copied.library.batch.try_lock().is_ok()
                        && cache.get(id, &request).is_none() && cached(&request).is_none();
                    if display_needed {
                        match prepare(&copied, &request, &settings, is_selected, &cancelled) {
                            Ok(entry) => cache.publish(id, &flight, entry),
                            Err(error) if !cancelled() => {
                                *flight.error.lock().unwrap() = Some(format!("{error:#}"))
                            }
                            Err(_) => (),
                        }
                    }
                    Ok(())
                })
                .await;
                if prefetch.generation.load(Ordering::SeqCst) != version {
                    return;
                }
                if state.library.updates.generation.load(Ordering::SeqCst) != foreground {
                    continue;
                }
                // Missing sources and decoder failures must not become a background retry loop.
                break;
            }
        }
    });
    Ok(())
}

fn prepare(
    state: &AppState,
    request: &Request,
    settings: &Settings,
    selected: bool,
    cancelled: &(dyn Fn() -> bool + Sync),
) -> Result<Entry> {
    let (directory, frame) = state.library.with_private_workspace(|| {
        ensure!(!cancelled(), "Prefetch cancelled");
        let directory = tempfile::Builder::new()
            .prefix("develop-prefetch-")
            .tempdir_in(&state.cache)?;
        let editable = if selected && uses_raw_worker(&request.source) {
            crate::develop_worker::try_prefetch_selected(&request.source, None, settings, cancelled)?
        } else { None };
        let frame = if let Some((rendered, info)) = editable {
            write_frame(directory.path(), rendered, info)?
        } else if cfg!(test) && std::env::var_os("AE_TEST_EXECUTABLE").is_none() {
            render_worker(&request.source, directory.path(), settings, None)?
        } else {
            let recipe = directory.path().join("recipe.json");
            std::fs::write(&recipe, serde_json::to_vec(settings)?)?;
            let mut command = std::process::Command::new(media::worker_executable()?);
            command
                .arg("--develop-prefetch")
                .arg(&request.source)
                .arg(directory.path())
                .arg(recipe)
                .env("OMP_NUM_THREADS", "2")
                .env("OMP_MAX_ACTIVE_LEVELS", "1");
            media::run_worker(command, None, cancelled)?
        };
        ensure!(!cancelled(), "Prefetch cancelled");
        let current = state.with_catalog(|catalog| state.original(catalog, request.id))?;
        ensure!(current.image == request.source_key, "生成中に原本が変更されました。");
        Ok((directory, frame))
    })?;
    Ok(Entry {
        key: request.image.clone(),
        store: state.library.clone(),
        directory,
        frame,
    })
}

pub(super) fn render_worker(
    source: &Path,
    directory: &Path,
    settings: &Settings,
    gain: Option<f32>,
) -> Result<DevelopedPreview> {
    settings.validate()?;
    let with_tiff = || -> Result<_> {
        let base = engine::prepare_with_camera_saturation(source, 1600, gain)?;
        let rendered = engine::render(&base, settings, &|| false)?;
        engine::write_base(&directory.join("base.tif"), &base)?;
        Ok((rendered, base.info))
    };
    let (rendered, info) = if openroom_media::is_raw(source) {
        engine::render_raw_display(source, 1600, settings, gain, &|| false)?
    } else {
        with_tiff()?
    };
    write_frame(directory, rendered, info)
}

fn write_frame(directory: &Path, rendered: engine::RenderedImage, mut info: BaseInfo) -> Result<DevelopedPreview> {
    let output = directory.join("preview.png");
    openroom_media::write_display_preview(&output, rendered.image)?;
    engine::refresh_raw_profile(&mut info);
    Ok(DevelopedPreview {
        region: None,
        crop_size: None,
        source_version: String::new(), // The parent attaches its validated source key on delivery.
        path: output.to_string_lossy().into_owned(),
        encoded: Vec::new(),
        image_bytes: std::fs::metadata(output)?.len(),
        info: rendered.info,
        base: info,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "requires AE_PREVIEW_PHOTO and the built AE_TEST_EXECUTABLE"]
    fn raw_prefetch_matches_foreground_and_cancellation_removes_worker_outputs() {
        let (_directory, state, _) = super::super::tests::fixture();
        let original = PathBuf::from(std::env::var_os("AE_PREVIEW_PHOTO").unwrap());
        assert!(std::env::var_os("AE_TEST_EXECUTABLE").is_some());
        let source = state
            .db
            .parent()
            .unwrap()
            .join("photos")
            .join(original.file_name().unwrap());
        std::fs::copy(&original, &source).unwrap();
        let mut catalog = Catalog::open(&state.db).unwrap();
        catalog
            .scan(&std::sync::atomic::AtomicBool::new(false), |_| {})
            .unwrap();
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
        let settings = Settings {
            contrast: 12.,
            saturation: 8.,
            ..Default::default()
        };
        let develop = DevelopState::new().unwrap();
        let started = std::time::Instant::now();
        let cold = tauri::async_runtime::block_on(preview_inner(
            &state,
            &develop,
            id,
            settings.clone(),
            1600,
        ))
        .unwrap();
        let cold_ms = started.elapsed().as_secs_f64() * 1000.;
        let expected = image::open(&cold.path).unwrap().into_rgba8();
        let request = request(&state, id, &settings, 1600)
        .unwrap();
        let cancelled_at = std::time::Instant::now();
        assert!(
            prepare(&state, &request, &settings, false, &|| cancelled_at.elapsed()
                > Duration::from_millis(50))
            .is_err()
        );
        assert!(cancelled_at.elapsed() < Duration::from_secs(5));
        develop.prefetch.replace(vec![id]).unwrap();
        let entry = prepare(&state, &request, &settings, true, &|| false).unwrap();
        {
            assert!(!entry.directory.path().join("base.tif").exists());
            assert!(!entry.directory.path().join("recipe.json").exists());
            assert!(crate::develop_worker::display_loaded(&request.source));
        }
        develop
            .prefetch
            .publish(id, &develop.prefetch.flight(id, &request), entry);
        *develop.resident.lock().unwrap() = None;
        let started = std::time::Instant::now();
        let warm =
            tauri::async_runtime::block_on(preview_inner(&state, &develop, id, settings, 1600))
                .unwrap();
        let warm_ms = started.elapsed().as_secs_f64() * 1000.;
        let png = warm.encoded;
        assert_eq!(
            image::load_from_memory(&png).unwrap().into_rgba8(),
            expected
        );
        develop.shutdown();
        assert!(!std::fs::read_dir(&state.cache).unwrap().any(|entry| {
            entry
                .unwrap()
                .file_name()
                .to_string_lossy()
                .starts_with("develop-prefetch-")
        }));
        assert_eq!(
            std::fs::read(original).unwrap(),
            std::fs::read(source).unwrap()
        );
        assert_eq!(catalog.develop_recipe(id).unwrap().1, 0);
        println!(
            "prefetch: cold={cold_ms:.1}ms warm={warm_ms:.1}ms; identical pixels, original unchanged, no temporary files"
        );
    }

    #[test]
    fn queue_waits_for_foreground_and_keeps_only_the_latest_window() {
        let (_directory, state, id) = super::super::tests::fixture();
        let source = Catalog::open(&state.db).unwrap().source_path(id).unwrap();
        for index in 1..7 {
            std::fs::copy(&source, source.with_file_name(format!("photo-{index}.png"))).unwrap();
        }
        let mut catalog = Catalog::open(&state.db).unwrap();
        catalog
            .scan(&std::sync::atomic::AtomicBool::new(false), |_| {})
            .unwrap();
        let ids: Vec<_> = catalog
            .page(&Default::default(), 10, None)
            .unwrap()
            .items
            .into_iter()
            .map(|photo| photo.id)
            .collect();
        let prefetch = Arc::new(Prefetch::default());
        assert!(start((*state).clone(), prefetch.clone(), vec![id; 8]).is_err());
        assert!(start((*state).clone(), prefetch.clone(), vec![id, id]).is_err());
        assert!(start((*state).clone(), prefetch.clone(), vec![0]).is_err());
        let foreground = state.library.updates.foreground();
        start((*state).clone(), prefetch.clone(), ids.clone()).unwrap();
        std::thread::sleep(Duration::from_millis(1100));
        assert!(prefetch.selection.lock().unwrap().ready.is_empty());
        drop(foreground);
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while prefetch.selection.lock().unwrap().ready.len() != 7 {
            assert!(
                std::time::Instant::now() < deadline,
                "prefetch queue did not resume"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
        start((*state).clone(), prefetch.clone(), vec![id]).unwrap();
        assert_eq!(prefetch.selection.lock().unwrap().ready.len(), 1);
        start((*state).clone(), prefetch.clone(), vec![]).unwrap();
        tauri::async_runtime::block_on(prefetch.shutdown());
        assert!(prefetch.selection.lock().unwrap().ready.is_empty());
        assert!(!std::fs::read_dir(&state.cache).unwrap().any(|entry| {
            entry
                .unwrap()
                .file_name()
                .to_string_lossy()
                .starts_with("develop-prefetch-")
        }));
    }

    #[test]
    fn background_queue_skips_a_busy_foreground_flight() {
        let (_directory, state, id) = super::super::tests::fixture();
        let cache = Arc::new(Prefetch::default());
        let request = request(&state, id, &Settings::default(), 1600).unwrap();
        let flight = cache.flight(id, &request);
        let _owner = flight.lock.blocking_lock();
        let foreground = state.library.updates.foreground();
        start((*state).clone(), cache.clone(), vec![id]).unwrap();
        tauri::async_runtime::block_on(async {
            tokio::time::timeout(Duration::from_secs(5), async {
                while cache.job.try_lock().is_ok() {
                    tokio::task::yield_now().await;
                }
                drop(foreground);
                let _done = cache.job.lock().await;
            }).await.expect("prefetch waited for a foreground flight");
        });
        assert!(cache.get(id, &request).is_none());
    }

    #[test]
    fn prefetch_rejects_a_source_replaced_after_the_request() {
        let (_directory, state, id) = super::super::tests::fixture();
        let settings = Settings::default();
        let request = request(&state, id, &settings, 1600).unwrap();
        let replacement = request.source.with_file_name("replacement.png");
        image::RgbaImage::from_pixel(67, 37, image::Rgba([10, 20, 30, 255]))
            .save(&replacement)
            .unwrap();
        std::fs::rename(replacement, &request.source).unwrap();
        assert!(prepare(&state, &request, &settings, true, &|| false).is_err());
    }

    #[test]
    fn prefetch_reuses_exact_pixels_and_rejects_changed_settings_or_source() {
        let (_directory, state, id) = super::super::tests::fixture();
        let develop = DevelopState::new().unwrap();
        let settings = Settings {
            exposure: 0.5,
            ..Default::default()
        };
        let make_request = |settings: &Settings| {
            request(&state, id, settings, 1600)
            .unwrap()
        };
        let request = make_request(&settings);
        let original = std::fs::read(&request.source).unwrap();
        develop.prefetch.replace(vec![id]).unwrap();
        let entry = prepare(&state, &request, &settings, true, &|| false).unwrap();
        let expected = std::fs::read(entry.directory.path().join("preview.png")).unwrap();
        let temporary = entry.directory.path().to_owned();
        // A damaged editable TIFF must not hide an otherwise valid prefetched PNG.
        std::fs::write(temporary.join("base.tif"), b"damaged").unwrap();
        develop
            .prefetch
            .publish(id, &develop.prefetch.flight(id, &request), entry);
        // A hit must not enter the normal decoder queue.
        let _busy = tauri::async_runtime::block_on(develop.jobs.clone().acquire_owned()).unwrap();
        let frame = tauri::async_runtime::block_on(preview_inner(
            &state,
            &develop,
            id,
            settings.clone(),
            1600,
        ))
        .unwrap();
        let png = frame.encoded;
        assert_eq!(png, expected);
        assert_eq!(
            image::load_from_memory(&png).unwrap().into_rgba8(),
            engine::render(
                &engine::prepare(&request.source, 1600).unwrap(),
                &settings,
                &|| false
            )
            .unwrap()
            .image
        );
        // Display succeeds independently of asynchronously loading the editable base.
        assert!(
            develop
                .prefetch
                .get(id, &make_request(&Settings::default()))
                .is_none()
        );
        let entry = prepare(&state, &request, &settings, true, &|| false).unwrap();
        develop
            .prefetch
            .publish(id, &develop.prefetch.flight(id, &request), entry);
        image::RgbaImage::from_pixel(68, 37, image::Rgba([10, 20, 30, 255]))
            .save(&request.source)
            .unwrap();
        assert!(develop.prefetch.get(id, &make_request(&settings)).is_none());
        std::fs::write(&request.source, original).unwrap();
        // Editors can atomically replace a file while preserving its name, size and timestamp.
        let before = make_request(&settings);
        let replacement = request.source.with_extension("replacement");
        std::fs::copy(&request.source, &replacement).unwrap();
        let time = std::fs::metadata(&request.source).unwrap().modified().unwrap();
        std::fs::File::options().write(true).open(&replacement).unwrap().set_modified(time).unwrap();
        std::fs::rename(&replacement, &request.source).unwrap();
        assert_ne!(before.image, make_request(&settings).image);
        assert_eq!(
            Catalog::open(&state.db)
                .unwrap()
                .develop_recipe(id)
                .unwrap()
                .1,
            0
        );
        develop.shutdown();
        assert!(!temporary.exists());
    }

    #[test]
    fn foreground_joins_running_prefetch_and_cancelled_waiters_release() {
        let (_directory, state, id) = super::super::tests::fixture();
        let develop = DevelopState::new().unwrap();
        let settings = Settings::default();
        let request = request(&state, id, &settings, 1600)
        .unwrap();
        // Force a cold request: without the published entry this consumer would need a new decoder.
        std::fs::remove_file(&request.base).unwrap();
        std::fs::remove_file(&request.base_info).unwrap();
        develop.prefetch.replace(vec![id]).unwrap();
        let flight = develop.prefetch.flight(id, &request);
        tauri::async_runtime::block_on(async {
            let owner = flight.lock.lock().await;
            let foreground = preview_inner(&state, &develop, id, settings.clone(), 1600);
            tokio::pin!(foreground);
            assert!(
                tokio::time::timeout(Duration::from_millis(100), &mut foreground)
                    .await
                    .is_err()
            );
            develop.generation.fetch_add(1, Ordering::SeqCst);
            assert!(
                tokio::time::timeout(Duration::from_secs(2), foreground)
                    .await
                    .unwrap()
                    .is_err()
            );
            let failed = preview_inner(&state, &develop, id, settings.clone(), 1600);
            tokio::pin!(failed);
            assert!(
                tokio::time::timeout(Duration::from_millis(100), &mut failed)
                    .await
                    .is_err()
            );
            *flight.error.lock().unwrap() = Some("decoder failed".into());
            drop(owner);
            assert_eq!(failed.await.err().as_deref(), Some("decoder failed"));
            let owner = flight.lock.lock().await;
            *flight.error.lock().unwrap() = None;
            // Only the original owner prepares pixels. The foreground cannot use its normal decoder.
            let _blocked = develop.jobs.acquire().await.unwrap();
            let consumer = preview_inner(&state, &develop, id, settings.clone(), 1600);
            tokio::pin!(consumer);
            assert!(
                tokio::time::timeout(Duration::from_millis(100), &mut consumer)
                    .await
                    .is_err()
            );
            let entry = prepare(&state, &request, &settings, true, &|| false).unwrap();
            develop
                .prefetch
                .publish(id, &develop.prefetch.flight(id, &request), entry);
            drop(owner);
            assert!(
                !tokio::time::timeout(Duration::from_secs(2), consumer)
                    .await
                    .unwrap()
                    .unwrap()
                    .encoded
                    .is_empty()
            );
        });
        develop.shutdown();
    }

    #[test]
    fn leaving_window_discards_results_and_late_completion_cannot_restore_them() {
        let (_directory, state, id) = super::super::tests::fixture();
        let cache = Prefetch::default();
        let settings = Settings::default();
        let request = request(&state, id, &settings, 1600)
        .unwrap();
        cache.replace(vec![id]).unwrap();
        let flight = cache.flight(id, &request);
        let entry = prepare(&state, &request, &settings, true, &|| false).unwrap();
        let directory = entry.directory.path().to_owned();
        cache.publish(id, &flight, entry);
        assert!(cache.replace(vec![id]).is_none());
        cache.replace(vec![id, id + 1]);
        assert!(
            directory.exists(),
            "overlapping neighbors should survive navigation"
        );
        cache.replace(vec![id + 1]);
        assert!(!directory.exists(), "out-of-window data must be deleted");
        let late = prepare(&state, &request, &settings, true, &|| false).unwrap();
        let late_directory = late.directory.path().to_owned();
        cache.replace(vec![id]);
        cache.publish(id, &flight, late);
        assert!(!late_directory.exists());
        assert!(cache.get(id, &request).is_none());
        assert!(prepare(&state, &request, &settings, true, &|| true).is_err());
        assert!(!std::fs::read_dir(&state.cache).unwrap().any(|entry| {
            entry
                .unwrap()
                .file_name()
                .to_string_lossy()
                .starts_with("develop-prefetch-")
        }));
    }
}
