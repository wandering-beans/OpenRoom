//! High-noise cell filter. A pilot made at three scales guides patch matching
//! and shrinkage of the original measurements. No learned weights or profiles.
use super::{Noise, Refinement, basis};
use rayon::prelude::*;
use std::array;

type Cell = [f32; 4];
type Patch<const N: usize> = [[Cell; N]; N];
const P: usize = 4; // cells per side of a matched patch
const K: usize = 8; // patches per group
const PYRAMID_LEVELS: usize = 2;
const RADIUS: usize = 9; // search radius in cells
type Group = [Patch<P>; K];

pub(super) fn needed(input: &[f32], noise: &Noise) -> bool {
    // Keep the cheaper spectral path for clean frames and weak repeated
    // patterns. The stabilizer needs a measurable shot component.
    if noise.shot < 1.0 / 8192.0 {
        return false;
    }
    // Consider both midtone noise and shadow coverage. Solve x² = 64 Var(x)
    // for SNR = 8.0 Count only shadows, never a uniform midtone texture.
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

// Estimate the gradient correlation from two separate sensor rows and
// again from two columns. Cross-products suppress the bias from independent
// noise. Within each row compare pairs with the same Bayer phase.
#[derive(Default)]
struct Gradients {
    energy: f64,
    alignment: f64,
}

impl Gradients {
    fn measure(&mut self, patch: &[f32], step: usize, cross: usize) {
        let sum =
            |x: usize, y: usize| patch[x * step + y * cross] + patch[(x + 1) * step + y * cross];
        let diff = |y| [sum(4, y) - sum(0, y), sum(8, y) - sum(4, y)];
        let ([a, b], [c, d]) = (diff(0), diff(1));
        self.energy += f64::from(a * c + b * d);
        self.alignment += f64::from(a * d + b * c);
    }

    fn coherence(&self) -> f32 {
        if self.energy <= f64::EPSILON {
            return 0.0;
        }
        (self.alignment / self.energy).clamp(0.0, 1.0) as f32
    }
}

#[derive(Default)]
struct Response {
    shared: f32,
    smooth: f32,
}

impl Response {
    // A fit to differences on a single CFA phase cannot see correlations
    // across phases. After stabilizing the noise, compare detail power on
    // the light axis with power on its three orthogonal color axes.
    fn measure(input: &[f32], width: usize, axis: &LightAxis, noise: &Noise) -> Self {
        let (w, h) = (width / 16, input.len() / width / 16);
        if w * h < 256 {
            return Self::default();
        }
        let dct = Dct::<8>::new();
        let transform = Stabilizer::new(noise);
        let mut gradient = Gradients::default();
        let mut bins: [Vec<[f32; 3]>; 2] = array::from_fn(|_| Vec::new());
        for top in (0..h).step_by(h.div_ceil(80).max(1)) {
            for left in (0..w).step_by(w.div_ceil(80).max(1)) {
                let patch = &input[16 * (top * width + left)..];
                let mut sum = 0.0;
                let mut block = [[[0.0; 4]; 8]; 8];
                for (y, row) in block.iter_mut().enumerate() {
                    for (x, out) in row.iter_mut().enumerate() {
                        let i = 2 * (y * width + x);
                        let raw = [
                            patch[i],
                            patch[i + 1],
                            patch[i + width],
                            patch[i + width + 1],
                        ];
                        sum += raw.iter().sum::<f32>();
                        *out = axis.project(raw.map(|x| transform.forward(x)));
                    }
                }
                // A 16×16 patch above half white may contain clipped channels.
                if !(0.0..128.0).contains(&sum) {
                    continue;
                }
                for j in [0, 4, 8, 12] {
                    gradient.measure(&patch[j * width..], 1, width);
                    gradient.measure(&patch[j..], width, 1);
                }
                let coeff = Dct::axis(&dct.forward, &Dct::axis(&dct.forward, &block));
                let mut high = 0.0;
                let mut color = 0.0;
                let mut mid = 0.0;
                for (y, row) in coeff.iter().enumerate() {
                    for (x, &[a, b, c, d]) in row.iter().enumerate() {
                        match x * x + y * y {
                            25.. => {
                                high += a * a;
                                color += b * b + c * c + d * d;
                            }
                            4..25 => mid += a * a,
                            _ => {}
                        }
                    }
                }
                bins[usize::from(sum > 0.04 * 256.0)].push([high, color, mid]);
            }
        }
        Self::from_bands(bins, gradient.coherence())
    }

    fn from_bands(bins: [Vec<[f32; 3]>; 2], coherence: f32) -> Self {
        let mut power = 1.5_f32;
        let mut confidence = 1.0_f32;
        let mut smooth = 0.0;
        for (bin, mut samples) in bins.into_iter().enumerate() {
            if samples.len() < 128 {
                return Self::default();
            }
            // The two annuli contain 42 and 18 frequencies. Scale the
            // quiet quartile by the corresponding chi-square quantiles.
            let rank = samples.len() / 4;
            let mut quarter = |p: usize| {
                samples
                    .select_nth_unstable_by(rank, |a, b| a[p].total_cmp(&b[p]))
                    .1[p]
            };
            let high = quarter(0) / (42.0 * 0.84547);
            let color = quarter(1) / (126.0 * 0.91239);

            power = power.min(high);
            confidence = confidence.min((high - color) / color.max(0.5) * 5.0);
            // The brighter bin guides high-signal smoothing. Avoid
            // treating texture as correlated noise on a sharp subject.
            if bin == 1 {
                let mid = quarter(2) / (18.0 * 0.75974);
                smooth = ((mid - high - 0.18) / 0.24).clamp(0.0, 1.0)
                    * ((coherence - 0.25) / 0.3).clamp(0.0, 1.0);
            }
        }
        // Require excess light power in *both* shadows and midtones.
        let shared = ((power - 1.15) * 1.5).clamp(0.0, 0.5) * confidence.max(0.0);
        Self { shared, smooth }
    }
}

// Brightness in stabilized space scales as twice the square root of the
// photon count. The DC coefficient also includes the size of the block,
// the four Bayer phases and, for the pyramid, its downsampling factor.
#[derive(Clone, Copy)]
struct Shrinkage {
    shot: f32,
    bias: f32,
    amount: f32,
}

impl Shrinkage {
    fn at(&self, dc: f32) -> f32 {
        self.amount * ((self.shot * (dc * dc - self.bias) - 0.025) / 0.125).clamp(0.0, 1.0)
    }
}

pub(super) fn filter(
    input: &[f32],
    width: usize,
    height: usize,
    fit: &Noise,
) -> (Vec<f32>, Refinement) {
    filter_cells(input, width, height, fit, true)
}

pub(super) fn filter_cells(
    input: &[f32],
    width: usize,
    height: usize,
    fit: &Noise,
    staggered: bool,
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
    // Check the stabilized color projections before changing the
    // shot/read balance. Limit the increase in the dark to protect stars.
    let response = Response::measure(input, width, &axis, &noise);
    let noise = Noise {
        shot: noise.shot * (1.0 + response.shared),
        read: noise.read * (1.0 + 0.75 * response.shared),
    };
    let transform = Stabilizer::new(&noise);
    let shrink = Shrinkage {
        shot: noise.shot,
        bias: transform.bias,
        amount: response.smooth,
    };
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
    let mut guide = pilot(&source, w, PYRAMID_LEVELS, 1.0 - 0.15 * imbalance, shrink);
    // Only Bayer samples are offset from the cell center. The X-Trans
    // averages already have the same spatial center in every channel.
    if staggered {
        align(&mut guide, Some(&mut source), w);
    }
    let mut cells = group_filter(&source, &guide, w, shrink);
    drop(guide);
    if staggered {
        align(&mut cells, None, w);
    }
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
    // The wider search window needs more overlap per anchor. Keep
    // stripes small enough to distribute the work on typical sensors.
    let stripe = if radius == 0 { 96 } else { 128 };
    let mut output = vec![[0.0; 4]; w * h];
    let anchors = |len: usize| {
        (0..=(len - N).next_multiple_of(step))
            .step_by(step)
            .map(move |x| x.min(len - N))
    };
    output
        .par_chunks_mut(stripe * w)
        .enumerate()
        .for_each(|(idx, rows)| {
            let top = idx * stripe;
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

fn pilot(
    input: &[Cell],
    w: usize,
    levels: usize,
    light_scale: f32,
    shrink: Shrinkage,
) -> Vec<Cell> {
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
        // A low-frequency fluctuation can survive the finest pass.
        // Increase the threshold in the two reduced-resolution guides.
        let dc = block[0][0][0] / ((8 * 4 * (1 << (PYRAMID_LEVELS - levels))) as f32);
        let strength = shrink.at(dc) * if levels == PYRAMID_LEVELS { 1.0 } else { 2.0 };
        let luma = (2.9 - 0.7 * activity) * light_scale * (1.0 + 0.4 * strength);
        let color = (3.2 - 1.25 * activity) * (1.0 + 0.1 * strength);
        let mut kept = 0.0;
        for sample in block.iter_mut().flatten().skip(1) {
            for (v, cut) in sample.iter_mut().zip([luma, color, color, color]) {
                let t = cut * cut;
                let gain = 1.0 - (t / (*v * *v).max(t)).powi(2);
                *v *= gain;
                kept += gain;
            }
        }
        // A block with only DC left decodes to a constant. Apply each
        // normalization in the same order as the separable inverse DCT.
        if kept == 0.0 {
            let factor = dct.forward[0][0];
            let mean = block[0][0].map(|v| v * factor * factor);
            add(pos, &[[mean; 8]; 8], 1.0 / 12.0);
        } else {
            add(pos, &dct.decode(&block), 1.0 / (12.0 + kept));
        }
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
    let mut residual = pilot(&small, half, levels - 1, light_scale, shrink);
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
    // One contiguous butterfly per patch pair, with all four channels together.
    let cells = group.as_flattened_mut().as_flattened_mut();
    let mut step = P * P;
    while step < cells.len() {
        for pair in cells.chunks_exact_mut(step * 2) {
            let (left, right) = pair.split_at_mut(step);
            for (a, b) in left.iter_mut().zip(right) {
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
    // Most candidates miss. Avoid indexing costs again until a patch qualifies.
    let mut maximum = f32::INFINITY;
    let offsets = [0, 2, 2 * w, 2 * w + 2];
    let target = offsets.map(|off| shape[pos + off]);
    // Compute one contiguous scanline of costs before updating the
    // nearest neighbors. The ranking still uses the original raster order.
    let start = x.saturating_sub(RADIUS);
    let last = (x + RADIUS).min(w - P);
    let width = last - start + 1;
    let mut distances = [0.0; 2 * RADIUS + 1];
    for j in y.saturating_sub(RADIUS)..=(y + RADIUS).min(h - P) {
        let row = j * w + start;
        let upper = &shape[row..row + width + 2];
        let lower = &shape[row + 2 * w..row + 2 * w + width + 2];
        let scores = &mut distances[..width];
        for (i, d) in scores.iter_mut().enumerate() {
            let samples = [upper[i], upper[i + 2], lower[i], lower[i + 2]];
            let mut diff = [0.0; 4];
            for (sample, cell) in samples.into_iter().zip(target) {
                for p in 0..4 {
                    diff[p] += (sample[p] - cell[p]).powi(2);
                }
            }
            *d = diff.into_iter().sum::<f32>();
        }
        for (i, &cost) in scores.iter().enumerate() {
            let other = row + i;
            if cost < maximum && other != pos {
                maximum = cost;
                costs[worst] = cost;
                best[worst] = other;
                for (k, &value) in costs.iter().enumerate().skip(1) {
                    if value > maximum {
                        worst = k;
                        maximum = value;
                    }
                }
            }
        }
    }
    best
}

fn group_filter(input: &[Cell], guide: &[Cell], w: usize, shrink: Shrinkage) -> Vec<Cell> {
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
        let dc = pilot[0][0][0][0] / ((K * P * 4) as f32);
        let strength = shrink.at(dc);
        let mut power = 4.0;
        let samples = data.iter_mut().flatten().flatten();
        for (index, (cell, g)) in samples.zip(pilot.iter().flatten().flatten()).enumerate() {
            if index == 0 {
                for p in 0..4 {
                    cell[p] = (g[p] + (0.35 - 0.2 * shrink.amount) * (cell[p] - g[p])) / K as f32;
                }
                continue;
            }
            // Small shared support retains weak color at a strong edge.
            let shared = 0.04 * g.iter().map(|z| z * z).sum::<f32>();
            for p in 0..4 {
                let e = g[p] * g[p] + shared;
                let variance = if p == 0 {
                    1.0 + 1.5 * strength
                } else {
                    1.5 + 0.5 * strength
                };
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
    fn matching_keeps_the_anchor_and_breaks_ties_in_scan_order() {
        let w = 20;
        let pos = 8 * w + 7;
        let flat = vec![[0.0; 4]; w * w];
        assert_eq!(nearest(&flat, pos, w), [pos, 0, 1, 2, 3, 4, 5, 6]);

        let ramp: Vec<_> = (0..w * w).map(|i| [i as f32; 4]).collect();
        let mut best = nearest(&ramp, pos, w);
        assert_eq!(best[0], pos);
        best.sort_unstable();
        assert_eq!(best, array::from_fn(|i| pos + i - 4));
    }

    #[test]
    fn walsh_only_mixes_matching_cells_and_reverses_up_to_scale() {
        let mut group = [[[[0.0; 4]; P]; P]; K];
        group[3][2][1][0] = 1.0;
        walsh(&mut group);
        assert_eq!(
            group.map(|patch| patch[2][1][0]),
            [1.0, -1.0, -1.0, 1.0, 1.0, -1.0, -1.0, 1.0]
        );
        walsh(&mut group);
        let mut expected = [[[[0.0; 4]; P]; P]; K];
        expected[3][2][1][0] = K as f32;
        assert_eq!(group, expected);
    }

    #[test]
    fn extra_noise_requires_both_tonal_ranges_and_a_color_difference() {
        let sample = |light: f32, color: f32| {
            [
                42.0 * 0.84547 * light,
                126.0 * 0.91239 * color,
                18.0 * 0.75974 * (light + 0.55),
            ]
        };
        let check = |a, b, c| Response::from_bands([vec![a; 150], vec![b; 150]], c);
        let high = sample(1.5, 1.0);
        let ordinary = sample(1.0, 1.0);
        let strong = check(high, high, 0.7);
        assert!(strong.shared > 0.45 && strong.shared <= 0.5);
        assert_eq!(check(ordinary, high, 0.7).shared, 0.0);
        assert_eq!(check(high, ordinary, 0.7).shared, 0.0);
        assert_eq!(check(high, sample(1.5, 1.55), 0.7).shared, 0.0);
        assert_eq!(check(high, high, 0.0).smooth, 0.0);
        assert!(strong.smooth > 0.95);
        let sparse = Response::from_bands([vec![high; 127], vec![high; 150]], 0.8);
        assert_eq!((sparse.shared, sparse.smooth), (0.0, 0.0));
    }

    #[test]
    fn split_gradients_need_consistent_direction_on_both_rows() {
        let mut g = Gradients::default();
        let mut pair = [0.0; 20];
        for (i, x) in pair.iter_mut().enumerate() {
            *x = (i % 10) as f32;
        }
        g.measure(&pair, 1, 10);
        assert_eq!(g.coherence(), 1.0);
        pair[10..].reverse();
        let mut opposite = Gradients::default();
        opposite.measure(&pair, 1, 10);
        assert_eq!(opposite.coherence(), 0.0);
        let mut flat = Gradients::default();
        flat.measure(&[0.0; 20], 1, 10);
        assert_eq!(flat.coherence(), 0.0);
    }

    #[test]
    fn brighter_patch_gets_bounded_extra_shrinkage() {
        let model = Shrinkage {
            shot: 0.005,
            bias: 1.0,
            amount: 0.75,
        };
        assert_eq!(model.at(1.0), 0.0);
        assert!(model.at(3.0) > 0.0 && model.at(3.0) < model.at(4.0));
        assert_eq!(model.at(10.0), 0.75);
    }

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
