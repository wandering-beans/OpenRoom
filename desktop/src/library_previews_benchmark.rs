// Run with a disposable AE_BENCH_DB copy and AE_TEST_EXECUTABLE pointing at the matching Release worker.
use super::*;
use std::sync::Arc;
use std::time::{Duration, Instant};

fn state(directory: &Path) -> AppState {
    std::fs::create_dir_all(directory).unwrap();
    let db = directory.join("catalog.db");
    if !db.exists() {
        std::fs::copy(std::env::var_os("AE_BENCH_DB").unwrap(), &db).unwrap();
    }
    let library = Arc::new(Store::new(&db).unwrap());
    let cache = library.directory.join("working");
    std::fs::create_dir_all(&cache).unwrap();
    AppState {
        renderer: crate::Renderer::new(&cache).unwrap(),
        db,
        cache,
        library,
        scanning: Arc::new(AtomicBool::new(false)),
        cancel: Arc::new(AtomicBool::new(false)),
        thumbs: Arc::new(tokio::sync::Semaphore::new(3)),
        previews: Arc::new(tokio::sync::Semaphore::new(1)),
        preview_version: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
        catalogs: Default::default(),
        metadata_jobs: Arc::new(tokio::sync::Semaphore::new(1)),
        metadata_version: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
    }
}

#[test]
#[ignore = "requires AE_BENCH_DB with a completed catalog and its previews"]
fn reopen_completed_catalog_without_rendering_or_cache_growth() {
    let dir = tempfile::tempdir().unwrap();
    let original = PathBuf::from(std::env::var_os("AE_BENCH_DB").unwrap());
    copy(&original, &dir.path().join("catalog.db")).unwrap();
    let snapshot = |store: &Store| {
        assert!(!store.usage.lock().unwrap().inventoried, "viewing stored images triggered a quota inventory");
        let mut paths = Vec::new();
        for folder in ["large", "thumbnails"] {
            files(&store.directory.join(folder), &mut paths).unwrap();
        }
        paths.into_iter().map(|path| {
            let data = std::fs::read(&path).unwrap();
            (path, (data.len(), crc32fast::hash(&data)))
        }).collect::<std::collections::BTreeMap<_, _>>()
    };
    let before = snapshot(&state(dir.path()).library);
    assert!(!before.is_empty());
    for run in 1..=3 {
        let state = state(dir.path());
        let catalog = Catalog::open(&state.db).unwrap();
        assert_eq!(prepare_pending(&state, |_| {}).unwrap().total, 0);
        let mut after = 0;
        let mut viewed = 0;
        loop {
            let ids = catalog.preview_items(None, after).unwrap();
            let Some(&last) = ids.last() else { break };
            for id in ids {
                let thumbnail = state.library.early_preview(&catalog, id, false, None).unwrap().unwrap();
                let path = Path::new(thumbnail["path"].as_str().unwrap());
                openroom_media::preview::read_thumbnail(path).unwrap();
                let large = tauri::async_runtime::block_on(crate::preview_inner(&state, id, true, Some(1600), None)).unwrap();
                let display = dir.path().join("display.png");
                let info = openroom_media::render(Path::new(&large.path), &display, 1600).unwrap();
                assert_eq!((info.render_width, info.render_height), (large.render_width, large.render_height));
                std::fs::remove_file(display).unwrap();
                viewed += 1;
            }
            after = last;
        }
        assert!(viewed > 0 && state.library.counts.lock().unwrap().is_empty());
        assert_eq!(snapshot(&state.library), before);
        let bytes: usize = before.values().map(|(bytes, _)| *bytes).sum();
        println!("Reopen {run}: {viewed} photos, {} files, {bytes} bytes, zero renders", before.len());
    }
}

#[test]
#[ignore = "measures a disposable copy of an AE_BENCH_DB catalog with complete preview pairs"]
fn remove_individual_photos_without_inventorying_the_catalog() {
    let dir = tempfile::tempdir().unwrap();
    let original = PathBuf::from(std::env::var_os("AE_BENCH_DB").unwrap());
    copy(&original, &dir.path().join("catalog.db")).unwrap();
    let state = state(dir.path());
    let catalog = Catalog::open(&state.db).unwrap();
    let ids = catalog.preview_items(None, 0).unwrap();
    assert!(ids.len() > 6);
    let pair = |id| {
        let record = catalog.library_preview(id).unwrap().unwrap();
        let images: Images = serde_json::from_str(record.data.as_deref().unwrap()).unwrap();
        [384, 1600].map(|bound| state.library.path(images.disk_stamp(&record.stamp), &images.extension, bound, &images.render_version))
    };
    let retained = pair(ids[6]);
    for &id in &ids[..6] {
        let paths = pair(id);
        assert!(paths.iter().all(|p| p.is_file()));
        let started = Instant::now();
        let selection = openroom_catalog::removal::Removal::Photos { ids: vec![id] };
        assert_eq!(state.library.remove_catalog_items(&state, &selection).unwrap(), 1);
        println!("remove {id}: {:.2} ms", started.elapsed().as_secs_f64() * 1000.);
        assert!(paths.iter().all(|p| !p.exists()) && retained.iter().all(|p| p.is_file()));
        assert!(!state.library.usage.lock().unwrap().inventoried);
    }
    let mut usage = state.library.usage.lock().unwrap();
    let started = Instant::now();
    usage.inventory(&state.library.directory).unwrap();
    println!("first quota inventory: {} files, {:.2} ms", usage.files.len(), started.elapsed().as_secs_f64() * 1000.);
}

#[test]
#[ignore = "reads opt-in NAS sample catalog; writes only the designated temporary output"]
fn nas_pipeline() {
    let output = PathBuf::from(std::env::var_os("AE_BENCH_OUTPUT").unwrap());
    assert!(!output.exists(), "use a new benchmark output directory");
    let state = state(&output.join("bulk"));
    let catalog = Catalog::open(&state.db).unwrap();
    let ids = catalog.preview_items(None, 0).unwrap();
    assert_eq!(ids.len(), 12);
    let started = Instant::now();
    let mut availability = std::collections::BTreeMap::new();
    let done = AtomicBool::new(false);
    let report = std::thread::scope(|scope| {
        let job = scope.spawn(|| {
            let result = prepare(&state, None, |_| {}).unwrap();
            done.store(true, Ordering::SeqCst);
            result
        });
        while !done.load(Ordering::SeqCst) {
            for id in &ids {
                if !availability.contains_key(id)
                    && state
                        .library
                        .lookup_stored(&catalog, *id, 384)
                        .unwrap()
                        .is_some()
                {
                    availability.insert(*id, started.elapsed().as_secs_f64() * 1000.);
                }
            }
            assert!(started.elapsed() < Duration::from_secs(180));
            std::thread::sleep(Duration::from_millis(2));
        }
        job.join().unwrap()
    });
    let total_ms = started.elapsed().as_secs_f64() * 1000.;
    assert_eq!((report.ready, report.generated, report.failed), (12, 12, 0));
    let started = Instant::now();
    assert_eq!(prepare(&state, None, |_| {}).unwrap().generated, 0);
    let reuse_ms = started.elapsed().as_secs_f64() * 1000.;
    let mut selected = Vec::new();
    for id in &ids {
        let directory = output.join(format!("selected-{id}"));
        let state = self::state(&directory);
        let catalog = Catalog::open(&state.db).unwrap();
        let started = Instant::now();
        let done = AtomicBool::new(false);
        let _viewer = state.library.subscribe(*id, 1600);
        let ready = std::thread::scope(|scope| {
            let job = scope.spawn(|| {
                state.library.generate_explicit(&state, *id).unwrap();
                done.store(true, Ordering::SeqCst);
            });
            let ready = loop {
                if let Some(preview) = state.library.early_preview(&catalog, *id, true, None).unwrap() {
                    break (started.elapsed().as_secs_f64() * 1000., preview);
                }
                if done.load(Ordering::SeqCst) {
                    break (
                        started.elapsed().as_secs_f64() * 1000.,
                        serde_json::to_value(
                            state
                                .library
                                .lookup_stored(&catalog, *id, 1600)
                                .unwrap()
                                .unwrap(),
                        )
                        .unwrap(),
                    );
                }
                assert!(started.elapsed() < Duration::from_secs(60));
                std::thread::sleep(Duration::from_millis(2));
            };
            job.join().unwrap();
            ready
        });
        let finished_ms = started.elapsed().as_secs_f64() * 1000.;
        let final_preview = state
            .library
            .lookup_stored(&catalog, *id, 1600)
            .unwrap()
            .unwrap();
        std::fs::copy(&final_preview.path, directory.join("final.avif")).unwrap();
        let decoded = directory.join("decoded.tif");
        openroom_media::render(Path::new(&final_preview.path), &decoded, 1600).unwrap();
        let pixels = openroom_media::preview::read_srgb(&decoded).unwrap();
        std::fs::write(directory.join("pixels.rgb"), pixels.as_raw()).unwrap();
        if let Some(inline) = ready.1["inline_image"].as_str() {
            use base64::Engine;
            let png = base64::engine::general_purpose::STANDARD
                .decode(inline.strip_prefix("data:image/png;base64,").unwrap())
                .unwrap();
            std::fs::write(directory.join("early.png"), png).unwrap();
        }
        selected.push(serde_json::json!({"id":id,"ready_ms":ready.0,"finished_ms":finished_ms,"inline":ready.1["inline_image"].is_string(),"dimensions":[pixels.width(),pixels.height()]}));
    }
    let result = serde_json::json!({"bulk_ms":total_ms,"thumbnail_ready_ms":availability,"cached_bulk_ms":reuse_ms,"selected":selected});
    std::fs::write(
        output.join("results.json"),
        serde_json::to_vec_pretty(&result).unwrap(),
    )
    .unwrap();
    println!("{result}");
}

#[cfg(ai_denoise)]
#[test]
#[ignore = "requires AE_PREVIEW_PHOTO (Bayer RAW) and matching AE_TEST_EXECUTABLE with model"]
fn denoise_strength_reuses_inference_and_discards_private_files() {
    use crate::ai_denoise::*;
    use tauri::Manager;
    let (_dir, state, root) = super::tests::fixture();
    let source = root.join("strength.NEF");
    std::fs::copy(std::env::var_os("AE_PREVIEW_PHOTO").unwrap(), &source).unwrap();
    let mut catalog = Catalog::open(&state.db).unwrap();
    catalog.scan(&AtomicBool::new(false), |_| {}).unwrap();
    let id = catalog.page(&openroom_catalog::Query {text:"strength.NEF".into(), ..Default::default()}, 1, None).unwrap().items[0].id;
    let app = tauri::test::mock_builder().manage(state).manage(DenoiseState::default())
        .build(tauri::test::mock_context(tauri::test::noop_assets())).unwrap();
    let preview = |strength, token: String, previous, method| {
        let started = Instant::now();
        let result = tauri::async_runtime::block_on(preview_ai_denoise(
            app.state(), app.state(), id, token, previous, Some(strength), method, Default::default(),
        )).unwrap();
        let json = serde_json::to_value(result).unwrap();
        println!("strength={strength} seconds={:.2} metrics={}", started.elapsed().as_secs_f64(), json["metrics"]);
        json
    };
    let first_token = "a".repeat(36);
    let next_token = "b".repeat(36);
    let first = preview(60, first_token.clone(), None, None);
    assert!(first["metrics"]["tiles"].as_u64().unwrap() > 0);
    let path = |frame: &serde_json::Value, name: &str| PathBuf::from(frame[name].as_str().unwrap());
    let before = std::fs::read(path(&first, "before")).unwrap();
    let first_after = crc32fast::hash(&std::fs::read(path(&first, "after")).unwrap());
    let second = preview(80, next_token.clone(), Some(first_token), None);
    assert_eq!(second["metrics"]["tiles"], 0);
    assert_eq!(second["metrics"]["provider"], "cached");
    assert!(!path(&first, "before").exists());
    assert!(std::fs::read(path(&second, "before")).unwrap() == before);
    let after = std::fs::read(path(&second, "after")).unwrap();
    assert_ne!(crc32fast::hash(&after), first_after);
    // A fresh 80% trial is the reference for the exact comparison pixels.
    let fresh_token = "c".repeat(36);
    let fresh = preview(80, fresh_token.clone(), None, None);
    assert!(fresh["metrics"]["tiles"].as_u64().unwrap() > 0);
    assert!(std::fs::read(path(&fresh, "after")).unwrap() == after);
    assert!(tauri::async_runtime::block_on(accept_ai_denoise(app.state(), app.state(), id, next_token)).is_err());
    // Switching methods may reuse the reference, never the filtered pixels.
    let analytic = Some(openroom_catalog::DenoiseMethod::Analytic);
    let math = preview(80, "d".repeat(36), Some(fresh_token), analytic);
    assert_eq!(math["metrics"]["provider"], "analytic");
    assert!(std::fs::read(path(&math, "before")).unwrap() == before);
    assert!(!path(&fresh, "after").parent().unwrap().exists());
    let cached = preview(60, "e".repeat(36), Some("d".repeat(36)), analytic);
    assert_eq!(cached["metrics"]["provider"], "cached");
    assert!(!path(&math, "after").parent().unwrap().exists());
    let last_token = "f".repeat(36);
    let last = preview(80, last_token.clone(), Some("e".repeat(36)), None);
    assert!(last["metrics"]["tiles"].as_u64().unwrap() > 0);
    assert!(std::fs::read(path(&last, "after")).unwrap() == after);
    assert!(!path(&cached, "after").parent().unwrap().exists());
    let saved = tauri::async_runtime::block_on(accept_ai_denoise(app.state(), app.state(), id, last_token)).unwrap();
    assert!(catalog.source_path(saved).unwrap().is_file());
    assert!(!path(&last, "after").parent().unwrap().exists());
}
