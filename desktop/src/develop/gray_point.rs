//! Measure the clicked patch before creative color adjustments, in the displayed geometry.
use super::*;

const INVALID: &str = "色を測れません。白飛びや黒つぶれのないグレーの部分を選んでください。";
const UNREACHABLE: &str = "補正範囲内でグレーに合わせられません。別の部分を選んでください。";

fn sample(image: &image::RgbaImage, point: [f32; 2]) -> Result<[f32; 3]> {
    let (w, h) = image.dimensions();
    ensure!(w > 0 && h > 0, INVALID);
    let x = ((point[0] * w as f32) as u32).min(w - 1);
    let y = ((point[1] * h as f32) as u32).min(h - 1);
    let mut sum = [0.; 3];
    let (mut count, mut total) = (0, 0);
    for j in y.saturating_sub(2)..=(y + 2).min(h - 1) {
        for i in x.saturating_sub(2)..=(x + 2).min(w - 1) {
            let p = image.get_pixel(i, j).0;
            total += 1;
            if p[3] != 255 || p[..3].iter().any(|&v| !(5..=250).contains(&v)) {
                continue;
            }
            for c in 0..3 {
                let s = f32::from(p[c]) / 255.;
                sum[c] += if s <= 0.04045 {
                    s / 12.92
                } else {
                    ((s + 0.055) / 1.055).powf(2.4)
                };
            }
            count += 1;
        }
    }
    ensure!(count * 2 >= total, INVALID);
    Ok(sum.map(|v| v / count as f32))
}

// The native RAW camera profile owns its WB response. Measure its two local slopes
// once, then refine the answer against that same renderer in reciprocal kelvin and tint.
fn raw_balance(
    initial: [f32; 2],
    rgb: [f32; 3],
    mut measure: impl FnMut([f32; 2]) -> Result<[f32; 3]>,
) -> Result<[f32; 2]> {
    let wb = |mired: f32, tint: f32| {
        [
            (1e6 / mired).round().clamp(2000., 60000.),
            tint.round().clamp(-150., 150.),
        ]
    };
    let mut at = [
        1e6 / initial[0].clamp(2000., 60000.),
        initial[1].clamp(-150., 150.),
    ];
    let error = |[r, g, b]: [f32; 3]| [(r / g).ln(), (b / g).ln()];
    let mut residual = |m, t| measure(wb(m, t)).map(error);
    let mut e = error(rgb);
    let norm = |e: [f32; 2]| e[0].abs().max(e[1].abs());
    if norm(e) <= 0.02 {
        return Ok(wb(at[0], at[1]));
    }
    let dm = if at[0] > 475. { -18. } else { 18. };
    let dt = if at[1] > 130. { -12. } else { 12. };
    let m = residual(at[0] + dm, at[1])?;
    let t = residual(at[0], at[1] + dt)?;
    let [a, c] = std::array::from_fn(|i| (m[i] - e[i]) / dm);
    let [b, d] = std::array::from_fn(|i| (t[i] - e[i]) / dt);
    let det = a * d - b * c;
    ensure!(det.abs() > 1e-8, UNREACHABLE);
    for _ in 0..4 {
        let next = [
            (at[0] - (d * e[0] - b * e[1]) / det).clamp(1e6 / 60000., 500.),
            (at[1] - (a * e[1] - c * e[0]) / det).clamp(-150., 150.),
        ];
        if wb(next[0], next[1]) == wb(at[0], at[1]) {
            break;
        }
        let trial = residual(next[0], next[1])?;
        if norm(trial) >= norm(e) {
            break;
        }
        at = next;
        e = trial;
        if norm(e) <= 0.02 {
            break;
        }
    }
    ensure!(norm(e) <= 0.045, UNREACHABLE);
    Ok(wb(at[0], at[1]))
}

#[tauri::command]
pub async fn gray_point_balance(
    state: State<'_, AppState>,
    develop: State<'_, DevelopState>,
    id: i64,
    settings: Settings,
    point: [f32; 2],
) -> Reply<[f32; 2]> {
    measure_balance(state, develop, id, settings, point).await.map(|(balance, _)| balance)
}

#[tauri::command]
pub async fn gray_point_patch(
    state: State<'_, AppState>,
    develop: State<'_, DevelopState>,
    id: i64,
    settings: Settings,
    point: [f32; 2],
) -> Reply<serde_json::Value> {
    let ([temperature, tint], reference) = measure_balance(state, develop, id, settings, point).await?;
    Ok(match reference {
        Some(reference) => serde_json::json!({"raster_temperature":temperature, "raster_tint":tint,
            "raster_reference_temperature":reference, "temperature":0, "tint":0}),
        None => serde_json::json!({"raw_temperature":temperature, "raw_tint":tint, "temperature":0, "tint":0}),
    })
}

async fn measure_balance(
    state: State<'_, AppState>, develop: State<'_, DevelopState>, id: i64,
    settings: Settings, point: [f32; 2],
) -> Reply<([f32; 2], Option<f32>)> {
    if !point.iter().all(|v| (0. ..=1.).contains(v)) {
        return Err("Invalid gray point".into());
    }
    let state = (*state).clone();
    let selection = develop.selection_generation.clone();
    let version = selection.load(Ordering::SeqCst);
    let generation = develop.reference_generation.clone();
    let ticket = generation.fetch_add(1, Ordering::SeqCst) + 1;
    let resident = develop.resident.clone();
    let pool = develop.pool.clone();
    let _permit = develop.jobs.acquire().await.map_err(|e| e.to_string())?;
    work(move || {
        pool.install(|| {
            let switched = || selection.load(Ordering::SeqCst) != version;
            let cancelled = || switched() || generation.load(Ordering::SeqCst) != ticket;
            ensure!(!cancelled(), "現像対象が変更されました。");
            let request = request(
                state.db.clone(),
                state.cache.clone(),
                state.renderer.clone(),
                id,
                &settings,
                1600,
            )?;
            // Use the same crop, lens and orientation as the image under the pointer.
            let mut probe = Settings {
                crop: settings.crop,
                crop_from_end: settings.crop_from_end,
                constrain_crop: settings.constrain_crop,
                flip_h: settings.flip_h,
                flip_v: settings.flip_v,
                quarter_turns: settings.quarter_turns,
                angle: settings.angle,
                perspective_h: settings.perspective_h,
                perspective_v: settings.perspective_v,
                scale: settings.scale,
                distortion: settings.distortion,
                aspect: settings.aspect,
                aspect_vertical: settings.aspect_vertical,
                offset_x: settings.offset_x,
                offset_y: settings.offset_y,
                lens_profile: settings.lens_profile,
                lens_model: settings.lens_model,
                repairs: settings.repairs,
                ca_auto: settings.ca_auto,
                ca_red: settings.ca_red,
                ca_blue: settings.ca_blue,
                ..Default::default()
            };
            let render = |p: &Settings| -> Result<_> {
                ensure!(!cancelled(), "現像対象が変更されました。");
                #[cfg(desktop_rtengine)]
                if uses_raw_worker(&request.source) {
                    return raw_frame(&request, p, 1600, None, false, &cancelled, &switched);
                }
                let scratch = tempfile::tempdir_in(&state.cache)?;
                let base = load_base_into(
                    &request,
                    &scratch.path().join("base.tif"),
                    1600,
                    &resident,
                    true,
                    &cancelled,
                )?;
                Ok((render_frame(&base, p, 1600, &cancelled)?, base.info.clone()))
            };
            let (frame, base) = render(&probe)?;
            let rgb = sample(&frame.image, point)?;
            drop(frame);
            if let Some(raw) = base.raw {
                raw_balance(raw.as_shot, rgb, |[k, t]| {
                    probe.raw_temperature = Some(k);
                    probe.raw_tint = t;
                    sample(&render(&probe)?.0.image, point)
                }).map(|balance| (balance, None))
            } else {
                let reference = settings.raster_reference_temperature.unwrap_or_else(|| {
                    if settings.raster_temperature.is_some() {
                        6504.
                    } else {
                        base.raster_wb_temperature.unwrap_or(6504.)
                    }
                });
                engine::raster_gray_point(rgb, reference).context(UNREACHABLE).map(|balance| (balance, Some(reference)))
            }
        })
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use tauri::Manager;

    #[test]
    fn sampler_rejects_empty_or_clipped_patches_and_uses_edge_pixels() {
        let mut pixels = image::RgbaImage::from_pixel(10, 5, image::Rgba([0, 0, 0, 0]));
        for y in 0..5 {
            for x in 5..10 {
                pixels.put_pixel(x, y, image::Rgba([128, 140, 150, 255]));
            }
        }
        assert!(sample(&pixels, [0., 1.]).is_err());
        assert!(sample(&pixels, [1., 1.]).is_ok());
        pixels.fill(255);
        assert!(sample(&pixels, [0.5, 0.5]).is_err());
    }

    async fn measure_photo(
        state: Arc<AppState>,
        path: &Path,
        settings: Settings,
        point: [f32; 2],
    ) -> [f32; 2] {
        let name = path.file_name().unwrap().to_str().unwrap();
        let mut catalog = Catalog::open(&state.db).unwrap();
        catalog
            .scan(&std::sync::atomic::AtomicBool::new(false), |_| {})
            .unwrap();
        let id = catalog
            .page(&Default::default(), 10, None)
            .unwrap()
            .items
            .into_iter()
            .find(|p| p.name == name)
            .unwrap()
            .id;
        let app = tauri::test::mock_app();
        app.manage((*state).clone());
        let develop = DevelopState::new().unwrap();
        if !advanced_explorer_media::is_raw(path) {
            let req = request(
                state.db.clone(),
                state.cache.clone(),
                state.renderer.clone(),
                id,
                &settings,
                1600,
            )
            .unwrap();
            remember_base(
                engine::prepare(path, 1600).unwrap(),
                &req,
                1600,
                &develop.resident,
                true,
                &|| false,
            )
            .unwrap();
        }
        app.manage(develop);
        gray_point_balance(app.state(), app.state(), id, settings, point)
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn cropped_rotated_jpeg_is_neutral_after_one_pick() {
        let (directory, state, _) = super::super::tests::fixture();
        let path = directory.path().join("photos/gray.jpg");
        image::RgbImage::from_fn(120, 80, |x, _| {
            image::Rgb(if x < 60 {
                [253, 253, 253]
            } else {
                [155, 138, 123]
            })
        })
        .save(&path)
        .unwrap();
        let recipe = Settings {
            quarter_turns: 1,
            crop: [0., 0.5, 1., 0.5],
            monochrome: true,
            ..Default::default()
        };
        let [k, t] = measure_photo(state, &path, recipe.clone(), [0.5; 2]).await;
        let corrected = Settings {
            raster_temperature: Some(k),
            raster_tint: t,
            monochrome: false,
            ..recipe
        };
        let base = engine::prepare(&path, 1600).unwrap();
        let frame = engine::render(&base, &corrected, &|| false).unwrap();
        let [r, g, b] = sample(&frame.image, [0.5; 2]).unwrap();
        assert!(
            (r / g - 1.).abs().max((b / g - 1.).abs()) < 0.04,
            "{k}, {t}: {r}, {g}, {b}"
        );
    }

    #[cfg(desktop_rtengine)]
    #[tokio::test]
    #[ignore = "requires AE_PREVIEW_PHOTO and AE_TEST_EXECUTABLE"]
    async fn native_raw_pick_neutralizes_a_measured_patch() {
        let path = PathBuf::from(std::env::var_os("AE_PREVIEW_PHOTO").unwrap());
        let (directory, state, _) = super::super::tests::fixture();
        let copy = directory
            .path()
            .join("photos")
            .join(path.file_name().unwrap());
        std::fs::copy(&path, &copy).unwrap();
        let render = |k: Option<f32>, t| {
            engine::render_raw_display(
                &path,
                &Settings {
                    raw_temperature: k,
                    raw_tint: t,
                    ..Default::default()
                },
                None,
            )
            .unwrap()
        };
        let (frame, _) = render(None, 0.);
        let (point, _) = (1..20)
            .flat_map(|y| (1..20).map(move |x| [x as f32 / 20., y as f32 / 20.]))
            .filter_map(|p| Some((p, sample(&frame.image, p).ok()?)))
            .find(|(_, [r, g, b])| {
                let cast = (r / g - 1.).abs().max((b / g - 1.).abs());
                (0.08..0.18).contains(&cast) && (0.1..0.6).contains(g)
            })
            .expect("sample photo should contain a midtone with a small cast");
        let [k, t] = measure_photo(state, &copy, Settings::default(), point).await;
        let [r, g, b] = sample(&render(Some(k), t).0.image, point).unwrap();
        assert!(
            (r / g - 1.).abs().max((b / g - 1.).abs()) < 0.05,
            "{k}, {t}: {r}, {g}, {b}"
        );
    }
}
