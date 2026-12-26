use super::Session;
use crate::{self as engine, Settings};
use image::{Rgba, Rgba32FImage};
use std::{borrow::Cow, path::PathBuf};

#[test]
fn native_raster_retains_display_tone_and_applies_adjustments_once() {
    let directory = tempfile::tempdir().unwrap();
    let source = directory.path().join("display.png");
    image::RgbaImage::from_fn(96, 64, |x, y| {
        Rgba([(x * 2 + 30) as u8, (y * 3 + 20) as u8, 90, (x * 2) as u8])
    })
    .save(&source)
    .unwrap();
    let native = engine::prepare(&source, 0).unwrap();
    let mut reference = native.clone();
    reference.info.native_source = None;
    let detail = Settings {
        sharpen: 40.,
        noise_luma: 15.,
        ..Default::default()
    };
    for ca_red in [0., 30.] {
        let settings = Settings {
            ca_red,
            defringe: true,
            noise_color: 20.,
            ..detail.clone()
        };
        let borrowed = engine::process(false, Cow::Borrowed(&native), &settings, None).unwrap();
        let input = native.clone();
        let buffer = input.pixels.as_raw().as_ptr();
        let owned = engine::process(false, Cow::Owned(input), &settings, None).unwrap();
        if ca_red == 0. {
            assert_eq!(owned.as_raw().as_ptr(), buffer);
        }
        assert_eq!(owned, borrowed);
        assert!(owned.pixels().zip(native.pixels.pixels()).all(|(a, b)| a[3] == b[3]));
        assert_eq!(native.pixels, reference.pixels);

        let output = directory.path().join(format!("owned-{ca_red}.png"));
        engine::export_source_with_options(&source, &settings, &output, "png", &Default::default())
            .unwrap();
        let expected = image::DynamicImage::ImageRgba32F(borrowed).into_rgba16();
        assert_eq!(image::open(output).unwrap().into_rgba16(), expected);
    }
    let detailed = super::session::raster(Cow::Borrowed(&native.pixels), &detail, 1.).unwrap();
    assert!(
        detailed
            .pixels()
            .zip(native.pixels.pixels())
            .all(|(a, b)| a[3] == b[3])
    );
    for with_detail in [false, true] {
        reference.pixels = if with_detail {
            detailed.clone()
        } else {
            native.pixels.clone()
        };
        for kind in ["raster-display-linear", "raster-linear"] {
            let mut native = native.clone();
            native.info.source_kind = kind.into();
            reference.info.source_kind = kind.into();
            for recipe in [
                "{}",
                r#"{"saturation":300}"#,
                r#"{"exposure":1,"contrast":35,"temperature":30,"tint":-20}"#,
                r#"{"exposure":-2,"contrast":-50,"highlights":-60,"shadows":40}"#,
                r#"{"exposure":0.5,"raster_temperature":8000,"raster_reference_temperature":5200,"raster_tint":15,"temperature":30,"tint":20,"crop":[0.1,0.1,0.8,0.8],"quarter_turns":1}"#,
            ] {
                let mut settings: Settings = serde_json::from_str(recipe).unwrap();
                let expected = engine::render(&reference, &settings, &|| false)
                    .unwrap()
                    .image;
                if with_detail {
                    settings.sharpen = detail.sharpen;
                    settings.noise_luma = detail.noise_luma;
                }
                let actual = engine::render(&native, &settings, &|| false).unwrap().image;
                assert_eq!(actual.dimensions(), expected.dimensions());
                assert!(
                    actual
                        .as_raw()
                        .iter()
                        .zip(expected.as_raw())
                        .all(|(a, b)| a.abs_diff(*b) <= 1),
                    "{kind}: {recipe}"
                );
                let output = directory.path().join("export.png");
                engine::export(&native, &settings, &output, "png").unwrap();
                let exported = image::open(&output).unwrap().into_rgba16();
                assert!(
                    exported
                        .as_raw()
                        .iter()
                        .zip(actual.as_raw())
                        .all(|(a, b)| a.abs_diff(u16::from(*b) * 257) <= 129)
                );
                std::fs::remove_file(output).unwrap();
            }
        }
    }
}

#[test]
fn truncated_sensor_and_invalid_regions_fail_before_allocating_a_frame() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("truncated.nef");
    std::fs::write(&file, b"II*\0\x08\0\0\0").unwrap();
    assert!(Session::open(&file).is_err());
    for rect in [
        [0, 0, 0, 4],
        [1, 3, 2, 2],
        [0, 0, u32::MAX, u32::MAX],
        [u32::MAX, 0, 1, 1],
    ] {
        assert!(super::validate_region(rect, [0, 0, 4, 4]).is_err());
    }
}

#[test]
fn lens_corrections_reduce_channel_misalignment_and_fringe_chroma() {
    let chroma = |frame: &Rgba32FImage| {
        frame
            .enumerate_pixels()
            .filter(|(x, y, _)| *x > 8 && *y > 8 && x + 9 < frame.width() && y + 9 < frame.height())
            .map(|(_, _, p)| (p[0] - p[1]).abs() + (p[2] - p[1]).abs())
            .sum::<f32>()
    };
    let pattern = |x: f32, y: f32| 0.5 + 0.4 * (x * 0.12).sin() * (y * 0.12).cos();
    let shifted = Rgba32FImage::from_fn(512, 384, |x, y| {
        let (x, y) = (x as f32 - 255.5, y as f32 - 191.5);
        Rgba([
            pattern(x / 1.004, y / 1.004),
            pattern(x, y),
            pattern(x / 0.996, y / 0.996),
            1.,
        ])
    });
    let estimate = super::lens::estimate_ca(&shifted);
    let auto = Settings {
        ca_auto: true,
        ..Default::default()
    };
    let auto = super::lens::Optics::select(&[], &auto, || estimate).map(shifted.dimensions());
    let rect = [0, 0, 512, 384];
    let aligned = auto.apply(&shifted, rect, rect);
    assert!(
        chroma(&aligned) < chroma(&shifted) * 0.5,
        "estimated {estimate:?}"
    );
    let settings = Settings {
        ca_red: 80.,
        ca_blue: -80.,
        ..Default::default()
    };
    let corrected = super::session::raster(Cow::Borrowed(&shifted), &settings, 1.).unwrap();
    assert!(chroma(&corrected) < chroma(&shifted) * 0.3);
    let fringe = Rgba32FImage::from_fn(96, 64, |x, y| {
        let grey = if x < 48 { 0.1 } else { 0.8 };
        Rgba(if (46..=48).contains(&x) && (12..52).contains(&y) {
            [0.7, 0.15, 0.7, 1.]
        } else {
            [grey, grey, grey, 1.]
        })
    });
    let corrected = super::session::raster(
        Cow::Borrowed(&fringe),
        &Settings {
            defringe: true,
            ..Default::default()
        },
        1.,
    )
    .unwrap();
    assert!(chroma(&corrected) < chroma(&fringe) * 0.8);
    assert_eq!(
        super::session::raster(Cow::Borrowed(&fringe), &Settings::default(), 1.).unwrap(),
        fringe
    );
}

#[test]
#[ignore = "requires AE_Z8_SAMPLES pointing to the three raw.pixls.us Nikon Z8 fixtures"]
fn z8_high_efficiency_and_lossless_keep_the_raw_develop_path() {
    use ticoraw::NikonCompression::{HighEfficiency, HighEfficiencyStar, Lossless};
    let dir = PathBuf::from(std::env::var_os("AE_Z8_SAMPLES").unwrap());
    for (name, mode) in [
        ("6616.NEF", HighEfficiency),
        ("6617.NEF", Lossless),
        ("6618.NEF", HighEfficiencyStar),
    ] {
        let path = dir.join(name);
        assert_eq!(
            ticoraw::inspect_nef(&std::fs::read(&path).unwrap())
                .unwrap()
                .compression,
            Some(mode)
        );
        let mut session = Session::open(&path).unwrap();
        assert_eq!(session.source_size(), (8272, 5512));
        let neutral = session
            .render(&Settings::default(), 384, None, None)
            .unwrap()
            .0;
        assert_eq!(neutral.info.auto_ca_supported, Some(true));
        let raw = neutral.info.raw.unwrap();
        assert!(raw.camera.contains("Z 8") && raw.as_shot[0] > 0.);
        let bright = session
            .render(
                &Settings {
                    exposure: 1.,
                    ..Default::default()
                },
                384,
                None,
                None,
            )
            .unwrap()
            .0;
        let sum = |img: &Rgba32FImage| img.pixels().map(|p| p[1] as f64).sum::<f64>();
        assert!(sum(&bright.pixels) > sum(&neutral.pixels) && sum(&neutral.pixels) > 0.);
    }
}

fn fixture() -> Session {
    Session::open(&PathBuf::from(std::env::var_os("AE_RAW_PHOTO").unwrap())).unwrap()
}

#[test]
fn draft_clarity_reads_the_step_outside_the_tile() {
    let source = std::env::current_exe().unwrap();
    let settings = Settings {
        clarity: 100.,
        ..Default::default()
    };
    let full = Rgba32FImage::from_fn(512, 100, |x, _| {
        let value = if x < 64 { 1. } else { 0.1 };
        Rgba([value, value, value, 1.])
    });
    let rect = [64, 17, 384, 72];
    let padded =
        super::padded_region(rect, [0, 0, 512, 100], crate::detail_halo(&settings, 1.), 1).unwrap();
    let info: crate::BaseInfo = serde_json::from_value(serde_json::json!({
        "width":padded[2], "height":padded[3], "source_width":512, "source_height":100,
        "source_kind":"raw-linear-srgb", "color_note":""
    }))
    .unwrap();
    let mut stage = Some(super::RawPreviewStage {
        key: (
            (source.clone(), super::FileVersion::read(&source).unwrap()),
            384,
            None,
        ),
        base: crate::WorkingImage {
            pixels: crate::crop_pixels(&full, padded),
            info: info.clone(),
        },
        info,
        generation: 0,
        adjustments: super::projection_key(&settings, true),
        scratch: Default::default(),
        output_region: Some((rect, (&settings).into(), padded)),
        projected_repairs: vec![],
        region: Some(padded),
        step: 1,
    });
    let (draft, _) = super::RawPreviewStage::render_view(
        &mut stage,
        &source,
        384,
        &settings,
        None,
        Some(rect),
        true,
    )
    .unwrap();
    let visible = stage.unwrap().scratch.local.unwrap().pixels.unwrap();
    assert!((visible[(16, 35)][0] - 0.075).abs() < 0.002);
    let expected = crate::detail(full, &settings, 1., &|| false).unwrap();
    assert!(visible == crate::crop_pixels(&expected, rect));
    assert_eq!(draft.info.histogram, crate::histogram(&draft.image));
}

#[test]
#[ignore = "requires AE_PREVIEW_PHOTO pointing to a supported RAW"]
fn draft_detail_keeps_the_visible_sample_grid_and_histogram() {
    let source = PathBuf::from(std::env::var_os("AE_PREVIEW_PHOTO").unwrap());
    let mut stage = None;
    let settings = Settings {
        lens_profile: false,
        clarity: 100.,
        ..Default::default()
    };
    let rect = Some([437, 275, 384, 197]);
    let (draft, info) =
        super::RawPreviewStage::render_view(&mut stage, &source, 384, &settings, None, rect, true)
            .unwrap();
    let (native, _) =
        super::RawPreviewStage::render_view(&mut None, &source, 0, &settings, None, rect, false)
            .unwrap();
    assert_eq!((info.width, info.height), (384, 197));
    assert_eq!(draft.image.dimensions(), native.image.dimensions());
    let difference = draft
        .image
        .iter()
        .zip(native.image.iter())
        .map(|(a, b)| a.abs_diff(*b))
        .max()
        .unwrap();
    // The full camera canvas may use GPU color conversion while a draft uses CPU.
    assert!(difference <= 1, "clarity differs from 1:1 by {difference}");
    assert_eq!(draft.info.histogram, crate::histogram(&draft.image));
    for (w, h, step) in [(384, 198, 1), (768, 426, 2)] {
        let rect = Some([437, 275, w, h]);
        let (first, _) = super::RawPreviewStage::render_view(
            &mut stage, &source, 384, &settings, None, rect, true,
        )
        .unwrap();
        assert_eq!(first.image.dimensions(), (384, h / step));
        let next = Some([437 + 32 * step, 275 + 16 * step, w, h]);
        let (second, _) = super::RawPreviewStage::render_view(
            &mut stage, &source, 384, &settings, None, next, true,
        )
        .unwrap();
        let crop = |img, x, y| image::imageops::crop_imm(img, x, y, 352, h / step - 16).to_image();
        assert!(
            crop(&first.image, 32, 16) == crop(&second.image, 0, 0),
            "step {step}"
        );
    }
    let mut edit: Settings = serde_json::from_value(serde_json::json!({
        "crop":[0.1,0.2,0.7,0.6],"quarter_turns":1,"flip_v":true,"lens_profile":false,
        "vignette":-55,"masks":[{"name":"Local","enabled":true,"invert":false,"amount":0.8,
            "adjustments":{"contrast":50},"shapes":[{"kind":"linear","operation":"add",
            "start":[0.1,0.2],"end":[0.23,0.3],"radius":0.1,"feather":0.5,"opacity":1.0,
            "points":[],"color":[0.5,0.5,0.5],"range":[0.1,0.8]}]}]
    }))
    .unwrap();
    let [cx, cy, ..] = edit.native_crop(info.source_width, info.source_height);
    let rect @ [x, y, w, h] = [cx + 11, cy + 17, 767, 425];
    for sharpen in [0., 25.] {
        edit.sharpen = sharpen;
        let render = |stage: &mut _, s: &Settings| {
            super::RawPreviewStage::render_view(stage, &source, 384, s, None, Some(rect), true)
                .unwrap()
                .0
        };
        let plain = render(&mut stage, &edit);
        let center = stage.as_ref().unwrap().base.pixels.clone();
        let mut local = edit.clone();
        local.masks[0].adjustments.insert("clarity".into(), 100.);
        let changed = render(&mut stage, &local);
        let padded = stage.as_ref().unwrap();
        let [left, top, ..] = padded.region.unwrap();
        assert!(left < x && top < y && left >= cx && top >= cy);
        let step = if sharpen == 0. {
            2
        } else {
            info.source_width
                .max(info.source_height)
                .div_ceil(1600)
                .max(2)
        };
        let trim = [
            (x - left) / step,
            (y - top) / step,
            w.div_ceil(step),
            h.div_ceil(step),
        ];
        assert!(
            crate::crop_pixels(&padded.base.pixels, trim) == center,
            "sample grid moved, sharpen={sharpen}"
        );
        assert_eq!(changed.image.dimensions(), (trim[2], trim[3]));
        let fresh = render(&mut None, &local);
        assert!(changed.image == fresh.image && changed.image != plain.image);
        assert_eq!(changed.info.histogram, crate::histogram(&changed.image));
    }
}

fn frame(
    session: &mut Session,
    settings: &Settings,
    size: u32,
    view: Option<[u32; 4]>,
) -> Rgba32FImage {
    let image = session.render(settings, size, view, None).unwrap().0.pixels;
    assert!(image.as_raw().iter().all(|v| v.is_finite()));
    image
}

#[test]
#[ignore = "requires AE_RAW_PHOTO with a unique Lensfun match"]
fn lens_profile_switch_is_reversible() {
    let mut session = fixture();
    let off = Settings {
        lens_profile: false,
        ..Default::default()
    };
    let auto = Settings::default();
    let original = session.render(&off, 1600, None, None).unwrap().0;
    assert_eq!(original.info.lens_profiles.len(), 1);
    let manual = Settings {
        lens_model: Some(original.info.lens_profiles[0].0.clone()),
        ..auto.clone()
    };
    let unknown = Settings {
        lens_model: Some("?".into()),
        ..auto.clone()
    };
    let expected = frame(&mut session, &auto, 1600, None);
    assert!(original.pixels != expected);
    for s in [&auto, &manual, &unknown, &off] {
        let actual = frame(&mut session, s, 1600, None);
        assert!(
            &actual
                == if s == &off || s == &unknown {
                    &original.pixels
                } else {
                    &expected
                }
        );
        for bound in [384, 1600] {
            let detail = Settings {
                sharpen: 45.,
                noise_luma: 12.,
                ..s.clone()
            };
            assert!(
                frame(&mut session, &detail, bound, None)
                    == frame(&mut fixture(), &detail, bound, None)
            );
        }
    }
}

#[test]
#[ignore = "requires AE_RAW_PHOTO, preferably an X-Trans RAW"]
fn fit_and_full_size_share_decoded_raw_without_changing_pixels() {
    let mut session = fixture();
    for bound in [1600, 384, 0, 1600] {
        let mut fresh = fixture();
        for edit in [
            Settings::default(),
            Settings {
                sharpen: 40.,
                noise_luma: 15.,
                noise_color: 15.,
                ..Default::default()
            },
        ] {
            let reference = frame(&mut fresh, &edit, bound, None);
            assert!(frame(&mut session, &edit, bound, None) == reference);
        }
    }
}

#[test]
#[ignore = "requires AE_RAW_PHOTO with an embedded JPEG"]
fn camera_tone_is_stable_and_preserves_highlight_headroom() {
    let mut session = fixture();
    let (initial, matched) = session
        .render(&Settings::default(), 1600, None, None)
        .unwrap();
    assert!(matched);
    let (w, h) = session.source_size();
    let (x, y, rows) = (w / 2 - 7, h / 4, (h / 2).min(511));
    for exposure in [-2., 0., 1.25, 5.] {
        let edit = Settings {
            exposure,
            ..Default::default()
        };
        let changed = frame(&mut session, &edit, 1600, None);
        if exposure == 5. {
            assert!(changed.as_raw().iter().any(|v| *v > 1.1));
        }
        let wide = frame(&mut session, &edit, 0, Some([x, y, 15, rows]));
        for i in (0..15).step_by(3) {
            let strip = frame(&mut session, &edit, 0, Some([x + i, y, 3, rows]));
            assert!(strip == image::imageops::crop_imm(&wide, i, 0, 3, rows).to_image());
        }
        assert!(frame(&mut session, &Settings::default(), 1600, None) == initial.pixels);
    }
}

#[test]
#[ignore = "requires AE_RAW_PHOTO larger than 2500x2100"]
fn fit_geometry_survives_detail_edits_but_invalidates_with_the_lens_and_wb() {
    let mut session = fixture();
    let mut reference = fixture();
    for (size, recipe) in [
        (1600, r#"{"exposure":0.3}"#),
        (1600, r#"{"exposure":-1.1}"#),
        (2048, r#"{"ca_red":6,"sharpen":45}"#),
        (1600, r#"{"lens_profile":false}"#),
        (1600, r#"{"noise_color":16}"#),
        (1600, r#"{"defringe":true}"#),
        (2048, r#"{"raw_temperature":4700,"noise_luma":12}"#),
        (2560, r#"{"raw_temperature":4300}"#),
        (3840, r#"{"raw_temperature":5300,"raw_tint":7}"#),
        (4096, r#"{"raw_temperature":4400}"#),
    ] {
        let edit: Settings = serde_json::from_str(recipe).unwrap();
        for rect in [
            [400, 300, 900, 700],
            [1298, 300, 386, 700],
            [400, 998, 1284, 130],
            [16, 300, 386, 828],
        ] {
            frame(&mut session, &Settings::default(), 0, Some(rect));
        }
        for (bound, view) in [
            (384, Some([400, 300, 900, 700])),
            (0, Some([100, 200, 240, 311])),
            (384, None),
            (size, None),
        ] {
            assert!(
                frame(&mut session, &edit, bound, view)
                    == frame(&mut reference, &edit, bound, view),
                "{recipe} {bound}"
            );
        }
    }
}

#[test]
#[ignore = "requires AE_RAW_PHOTO larger than 2500x2100"]
fn denoise_tiles_match_full_frame_at_overlaps_edges_and_after_panning() {
    let mut session = fixture();
    let (w, h) = session.source_size();
    let mut reference = fixture();
    for recipe in [
        r#"{"noise_luma":20}"#,
        r#"{"noise_color":15,"lens_profile":false}"#,
        r#"{"noise_luma":9,"noise_color":7,"ca_red":6,"raw_temperature":5500}"#,
        r#"{"sharpen":56,"sharpen_masking":42}"#,
        r#"{"sharpen":35,"sharpen_detail":95,"sharpen_radius":0.5}"#,
        r#"{"sharpen":0.1,"lens_profile":false}"#,
        r#"{"sharpen":35,"raw_temperature":4950}"#,
        r#"{"defringe":true,"ca_auto":true,"noise_luma":30,"sharpen":45}"#,
    ] {
        let edit: Settings = serde_json::from_str(recipe).unwrap();
        let full = frame(&mut reference, &edit, 0, None);
        let center = [w / 2 - 535, h / 2 - 521, 1071, 1043];
        for rect @ [x, y, rw, rh] in [
            center,
            [w / 2, h / 2, 7, 1],
            [w / 2 + 536, h / 2 - 521, 32, 1043],
            [0, 0, 301, 177],
            [w - 311, h - 199, 311, 199],
            [0, h - 181, 317, 181],
            [w - 291, 0, 291, 183],
            center,
        ] {
            frame(&mut session, &edit, 384, Some(rect));
            let tile = frame(&mut session, &edit, 0, Some(rect));
            assert!(
                tile == image::imageops::crop_imm(&full, x, y, rw, rh).to_image(),
                "{recipe} {rect:?}"
            );
        }
        assert!(frame(&mut session, &edit, 384, None) == frame(&mut reference, &edit, 384, None));
    }
}
