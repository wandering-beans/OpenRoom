use super::*;
use std::f32::consts::PI;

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
