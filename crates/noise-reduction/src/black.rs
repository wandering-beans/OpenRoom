//! Check the metadata's black level using signed measurements, before clipping.
//! Choosing the darkest samples alone would find a bias even in pure noise.
use rayon::prelude::*;
use std::array;

const SIDE: usize = 64;
// Two interleaved sets of 512 measurements per Bayer phase.
const N: f32 = (SIDE * SIDE / 8) as f32;
type Patch = [[f32; 2]; 4];

fn means(input: &[f32], width: usize, origin: usize, read: f32) -> Patch {
    let mut sums = [[0.0; 2]; 4];
    let mut energy = [0.0; 4];
    for y in 0..SIDE / 2 {
        let row = origin + 2 * y * width;
        for x in 0..SIDE / 2 {
            let i = row + 2 * x;
            let half = (x + y) % 2;
            for (p, j) in [i, i + 1, i + width, i + width + 1].into_iter().enumerate() {
                let v = input[j];
                sums[p][half] += v;
                energy[p] += v * v;
            }
        }
    }
    array::from_fn(|p| {
        let pair = sums[p].map(|x| x / N);
        let mean = (pair[0] + pair[1]) * 0.5;
        let variance = energy[p] / (2.0 * N) - mean * mean;
        // Exclude blank borders, defective areas and strong texture.
        if variance >= 0.25 * read && variance <= 4.0 * read && mean >= -read.sqrt() {
            pair
        } else {
            [1.0; 2]
        }
    })
}

pub(super) fn correction(input: &[f32], width: usize, read: f32) -> [f32; 4] {
    let columns = width / SIDE;
    let blocks = columns * (input.len() / width / SIDE);
    if blocks < 128 || read < f32::EPSILON.powi(2) {
        return [0.0; 4];
    }
    let mut patches: Vec<_> = (0..blocks)
        .into_par_iter()
        .map(|i| {
            means(
                input,
                width,
                (i / columns * width + i % columns) * SIDE,
                read,
            )
        })
        .collect();

    let count = (blocks / 1024).max(8);
    let mut evidence = [0.0; 4];
    let mut bias = [0.0; 4];
    for p in 0..4 {
        // Locate dark patches with one half and check the other half.
        // Exchange roles so the result is independent of checkerboard parity.
        for half in 0..2 {
            let (dark, _, _) =
                patches.select_nth_unstable_by(count, |a, b| a[p][half].total_cmp(&b[p][half]));
            for pair in dark {
                evidence[p] -= pair[p][1 - half];
                bias[p] -= pair[p][0] + pair[p][1];
            }
        }
        evidence[p] /= 2.0 * count as f32;
        bias[p] = (bias[p] / (4.0 * count as f32)).max(0.0);
    }
    // The two checks can be correlated. Use the standard error of one
    // half. A bias on just one phase must clear a higher bar and never
    // move the other three. Reject a lone outlier far beyond the cap.
    let stderr = (read / (N * count as f32)).sqrt();
    let limit = 0.1 * read.sqrt();
    let single = array::from_fn::<_, 4, _>(|p| {
        let strong = (evidence[p] / stderr - 5.0).clamp(0.0, 1.0);
        let bounded = (2.0 - bias[p] / limit).clamp(0.0, 1.0);
        strong * bounded * bias[p].min(limit)
    });
    // Require confirmation on at least two phases for a shared lift.
    evidence.sort_unstable_by(f32::total_cmp);
    let confidence = ((evidence[2] / stderr - 2.0) * 0.5).clamp(0.0, 1.0);
    let mut ranked = bias;
    ranked.sort_unstable_by(f32::total_cmp);
    // Pull each estimate toward the shared black point. A brighter phase
    // may have no truly black pixels. Never lift by more than 0.1 read RMS.
    let common = 0.5 * (ranked[2] + ranked[3]);
    array::from_fn(|p| {
        let pooled = (0.5 * (common + bias[p])).min(limit);
        (1.0 - confidence) * single[p] + confidence * pooled
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const W: usize = 16 * SIDE + 3;
    const H: usize = 8 * SIDE + 1;
    const SIGMA: f32 = 0.01;

    // Numeric sensor measurements only. Equal energy in both checkerboards.
    fn measure(offsets: impl Fn(usize, usize, usize) -> f32) -> [f32; 4] {
        let input: Vec<_> = (0..W * H)
            .map(|i| {
                let (x, y) = (i % W, i / W);
                let signal = offsets(x, y, 2 * (y % 2) + x % 2);
                signal + if y % 8 < 4 { SIGMA } else { -SIGMA }
            })
            .collect();
        correction(&input, W, SIGMA * SIGMA)
    }

    #[test]
    fn rejects_selection_bias_and_defective_phases() {
        assert_eq!(measure(|_, _, _| 0.0), [0.0; 4]);
        assert_eq!(
            measure(|_, _, p| if p == 0 { -0.004 } else { 0.0 }),
            [0.0; 4]
        );
        // Each half has dark patches, but they never agree on where they are.
        let alternating = measure(|x, y, _| {
            if (x / SIDE + x / 2 + y / 2).is_multiple_of(2) {
                -0.004
            } else {
                0.004
            }
        });
        assert_eq!(alternating, [0.0; 4]);
        assert_eq!(correction(&vec![-1.0; W * H], W, SIGMA * SIGMA), [0.0; 4]);
    }

    #[test]
    fn an_isolated_small_bias_needs_strong_evidence_and_stays_local() {
        for phase in 0..4 {
            let weak = measure(|_, _, p| if p == phase { -0.0006 } else { 0.0 });
            assert_eq!(weak, [0.0; 4]);
            let strong = measure(|_, _, p| if p == phase { -0.001 } else { 0.0 });
            for (p, &lift) in strong.iter().enumerate() {
                let expected = if p == phase { 0.001 } else { 0.0 };
                assert!((lift - expected).abs() < 1e-6, "{strong:?}");
            }
        }
    }

    #[test]
    fn requires_repeatable_negative_black_and_caps_lift() {
        let lift = measure(|_, _, p| if p == 0 || p == 3 { -0.0009 } else { 0.0 });
        for (actual, expected) in lift.into_iter().zip([0.0009, 0.00045, 0.00045, 0.0009]) {
            assert!((actual - expected).abs() < 1e-6, "{lift:?}");
        }
        let capped = measure(|_, _, _| -0.006);
        assert!(capped.into_iter().all(|v| (v - SIGMA * 0.1).abs() < 1e-7));
    }
}
