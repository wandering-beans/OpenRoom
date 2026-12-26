use super::*;
use openroom_catalog::{Annotation, AnnotationPatch, Catalog, HistoryEdit, Query};
use std::sync::atomic::{AtomicUsize, Ordering};

fn fixture() -> (tempfile::TempDir, Operations, Vec<i64>) {
    let directory = tempfile::tempdir().unwrap();
    let photos = directory.path().join("photos");
    let cache = directory.path().join("cache");
    std::fs::create_dir(&photos).unwrap();
    std::fs::create_dir(&cache).unwrap();
    for name in ["a.png", "b.png"] {
        image::RgbImage::from_pixel(32, 24, image::Rgb([50, 100, 150]))
            .save(photos.join(name))
            .unwrap();
    }
    let db = directory.path().join("catalog.db");
    let mut catalog = Catalog::open(&db).unwrap();
    catalog.add_root(&photos).unwrap();
    catalog.scan(&AtomicBool::new(false), |_| {}).unwrap();
    let ids = catalog
        .page(&Query::default(), 200, None)
        .unwrap()
        .items
        .into_iter()
        .map(|item| item.id)
        .collect();
    let state = AppState {
        library: Arc::new(crate::library_previews::Store::new(&db).unwrap()),
        db,
        cache: cache.clone(),
        renderer: crate::media::Renderer::new(&cache).unwrap(),
        scanning: Arc::new(AtomicBool::new(false)),
        cancel: Arc::new(AtomicBool::new(false)),
        thumbs: Arc::new(tokio::sync::Semaphore::new(1)),
        previews: Arc::new(tokio::sync::Semaphore::new(1)),
        preview_version: Arc::new(AtomicUsize::new(0)),
        catalogs: Default::default(),
        metadata_jobs: Arc::new(tokio::sync::Semaphore::new(1)),
        metadata_version: Arc::new(AtomicUsize::new(0)),
    };
    let operations = Operations {
        denoise: Default::default(),
        state: Arc::new(state),
        jobs: Arc::new(Jobs::default()),
        app: None,
        stop: CancellationToken::new(),
        reads: Arc::new(tokio::sync::Semaphore::new(1)),
    };
    (directory, operations, ids)
}
#[tokio::test]
async fn failed_restart_restores_only_a_previously_running_server() {
    for (running, success, enabled) in [
        (true, false, true),
        (true, true, true),
        (false, false, true),
        (true, false, false),
    ] {
        let (dir, operations, _) = fixture();
        let state = McpState::new(dir.path().into());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        *state.config.lock().unwrap() = Config { enabled: true, port: addr.port() };
        if running {
            let task = tauri::async_runtime::spawn(async move { let _ = listener.accept().await; });
            *state.running.lock().await = Some(Running { operations, task });
        }
        let mut resumed = false;
        let result = stop_for_exit(&state, async {
            assert!(state.running.lock().await.is_none());
            state.config.lock().unwrap().enabled = enabled;
            if success { Ok(()) } else { Err("launch failed".into()) }
        }, async |config| {
            assert_eq!(config.port, addr.port());
            let _rebound = tokio::net::TcpListener::bind(addr).await.unwrap();
            resumed = true;
        }).await;
        assert_eq!(result, if success { Ok(()) } else { Err("launch failed".into()) });
        assert_eq!(resumed, running && !success && enabled);
    }
}

#[test]
fn develop_patch_advertises_current_and_legacy_film_looks() {
    let tool = schemas::tools().iter().find(|tool| tool.name == "update_develop_settings").unwrap();
    let choices = tool.input_schema["properties"]["patch"]["properties"]["film_look"]["enum"]
        .as_array().unwrap();
    for (family, current) in [
        ("portra-400", 3), ("pro-400h", 2), ("tri-x-400", 3), ("velvia-50", 3),
        ("provia-100f", 2), ("ultramax-400", 3), ("gold-200", 2),
    ] {
        for version in 1..=current {
            let id = format!("{family}-v{version}");
            assert!(choices.contains(&json!(id)), "missing film look {id}");
        }
    }
    assert!(choices.contains(&Value::Null));
}

#[test]
fn authentication_rejects_foreign_origins_hosts_and_old_tokens() {
    let auth = Authentication {
        token: Arc::new("test-secret-abcdefghijklmnopqrstuvwxyz".into()),
        port: 39127,
        stop: CancellationToken::new(),
    };
    let mut headers = HeaderMap::new();
    headers.insert("host", "127.0.0.1:39127".parse().unwrap());
    assert_eq!(authorized(&headers, &auth), Err(StatusCode::UNAUTHORIZED));
    headers.insert(
        "authorization",
        format!("Bearer {}", auth.token).parse().unwrap(),
    );
    assert!(authorized(&headers, &auth).is_ok());
    headers.insert("origin", "https://untrusted.example".parse().unwrap());
    assert_eq!(authorized(&headers, &auth), Err(StatusCode::FORBIDDEN));
    headers.insert("origin", "http://127.0.0.1:39127".parse().unwrap());
    assert!(authorized(&headers, &auth).is_ok());
    headers.insert("host", "attacker.example:39127".parse().unwrap());
    assert_eq!(authorized(&headers, &auth), Err(StatusCode::FORBIDDEN));
    headers.insert("host", "127.0.0.1:39127".parse().unwrap());
    let rotated = Authentication {
        token: Arc::new("replacement-secret-abcdefghijklmnopqrstuvwxyz".into()),
        ..auth.clone()
    };
    assert_eq!(
        authorized(&headers, &rotated),
        Err(StatusCode::UNAUTHORIZED)
    );
    auth.stop.cancel();
    assert_eq!(
        authorized(&headers, &auth),
        Err(StatusCode::SERVICE_UNAVAILABLE)
    );
}
#[test]
fn partial_annotations_and_id_filter_preserve_other_values_and_rollback() {
    let (_directory, operations, ids) = fixture();
    let mut catalog = Catalog::open(&operations.state.db).unwrap();
    catalog
        .annotate(
            &ids,
            &Annotation {
                rating: 4,
                tags: vec!["旅行".into()],
                memo: "keep".into(),
            },
        )
        .unwrap();
    catalog
        .patch_annotations(
            &[ids[0]],
            &AnnotationPatch {
                memo: Some("changed".into()),
                ..Default::default()
            },
        )
        .unwrap();
    let detail = catalog.detail(ids[0]).unwrap();
    assert_eq!(detail.item.rating, 4);
    assert_eq!(detail.tags, vec!["旅行"]);
    assert_eq!(detail.memo, "changed");
    assert!(
        catalog
            .patch_annotations(
                &[ids[0], 999999],
                &AnnotationPatch {
                    memo: Some("wrong".into()),
                    ..Default::default()
                }
            )
            .is_err()
    );
    assert_eq!(catalog.detail(ids[0]).unwrap().memo, "changed");
    let query = Query {
        ids: vec![ids[1]],
        ..Default::default()
    };
    assert_eq!(catalog.count(&query).unwrap(), 1);
    assert_eq!(catalog.page(&query, 200, None).unwrap().items[0].id, ids[1]);
    catalog
        .patch_annotations(
            &[ids[0]],
            &AnnotationPatch {
                tags: Some(vec![]),
                ..Default::default()
            },
        )
        .unwrap();
    assert!(catalog.detail(ids[0]).unwrap().tags.is_empty());
}
#[tokio::test]
async fn search_defaults_to_an_exact_rating_and_pages_the_visible_rating_filter() {
    let (_directory, operations, ids) = fixture();
    let run = |name: &str, args| operations.execute(name.to_owned(), args);
    for (id, rating) in [(ids[0], 4), (ids[1], 5)] {
        run("update_photo_attributes", json!({"ids":[id],"rating":rating})).await.unwrap();
    }
    let default_mode = |name: &str| {
        let tool = schemas::tools().iter().find(|tool| tool.name == name).unwrap();
        &tool.input_schema["properties"]["query"]["properties"]["rating_mode"]["default"]
    };
    assert_eq!(default_mode("search_photos"), "eq");
    let exact = run("search_photos", json!({"query":{"rating":4}})).await.unwrap();
    assert_eq!(exact["items"].as_array().unwrap().len(), 1);
    assert_eq!(exact["items"][0]["id"], ids[0]);

    let query = json!({"rating":4,"rating_mode":default_mode("set_library_filter")});
    let first = run("search_photos", json!({"query":query,"limit":1})).await.unwrap();
    let next = run("search_photos", json!({"query":query,"limit":1,"cursor":first["next"]})).await.unwrap();
    assert_eq!(first["items"][0]["id"], ids[0]);
    assert_eq!(next["items"][0]["id"], ids[1]);
    assert!(next["next"].is_null());
}

#[tokio::test]
async fn edits_reject_invalid_values_and_stale_revisions_and_restore_history() {
    let (_directory, operations, ids) = fixture();
    let id = ids[0];
    let edit = |revision, patch| json!({"id":id,"expected_revision":revision,"patch":patch});
    assert!(
        operations
            .execute(
                "update_develop_settings".into(),
                edit(0, json!({"exposure":7}))
            )
            .await
            .is_err()
    );
    assert!(
        operations
            .execute(
                "update_develop_settings".into(),
                edit(0, json!({"expousure":1}))
            )
            .await
            .is_err()
    );
    let result = operations
        .execute(
            "update_develop_settings".into(),
            edit(0, json!({"exposure":1.25})),
        )
        .await
        .unwrap();
    assert_eq!(result["revision"], 1);
    assert!(
        operations
            .execute(
                "update_develop_settings".into(),
                edit(0, json!({"contrast":20}))
            )
            .await
            .is_err()
    );
    let history = Catalog::open(&operations.state.db)
        .unwrap()
        .develop_history(id, None)
        .unwrap();
    let initial = history.last().unwrap().id;
    operations
        .execute(
            "restore_develop_history".into(),
            json!({"id":id,"history_id":initial,"expected_revision":1}),
        )
        .await
        .unwrap();
    let result = operations
        .execute("get_develop_settings".into(), json!({"id":id}))
        .await
        .unwrap();
    assert_eq!(result["settings"]["exposure"], 0.0);
    assert_eq!(result["revision"], 2);
    let mut catalog = Catalog::open(&operations.state.db).unwrap();
    let edits = vec![
        (
            ids[0],
            HistoryEdit {
                recipe: "{\"version\":1,\"contrast\":20}".into(),
                label: "batch".into(),
            },
            2,
        ),
        (
            ids[1],
            HistoryEdit {
                recipe: "{\"version\":1,\"contrast\":20}".into(),
                label: "batch".into(),
            },
            99,
        ),
    ];
    assert!(catalog.save_develop_batch(&edits).is_err());
    assert_eq!(catalog.develop_recipe(ids[0]).unwrap().1, 2);
}
async fn finished(jobs: &Jobs, id: &str) -> jobs::Job {
    for _ in 0..200 {
        let job = jobs.get(id).unwrap();
        if job.status != "running" {
            return job;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    panic!("Job did not finish");
}
#[tokio::test]
async fn imports_snapshot_restore_and_backup_use_the_open_catalog() {
    let (directory, operations, ids) = fixture();
    let run = |name: &str, args| operations.execute(name.to_owned(), args);
    let imported = directory.path().join("single.png");
    std::fs::copy(directory.path().join("photos/a.png"), &imported).unwrap();
    let report = run("import_photos", json!({"paths":[imported]})).await.unwrap();
    assert_eq!(report["ids"].as_array().unwrap().len(), 1);
    let id = ids[0];
    let snapshot = run("save_snapshot", json!({"id":id, "name":"original"})).await.unwrap()["snapshot_id"].clone();
    run("rename_recipe", json!({"id":snapshot, "name":"initial"})).await.unwrap();
    let list = run("list_snapshots", json!({"id":id})).await.unwrap();
    assert_eq!(list["snapshots"][0]["name"], "initial");
    run("update_develop_settings", json!({"id":id, "expected_revision":0, "patch":{"contrast":15}})).await.unwrap();
    let sync = |revision, targets| json!({"id":id, "expected_revision":revision, "ids":targets, "fields":["contrast"]});
    assert!(run("sync_develop_settings", sync(0, vec![ids[1]])).await.is_err());
    assert!(run("sync_develop_settings", sync(1, vec![ids[1], i64::MAX])).await.is_err());
    assert_eq!(run("get_develop_settings", json!({"id":ids[1]})).await.unwrap()["revision"], 0);
    run("sync_develop_settings", sync(1, vec![ids[1]])).await.unwrap();
    assert_eq!(run("get_develop_settings", json!({"id":ids[1]})).await.unwrap()["settings"]["contrast"], 15.0);
    let restore = |id, revision| json!({"id":id, "snapshot_id":snapshot, "expected_revision":revision});
    assert!(run("restore_snapshot", restore(ids[1], 0)).await.is_err());
    assert!(run("restore_snapshot", restore(id, 0)).await.is_err());
    assert_eq!(run("restore_snapshot", restore(id, 1)).await.unwrap()["revision"], 2);
    assert_eq!(run("get_develop_settings", json!({"id":id})).await.unwrap()["settings"]["contrast"], 0.0);
    let history = run("list_develop_history", json!({"id":id})).await.unwrap()["history"][0]["id"].clone();
    run("rename_history", json!({"photo_id":id, "id":history, "name":"restored"})).await.unwrap();
    let backup = directory.path().join("copy.openroom");
    run("backup_catalog", json!({"destination":backup})).await.unwrap();
    assert!(run("backup_catalog", json!({"destination":backup})).await.is_err());
    run("delete_recipe", json!({"id":snapshot})).await.unwrap();
    assert_eq!(Catalog::open(&backup).unwrap().saved_recipes(Some(id)).unwrap().len(), 1);
}

#[tokio::test]
async fn export_returns_a_cancellable_job_before_accessing_the_source_volume() {
    let (directory, operations, ids) = fixture();
    let photos = directory.path().join("photos");
    let offline = directory.path().join("offline");
    let destination = directory.path().join("exports");
    std::fs::create_dir(&destination).unwrap();
    for cancel in [true, false] {
        std::fs::rename(&photos, &offline).unwrap();
        let job = operations.execute("start_export".into(),
            json!({"ids":ids,"format":"png","destination":destination})).await.unwrap();
        // This current-thread runtime has not yielded to the export worker yet.
        let id = job["id"].as_str().unwrap();
        if cancel {
            operations.jobs.cancel(id, &operations.state.library.batch_cancel).unwrap();
        }
        std::fs::rename(&offline, &photos).unwrap();
        let job = finished(&operations.jobs, id).await;
        if cancel {
            assert_eq!(job.status, "cancelled");
            assert_eq!(std::fs::read_dir(&destination).unwrap().count(), 0);
        } else {
            assert_eq!(job.status, "completed");
            let result = job.result.unwrap();
            assert_eq!(result["errors"], json!([]));
            assert_eq!(result["files"].as_array().unwrap().len(), ids.len());
        }
    }
}

#[tokio::test]
async fn export_keeps_queued_compressed_settings_and_reports_only_the_invalid_photo() {
    let (directory, operations, ids) = fixture();
    let dest = directory.path().join("exports");
    std::fs::create_dir(&dest).unwrap();
    let mut catalog = Catalog::open(&operations.state.db).unwrap();
    let rotated = format!(r#"{{"version":1,"quarter_turns":1}}{}"#, " ".repeat(4096));
    catalog.save_develop_recipe(ids[0], r#"{"version":1,"unknown":true}"#, 0).unwrap();
    catalog.save_develop_recipe(ids[1], &rotated, 0).unwrap();
    let job = operations.execute("start_export".into(),
        json!({"ids":ids,"format":"png","destination":dest,"naming":"photo"})).await.unwrap();
    // On the current-thread runtime these writes happen before the export worker starts.
    for &id in &ids {
        catalog.save_develop_recipe(id, r#"{"version":1}"#, 1).unwrap();
    }
    let result = finished(&operations.jobs, job["id"].as_str().unwrap()).await.result.unwrap();
    assert_eq!(result["errors"].as_array().unwrap().len(), 1);
    assert_eq!(result["errors"][0]["id"], ids[0]);
    let exported = dest.join("photo.png");
    assert_eq!(result["files"], json!([exported]));
    assert_eq!(image::image_dimensions(exported).unwrap(), (24, 32));
}

#[tokio::test]
async fn export_raw_and_named_files_preserve_existing_outputs() {
    let (directory, operations, ids) = fixture();
    let dest = directory.path().join("exports");
    std::fs::create_dir(&dest).unwrap();
    let raw = directory.path().join("test.dng");
    std::fs::write(&raw, b"sample RAW copy").unwrap();
    let imported = operations.execute("import_photos".into(), json!({"paths":[raw]})).await.unwrap();
    let cases = [
        (json!({"ids":imported["ids"], "format":"raw","destination":dest}), "test.dng", "test-1.dng"),
        (json!({"ids":[ids[0]],"format":"jpeg","destination":dest,"naming":"{seq}-{name}"}), "0001-a.jpg", "0001-a-1.jpg"),
    ];
    for (args, original, copy) in cases {
        let protected = dest.join(original);
        std::fs::write(&protected, b"existing").unwrap();
        let job = operations.execute("start_export".into(), args).await.unwrap();
        let result = finished(&operations.jobs, job["id"].as_str().unwrap()).await.result.unwrap();
        assert_eq!(result["errors"], json!([]));
        assert_eq!(std::fs::read(protected).unwrap(), b"existing");
        if copy.ends_with(".dng") { assert_eq!(std::fs::read(dest.join(copy)).unwrap(), std::fs::read(&raw).unwrap()); }
        else { assert_eq!(image::open(dest.join(copy)).unwrap().width(), 32); }
    }
}

async fn replace_queued_original(format: &str) {
    let (directory, operations, ids) = fixture();
    let folder = directory.path();
    let dest = folder.join("exports");
    std::fs::create_dir(&dest).unwrap();
    let replacement = folder.join("replacement.png");
    let (ids, second, first_output) = if format == "raw" {
        let first = folder.join("first.dng");
        let second = folder.join("second.dng");
        std::fs::write(&first, b"first").unwrap();
        std::fs::write(&second, b"original").unwrap();
        std::fs::write(&replacement, b"replaced").unwrap();
        let imported = operations.execute("import_photos".into(), json!({"paths":[first,second]})).await.unwrap();
        (imported["ids"].clone(), second, dest.join("first.dng"))
    } else {
        image::RgbImage::from_pixel(32, 24, image::Rgb([150, 100, 50])).save(&replacement).unwrap();
        (json!(ids), folder.join("photos/b.png"), dest.join(format!("a-{}-edited.png", ids[0])))
    };
    let before = second.metadata().unwrap();
    assert_eq!(replacement.metadata().unwrap().len(), before.len());
    std::fs::File::options().write(true).open(&replacement).unwrap()
        .set_modified(before.modified().unwrap()).unwrap();
    let job = operations.execute("start_export".into(),
        json!({"ids":ids,"format":format,"destination":dest})).await.unwrap();
    // On the current-thread runtime the job cannot start until we yield.
    std::fs::rename(replacement, second).unwrap();
    let job = finished(&operations.jobs, job["id"].as_str().unwrap()).await;
    assert_eq!(job.status, "completed");
    let result = job.result.unwrap();
    assert_eq!(result["files"], json!([first_output]));
    assert_eq!(result["errors"].as_array().unwrap().len(), 1);
    assert_eq!(result["errors"][0]["id"], ids[1]);
    assert!(result["errors"][0]["error"].as_str().unwrap().contains("原本が変更"));
    assert!(first_output.is_file());
    assert_eq!(std::fs::read_dir(dest).unwrap().count(), 1);
}

#[tokio::test]
async fn queued_raw_export_rejects_replacement() {
    replace_queued_original("raw").await;
}

#[tokio::test]
async fn queued_rendered_export_rejects_replacement() {
    replace_queued_original("png").await;
}

#[cfg(ai_denoise)]
#[tokio::test]
#[ignore = "requires AE_PREVIEW_PHOTO (Bayer or X-Trans RAW) and AE_TEST_EXECUTABLE"]
async fn denoise_trial_returns_png_and_accepts_only_its_own_photo() {
    use std::time::Duration;
    let (directory, operations, ids) = fixture();
    let raw = Path::new(&std::env::var_os("AE_PREVIEW_PHOTO").unwrap()).to_owned();
    let source = directory.path().join(raw.file_name().unwrap());
    std::fs::copy(&raw, &source).unwrap();
    let imported = operations.execute("import_photos".into(), json!({"paths":[source]})).await.unwrap();
    let id = &imported["ids"][0];
    assert!(operations.execute("start_denoise".into(), json!({"id":id,"method":"invalid"})).await.is_err());
    let options = json!({"id":id,"strength":50});
    let job = operations.execute("start_denoise".into(), options).await.unwrap();
    let result = tokio::time::timeout(Duration::from_secs(910), async {
        loop {
            let status = operations.jobs.get(job["id"].as_str().unwrap()).unwrap();
            if status.status != "running" {
                assert_eq!(status.status, "completed", "{:?}", status.error);
                break status.result.unwrap();
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    }).await.unwrap();
    assert_eq!(result["metrics"]["provider"], "analytic");
    assert_eq!(result["metrics"]["tiles"], 0);
    let token = &result["token"];
    for image in ["before","after"] {
        let response = operations.execute("denoise_comparison".into(), json!({"image":image,"token":token})).await.unwrap();
        use base64::Engine;
        let bytes = base64::engine::general_purpose::STANDARD.decode(response["image_base64"].as_str().unwrap()).unwrap();
        assert_eq!(image::guess_format(&bytes).unwrap(), image::ImageFormat::Png);
    }
    for action in ["accept","discard"] {
        assert!(operations.execute("finish_denoise".into(), json!({"id":ids[0],"action":action,"token":token})).await.is_err());
    }
    let copy = operations.execute("finish_denoise".into(), json!({"id":id,"action":"accept","token":token})).await.unwrap();
    assert_ne!(copy["id"], *id);
    let saved = Catalog::open(&operations.state.db).unwrap().source_path(copy["id"].as_i64().unwrap()).unwrap();
    assert!(saved.is_file() && saved.to_string_lossy().ends_with("-Analytic-Denoise.dng"));
    assert!(operations.execute("denoise_comparison".into(), json!({"image":"after","token":token})).await.is_err());
    assert_eq!(std::fs::read(raw).unwrap(), std::fs::read(source).unwrap());
}

#[tokio::test]
async fn cancelling_a_client_request_invalidates_its_local_approval() {
    let bridge = Arc::new(Bridge::default());
    let caller = bridge.clone();
    let client = CancellationToken::new();
    let cancel = client.clone();
    let task = tokio::spawn(async move {
        caller.request(None, "request_photo_removal".into(), json!({"ids":[1], "mode":"trash"}),
            CancellationToken::new(), cancel).await
    });
    tokio::task::yield_now().await;
    let id = bridge.queued()[0].id.clone();
    bridge.claim(&id).unwrap();
    client.cancel();
    assert!(bridge.begin(&id).is_err());
    assert!(task.await.unwrap().is_err());
    assert!(bridge.begin(&id).is_err());
}

#[test]
fn catalog_folder_removal_rejects_a_selection_changed_since_approval() {
    let (directory, operations, ids) = fixture();
    let mut catalog = Catalog::open(&operations.state.db).unwrap();
    let folder = openroom_catalog::removal::Removal::Folder {
        root_id: catalog.roots().unwrap()[0].id, path: String::new()
    };
    let approved = catalog.plan_trash(&folder).unwrap();
    let source = directory.path().join("photos/new.png");
    std::fs::copy(directory.path().join("photos/a.png"), &source).unwrap();
    catalog.scan(&AtomicBool::new(false), |_| {}).unwrap();
    let remove = |generation| operations.state.library.remove_catalog_items_at_generation(&operations.state, &folder, Some(generation));
    assert!(remove(approved.generation).is_err());
    assert_eq!(catalog.count(&Query::default()).unwrap(), ids.len() as i64 + 1);
    assert_eq!(remove(catalog.plan_trash(&folder).unwrap().generation).unwrap(), 3);
    assert!(source.is_file());
}

#[tokio::test]
async fn export_freezes_settings_preserves_originals_and_refuses_existing_output() {
    let (directory, operations, ids) = fixture();
    let source = directory.path().join("photos/a.png");
    let original = std::fs::read(&source).unwrap();
    let destination = directory.path().join("exports");
    std::fs::create_dir(&destination).unwrap();
    let input = json!({"ids":ids,"destination":destination,"format":"jpeg","options":{"quality":85,"long_edge":16}});
    let started = operations
        .execute("start_export".into(), input.clone())
        .await
        .unwrap();
    let job = finished(&operations.jobs, started["id"].as_str().unwrap()).await;
    assert_eq!(job.status, "completed");
    let result = job.result.unwrap();
    assert_eq!(result["files"].as_array().unwrap().len(), 2);
    assert!(result["errors"].as_array().unwrap().is_empty());
    let output = destination.join(format!("a-{}-edited.jpg", ids[0]));
    let before = std::fs::read(&output).unwrap();
    assert_eq!(image::open(&output).unwrap().width(), 16);
    let again = operations
        .execute("start_export".into(), input)
        .await
        .unwrap();
    let again = finished(&operations.jobs, again["id"].as_str().unwrap()).await;
    assert_eq!(again.result.unwrap()["errors"].as_array().unwrap().len(), 2);
    assert_eq!(std::fs::read(&source).unwrap(), original);
    assert_eq!(std::fs::read(output).unwrap(), before);

    std::fs::rename(source, directory.path().join("offline")).unwrap();
    let partial = operations.execute("start_export".into(),
        json!({"ids":ids,"destination":destination,"format":"png"})).await.unwrap();
    let job = finished(&operations.jobs, partial["id"].as_str().unwrap()).await;
    let result = job.result.unwrap();
    assert_eq!(result["errors"].as_array().unwrap().len(), 1);
    assert_eq!(result["errors"][0]["id"], ids[0]);
    assert_eq!(result["files"].as_array().unwrap().len(), 1);
    assert!(destination.join(format!("b-{}-edited.png", ids[1])).is_file());
}
#[tokio::test]
async fn scan_prepares_library_images_and_comparison_loads_both_cold_photos() {
    let (_directory, operations, ids) = fixture();
    operations.state.library.set_avif_supported(false);
    let (first, second) = tokio::join!(
        crate::preview_inner(&operations.state, ids[0], true, Some(1600), None),
        crate::preview_inner(&operations.state, ids[1], true, Some(1600), None),
    );
    assert_ne!(first.unwrap().path, second.unwrap().path);
    let catalog = Catalog::open(&operations.state.db).unwrap();
    for id in &ids {
        operations.state.library.invalidate(&catalog, *id, 1600).unwrap();
        operations.state.library.invalidate(&catalog, *id, 384).unwrap();
    }
    let job = operations.execute("start_scan".into(), json!({})).await.unwrap();
    let done = finished(&operations.jobs, job["id"].as_str().unwrap()).await;
    assert_eq!(done.status, "completed");
    assert_eq!(done.result.unwrap()["previews"]["generated"], 2);
    for id in ids {
        std::fs::remove_file(catalog.source_path(id).unwrap()).unwrap();
        for bound in [384, 1600] {
            assert!(operations.state.library.lookup(&catalog, id, bound).unwrap().is_some());
        }
    }
}
#[tokio::test]
async fn shutdown_cancels_the_mcp_scan_before_its_first_progress_event() {
    let (directory, operations, _) = fixture();
    let mut state = McpState::new(directory.path().into());
    state.jobs = operations.jobs.clone();
    *state.running.get_mut() = Some(Running {
        operations: operations.clone(),
        task: tauri::async_runtime::spawn(async {}),
    });
    let job = operations.execute("start_scan".into(), json!({})).await.unwrap();
    state.shutdown();
    let done = finished(&operations.jobs, job["id"].as_str().unwrap()).await;
    assert_eq!(done.status, "cancelled");
    assert_eq!(done.result.unwrap()["cancelled"], true);
    assert!(!operations.state.cancel.load(Ordering::SeqCst));

    // A retained, completed scan must not stop a subsequent GUI preview batch.
    operations.state.library.batch_cancel.store(false, Ordering::SeqCst);
    state.shutdown();
    assert!(!operations.state.library.batch_cancel.load(Ordering::SeqCst));
}

#[tokio::test]
async fn job_controls_do_not_require_an_accessible_catalog() {
    let (directory, mut operations, _) = fixture();
    Arc::get_mut(&mut operations.state).unwrap().db = directory.path().to_owned();
    let job = operations.jobs.start("test", None, |_, _| Ok(Value::Null)).unwrap();
    for name in ["get_job", "cancel_job"] {
        let reply = operations.execute(name.into(), json!({"job_id": job.id})).await.unwrap();
        assert_eq!(reply["id"], job.id);
    }
    assert!(job.cancel.load(Ordering::SeqCst));
}

#[tokio::test]
async fn cancellation_and_duplicate_jobs_are_reported() {
    let jobs = Arc::new(Jobs::default());
    let first = jobs
        .start("test", None, |cancel, _| {
            while !cancel.load(Ordering::SeqCst) {
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            Ok(json!({"stopped":true}))
        })
        .unwrap();
    assert!(jobs.start("test", None, |_, _| Ok(Value::Null)).is_err());
    let restarted = Arc::new(Jobs::default());
    let next = restarted.start("test", None, |_, _| Ok(Value::Null)).unwrap();
    assert_ne!(next.id, first.id);
    let batch_cancel = AtomicBool::new(false);
    assert!(restarted.cancel(&first.id, &batch_cancel).is_err());
    jobs.cancel(&first.id, &batch_cancel).unwrap();
    assert!(!batch_cancel.load(Ordering::SeqCst));
    let done = finished(&jobs, &first.id).await;
    assert_eq!(done.status, "cancelled");
    assert_eq!(done.result.unwrap()["stopped"], true);
}
#[tokio::test]
async fn disconnected_and_stopped_ui_requests_cannot_execute_later() {
    let bridge = Arc::new(Bridge::default());
    let caller = bridge.clone();
    let stop = CancellationToken::new();
    let request_stop = stop.clone();
    let task = tokio::spawn(async move {
        caller
            .request(
                None,
                "select_photos".into(),
                json!({"ids":[1]}),
                request_stop,
                CancellationToken::new(),
            )
            .await
    });
    tokio::task::yield_now().await;
    let id = bridge.queued()[0].id.clone();
    bridge.claim(&id).unwrap();
    stop.cancel();
    assert!(bridge.begin(&id).is_err());
    bridge.stop();
    assert!(task.await.unwrap().is_err());
    assert!(bridge.claim(&id).is_err());
    let caller = bridge.clone();
    let task = tokio::spawn(async move {
        caller
            .request(None, "set_view".into(), json!({}), CancellationToken::new(), CancellationToken::new())
            .await
    });
    tokio::task::yield_now().await;
    let id = bridge.queued()[0].id.clone();
    task.abort();
    let _ = task.await;
    assert!(bridge.claim(&id).is_err());
}
#[tokio::test]
async fn http_roundtrip_lists_tools_searches_previews_edits_and_exports() {
    let (directory, operations, ids) = fixture();
    let bridge = Arc::new(Bridge::default());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let handler = Handler {
        operations: operations.clone(),
        bridge: bridge.clone(),
    };
    let authentication = "test-only-http-credential";
    let router = router(handler, authentication.into(), port);
    let server = tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });
    // Simulate the UI acknowledgement only here; browser tests exercise the real JS gate.
    let ui_operations = operations.clone();
    let ui_bridge = bridge.clone();
    let ui = tokio::spawn(async move {
        loop {
            for request in ui_bridge.queued() {
                ui_bridge.claim(&request.id).unwrap();
                ui_bridge.begin(&request.id).unwrap();
                let result = ui_operations.execute(request.name, request.arguments).await;
                match result {
                    Ok(value) => ui_bridge.complete(&request.id, value, None).unwrap(),
                    Err(error) => {
                        let message = ui_bridge.operation_failed(&request.id, error);
                        ui_bridge.complete(&request.id, Value::Null, Some(message)).unwrap();
                    }
                }
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    });
    let client = reqwest::Client::new();
    let url = format!("http://127.0.0.1:{port}/mcp");
    assert_eq!(client.post(&url).send().await.unwrap().status(), 401);
    let rpc = |method: &str, params: Value| {
        client
            .post(&url)
            .bearer_auth(authentication)
            .header("Accept", "application/json, text/event-stream")
            .header("MCP-Protocol-Version", "2025-11-25")
            .json(&json!({"jsonrpc":"2.0","id":1,"method":method,"params":params}))
    };
    let initialize:Value=rpc("initialize",json!({"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"integration-test","version":"1"}})).send().await.unwrap().json().await.unwrap();
    assert!(initialize.get("result").is_some(), "{initialize}");
    let listed: Value = rpc("tools/list", json!({}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let offered = listed["result"]["tools"].as_array().unwrap();
    for name in ["request_photo_removal", "request_catalog_switch", "request_update", "preferences_action",
        "start_denoise", "denoise_comparison", "finish_denoise", "measure_photo", "save_snapshot", "set_library_filter"] {
        assert!(offered.iter().any(|tool| tool["name"] == name), "Missing {name}");
    }
    assert_eq!(offered.len(), schemas::tools().len());
    let search: Value = rpc(
        "tools/call",
        json!({"name":"search_photos","arguments":{"query":{},"limit":1}}),
    )
    .send()
    .await
    .unwrap()
    .json()
    .await
    .unwrap();
    assert_eq!(
        search["result"]["structuredContent"]["items"]
            .as_array()
            .unwrap()
            .len(),
        1,
        "{search}"
    );
    let preview:Value=rpc("tools/call",json!({"name":"preview_photo","arguments":{"id":ids[0],"bound":384,"patch":{"exposure":0.5}}})).send().await.unwrap().json().await.unwrap();
    assert_eq!(
        preview["result"]["content"][1]["type"], "image",
        "{preview}"
    );
    let edited:Value=rpc("tools/call",json!({"name":"update_develop_settings","arguments":{"id":ids[0],"expected_revision":0,"patch":{"exposure":0.5}}})).send().await.unwrap().json().await.unwrap();
    assert_eq!(
        edited["result"]["structuredContent"]["revision"], 1,
        "{edited}"
    );
    for (catalog, expected_revision, code) in [
        (directory.path().join("other.db"), 1, "catalog_changed"),
        (operations.state.db.clone(), 0, "revision_conflict"),
    ] {
        let rejected: Value = rpc("tools/call", json!({"name":"update_develop_settings",
            "arguments":{"expected_catalog":catalog, "id":ids[0], "expected_revision":expected_revision,"patch":{"exposure":2.0}}}))
            .send().await.unwrap().json().await.unwrap();
        assert_eq!(rejected["result"]["isError"], true);
        assert_eq!(rejected["result"]["structuredContent"]["code"], code);
    }
    let (saved, revision) = operations::settings(&Catalog::open(&operations.state.db).unwrap(), ids[0]).unwrap();
    assert_eq!((saved.exposure, revision), (0.5, 1));
    let exported:Value=rpc("tools/call",json!({"name":"start_export","arguments":{"ids":[ids[0]],"destination":directory.path(),"format":"png"}})).send().await.unwrap().json().await.unwrap();
    let job_id = exported["result"]["structuredContent"]["id"]
        .as_str()
        .unwrap();
    let job = finished(&operations.jobs, job_id).await;
    assert_eq!(job.status, "completed");
    assert_eq!(job.result.unwrap()["files"].as_array().unwrap().len(), 1);
    if let Some(cli) = std::env::var_os("OPENROOM_TEST_CLI") {
        let db = operations.state.db.clone();
        let image = directory.path().join("cli.jpg");
        let first = ids[0];
        tokio::task::spawn_blocking(move || {
            let run = |args: &[&str], expected| -> Value {
                let output = std::process::Command::new(&cli)
                    .args(["--port", &port.to_string()])
                    .args(args)
                    .env("OPENROOM_MCP_TOKEN", authentication)
                    .output()
                    .unwrap();
                assert_eq!(output.status.code(), Some(expected), "{args:?}: {}", String::from_utf8_lossy(&output.stderr));
                let body = if output.stdout.is_empty() { output.stderr } else { output.stdout };
                serde_json::from_slice(&body).unwrap()
            };
            let listed = run(&["tools"], 0);
            for (item, tool) in listed.as_array().unwrap().iter().zip(schemas::tools()) {
                assert_eq!(item["name"], tool.name.as_ref());
                let description = run(&["describe", &tool.name], 0);
                assert_eq!(description["inputSchema"], json!(tool.input_schema));
            }
            assert_eq!(listed.as_array().unwrap().len(), schemas::tools().len());
            let preview = |arguments: Value, path: &Path| {
                let args = arguments.to_string();
                let result = run(&["preview_photo", "--json", &args, "--out", path.to_str().unwrap()], 0);
                assert_eq!(result["revision"], 1);
                assert!(std::fs::read(path).unwrap().starts_with(&[0xff, 0xd8]));
                image::open(path).unwrap().to_rgb8().get_pixel(8, 8).0
            };
            let base = preview(json!({"id":first,"bound":384}), &image.with_file_name("base.jpg"));
            let grading = [[0.0_f32; 3], [210.0, 65.0, 0.0], [0.0; 3], [0.0; 3]];
            let graded = preview(json!({"id":first,"bound":384,"patch":{"grading":grading}}), &image);
            assert_ne!(base, graded, "changing only midtone grading should change the rendered pixels");
            let edit = json!({"id":first,"expected_revision":1,"patch":{"grading":grading}}).to_string();
            let save = ["call", "update_develop_settings", "--json", &edit, "--if-catalog", db.to_str().unwrap()];
            let saved = run(&save, 0);
            assert_eq!(saved["revision"], 2);
            assert_eq!(saved["settings"]["grading"], json!(grading));
            assert_eq!(run(&save, 5)["code"], "revision_conflict");
        }).await.unwrap();
    }
    operations.stop.cancel();
    assert_eq!(
        rpc("tools/list", json!({})).send().await.unwrap().status(),
        503
    );
    server.abort();
    ui.abort();

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let renewed = "replacement-test-only-http-credential";
    let mut operations = operations;
    operations.stop = CancellationToken::new();
    let router = super::router(Handler { operations, bridge }, renewed.into(), port);
    let server = tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });
    let url = format!("http://127.0.0.1:{port}/mcp");
    assert_eq!(
        client
            .post(&url)
            .bearer_auth(authentication)
            .send()
            .await
            .unwrap()
            .status(),
        401
    );
    let listed: Value = client
        .post(&url)
        .bearer_auth(renewed)
        .header("Accept", "application/json, text/event-stream")
        .json(&json!({"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(listed["result"]["tools"].as_array().unwrap().len(), schemas::tools().len());
    server.abort();
}
#[test]
fn settings_persist_without_credentials() {
    let directory = tempfile::tempdir().unwrap();
    assert!(!read_config(directory.path()).unwrap().enabled);
    save_config(
        directory.path(),
        &Config {
            enabled: true,
            port: 39128,
        },
    )
    .unwrap();
    let loaded = read_config(directory.path()).unwrap();
    assert!(loaded.enabled);
    assert_eq!(loaded.port, 39128);
    let value: Value =
        serde_json::from_slice(&std::fs::read(directory.path().join("mcp-settings.json")).unwrap())
            .unwrap();
    assert_eq!(value.as_object().unwrap().len(), 2);
}
#[test]
#[ignore = "requires access to the OS credential store"]
fn native_credential_persists_and_rotates() {
    let directory = tempfile::tempdir().unwrap();
    let original = token(directory.path(), false).unwrap();
    assert_eq!(token(directory.path(), false).unwrap(), original);
    let rotated = token(directory.path(), true).unwrap();
    assert_ne!(original, rotated);
    assert_eq!(token(directory.path(), false).unwrap(), rotated);
    credential(directory.path())
        .unwrap()
        .delete_credential()
        .unwrap();
}
