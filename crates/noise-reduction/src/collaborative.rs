//! High-noise Bayer path. A pilot made at three scales guides patch matching
//! and shrinkage of the original measurements. No learned weights or profiles.
use super::{Noise, Refinement, basis};
use rayon::prelude::*;
use std::array;

type Cell = [f32; 4];
type Patch<const N: usize> = [[Cell; N]; N];
const P: usize = 4; // cells per side of a matched patch
const K: usize = 8; // patches per group
const RADIUS: usize = 9; // search radius in cells
type Group = [Patch<P>; K];

pub(super) fn needed(input: &[f32], noise: &Noise) -> bool {
    // Keep the cheaper spectral path for clean frames and weak repeated
    // patterns. The stabilizer needs a measurable shot component.
    if noise.shot < 1.0 / 8192.0 {
        return false;
    }
    // Consider both midtone noise and shadow coverage. Solve x² = 64 Var(x)
    // for SNR = 8. Count only shadows, never a uniform midtone texture.
    let a = 64.0 * noise.shot;
    let limit = (0.5 * (a + (a * a + 256.0 * noise.read).sqrt())).min(0.03);
    noise.midtone_power() >= 1.0
        || input.iter().step_by(31).filter(|&&x| x < limit).count() >= input.len().div_ceil(31 * 20)
}

// Generalized Anscombe transform with a linear continuation below one
// electron. Clipping to black here would lift the darkest shadows.
struct Stabilizer {
    shot: f32,
    bias: f32,
}

impl Stabilizer {
    fn new(noise: &Noise) -> Self {
        Self {
            shot: noise.shot,
            bias: noise.read / noise.shot.powi(2) + 0.375,
        }
    }

    fn forward(&self, x: f32) -> f32 {
        let s = x / self.shot + self.bias;
        if s < 1.0 {
            s.max(-4.0) + 1.0
        } else {
            2.0 * s.sqrt()
        }
    }

    fn inverse(&self, x: f32) -> f32 {
        let s = if x < 2.0 { x - 1.0 } else { x * x * 0.25 };
        self.shot * (s - self.bias)
    }

    // Squaring a filtered mean loses some of the variance removed by
    // shrinkage. Estimate that bias for each phase before clipping to black.
    fn offsets(&self, input: &[f32], cells: &[Cell], width: usize) -> Cell {
        let mut sum = [0.0_f64; 4];
        let mut count = 0usize;
        let rows = input.chunks_exact(2 * width);
        for (pair, row) in rows.zip(cells.chunks_exact(width.div_ceil(2))) {
            for (x, cell) in row[..width / 2].iter().enumerate() {
                let filtered = rotate(*cell).map(|v| self.inverse(v));
                // Reject the entire cell near highlights to keep the same
                // population for all four phases, even with clipping.
                if filtered.iter().any(|&v| v > 0.55) {
                    continue;
                }
                let j = 2 * x;
                for (p, i) in [j, j + 1, width + j, width + j + 1].into_iter().enumerate() {
                    sum[p] += f64::from(pair[i] - filtered[p]);
                }
                count += 1;
            }
        }
        // The inverse of the square-root transform has a nominal correction
        // of 1/4 shot unit. Bound the measured offset to twice that amount.
        if count < 128 {
            return [0.25 * self.shot; 4];
        }
        sum.map(|s| ((s / count as f64) as f32).clamp(0.0, 0.5 * self.shot))
    }
}

// Orthonormal, self-inverse. Common signal, top-bottom, left-right and
// diagonal differences. The ordering is independent of the red site's phase.
fn rotate([a, b, c, d]: Cell) -> Cell {
    [
        (a + b + c + d) * 0.5,
        (a + b - c - d) * 0.5,
        (a - b + c - d) * 0.5,
        (a - b - c + d) * 0.5,
    ]
}

// In stabilized space, a brightness change is approximately proportional
// to the square roots of the four sensor responses. Align this direction
// with the first axis. Otherwise a weak channel under colored light can
// make real luminance detail look like chroma noise.
struct LightAxis(Cell);

impl LightAxis {
    fn estimate(input: &[f32], width: usize) -> (Self, f32) {
        let mut sums = [0.0_f64; 4];
        // Stagger the sampled cells so repeated lines don't dominate.
        for (y, rows) in input.chunks_exact(2 * width).enumerate() {
            for x in (y % 7..width / 2).step_by(7) {
                let j = 2 * x;
                for (k, i) in [j, j + 1, width + j, width + j + 1].into_iter().enumerate() {
                    sums[k] += f64::from(rows[i].max(0.0));
                }
            }
        }
        // A channel one to two stops below the strongest has less signal
        // to constrain the intercept of the pooled noise fit.
        let lowest = sums.into_iter().fold(f64::INFINITY, f64::min);
        let highest = sums.into_iter().fold(0.0, f64::max);
        let imbalance = if highest > 0.0 {
            (2.0 - 4.0 * lowest / highest).clamp(0.0, 1.0) as f32
        } else {
            0.0
        };
        let total = sums.iter().sum::<f64>();
        let mut axis = if total > 0.0 {
            rotate(sums.map(|s| (s / total).sqrt() as f32))
        } else {
            [1.0, 0.0, 0.0, 0.0]
        };
        // A Householder reflection with v = (axis + e0) / sqrt(1 + axis[0])
        // maps axis to -e0 and leaves the other noise variances unchanged.
        axis[0] += 1.0;
        let norm = axis[0].sqrt();
        (Self(axis.map(|v| v / norm)), imbalance)
    }

    fn reflect(&self, mut value: Cell) -> Cell {
        let dot = self.0.iter().zip(value).map(|(a, b)| a * b).sum::<f32>();
        for (v, n) in value.iter_mut().zip(self.0) {
            *v -= dot * n;
        }
        value
    }

    fn project(&self, cell: Cell) -> Cell {
        let mut projected = self.reflect(rotate(cell));
        projected[0] = -projected[0];
        projected
    }

    fn restore(&self, mut cell: Cell) -> Cell {
        cell[0] = -cell[0];
        self.reflect(cell)
    }
}

// A read far below black can survive the stabilizer as a false dark
// feature. Require both an implausible signal in the dark and disagreement
// with neighbors of the same phase. Ordinary signed noise stays untouched.
fn sample(input: &[f32], i: usize, width: usize, noise: &Noise, floor: f32) -> f32 {
    let value = input[i];
    if value >= floor {
        return value;
    }
    let x = i % width;
    if x < 2 || x + 2 >= width || i < 2 * width || i + 2 * width >= input.len() {
        return value;
    }
    let a = input[i - 2];
    let b = input[i + 2];
    let c = input[i - 2 * width];
    let d = input[i + 2 * width];
    // Average the middle two so a single highlight cannot move the estimate.
    let middle = 0.5 * (a.min(b).max(c.min(d)) + a.max(b).min(c.max(d)));
    if middle > 0.0 && (middle - value).powi(2) > 16.0 * noise.variance(middle) {
        middle
    } else {
        value
    }
}

// After black subtraction, clipping at the ADC minimum creates a spike
// at the negative end of the histogram. Use the fraction of sub-black
// samples tied at that value. A few bad pixels are not enough evidence.
fn clipped_fraction(input: &[f32]) -> f32 {
    let mut floor = 0.0;
    let (mut at_floor, mut negative) = (0_usize, 0_usize);
    for &value in input.iter().step_by(31) {
        if value < 0.0 {
            negative += 1;
            if value < floor {
                floor = value;
                at_floor = 1;
            } else if value == floor {
                at_floor += 1;
            }
        }
    }
    // Require a distribution on the other side of the spike as well.
    // A uniform negative margin is not evidence of a clipped noise tail.
    let fraction = at_floor.min(negative - at_floor) as f32 / negative.max(4096) as f32;
    (fraction - 0.01).max(0.0)
}

pub(super) fn filter(
    input: &[f32],
    width: usize,
    height: usize,
    fit: &Noise,
) -> (Vec<f32>, Refinement) {
    let (w, h) = (width.div_ceil(2), height.div_ceil(2));
    let (axis, imbalance) = LightAxis::estimate(input, width);
    // Regularize the pooled slope around 4% of sensor white. Suppress more
    // noise in the weak shadows without darkening the well-exposed phases.
    let transfer = fit.shot * imbalance * 0.3;
    let noise = Noise {
        shot: fit.shot - transfer,
        read: fit.read + 0.04 * transfer,
    };
    let transform = Stabilizer::new(&noise);
    // Require a 3.5-sigma excursion even when the estimated intercept
    // vanishes. The shot term keeps the threshold below black in that case.
    let floor = -3.5 * noise.read.sqrt().max(0.75 * noise.shot);
    let mut source: Vec<Cell> = (0..w * h)
        .into_par_iter()
        .map(|i| {
            let (x, y) = (2 * (i % w), 2 * (i / w));
            // Mirror the last incomplete cell without changing phase.
            let right = if x + 1 == width { x - 1 } else { x + 1 };
            let bottom = if y + 1 == height { y - 1 } else { y + 1 };
            axis.project(
                [
                    y * width + x,
                    y * width + right,
                    bottom * width + x,
                    bottom * width + right,
                ]
                .map(|j| transform.forward(sample(input, j, width, &noise, floor))),
            )
        })
        .collect();
    let mut guide = pilot(&source, w, 2, 1.0 - 0.15 * imbalance);
    align(&mut guide, Some(&mut source), w);
    let mut cells = group_filter(&source, &guide, w);
    drop(guide);
    align(&mut cells, None, w);
    cells.par_iter_mut().for_each(|v| *v = axis.restore(*v));
    let offsets = transform.offsets(input, &cells, width);
    let clipped = clipped_fraction(input);
    // Censoring masks negative offsets in the darkest patch means. Use a
    // small pooled allowance for the missing tail, capped at 0.1 read RMS.
    // Do not add it on top of an already measured black correction.
    let allowance = clipped.min(0.1) * noise.read.sqrt();
    let black = super::black::correction(input, width, noise.read).map(|v| v.max(allowance));
    // Near white, even an unsaturated surface can have many clipped
    // measurements. Restoring every one of them produces bright speckles.
    // Preserve isolated highlights outside the expected noise envelope.
    let highlight = 1.0 - 3.0 * noise.variance(1.0).sqrt();
    // Every output site is overwritten. Reuse the four-phase allocation
    // and discard the padding introduced for odd sensor dimensions.
    let mut out = source.into_flattened();
    out.truncate(input.len());
    out.par_chunks_mut(2 * width)
        .enumerate()
        .for_each(|(y, rows)| {
            for (x, cell) in cells[y * w..(y + 1) * w].iter().enumerate() {
                for (p, v) in rotate(*cell).into_iter().enumerate() {
                    let col = 2 * x + p % 2;
                    let i = (p / 2) * width + col;
                    if col < width && i < rows.len() {
                        let raw = input[2 * y * width + i];
                        let level = transform.inverse(v) + offsets[p];
                        // Changing the black point must not move sensor white.
                        let estimate = (level + (1.0 - level) * black[p]).clamp(0.0, 1.0);
                        rows[i] = if raw == 1.0 && estimate < highlight {
                            raw
                        } else {
                            estimate
                        };
                    }
                }
            }
        });
    // Propagate the black-point adjustment into the pooled color model:
    // Y = scale * X + black, so Var(Y) = scale² * Var(X).
    let shift = black.iter().sum::<f32>() * 0.25;
    let scale = 1.0 - shift;
    let noise = Noise {
        shot: scale * noise.shot,
        read: (scale * (scale * noise.read - shift * noise.shot)).max(0.0),
    };
    (
        out,
        Refinement {
            noise,
            imbalance,
            // Fade in the color adjustment between 1% and 3% clipping.
            clipped_black: (clipped / 0.02).min(1.0),
        },
    )
}

// All four phases share one spatial grid but are offset by a quarter cell
// from its center. Subtract the pilot's intensity gradient before comparing
// colors. Restore the offsets from the filtered intensity before demosaicing.
fn align(guide: &mut [Cell], source: Option<&mut [Cell]>, w: usize) {
    let light: Vec<_> = guide.iter().map(|p| p[0]).collect();
    let h = light.len() / w;
    let gradient = |i: usize, pos: usize, len: usize, pitch: usize| {
        let diff = |r: usize| {
            if pos >= r && pos + r < len {
                light[i + r * pitch] - light[i - r * pitch]
            } else {
                0.0
            }
        };
        1.75 * diff(1) / 8.0 - 0.75 * diff(2) / 16.0
    };
    let shifts = (0..light.len())
        .into_par_iter()
        .map(|i| (gradient(i, i / w, h, w), gradient(i, i % w, w, 1)));
    if let Some(src) = source {
        guide
            .par_iter_mut()
            .zip(src)
            .zip(shifts)
            .for_each(|((g, s), (dy, dx))| {
                g[1] += dy;
                g[2] += dx;
                s[1] += dy;
                s[2] += dx;
            });
    } else {
        guide.par_iter_mut().zip(shifts).for_each(|(g, (dy, dx))| {
            g[1] -= dy;
            g[2] -= dx;
        });
    }
}

struct Dct<const N: usize> {
    forward: [[f32; N]; N],
    inverse: [[f32; N]; N],
}

impl<const N: usize> Dct<N> {
    fn new() -> Self {
        let forward = basis();
        let inverse = array::from_fn(|x| array::from_fn(|k| forward[k][x]));
        Self { forward, inverse }
    }

    fn axis(matrix: &[[f32; N]; N], src: &Patch<N>) -> Patch<N> {
        let mut dst = [[[0.0; 4]; N]; N];
        for (k, kernel) in matrix.iter().enumerate() {
            let mut row = [[0.0; 4]; N];
            for (weight, samples) in kernel.iter().zip(src) {
                for x in 0..N {
                    for p in 0..4 {
                        row[x][p] += samples[x][p] * weight;
                    }
                }
            }
            for x in 0..N {
                dst[x][k] = row[x];
            }
        }
        dst
    }

    fn read(&self, src: &[Cell], pos: usize, w: usize) -> Patch<N> {
        let mut block = [[[0.0; 4]; N]; N];
        for (i, row) in block.iter_mut().enumerate() {
            let start = pos + w * i;
            row.copy_from_slice(&src[start..start + N]);
        }
        Self::axis(&self.forward, &Self::axis(&self.forward, &block))
    }

    fn decode(&self, block: &Patch<N>) -> Patch<N> {
        Self::axis(&self.inverse, &Self::axis(&self.inverse, block))
    }
}

// Re-evaluate anchors in a narrow overlap. Each job accumulates only the
// rows it owns, so thread count and scheduling never change the result.
fn overlap<const N: usize>(
    w: usize,
    h: usize,
    step: usize,
    radius: usize,
    process: impl Fn(usize, &mut dyn FnMut(usize, &Patch<N>, f32)) + Sync,
) -> Vec<Cell> {
    const STRIPE: usize = 160;
    let mut output = vec![[0.0; 4]; w * h];
    let anchors = |len: usize| {
        (0..=(len - N).next_multiple_of(step))
            .step_by(step)
            .map(move |x| x.min(len - N))
    };
    output
        .par_chunks_mut(STRIPE * w)
        .enumerate()
        .for_each(|(idx, rows)| {
            let top = idx * STRIPE;
            let bottom = top + rows.len() / w;
            let mut weight = vec![0.0; rows.len()];
            let mut add = |pos: usize, block: &Patch<N>, conf: f32| {
                let (x, y) = (pos % w, pos / w);
                for i in y.max(top)..(y + N).min(bottom) {
                    let offset = (i - top) * w + x;
                    for j in 0..N {
                        for p in 0..4 {
                            rows[offset + j][p] += conf * block[i - y][j][p];
                        }
                        weight[offset + j] += conf;
                    }
                }
            };
            for y in anchors(h).filter(|y| y + N + radius > top && *y < bottom + radius) {
                for x in anchors(w) {
                    process(y * w + x, &mut add);
                }
            }
            for (cell, den) in rows.iter_mut().zip(weight) {
                for v in cell {
                    *v /= den;
                }
            }
        });
    output
}

fn pilot(input: &[Cell], w: usize, levels: usize, light_scale: f32) -> Vec<Cell> {
    let h = input.len() / w;
    let dct = Dct::<8>::new();
    let mut coarse = overlap(w, h, 2, 0, |pos, add| {
        let mut block = dct.read(input, pos, w);
        // A single large coefficient can be a noise outlier. Several
        // independent large coefficients indicate texture. Retain weaker
        // color components there to keep narrow colored edges saturated.
        let support = block
            .iter()
            .flatten()
            .skip(1)
            .flatten()
            .filter(|v| v.abs() > 3.6)
            .count();
        let activity = (support.saturating_sub(1) as f32 / 8.0).min(1.0);
        let luma = (2.9 - 0.7 * activity) * light_scale;
        let color = 3.2 - 1.25 * activity;
        let mut kept = 0.0;
        for sample in block.iter_mut().flatten().skip(1) {
            for (v, cut) in sample.iter_mut().zip([luma, color, color, color]) {
                let t = cut * cut;
                let gain = 1.0 - (t / (*v * *v).max(t)).powi(2);
                *v *= gain;
                kept += gain;
            }
        }
        add(pos, &dct.decode(&block), 1.0 / (12.0 + kept));
    });
    if levels == 0 {
        return coarse;
    }
    // Downsample with unit noise gain. Replace just the low-frequency
    // residual, keeping fine structure at its native scale.
    let half = w / 2;
    let reduce = |src: &[Cell], j: usize| -> Cell {
        let i = j / half * 2 * w + 2 * (j % half);
        array::from_fn(|p| (src[i][p] + src[i + 1][p] + src[i + w][p] + src[i + w + 1][p]) * 0.5)
    };
    let small: Vec<_> = (0..half * (h / 2)).map(|j| reduce(input, j)).collect();
    let mut residual = pilot(&small, half, levels - 1, light_scale);
    for (j, v) in residual.iter_mut().enumerate() {
        let a = reduce(&coarse, j);
        for p in 0..4 {
            v[p] = (v[p] - a[p]) * 0.5;
        }
    }
    coarse.par_chunks_mut(w).enumerate().for_each(|(y, row)| {
        for (x, cell) in row.iter_mut().enumerate() {
            let correction = super::upsample(&residual, half, x, y);
            for p in 0..4 {
                cell[p] += correction[p];
            }
        }
    });
    coarse
}

// Unnormalized Walsh-Hadamard transform across the matched patches. Its
// inverse is the same transform divided by K.
fn walsh(group: &mut Group) {
    let mut step = 1;
    while step < K {
        for pair in group.chunks_exact_mut(step * 2) {
            let (left, right) = pair.split_at_mut(step);
            for (a, b) in left
                .iter_mut()
                .flatten()
                .flatten()
                .zip(right.iter_mut().flatten().flatten())
            {
                for p in 0..4 {
                    (a[p], b[p]) = (a[p] + b[p], a[p] - b[p]);
                }
            }
        }
        step *= 2;
    }
}

// Each descriptor consists of the four 2×2 quadrant sums, evaluated once
// per location. Always include the anchor, even in a perfectly flat field.
fn nearest(shape: &[Cell], pos: usize, w: usize) -> [usize; K] {
    let (x, y) = (pos % w, pos / w);
    let h = shape.len() / w;
    let mut best = [pos; K];
    let mut costs = [f32::INFINITY; K];
    let mut worst = 1;
    let offsets = [0, 2, 2 * w, 2 * w + 2];
    let target = offsets.map(|off| shape[pos + off]);
    for j in y.saturating_sub(RADIUS)..=(y + RADIUS).min(h - P) {
        for i in x.saturating_sub(RADIUS)..=(x + RADIUS).min(w - P) {
            let other = j * w + i;
            let mut dist = [0.0; 4];
            for (off, cell) in offsets.into_iter().zip(target) {
                let sample = shape[other + off];
                for p in 0..4 {
                    dist[p] += (sample[p] - cell[p]).powi(2);
                }
            }
            let cost = dist.into_iter().sum::<f32>();
            if cost < costs[worst] && other != pos {
                costs[worst] = cost;
                best[worst] = other;
                for k in 1..K {
                    if costs[k] > costs[worst] {
                        worst = k;
                    }
                }
            }
        }
    }
    best
}

fn group_filter(input: &[Cell], guide: &[Cell], w: usize) -> Vec<Cell> {
    let h = input.len() / w;
    let mut shape = vec![[0.0; 4]; w * h];
    shape
        .par_chunks_mut(w)
        .take(h - 1)
        .enumerate()
        .for_each(|(y, row)| {
            for (x, cell) in row[..w - 1].iter_mut().enumerate() {
                let i = y * w + x;
                *cell = array::from_fn(|p| {
                    guide[i][p] + guide[i + 1][p] + guide[i + w][p] + guide[i + w + 1][p]
                });
            }
        });
    let dct = Dct::<P>::new();
    overlap(w, h, 3, RADIUS, |pos, add| {
        let best = nearest(&shape, pos, w);
        let mut pilot = best.map(|i| dct.read(guide, i, w));
        let mut data = best.map(|i| dct.read(input, i, w));
        walsh(&mut pilot);
        walsh(&mut data);
        // Keep a contribution from the measured group mean, so a pilot
        // smoothed across a color boundary cannot set the entire patch's tint.
        // For all other frequencies use a pilot-guided Wiener estimate.
        let mut power = 4.0;
        let samples = data.iter_mut().flatten().flatten();
        for (index, (cell, g)) in samples.zip(pilot.iter().flatten().flatten()).enumerate() {
            if index == 0 {
                for p in 0..4 {
                    cell[p] = (g[p] + 0.35 * (cell[p] - g[p])) / K as f32;
                }
                continue;
            }
            // Small shared support retains weak color at a strong edge.
            let shared = 0.04 * g.iter().map(|z| z * z).sum::<f32>();
            for p in 0..4 {
                let e = g[p] * g[p] + shared;
                let variance = if p == 0 { 1.0 } else { 1.5 };
                let gain = e / (e + K as f32 * variance);
                cell[p] *= gain / K as f32;
                power += gain * gain;
            }
        }
        walsh(&mut data);
        let confidence = 1.0 / (12.0 + power);
        for (i, block) in best.into_iter().zip(&data) {
            add(i, &dct.decode(block), confidence);
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clipping_requires_a_repeated_negative_floor() {
        let mut data = vec![0.0; 31 * 5000];
        assert_eq!(clipped_fraction(&data), 0.0);
        // Smooth signed noise and a single extreme excursion are not a pileup.
        for (i, value) in data.iter_mut().step_by(31).enumerate() {
            *value = -(i as f32 + 1.0) * 1e-6;
        }
        assert_eq!(clipped_fraction(&data), 0.0);
        data[..31 * 100].fill(-0.02);
        assert!((clipped_fraction(&data) - 0.01).abs() < 1e-6);
        data[..31 * 160].fill(-0.02);
        assert!((clipped_fraction(&data) - 0.022).abs() < 1e-6);
        assert_eq!(clipped_fraction(&data[..31 * 12]), 0.0);
        data.fill(-0.02);
        assert_eq!(clipped_fraction(&data), 0.0);
    }

    #[test]
    fn only_extreme_negative_outliers_with_same_phase_support_are_replaced() {
        let noise = Noise {
            shot: 0.008,
            read: 0.00016,
        };
        let w = 9;
        let i = 4 * w + 4;
        let mut data = vec![0.8; w * w];
        let at = |data: &[f32], j| sample(data, j, w, &noise, -0.045);
        data[i] = -0.072;
        data[i - 2] = 0.05;
        data[i + 2] = 0.1;
        data[i - 2 * w] = 0.12;
        data[i + 2 * w] = 1.0;
        assert!((at(&data, i) - 0.11).abs() < 1e-6);
        data[i] = -0.025;
        assert_eq!(at(&data, i), data[i]);
        data[0] = -0.072;
        assert_eq!(at(&data, 0), data[0]);
        data.fill(0.0);
        data[i] = -0.072;
        data[i + 2] = 1.0;
        assert_eq!(at(&data, i), data[i]);
    }

    #[test]
    fn negative_pair_does_not_leave_a_dark_speck() {
        let (w, h) = (96, 88);
        let mut input = vec![0.09; w * h];
        let i = w * 35 + 34;
        input[i] = -0.073;
        input[i + w] = -0.072;
        let noise = Noise {
            shot: 0.008,
            read: 0.00016,
        };
        let out = filter(&input, w, h, &noise).0;
        for j in [i, i + w] {
            assert!((out[j] - 0.09).abs() < 0.001);
        }
    }

    #[test]
    fn light_axis_separates_response_from_color_without_losing_energy() {
        for (signal, expected) in [
            ([0.0; 4], 0.0),
            ([0.25; 4], 0.0),
            ([0.1, 0.8, 0.8, 0.4], 1.0),
        ] {
            let (axis, imbalance) = LightAxis::estimate(&signal, 2);
            assert_eq!(imbalance, expected);
            let light = axis.project(signal.map(f32::sqrt));
            assert!(light[1..].iter().all(|a| a.abs() < 1e-6));
            let raw = [3.0, -1.4, 0.0, 6.5];
            let projected = axis.project(raw);
            let energy = |v: Cell| v.iter().map(|x| x * x).sum::<f32>();
            assert!((energy(raw) - energy(projected)).abs() < 2e-5);
            for (v, u) in rotate(axis.restore(projected)).into_iter().zip(raw) {
                assert!((v - u).abs() < 2e-6);
            }
        }
    }

    #[test]
    fn regularization_preserves_variance_at_the_pivot() {
        let (w, h) = (72, 66);
        let cast: Vec<_> = (0..w * h)
            .map(|i| if i % 2 == 0 { 0.02 } else { 0.2 })
            .collect();
        let noise = Noise {
            shot: 0.005,
            read: 0.00002,
        };
        let (_, params) = filter(&cast, w, h, &noise);
        assert_eq!(params.imbalance, 1.0);
        assert!(params.noise.read > noise.read && params.noise.shot < noise.shot);
        assert!((noise.variance(0.04) - params.noise.variance(0.04)).abs() < 1e-9);
    }
}
