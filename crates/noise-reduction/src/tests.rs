use super::*;
use std::f32::consts::PI;

#[test]
fn strength_separates_grain_from_color_and_respects_endpoints() {
    let neutral = [12000; 3];
    // A chroma excursion with unchanged camera luminance.
    let color = [20192, 7904, 12000];
    assert_eq!(blend(color, neutral, 75), [12032, 11984, 12000]);
    let [r, g, b] = blend([16000; 3], neutral, 75);
    assert_eq!([r, g, b], [r; 3]);
    assert!((12950..=13000).contains(&r));

    for (a, b) in [
        (color, neutral),
        ([0; 3], [65535; 3]),
        ([65535; 3], [0; 3]),
        ([65535, 0, 0], [0, 2, 1]),
        ([3456, 0, 65535], [3456, 0, 65535]),
    ] {
        assert_eq!(blend(a, b, 0), a);
        assert_eq!(blend(a, b, 100), b);
        assert_eq!(blend(a, a, 57), a);
    }
    assert!(blend([65535, 0, 0], [0, 2, 1], 90)[1] <= 3);
    for (a, b) in [(0, 1), (300, 0), (65535, 4), (22000, 14000), (100, 65535)] {
        let values = (0..=100).map(|s| blend([a; 3], [b; 3], s)[0]);
        assert!(values.is_sorted_by(|x, y| if a < b { x <= y } else { x >= y }));
    }
}

#[test]
fn bad_or_uninformative_inputs() {
    for dims in [(0, 2), (2, 1), (2, 3), (usize::MAX, 2)] {
        assert!(denoise_bayer(&[0.5; 4], dims.0, dims.1).is_err());
    }
    for sample in [-1.1, f32::NAN, f32::INFINITY, 1.1] {
        assert!(denoise_bayer(&[sample; 4], 2, 2).is_err());
    }
    let tiny = [0.1, 0.2, 0.2, 0.3];
    assert_eq!(denoise_bayer(&tiny, 2, 2).unwrap(), tiny);
    for sample in [0.0, 0.07, 1.0] {
        let src = vec![sample; 255 * 129];
        assert_eq!(denoise_bayer(&src, 255, 129).unwrap(), src);
    }
}

#[test]
fn phase_dc_survives_odd_edges_and_stripe_boundaries() {
    let filter = Filter::new(Noise {
        shot: 0.001,
        read: 1e-5,
    });
    let (w, h) = (77, 2 * STRIPE + 1);
    let src: Vec<_> = (0..w * h)
        .map(|i| [0.04, 0.34, 0.36, 0.97][2 * ((i / w) % 2) + i % 2])
        .collect();
    let mut whole = vec![0.0; src.len()];
    filter.stripe(&src, w, 0, &mut whole);
    let mut split = vec![0.0; src.len()];
    for (k, rows) in split.chunks_mut(STRIPE * w).enumerate() {
        filter.stripe(&src, w, k * STRIPE, rows);
    }
    assert_eq!(whole, split);
    assert!(whole.iter().zip(src).all(|(a, b)| (a - b).abs() < 2e-6));
}

#[test]
fn a_shared_horizontal_anchor_still_tracks_vertical_changes() {
    let width = SIDE - 1;
    let mut src = vec![0.1; width * 2 * SIDE];
    src[width * SIDE..].fill(0.4);
    let mut out = vec![0.0; src.len()];
    let filter = Filter::new(Noise {
        shot: 0.001,
        read: 1e-5,
    });
    filter.stripe(&src, width, 0, &mut out);
    for row in [0, 2 * SIDE - 1] {
        let start = row * width;
        for &v in &out[start..start + width] {
            assert!((v - src[start]).abs() < 2e-6);
        }
    }
}

#[test]
fn transform_roundtrip_and_power() {
    let f = Filter::new(Noise::default());
    let original: Block = array::from_fn(|y| array::from_fn(|x| ((y * 9 + x) as f32).sin()));
    let power = |b: &Block| b.iter().flatten().map(|v| v * v).sum::<f32>();
    let mut dct = original;
    transform(&f.forward, &mut dct);
    assert!((power(&dct) / power(&original) - 1.0).abs() < 1e-5);
    transform(&f.inverse, &mut dct);
    assert!(
        dct.iter()
            .flatten()
            .zip(original.iter().flatten())
            .all(|(a, b)| (a - b).abs() < 5e-6)
    );
}

fn noise(seed: &mut u32) -> f32 {
    let mut sum = -6.0;
    for _ in 0..12 {
        *seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
        sum += (*seed >> 8) as f32 / 16777216.0;
    }
    sum
}

#[test]
fn independent_signal_and_read_noise_are_estimated_from_one_ramp() {
    let mut seed = 797;
    let src: Vec<_> = (0..768 * 512)
        .map(|i| {
            let x = 0.03 + (i % 768) as f32 * 0.001;
            x + noise(&mut seed) * (0.0005 * x + 0.00001).sqrt()
        })
        .collect();
    let fit = Noise::estimate(&src, 768, 512, 2);
    for x in [0.03, 0.18, 0.79] {
        let ratio = fit.variance(x) / (0.0005 * x + 0.00001);
        assert!((0.75..1.25).contains(&ratio), "{x} {fit:?}");
    }
}

#[test]
fn flat_noise_and_weak_pattern_contrast() {
    let (w, h) = (768, 512);
    let mut seed = 27;
    let src: Vec<_> = (0..w * h)
        .map(|i| {
            let (x, y) = (i % w, i / w);
            let k = [0.5, 1.0, 1.0, 0.65][2 * (y % 2) + x % 2];
            let freq = [0.0, 1.0 / 24.0, 1.0 / 12.0, 1.0 / 6.0][y / 128];
            let v = k * (0.18 + 0.01 * (2.0 * PI * x as f32 * freq).sin());
            v + noise(&mut seed) * (v / 2048.0 + 1e-6).sqrt()
        })
        .collect();
    let out = denoise_bayer(&src, w, h).unwrap();
    let mut stats = [0.0f64; 4];
    let mut count = 0;
    for (i, v) in out.into_iter().enumerate() {
        assert!((0.0..=1.0).contains(&v));
        let (x, y) = (i % w, i / w);
        if (x + y) % 2 == 0 || !(48..w - 48).contains(&x) || !(32..96).contains(&(y % 128)) {
            continue;
        }
        let k = y / 128;
        let e = f64::from(v) - 0.18;
        if k == 0 {
            stats[0] += e * e;
            count += 1;
        } else {
            let period = [24.0, 12.0, 6.0][k - 1];
            stats[k] += 200.0 * e * (std::f64::consts::TAU * x as f64 / period).sin();
        }
    }
    for x in &mut stats {
        *x /= count as f64;
    }
    stats[0] = stats[0].sqrt();
    eprintln!("flat RMSE and retained amplitudes: {stats:?}");
    assert!(stats[0] < 0.00042);
    assert!(stats[1..].iter().all(|ratio| (0.95..1.05).contains(ratio)));
}

#[test]
fn weak_oblique_stripes_survive_high_noise() {
    let (w, h) = (768, 512);
    let (sin, cos) = 2.75_f32.sin_cos();
    let pattern = |x, y| 0.01 * (2.0 * PI * (cos * x as f32 + sin * y as f32) / 9.0).sin();
    let mut seed = 1307;
    let src: Vec<_> = (0..w * h)
        .map(|i| {
            let (x, y) = (i % w, i / w);
            let k = [0.5, 1.0, 1.0, 0.65][2 * (y % 2) + x % 2];
            let signal = k * (0.18 + pattern(x, y));
            signal + noise(&mut seed) * (signal / 512.0 + (2.0_f32 / 512.0).powi(2)).sqrt()
        })
        .collect();
    let out = denoise_bayer(&src, w, h).unwrap();
    let (mut cross, mut power) = (0.0_f64, 0.0_f64);
    for y in 64..h - 64 {
        for x in 64..w - 64 {
            if (x + y) % 2 == 1 {
                let p = f64::from(pattern(x, y));
                cross += (f64::from(out[y * w + x]) - 0.18) * p;
                power += p * p;
            }
        }
    }
    let retained = cross / power;
    assert!((0.90..1.10).contains(&retained), "{retained}");
}

#[test]
fn slanted_edges_and_saturated_samples_survive_deterministically() {
    let (w, h) = (517, 321);
    let mut seed = 991;
    let mut input: Vec<_> = (0..w * h)
        .map(|i| {
            let signal = if i % w > 150 + i / w / 3 { 0.50 } else { 0.05 };
            signal + 0.006 * noise(&mut seed)
        })
        .collect();
    input[6] = 1.0;
    input[w * 270 + 456] = 1.0;
    let out = denoise_bayer(&input, w, h).unwrap();
    assert_eq!(out, denoise_bayer(&input, w, h).unwrap());
    let mut flat_error = 0.0;
    for (i, &value) in out.iter().enumerate() {
        let edge = 150 + i / w / 3;
        let x = i % w;
        if input[i] == 1.0 || (edge - 1..=edge + 2).contains(&x) {
            assert!((value - input[i]).abs() < 1e-6);
        } else if x.abs_diff(edge) > SIDE {
            let signal = if x > edge { 0.50 } else { 0.05 };
            flat_error += (value - signal).powi(2);
        }
    }
    assert!((flat_error / out.len() as f32).sqrt() < 0.0015);
}

#[test]
fn all_36_xtrans_phases_stay_separate_on_odd_dimensions() {
    let (w, h) = (601, 463);
    let level = |i: usize| 0.1 + 0.02 * ((i / w % 6) * 6 + i % 6) as f32;
    let mut seed = 77;
    let input: Vec<_> = (0..w * h)
        .map(|i| level(i) + noise(&mut seed) * 0.008)
        .collect();
    let out = denoise_xtrans(&input, w, h).unwrap();
    assert_eq!(input.len(), out.len());
    let mut errors = [0.0; 36];
    for (i, &value) in out.iter().enumerate() {
        errors[(i / w % 6) * 6 + i % 6] += (value - level(i)).powi(2);
    }
    assert!(
        errors
            .iter()
            .all(|e| (e * 36.0 / out.len() as f32).sqrt() < 0.0015),
        "{errors:?}"
    );
    assert!(denoise_xtrans(&[0.5; 36], 4, 9).is_err());
}

#[test]
fn read_noise_is_not_confused_with_shot_noise_at_the_frame_edges() {
    let (w, h) = (513, 257);
    for seed in [1138, 2057] {
        let mut seed = seed;
        let source = |i: usize| [0.05, 0.3, 0.3, 0.1][2 * (i / w % 2) + i % 2];
        let input: Vec<_> = (0..w * h)
            .map(|i| source(i) + noise(&mut seed) * 0.007)
            .collect();
        let fit = Noise::estimate(&input, w, h, 2);
        assert!((0.000035..0.000065).contains(&fit.read), "{fit:?}");
        let out = denoise_bayer(&input, w, h).unwrap();
        let mut squared_error = 0.0;
        let mut n = 0;
        for (i, &value) in out.iter().enumerate() {
            if !(12..w - 12).contains(&(i % w)) || !(12..h - 12).contains(&(i / w)) {
                squared_error += (value - source(i)).powi(2);
                n += 1;
            }
        }
        assert!((squared_error / n as f32).sqrt() < 0.001);
    }
}

#[test]
fn deep_shadows_use_signed_samples_or_the_clipped_noise_floor() {
    let (w, h) = (383, 271);
    let mut seed = 987;
    let signal = 0.001;
    let mut src: Vec<_> = (0..w * h)
        .map(|_| signal + 0.004 * noise(&mut seed))
        .collect();
    for clipped in [false, true] {
        if clipped {
            for v in &mut src {
                *v = v.max(0.0);
            }
        }
        // A bright point and its same-phase neighbors must remain localized.
        let star = w * 121 + 91;
        src[star] = 0.32;
        let out = denoise_bayer(&src, w, h).unwrap();
        assert!((out[star] - src[star]).abs() < 1e-6);
        assert!(out[star + 2] < 0.02);
        let mut error = 0.0;
        for (i, v) in out.iter().enumerate() {
            assert!((0.0..=1.0).contains(v));
            if i != star {
                error += (v - signal).powi(2);
            }
        }
        let rmse = (error / out.len() as f32).sqrt();
        assert!(
            rmse < if clipped { 0.0016 } else { 0.00035 },
            "{clipped} {rmse}"
        );
    }
}

#[test]
fn collaborative_filter_requires_noisy_midtones_or_enough_dark_samples() {
    let mut frame = vec![0.18; 31 * 200];
    let mut estimate = Noise {
        shot: 0.00018,
        read: 0.000004,
    };
    assert!(!collaborative::needed(&frame, &estimate));
    frame[..31 * 9].fill(0.003);
    assert!(!collaborative::needed(&frame, &estimate));
    frame[..31 * 10].fill(0.003);
    assert!(collaborative::needed(&frame, &estimate));
    estimate.shot = 0.00006;
    assert!(!collaborative::needed(&frame, &estimate));
    estimate.shot = 0.005;
    frame.fill(0.18);
    assert!(collaborative::needed(&frame, &estimate));
}

#[test]
fn inverse_variance_stabilization_preserves_phase_means() {
    let (w, h) = (228, 186);
    let estimate = Noise {
        shot: 0.006,
        read: 0.00001,
    };
    let mut seed = 73;
    let phase = |i: usize| (i / w % 2) * 2 + i % 2;
    let input: Vec<_> = (0..w * h)
        .map(|i| {
            let p = phase(i);
            // Vary variance around the fitted model while keeping all
            // four offsets inside the bounded correction range.
            let scale = estimate.variance(0.085).sqrt() * [0.60, 0.88, 1.05, 1.23][p];
            0.085 + scale * noise(&mut seed)
        })
        .collect();
    let output = collaborative::filter(&input, w, h, &estimate).0;
    let mut drift = [0.0_f64; 4];
    for (i, (v, x)) in output.iter().zip(input).enumerate() {
        drift[phase(i)] += f64::from(v - x);
    }
    for diff in drift {
        let mean = diff * 4.0 / (w * h) as f64;
        assert!(mean.abs() < 0.0002, "phase drift {mean}");
    }
}

#[test]
fn high_noise_filter_keeps_bayer_phases_and_is_thread_independent() {
    let (w, h) = (385, 325);
    let mut seed = 3151;
    let signal = |i: usize| {
        let x = i % w;
        let y = i / w;
        let brightness = [0.02_f32, 0.13, 0.42][(x * 3) / w];
        brightness * [0.53, 0.94, 1.0, 0.71][(y % 2) * 2 + x % 2]
    };
    let mut input: Vec<_> = (0..w * h)
        .map(|i| {
            let x = signal(i);
            x + noise(&mut seed) * (x * 0.005 + 0.00008).sqrt()
        })
        .collect();
    let last = w * h - 1;
    input[last] = 1.0;
    assert!(input.iter().any(|v| *v < 0.0));
    let run = |threads| {
        rayon::ThreadPoolBuilder::new()
            .num_threads(threads)
            .build()
            .unwrap()
            .install(|| denoise(&input, w, h, 2).unwrap())
    };
    let (filtered, finish) = run(1);
    assert!(finish.is_some());
    assert_eq!(filtered, run(3).0);
    assert_eq!(filtered[last], 1.0);
    let mut mse = [0.0_f64; 4];
    let mut count = [0; 4];
    for (i, &v) in filtered.iter().enumerate() {
        assert!((0.0..=1.0).contains(&v));
        let x = i % w;
        if x.abs_diff(w / 3) < 16 || x.abs_diff(w * 2 / 3) < 16 || (x > w - 12 && i / w > h - 12) {
            continue;
        }
        let phase = (i / w % 2) * 2 + x % 2;
        mse[phase] += f64::from(v - signal(i)).powi(2);
        count[phase] += 1;
    }
    for (err, n) in mse.into_iter().zip(count) {
        let rmse = (err / f64::from(n)).sqrt();
        assert!(rmse < 0.004, "phase RMSE {rmse}");
    }
}

#[test]
fn high_noise_handles_short_and_odd_frames_without_wrapping() {
    let noise = Noise {
        shot: 0.005,
        read: 0.00008,
    };
    for (w, h) in [(64, 64), (65, 67), (67, 321), (129, 649)] {
        let levels = [0.024, 0.11, 0.14, 0.32];
        let src: Vec<_> = (0..w * h)
            .map(|i| levels[(i / w % 2) * 2 + i % 2])
            .collect();
        let out = collaborative::filter(&src, w, h, &noise).0;
        assert_eq!(out.len(), src.len());
        assert!(out.iter().zip(&src).all(|(a, b)| (a - b).abs() < 0.00001));
    }
}

#[test]
fn near_white_clipping_is_denoised_without_dimming_isolated_highlights() {
    let (w, h) = (123, 105);
    let noise = Noise {
        shot: 0.006,
        read: 0.0001,
    };
    let mut data = vec![0.86; w * h];
    for i in (0..data.len()).step_by(13) {
        data[i] = 1.0;
    }
    let filtered = collaborative::filter(&data, w, h, &noise).0;
    let peak = filtered.iter().step_by(13).copied().fold(0.0, f32::max);
    assert!(peak < 0.95, "retained clipped noise at {peak}");
    data.fill(1.0);
    assert_eq!(collaborative::filter(&data, w, h, &noise).0, data);
    data.fill(0.05);
    let center = w * (h / 2) + w / 2;
    data[center] = 1.0;
    assert_eq!(collaborative::filter(&data, w, h, &noise).0[center], 1.0);
}

#[test]
fn xtrans_cell_centers_keep_their_colors_at_all_crop_offsets() {
    let (w, h) = (97, 101);
    let noise = Noise {
        shot: 0.005,
        read: 0.0001,
    };
    for top in 0..6 {
        for left in 0..6 {
            let pattern: String = (0..36)
                .map(|i| {
                    let index = ((top + i / 6) % 6) * 6 + (left + i % 6) % 6;
                    xtrans::PATTERN.as_bytes()[index] as char
                })
                .collect();
            let input: Vec<_> = (0..w * h)
                .map(|i| match pattern.as_bytes()[i / w % 6 * 6 + i % w % 6] {
                    b'R' => 0.12,
                    b'G' => 0.27,
                    _ => 0.05,
                })
                .collect();
            let origin = xtrans::origin(&pattern).unwrap();
            let mut rgb = xtrans::reconstruct(&input, w, h, origin, &noise);
            detail::restore(&mut rgb, &input, w, &pattern, &noise, 1.0);
            assert_eq!(rgb.len(), w * h * 3);
            for (v, target) in rgb.iter().zip([0.12, 0.27, 0.05].into_iter().cycle()) {
                assert!((f32::from(*v) / 65535.0 - target).abs() < 0.001);
            }
        }
    }
    assert!(!is_xtrans("GRGGGBGGBGGRBRGRBGGGBGGRGGRGGBRBGBRG"));
    assert!(denoise_rgb(&[0.0; 64], 8, 8, "GGGG", |_| unreachable!()).is_err());
}

#[test]
fn high_noise_xtrans_uses_measured_pairs_and_rejects_color_speckles() {
    let (w, h) = (323, 257);
    let mut seed = 743;
    let input: Vec<_> = (0..w * h)
        .map(|i| {
            let signal = if i % w < w / 2 { 0.035_f32 } else { 0.24 };
            signal + noise(&mut seed) * (0.006 * signal + 0.00009).sqrt()
        })
        .collect();
    let output = denoise_rgb(&input, w, h, xtrans::PATTERN, |_| unreachable!()).unwrap();
    for x in [45, w - 45] {
        let target = if x < w / 2 { 0.035 } else { 0.24 };
        let mut mse = 0.0;
        for y in 0..h {
            let start = 3 * (y * w + x);
            for &v in &output[start..start + 3] {
                mse += (f32::from(v) / 65535.0 - target).powi(2);
            }
        }
        assert!((mse / (3 * h) as f32).sqrt() < 0.006);
    }
}

#[test]
fn xtrans_detail_follows_the_measured_edge_across_stripes() {
    let (w, h) = (131, 193);
    let noise = Noise {
        shot: 0.004,
        read: 0.00005,
    };
    let raw: Vec<_> = (0..w * h)
        .map(|i| if i % w < 65 { 0.06 } else { 0.38 })
        .collect();
    let mut rgb: Vec<_> = (0..3 * w * h)
        .map(|i| match i / 3 % w {
            0..=62 => 3932,
            63 => 6554,
            64 => 11796,
            65 => 17039,
            66 => 22282,
            _ => 24903,
        })
        .collect();
    let error = |row: &[u16]| {
        row.as_chunks::<3>()
            .0
            .iter()
            .zip(&raw)
            .map(|(p, v)| (p[0] as f32 / 65535.0 - v).abs())
            .sum::<f32>()
    };
    let baseline = error(&rgb[..3 * w]);
    detail::restore(&mut rgb, &raw, w, xtrans::PATTERN, &noise, 1.0);
    for row in rgb.chunks_exact(3 * w) {
        assert!(error(row) < 0.8 * baseline);
        assert!(row.iter().all(|v| (3932..=24903).contains(v)));
        assert_eq!(row, &rgb[..3 * w]);
        assert!(
            row.as_chunks::<3>()
                .0
                .iter()
                .all(|p| p[0] == p[1] && p[1] == p[2])
        );
    }
}

#[test]
fn bayer_detail_keeps_the_color_of_a_slanted_edge_in_every_phase() {
    // An odd-sized frame leaves a single line in the final stripe. The
    // edge crosses both overlap boundaries and stays inside the frame.
    let (w, h) = (173, 193);
    let noise = Noise {
        shot: 0.004,
        read: 0.00005,
    };
    let distance = |i: usize| (i % w) as f32 - 29.0 - 0.58 * (i / w) as f32;
    let truth = |i| if distance(i) < 0.0 { 1800u16 } else { 9600 };
    let guide: Vec<u16> = (0..w * h)
        .flat_map(|i| {
            let a = 1800 + (7800.0 * (0.5 + distance(i) * 0.25).clamp(0.0, 1.0)) as u16;
            [a, 2 * a, 3 * a]
        })
        .collect();
    let error = |rgb: &[u16]| {
        rgb.as_chunks::<3>()
            .0
            .iter()
            .enumerate()
            .map(|(i, p)| u64::from(p[0].abs_diff(truth(i))))
            .sum::<u64>()
    };
    for cfa in ["RGGB", "GRBG", "GBRG", "BGGR"] {
        let raw: Vec<_> = (0..w * h)
            .map(|i| {
                let weight = match cfa.as_bytes()[(i / w % 2) * 2 + (i % w % 2)] {
                    b'R' => 1,
                    b'G' => 2,
                    _ => 3,
                };
                f32::from(weight * truth(i)) / 65535.0
            })
            .collect();
        let mut rgb = guide.clone();
        detail::restore(&mut rgb, &raw, w, cfa, &noise, 1.0);
        assert!(error(&rgb) < error(&guide), "{cfa}");
        for &[r, g, b] in rgb.as_chunks::<3>().0 {
            assert!((1800..=9600).contains(&r));
            assert!(g.abs_diff(2 * r) <= 1 && b.abs_diff(3 * r) <= 2);
        }
    }
}

#[test]
fn xtrans_detail_preserves_an_isolated_clipped_sample_at_the_actual_site() {
    let (w, h) = (97, 101);
    let noise = Noise {
        shot: 0.004,
        read: 0.00005,
    };
    let mut raw = vec![0.07; w * h];
    let mut rgb = vec![4587; 3 * w * h];
    for i in [0, 1, 2, w * h - 1] {
        raw[i] = 1.0;
    }
    detail::restore(&mut rgb, &raw, w, xtrans::PATTERN, &noise, 1.0);
    for (i, p) in rgb.as_chunks::<3>().0.iter().enumerate() {
        let site = xtrans::PATTERN.as_bytes()[i / w % 6 * 6 + i % w % 6];
        for (&v, c) in p.iter().zip(b"RGB") {
            assert_eq!(v == u16::MAX, raw[i] == 1.0 && site == *c);
        }
    }
}

#[test]
fn rgb_callback_checks_shape_and_skips_unneeded_correction() {
    for pattern in ["RGGB", xtrans::PATTERN] {
        let src = vec![0.11; 95 * 71];
        assert!(denoise_rgb(&src, 95, 71, pattern, |_| vec![0; src.len()]).is_err());
        let rgb: Vec<_> = (0..3 * src.len()).map(|i| (i % 65536) as u16).collect();
        let out = denoise_rgb(&src, 95, 71, pattern, |pixels| {
            assert_eq!(pixels, src);
            rgb.clone()
        })
        .unwrap();
        assert_eq!(out, rgb);
    }
}

#[test]
fn alias_suppression_preserves_slopes_and_removes_two_pixel_ripples() {
    // Two vertical bands and one trailing row between the two margins.
    let (w, h) = (95, 2 * 128 + 7);
    let mut rgb: Vec<_> = (0..w * h)
        .flat_map(|i| {
            let (x, y) = (i % w, i / w);
            [
                if x % 2 == 0 { 3400 } else { 3000 },
                if y % 2 == 0 { 5500 } else { 4900 },
                1250 + (3 * x + 10 * y) as u16,
            ]
        })
        .collect();
    color::suppress_aliases(&mut rgb, w);
    for (i, samples) in rgb.as_chunks::<3>().0.iter().enumerate() {
        let (x, y) = (i % w, i / w);
        if (3..w - 3).contains(&x) && (3..h - 3).contains(&y) {
            assert_eq!(samples[..2], [3200, 5200]);
        }
        assert_eq!(samples[2], 1250 + (3 * x + 10 * y) as u16);
    }
    rgb.fill(0);
    rgb[3 * (w * 20 + 50)] = u16::MAX;
    let star = rgb.clone();
    color::suppress_aliases(&mut rgb, w);
    assert_eq!(rgb, star);

    // Keep near-clipped, dark and clipped peaks in adjacent channels.
    // Constant rows isolate the horizontal pass, including its SIMD tail.
    for row in rgb.chunks_exact_mut(w * 3) {
        row.fill(0);
        row[(w - 4) * 3..][..3].copy_from_slice(&[65534, 4096, 65535]);
    }
    color::suppress_aliases(&mut rgb, w);
    for row in rgb.chunks_exact(w * 3) {
        assert_eq!(row[(w - 4) * 3..][..3], [57087, 3328, 65535]);
    }
}

#[test]
fn color_finish_has_no_tile_seams_or_neutral_cast() {
    let (w, h) = (1127, 859);
    let estimate = Noise {
        shot: 0.006,
        read: 0.0001,
    };
    let mut seed = 145;
    let mut rgb: Vec<u16> = (0..w * h)
        .flat_map(|i| {
            let t = 0.17 + 0.11 * (i % w) as f32 / w as f32 + 0.002 * noise(&mut seed);
            let v = (65535.0 * t) as u16;
            if i % w > 1006 && i / w > 752 {
                [v, v / 2, v / 4]
            } else {
                [v; 3]
            }
        })
        .collect();
    rgb[0] = u16::MAX;
    let cut = 200;
    let inner = 428;
    let mut crop: Vec<_> = rgb
        .chunks_exact(w * 3)
        .skip(cut)
        .flat_map(|r| r[3 * inner..].iter().copied())
        .collect();
    let params = Refinement {
        noise: estimate,
        imbalance: 0.0,
        clipped_black: 0.0,
    };
    color::finish(&mut crop, w - inner, h - cut, &params);
    color::finish(&mut rgb, w, h, &params);
    assert_eq!(rgb[0], u16::MAX);
    for (i, pix) in rgb.as_chunks::<3>().0.iter().enumerate() {
        let (x, y) = (i % w, i / w);
        if (50..500).contains(&x) && y > 100 {
            assert!(pix[0].abs_diff(pix[1]) <= 1 && pix[1].abs_diff(pix[2]) <= 1);
        }
        if x >= inner + 160 && y >= cut + 160 {
            let j = (y - cut) * (w - inner) + x - inner;
            for k in 0..3 {
                assert!(pix[k].abs_diff(crop[3 * j + k]) <= 1, "{x} {y} {k}");
            }
        }
    }
}
