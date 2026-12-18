// Included in the development tests so the benchmark uses the real preview boundary.
#[test]
#[ignore = "requires AE_PREVIEW_PHOTO, AE_TEST_EXECUTABLE, and AE_BENCH_ADDRESS_FILE"]
fn frontend_benchmark_server() {
    use std::io::{BufRead, Read, Write};
    use tauri::ipc::InvokeResponseBody;
    let (_directory, state, _) = fixture();
    let source = PathBuf::from(std::env::var_os("AE_PREVIEW_PHOTO").unwrap())
        .canonicalize()
        .unwrap();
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
    state.library.updates.active.store(id, Ordering::SeqCst);
    state.library.updates.editor.store(id, Ordering::SeqCst);
    let develop = Arc::new(DevelopState::new().unwrap());
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    std::fs::write(
        std::env::var_os("AE_BENCH_ADDRESS_FILE").unwrap(),
        format!("http://{address}"),
    )
    .unwrap();
    for stream in listener.incoming() {
        let mut stream = stream.unwrap();
        let state = state.clone();
        let develop = develop.clone();
        stream
            .set_read_timeout(Some(std::time::Duration::from_secs(120)))
            .unwrap();
        let mut reader = std::io::BufReader::new(stream.try_clone().unwrap());
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        let image = line.strip_prefix("GET /develop-")
            .and_then(|s| s.split_once(".png HTTP/").map(|(key, _)| key))
            .filter(|key| !key.is_empty() && key.len() <= 16 && key.bytes().all(|b| b.is_ascii_hexdigit()))
            .map(|key| state.cache.join(format!("develop-{key}.png")));
        let stop = line.starts_with("POST /stop ");
        let save = line.starts_with("POST /save ");
        let warm = line.starts_with("POST /warm ");
        let state_request = line.starts_with("POST /get ");
        let mut length = 0;
        let mut header_bytes = line.len();
        loop {
            line.clear();
            reader.read_line(&mut line).unwrap();
            header_bytes += line.len();
            assert!(header_bytes <= 16384, "oversized benchmark HTTP headers");
            if line == "\r\n" {
                break;
            }
            if let Some(value) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                length = value.trim().parse::<usize>().unwrap();
            }
        }
        assert!(length <= 8 * 1024 * 1024);
        let mut body = vec![0; length];
        reader.read_exact(&mut body).unwrap();
        let handle = std::thread::spawn(move || {
            if let Some(path) = image {
                let Ok(mut file) = std::fs::File::open(path) else {
                    return write!(stream, "HTTP/1.1 404 Not Found\r\nConnection: close\r\n\r\n").unwrap();
                };
                let size = file.metadata().unwrap().len();
                write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: image/png\r\nAccess-Control-Allow-Origin: *\r\nContent-Length: {size}\r\nConnection: close\r\n\r\n").unwrap();
                let _ = std::io::copy(&mut file, &mut stream);
                return;
            }
            let mut respond = |mime: &str, bytes: &[u8]| {
                write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: {mime}\r\nAccess-Control-Allow-Origin: *\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", bytes.len()).unwrap();
                stream.write_all(bytes).unwrap();
            };
            let result = if stop {
                serde_json::json!({"stopped":true})
            } else if state_request {
                let (recipe, revision) = Catalog::open(&state.db)
                    .unwrap()
                    .develop_recipe(id)
                    .unwrap();
                serde_json::json!({"settings": recipe.map(|json| serde_json::from_str::<Settings>(&json).unwrap()).unwrap_or_default(), "revision":revision,"defaults":Settings::default()})
            } else if warm {
                let args: serde_json::Value = serde_json::from_slice(&body).unwrap();
                let settings = serde_json::from_value(args["settings"].clone()).unwrap();
                match tauri::async_runtime::block_on(warm_draft(&state, &develop, id, settings)) {
                    Ok(()) => serde_json::Value::Null,
                    Err(error) => serde_json::json!({"error":error}),
                }
            } else if save {
                #[derive(serde::Deserialize)]
                #[serde(rename_all = "camelCase")]
                struct Save {
                    settings: Settings,
                    expected_revision: i64,
                    steps: Vec<EditStep>,
                    undo: Option<Vec<Settings>>,
                }
                let input: Save = serde_json::from_slice(&body).unwrap();
                match save_inner(
                    &state,
                    id,
                    input.settings,
                    input.expected_revision,
                    input.steps,
                    input.undo,
                ) {
                    Ok(revision) => serde_json::json!(revision),
                    Err(error) => serde_json::json!({"error":error.to_string()}),
                }
            } else {
                #[derive(serde::Deserialize)]
                struct Input {
                    settings: Settings,
                    bound: u32,
                    region: Option<[u32; 4]>,
                    #[serde(default)]
                    binary: bool,
                    #[serde(default, rename = "acceptsBitmap")]
                    accepts_bitmap: bool,
                    #[serde(default)]
                    idle: bool,
                }
                let input: Input = serde_json::from_slice(&body).unwrap();
                let result = tauri::async_runtime::block_on(async {
                    let target = PreviewTarget::display(&state, id, &input.settings, input.bound, input.region, input.idle)?;
                    let encoding = PreviewEncoding::display(input.binary, input.accepts_bitmap);
                    render_preview(&state, &develop, id, input.settings, target, encoding).await
                });
                match result {
                    Ok(mut frame) => {
                        // Match the desktop asset URL for originals. WebKit can
                        // reject a large in-memory Blob even when the file decodes.
                        if input.binary && input.bound == 0 && frame.encoded.is_empty() {
                            let name = Path::new(&frame.path).file_name().unwrap().to_str().unwrap();
                            let mut value = serde_json::to_value(&frame).unwrap();
                            value["path"] = "".into();
                            value["inline_image"] = format!("http://{address}/{name}").into();
                            return respond("application/json", &serde_json::to_vec(&value).unwrap());
                        }
                        if frame.encoded.is_empty() {
                            frame.encoded = std::fs::read(&frame.path).unwrap();
                            frame.path.clear();
                        }
                        return match frame.response(input.binary).unwrap() {
                            InvokeResponseBody::Raw(bytes) => respond("application/octet-stream", &bytes),
                            InvokeResponseBody::Json(json) => respond("application/json", json.as_bytes()),
                        };
                    }
                    Err(error) => serde_json::json!({"error":error}),
                }
            };
            respond("application/json", &serde_json::to_vec(&result).unwrap());
        });
        if stop {
            handle.join().unwrap();
            break;
        }
    }
}

#[test]
#[ignore = "measures catalog lookup and preview request preparation, not image rendering"]
fn preview_request_cost() {
    let (_directory, state, id) = fixture();
    let image = Catalog::open(&state.db).unwrap().source_path(id).unwrap();
    let raw = image.with_file_name("bench.nef");
    std::fs::write(&raw, b"request-only").unwrap();
    let raw_id = {
        let mut catalog = Catalog::open(&state.db).unwrap();
        catalog.scan(&AtomicBool::new(false), |_| {}).unwrap();
        catalog.page(&openroom_catalog::Query { text: "bench.nef".into(), ..Default::default() }, 1, None).unwrap().items[0].id
    };
    for (label, id) in [("PNG", id), ("RAW", raw_id)] {
        let mut samples = Vec::new();
        let mut settings = Settings::default();
        for i in 0..1050 {
            settings.exposure = (i % 40) as f32 * 0.05;
            let start = std::time::Instant::now();
            std::hint::black_box(request(&state, id, &settings, 384).unwrap());
            if i >= 50 { samples.push(start.elapsed().as_nanos()); }
        }
        samples.sort_unstable();
        println!("{label}: median {} ns, p95 {} ns", samples[500], samples[950]);
    }
}
