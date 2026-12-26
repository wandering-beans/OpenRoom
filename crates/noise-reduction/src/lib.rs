//! Training-free denoising for normalized Bayer and X-Trans mosaics.
//! The low-noise filter shares spectral support across sensor phases.
//! For noisy frames, compare similar patches in stabilized sensor space
//! and refine the residual color after interpolation.
mod black;
mod collaborative;
mod color;
mod detail;
mod noise;
mod xtrans;

use anyhow::{Result, ensure};
use noise::Noise;
use rayon::prelude::*;
use std::{array, f64::consts::PI};

const N: usize = 32; // samples per side, per CFA phase
const SIDE: usize = 2 * N; // raw pixels, with 50% overlap
const STRIPE: usize = 8 * N;
type Block<const D: usize = N> = [[f32; D]; D];

fn basis<const D: usize>() -> [[f32; D]; D] {
    array::from_fn(|k| {
        let norm = (if k == 0 { 1.0 } else { 2.0 } / D as f64).sqrt();
        array::from_fn(|x| (norm * (PI / D as f64 * (x as f64 + 0.5) * k as f64).cos()) as f32)
    })
}

// Bilinear expansion from cell centers to the four original sample positions.
fn upsample<const D: usize>(src: &[[f32; D]], w: usize, x: usize, y: usize) -> [f32; D] {
    let pair = |i: usize, len: usize| {
        let next = if i.is_multiple_of(2) {
            (i / 2).saturating_sub(1)
        } else {
            i / 2 + 1
        };
        ((i / 2).min(len - 1), next.min(len - 1))
    };
    let (x, xx) = pair(x, w);
    let (y, yy) = pair(y, src.len() / w);
    array::from_fn(|p| {
        let a = src[y * w + x][p];
        let b = src[yy * w + x][p] + src[y * w + xx][p];
        let c = src[yy * w + xx][p];
        (9.0 * a + 3.0 * b + c) / 16.0
    })
}

struct Filter {
    forward: Block,
    inverse: Block,
    weights: [f32; N],
    noise: Noise,
}

impl Filter {
    fn new(noise: Noise) -> Self {
        let forward: Block = basis();
        let inverse = array::from_fn(|x| array::from_fn(|k| forward[k][x]));
        let weights = array::from_fn(|x| (PI / N as f64 * (x as f64 + 0.5)).sin().powi(2) as f32);
        Self {
            forward,
            inverse,
            weights,
            noise,
        }
    }

    // An isolated bright sample has energy at every frequency. Keep it out of
    // the spectrum of its neighbors. The edge rule below restores its measured
    // value in the final mosaic (14² exceeds the full restoration threshold).
    fn separate_peaks(&self, plane: &mut Block) {
        let src = *plane;
        for y in 1..N - 1 {
            for x in 1..N - 1 {
                let (left, right) = (src[y][x - 1], src[y][x + 1]);
                let (up, down) = (src[y - 1][x], src[y + 1][x]);
                let hi = left.max(right).max(up).max(down);
                let lo = left.min(right).min(up).min(down);
                let peak = src[y][x];
                let isolated =
                    (peak - hi).max(0.0).powi(2) > 196.0 * self.noise.variance(peak) + 1e-12;
                let flat = (hi - lo).powi(2) < 64.0 * self.noise.variance(hi) + 1e-12;
                plane[y][x] = if isolated & flat {
                    0.25 * (left + right + up + down)
                } else {
                    peak
                };
            }
        }
    }

    fn filter(&self, planes: &mut [Block; 4]) {
        let mut energy = [[0.0; N]; N];
        for plane in &mut *planes {
            self.separate_peaks(plane);
            transform(&self.forward, plane);
            let mean = plane[0][0] / N as f32;
            let inv_var = self.noise.variance(mean).max(1e-12).recip();
            for (row, coeff) in energy.iter_mut().zip(plane.iter()) {
                for (e, c) in row.iter_mut().zip(coeff) {
                    *e += c * c * inv_var;
                }
            }
        }
        // Power in four whitened noise coefficients has four degrees of
        // freedom. A few strong frequencies (e.g. stripes) are not enough
        // to classify a window as broadband detail.
        energy[0][0] = 0.0;
        let strong = energy.iter().flatten().filter(|&&e| e > 25.0).count();
        let density = strong as f32 / (N * N - 1) as f32;
        let sparse = (1.0 + 32.0 * (density - 1.0 / 64.0).max(0.0))
            .recip()
            .powi(2);
        let threshold = 3.0 + 13.0 * sparse;
        let scale = 1.0 - 0.3 * sparse;
        // Slanted or non-periodic stripes spread power across nearby DCT
        // bins. Relax the cutoff there only when a clear peak backs them.
        let mut supported = [[false; N]; N];
        if strong > 0 && threshold > 8.0 {
            for (y, row) in energy.iter().enumerate() {
                for (x, &power) in row.iter().enumerate() {
                    if power > 36.0 {
                        for band in &mut supported[y.saturating_sub(2)..=(y + 2).min(N - 1)] {
                            band[x.saturating_sub(2)..=(x + 2).min(N - 1)].fill(true);
                        }
                    }
                }
            }
        }
        for (e, &near_peak) in energy.iter_mut().flatten().zip(supported.iter().flatten()) {
            let cutoff = if near_peak { 8.0 } else { threshold };
            *e = ((*e - cutoff) / (scale * e.max(cutoff))).clamp(0.0, 1.0);
        }
        energy[0][0] = 1.0;
        for plane in planes {
            for (row, gain) in plane.iter_mut().zip(energy.iter()) {
                for (c, w) in row.iter_mut().zip(gain) {
                    *c *= w;
                }
            }
            transform(&self.inverse, plane);
        }
    }

    fn stripe(&self, input: &[f32], width: usize, top: usize, output: &mut [f32]) {
        let height = input.len() / width;
        let bottom = top + output.len() / width;
        let mut planes = [[[0.0; N]; N]; 4];
        // A mirrored half-block repeats noise and can turn it into a strong
        // frequency. Move the analysis window inwards by whole CFA cells.
        // The synthesis weights stay on their regular, complementary grid.
        let anchor = |start: isize, length: usize| {
            start.clamp(0, length.saturating_sub(SIDE).next_multiple_of(2) as isize)
        };
        let mut previous = None;
        for y in (top as isize - N as isize..bottom as isize).step_by(N) {
            let wy = anchor(y, height);
            let rows: [usize; SIDE] = array::from_fn(|i| reflect(wy + i as isize, height) * width);
            for x in (-(N as isize)..width as isize).step_by(N) {
                let wx = anchor(x, width);
                // At an edge, consecutive synthesis windows can share one filtered block.
                if previous != Some((wx, wy)) {
                    let cols: [usize; SIDE] = array::from_fn(|j| reflect(wx + j as isize, width));
                    for i in 0..N {
                        for j in 0..N {
                            for (phase, plane) in planes.iter_mut().enumerate() {
                                plane[i][j] =
                                    input[rows[2 * i + phase / 2] + cols[2 * j + phase % 2]];
                            }
                        }
                    }
                    self.filter(&mut planes);
                    previous = Some((wx, wy));
                }
                // Adjacent squared-sine windows sum to one. Each stripe
                // reconstructs its own overlap so no pixels race across threads.
                for sy in y.max(top as isize)..(y + SIDE as isize).min(bottom as isize) {
                    let i = (sy - y) as usize;
                    let row = (sy as usize - top) * width;
                    for sx in x.max(0)..(x + SIDE as isize).min(width as isize) {
                        let j = (sx - x) as usize;
                        let sample = planes[2 * (i % 2) + j % 2][(sy - wy) as usize / 2]
                            [(sx - wx) as usize / 2];
                        output[row + sx as usize] +=
                            self.weights[i / 2] * self.weights[j / 2] * sample;
                    }
                }
            }
        }
        // A sharp step spreads power across the spectrum. Trust the measured
        // value near that step to avoid halos. Never compare different colors.
        for (y, line) in output.chunks_exact_mut(width).enumerate() {
            let offset = (top + y) * width;
            let row = &input[offset..offset + width];
            let north = reflect((top + y) as isize - 2, height) * width;
            let south = reflect((top + y) as isize + 2, height) * width;
            for (x, dst) in line.iter_mut().enumerate() {
                let src = row[x];
                let left = if x >= 2 { row[x - 2] } else { src };
                let right = if x + 2 < width { row[x + 2] } else { src };
                let up = input[north + x];
                let down = input[south + x];
                let lo = src.min(left).min(right).min(up).min(down);
                let hi = src.max(left).max(right).max(up).max(down);
                let v = self.noise.variance(hi);
                let edge = (((hi - lo).powi(2) - 64.0 * v) / (120.0 * v + 1e-12)).clamp(0.0, 1.0);
                *dst = if src == 1.0 {
                    src
                } else {
                    (*dst + edge * (src - *dst)).clamp(0.0, 1.0)
                };
            }
        }
    }
}

// Reflect about the outermost sample, not between samples, preserving CFA parity.
fn reflect(x: isize, length: usize) -> usize {
    let span = 2 * (length as isize - 1);
    let x = x.rem_euclid(span);
    x.min(span - x) as usize
}

fn transform<const D: usize>(matrix: &Block<D>, pixels: &mut Block<D>) {
    let mut scratch = [[0.0; D]; D];
    axis(matrix, pixels, &mut scratch);
    axis(matrix, &scratch, pixels);
}

fn axis<const D: usize>(matrix: &Block<D>, src: &Block<D>, dst: &mut Block<D>) {
    // Transpose on write to reuse the contiguous loop for both axes.
    for (k, kernel) in matrix.iter().enumerate() {
        let mut row = [0.0; D];
        for (weight, samples) in kernel.iter().zip(src) {
            for i in 0..D {
                row[i] += weight * samples[i];
            }
        }
        for i in 0..D {
            dst[i][k] = row[i];
        }
    }
}

/// Keep values below black until after filtering to avoid bias in deep shadows.
/// Input is black-subtracted sensor data in [-1, 1]. Output is in [0, 1].
/// If too few measurements are usable, only clamp to the output range.
pub fn denoise_bayer(input: &[f32], width: usize, height: usize) -> Result<Vec<f32>> {
    Ok(denoise(input, width, height, 2)?.0)
}

/// Accept only shifts of the physical X-Trans pattern.
pub fn is_xtrans(cfa: &str) -> bool {
    xtrans::origin(cfa).is_some()
}

/// Restore some measured brightness at reduced strength, without adding the
/// same fraction of the original color noise. Both inputs are camera-linear.
#[inline]
pub fn blend(original: [u16; 3], filtered: [u16; 3], strength: u8) -> [u16; 3] {
    let keep = f32::from(100u8.saturating_sub(strength)) / 100.0;
    let color = keep.powi(4);
    let light = |[r, g, b]: [f32; 3]| (r + 2.0 * g + b) * 0.25;
    let raw = original.map(f32::from);
    let clean = filtered.map(f32::from);
    let level = light(clean);
    let delta = light(raw) - level;
    // Scale the denoised triplet together to preserve its hue. Regularize
    // the ratio near black and bound the influence of isolated bright reads.
    let gain = (keep - color) * delta / (level + 256.0).max(delta.abs());
    array::from_fn(|i| (clean[i] + color * (raw[i] - clean[i]) + gain * clean[i]).round() as u16)
}

struct Refinement {
    noise: Noise,
    imbalance: f32,
    clipped_black: f32,
}

/// The CFA is the row-major RGB pattern at the active crop's top left.
/// The callback returns interleaved camera-linear RGB before white balance.
/// The high-noise X-Trans path reconstructs RGB directly from its cells.
pub fn denoise_rgb(
    input: &[f32],
    width: usize,
    height: usize,
    cfa: &str,
    demosaic: impl FnOnce(Vec<f32>) -> Vec<u16>,
) -> Result<Vec<u16>> {
    let bayer = matches!(cfa, "RGGB" | "GRBG" | "GBRG" | "BGGR");
    let (pixels, finish) = if bayer {
        denoise(input, width, height, 2)?
    } else {
        let origin =
            xtrans::origin(cfa).ok_or_else(|| anyhow::anyhow!("Invalid sensor pattern"))?;
        let noise = measure(input, width, height, 6)?;
        // Three pyramid scales require at least 32 cell centers on each axis.
        if width.min(height) >= 96 && collaborative::needed(input, &noise) {
            let mut rgb = xtrans::reconstruct(input, width, height, origin, &noise);
            detail::restore(&mut rgb, input, width, cfa, &noise, 1.0);
            return Ok(rgb);
        }
        filter_mosaic(input, width, height, 6, noise)
    };
    let mut rgb = demosaic(pixels);
    ensure!(
        input.len().checked_mul(3) == Some(rgb.len()),
        "Invalid demosaiced RGB dimensions"
    );
    if let Some(params) = finish {
        let soft = color::finish(&mut rgb, width, height, &params);
        if bayer {
            color::suppress_aliases(&mut rgb, width);
            // A defocused scene has little information about the position of
            // a sharp edge. Do not force its gradients to become steeper.
            let amount = (1.5 - 2.5 * soft).clamp(0.0, 1.0);
            if amount > 0.0 {
                detail::restore(&mut rgb, input, width, cfa, &params.noise, amount);
            }
        }
    }
    Ok(rgb)
}

/// A 6×6 X-Trans cell contains nine interleaved grids of four phases each.
/// Measure noise once for the entire frame, then filter one grid at a time.
/// Each transform sees samples at pitch six, always of the same sensor color.
pub fn denoise_xtrans(input: &[f32], width: usize, height: usize) -> Result<Vec<f32>> {
    Ok(denoise(input, width, height, 6)?.0)
}

fn denoise(
    input: &[f32],
    width: usize,
    height: usize,
    period: usize,
) -> Result<(Vec<f32>, Option<Refinement>)> {
    let noise = measure(input, width, height, period)?;
    Ok(filter_mosaic(input, width, height, period, noise))
}

fn measure(input: &[f32], width: usize, height: usize, period: usize) -> Result<Noise> {
    ensure!(
        width >= period && height >= period && width.checked_mul(height) == Some(input.len()),
        "Invalid mosaic dimensions"
    );
    ensure!(
        input.iter().all(|v| (-1.0..=1.0).contains(v)),
        "Invalid mosaic samples"
    );
    Ok(Noise::estimate(input, width, height, period))
}

fn filter_mosaic(
    input: &[f32],
    width: usize,
    height: usize,
    period: usize,
    noise: Noise,
) -> (Vec<f32>, Option<Refinement>) {
    if noise.variance(1.0) < 1e-12 {
        return (input.iter().map(|v| v.max(0.0)).collect(), None);
    }
    let high_noise = width.min(height) >= 64 && collaborative::needed(input, &noise);
    if period == 2 && high_noise {
        let (pixels, params) = collaborative::filter(input, width, height, &noise);
        return (pixels, Some(params));
    }
    let filter = Filter::new(noise);
    let apply = |pixels: &[f32], columns: usize| {
        let mut output = vec![0.0; pixels.len()];
        output
            .par_chunks_mut(STRIPE * columns)
            .enumerate()
            .for_each(|(i, rows)| {
                filter.stripe(pixels, columns, i * STRIPE, rows);
            });
        output
    };
    if period == 2 {
        return (apply(input, width), None);
    }
    let mut output = vec![0.0; input.len()];
    for y in 0..3 {
        for x in 0..3 {
            let columns = (width - x).div_ceil(3);
            let indices = (y..height)
                .step_by(3)
                .flat_map(|row| (x..width).step_by(3).map(move |col| row * width + col));
            let grid: Vec<_> = indices.clone().map(|i| input[i]).collect();
            for (i, value) in indices.zip(apply(&grid, columns)) {
                output[i] = value;
            }
        }
    }
    let finish = high_noise.then_some(Refinement {
        noise: filter.noise,
        imbalance: 0.0,
        clipped_black: 0.0,
    });
    (output, finish)
}

#[cfg(test)]
mod tests;
