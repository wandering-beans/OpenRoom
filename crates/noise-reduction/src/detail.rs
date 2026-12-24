//! Recover luminance at sensor resolution. The interpolated RGB estimate
//! predicts a value at each actual CFA site. Keep measured deviations only
//! at frequencies supported by this estimate, then smooth along contours.
use super::{Block, Noise, basis, color, transform};
use rayon::prelude::*;
use std::array;

const N: usize = 8;
const ROWS: usize = 96;

fn starts(len: usize) -> impl Iterator<Item = usize> {
    (0..len - N).step_by(N / 2).chain([len - N])
}

fn coverage(len: usize) -> Vec<f32> {
    let mut counts = vec![0.0; len];
    for i in starts(len) {
        for v in &mut counts[i..i + N] {
            *v += 1.0;
        }
    }
    counts
}

pub(super) fn restore(
    rgb: &mut [u16],
    raw: &[f32],
    width: usize,
    cfa: &str,
    noise: &Noise,
    amount: f32,
) {
    let height = raw.len() / width;
    let bayer = cfa.len() == 4;
    let period = if bayer { 2 } else { 6 };
    let (scale, cutoff) = if bayer { (0.8, 22.0) } else { (0.9, 28.0) };
    let forward = basis::<N>();
    let inverse = array::from_fn(|y| array::from_fn(|x| forward[x][y]));
    let response: Block<N> = array::from_fn(|y| {
        array::from_fn(|x| {
            // No DC shift. Attenuate near the sampling limit where color aliases
            // can resemble brightness detail.
            let r2 = (x * x + y * y) as f32;
            if r2 == 0.0 {
                0.0
            } else {
                scale / (1.0 + (r2 / cutoff).powi(2))
            }
        })
    });
    let columns = coverage(width);
    let lines = coverage(height);
    let site: Vec<_> = cfa
        .bytes()
        .map(|b| match b {
            b'R' => 0,
            b'G' => 1,
            _ => 2,
        })
        .collect();
    let light = |p: &[u16]| (p[0] as f32 + 2.0 * p[1] as f32 + p[2] as f32) / (4.0 * 65535.0);
    let sigma = |y| (noise.variance(y) + 0.375 * noise.shot * noise.shot).sqrt();
    // Reflect the frame once. This keeps the same interpolation kernel at
    // the sensor border and at every stripe boundary.
    let pitch = width + 2 * PAD;
    let mut levels = vec![0.0; pitch * (height + 2 * PAD)];
    levels[PAD * pitch..(height + PAD) * pitch]
        .par_chunks_mut(pitch * ROWS)
        .enumerate()
        .for_each(|(stripe, dst)| {
            let top = stripe * ROWS;
            let end = top + dst.len() / pitch;
            let start = top.saturating_sub(N - 1);
            let bottom = (end + N - 1).min(height);
            let mut samples = Vec::with_capacity((bottom - start) * width);
            for y in start..bottom {
                let pattern = &site[y % period * period..];
                for x in 0..width {
                    let i = y * width + x;
                    let p = &rgb[3 * i..][..3];
                    let sd = sigma(light(p));
                    let measured = p[pattern[x % period]] as f32 / 65535.0;
                    let residual = (raw[i] - measured) / sd;
                    samples.push([2.0 * sd / noise.shot, residual.clamp(-5.0, 5.0)]);
                }
            }
            for y in starts(height)
                .skip(start / (N / 2))
                .take_while(|&y| y < end)
                .filter(|&y| y >= start)
            {
                for x in starts(width) {
                    let mut guide = [[0.0; N]; N];
                    let mut error = guide;
                    for j in 0..N {
                        let at = (y + j - start) * width + x;
                        for (i, &[g, r]) in samples[at..at + N].iter().enumerate() {
                            guide[j][i] = g;
                            error[j][i] = r;
                        }
                    }
                    transform(&forward, &mut guide);
                    transform(&forward, &mut error);
                    // Bayer samples have already been aligned to the pilot.
                    // Large unexplained residuals, the read floor and very
                    // clean highlights give little reason to amend that fit.
                    let confidence = if bayer {
                        let dev = guide[0][0] * noise.shot / (2 * N) as f32;
                        let signal =
                            ((dev * dev - noise.read) / noise.shot - 0.375 * noise.shot).max(0.0);
                        let snr2 = (signal / dev).powi(2);
                        let power = error.iter().flatten().skip(1).map(|x| x * x).sum::<f32>();
                        let variance = power / (N * N - 1) as f32;
                        snr2 / (snr2 + 1.0) * 44.0
                            / (snr2 + 44.0)
                            / (1.0 + (variance / 1.05).powi(4))
                    } else {
                        1.0
                    };
                    for j in 0..N {
                        for i in 0..N {
                            let power = guide[j][i].powi(2);
                            error[j][i] *= confidence * response[j][i] * power / (power + 0.5);
                        }
                    }
                    transform(&inverse, &mut error);
                    for (j, line) in error
                        .iter()
                        .enumerate()
                        .take(end - y)
                        .skip(top.saturating_sub(y))
                    {
                        let at = (y + j - top) * pitch + PAD + x;
                        for (v, r) in dst[at..at + N].iter_mut().zip(line) {
                            *v += r;
                        }
                    }
                }
            }
            // Ringing is especially visible just beside a bright edge. A
            // monotone slope may steepen, but must not acquire new extrema.
            for (j, line) in dst.chunks_exact_mut(pitch).enumerate() {
                let y = top + j;
                let center = (y - start) * width;
                let up = (y.saturating_sub(1) - start) * width;
                let down = ((y + 1).min(height - 1) - start) * width;
                for (x, v) in line[PAD..PAD + width].iter_mut().enumerate() {
                    let level = samples[center + x][0];
                    let left = samples[center + x.saturating_sub(1)][0];
                    let right = samples[center + (x + 1).min(width - 1)][0];
                    let a = samples[up + x][0];
                    let b = samples[down + x][0];
                    let lo = left.min(right).min(a).min(b).min(level);
                    let hi = left.max(right).max(a).max(b).max(level);
                    let delta = (*v / (columns[x] * lines[y])).clamp(lo - level, hi - level);
                    let contrast = (hi - lo).powi(2);
                    *v = level
                        + if bayer {
                            delta * contrast / (contrast + 0.01)
                        } else {
                            delta
                        };
                }
                for k in 1..=PAD {
                    line[PAD - k] = line[PAD + k];
                    line[PAD + width - 1 + k] = line[PAD + width - 1 - k];
                }
            }
        });
    for k in 1..=PAD {
        let bottom = PAD + height - 1;
        let a = (PAD + k) * pitch;
        let b = (bottom - k) * pitch;
        levels.copy_within(a..a + pitch, (PAD - k) * pitch);
        levels.copy_within(b..b + pitch, (bottom + k) * pitch);
    }
    rgb.par_chunks_mut(3 * width * ROWS)
        .enumerate()
        .for_each(|(stripe, rows)| {
            let top = stripe * ROWS;
            let end = top + rows.len() / (3 * width);
            let start = top.saturating_sub(RADIUS);
            let bottom = (end + RADIUS).min(height);
            let mut tensor = Vec::with_capacity((bottom - start) * width);
            for y in start..bottom {
                for x in 0..width {
                    let i = (y + PAD) * pitch + x + PAD;
                    let dx = 0.5 * (levels[i + 1] - levels[i - 1]);
                    let dy = 0.5 * (levels[i + pitch] - levels[i - pitch]);
                    tensor.push([dx * dx, dy * dy, dx * dy]);
                }
            }
            color::blur(&mut tensor, width, RADIUS);
            for (y, row) in (top..end).zip(rows.chunks_exact_mut(3 * width)) {
                let pattern = &site[y % period * period..];
                for (x, p) in row.as_chunks_mut::<3>().0.iter_mut().enumerate() {
                    let i = (y + PAD) * pitch + x + PAD;
                    let l = light(p);
                    let sd = sigma(l);
                    let smooth = along_contour(&levels, pitch, i, tensor[(y - start) * width + x]);
                    let r = amount * ((levels[i] - 2.0 * sd / noise.shot) + smooth);
                    // Invert the stabilized light increment and scale all channels
                    // together, limiting the ratio in deep shadows.
                    let delta = r * (sd + 0.25 * noise.shot * r);
                    let gain = 1.0 + delta / (l + 0.001).max(delta.abs());
                    for value in &mut *p {
                        if *value != u16::MAX {
                            *value = (*value as f32 * gain).round() as u16;
                        }
                    }
                    // Pooling must not erase an isolated clipped measurement.
                    // A clipped read close to the prediction is ordinary noise.
                    let c = pattern[x % period];
                    if !bayer
                        && raw[y * width + x] == 1.0
                        && (p[c] as f32) < 65535.0 * (1.0 - 3.0 * noise.variance(1.0).sqrt())
                    {
                        p[c] = u16::MAX;
                    }
                }
            }
        });
}

const RADIUS: usize = 4;
const REACH: usize = 5;
const PAD: usize = REACH + 2; // two extra samples for cubic interpolation

// Follow the minor eigenvector of the local gradient tensor. There is
// little directional evidence at corners or on flat fields. Interpolate in
// only the shorter dimension to keep one-pixel lines from hopping rows.
fn along_contour(levels: &[f32], width: usize, i: usize, [xx, yy, xy]: [f32; 3]) -> f32 {
    let gap = ((xx - yy).powi(2) + 4.0 * xy * xy).sqrt();
    let coherence = gap / (xx + yy + 0.06_f32.powi(2));
    if coherence < 0.015 {
        return 0.0;
    }
    let (step, pitch) = if xx > yy { (width, 1) } else { (1, width) };
    let slope = (-2.0 * xy / (gap + (xx - yy).abs())).clamp(-1.0, 1.0);
    let level = levels[i];
    let mut sum = 0.0;
    let mut norm = 1.0;
    for d in 1..=REACH {
        let offset = slope * d as f32;
        let floor = offset.floor();
        let t = offset - floor;
        let distance = (d * step) as isize + (floor as isize - 1) * pitch as isize;
        // Catmull-Rom weights. Sample opposite points as a pair so that a
        // contrast boundary on one side cannot pull the contour toward it.
        let u = 1.0 - t;
        let a = -0.5 * t * u * u;
        let b = -0.5 * u * t * t;
        let mut forward = 0.0;
        let mut backward = 0.0;
        for (j, w) in [a, u - 2.0 * a + b, t - 2.0 * b + a, b]
            .into_iter()
            .enumerate()
        {
            let shift = distance + (j * pitch) as isize;
            forward += w * levels[i.wrapping_add_signed(shift)];
            backward += w * levels[i.wrapping_add_signed(-shift)];
        }
        let diff = (forward - level).powi(2) + (backward - level).powi(2);
        let weight =
            1.0 / ((1.0 + (2.0 * diff).powi(2)) * (1.0 + 0.75 * (d as f32 / REACH as f32).powi(2)));
        sum += weight * (forward + backward - 2.0 * level);
        norm += 2.0 * weight;
    }
    let correction = sum / norm;
    let neighbors = [
        levels[i - 1],
        levels[i + 1],
        levels[i - width],
        levels[i + width],
    ];
    let low = neighbors.into_iter().fold(level, f32::min);
    let high = neighbors.into_iter().fold(level, f32::max);
    let curvature = level - 0.25 * neighbors.into_iter().sum::<f32>();
    let sharpen = (0.42 * (curvature + 0.5 * correction)).clamp(-0.2, 0.2);
    (coherence * (correction + sharpen)).clamp(low - level, high - level)
}
