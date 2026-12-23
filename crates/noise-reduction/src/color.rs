//! Reduce false color left by demosaicing. Fit local chroma as a function of
//! light at half resolution, then evaluate that model at each sensor pixel.
use super::{Noise, Refinement, reflect, upsample};
use rayon::prelude::*;

const FLOOR: f32 = 0.001;
const RADII: [usize; 3] = [2, 5, 11];
// Each pass uses three nested windows plus a residual window of radius <= 3.
// Allow for flat-field averaging, tangent interpolation (LINE + 1)
// and a final neighboring cell for bilinear reconstruction.
const LINE: usize = 4;
const FLAT_RADIUS: usize = 11;
const HALO: usize = 3 * (2 + 5 + 11) + 2 + 3 + 3 + FLAT_RADIUS + LINE + 2;
const TILE: usize = 512;
const BAND: usize = 384;
type Base = [f32; 4]; // intensity, relative texture energy, red and blue differences
type Model = [f32; 6]; // intensity, two differences, two slopes, light gain

fn components(rgb: &[u16]) -> [f32; 3] {
    let f = |n: u16| (n as f32 / 65535.0 + FLOOR).sqrt();
    let (r, g, b) = (f(rgb[0]), f(rgb[1]), f(rgb[2]));
    let y = 0.3 * (r + b) + 0.4 * g;
    [y, r - y, b - y]
}

fn variance(y: f32, noise: &Noise) -> f32 {
    0.25 * (noise.shot + noise.read / (y * y + 0.004))
}

// 0.3 R + 0.4 G + 0.3 B = 0 for the three differences.
fn energy(r: f32, b: f32) -> f32 {
    let g = -0.75 * (r + b);
    (r * r + g * g + b * b) / 3.0
}

fn half_resolution(rgb: &[u16], width: usize, height: usize, noise: &Noise) -> Vec<Base> {
    let w = width.div_ceil(2);
    let mut out = vec![[0.0; 4]; w * height.div_ceil(2)];
    out.par_chunks_mut(w).enumerate().for_each(|(y, row)| {
        for (x, cell) in row.iter_mut().enumerate() {
            let [mut light, mut square, mut red, mut blue] = [0.0; 4];
            for i in 2 * y..=(2 * y + 1).min(height - 1) {
                for j in 2 * x..=(2 * x + 1).min(width - 1) {
                    let [l, r, b] = components(&rgb[3 * (i * width + j)..]);
                    light += l;
                    square += l * l;
                    red += r;
                    blue += b;
                }
            }
            let n = ((height - 2 * y).min(2) * (width - 2 * x).min(2)) as f32;
            let l = light / n;
            let texture = (square / n - l * l).max(0.0) / variance(l, noise);
            *cell = [l, texture, red / n, blue / n];
        }
    });
    out
}

// Sliding window means in O(pixels), independent of the smoothing radius.
// Accumulate in f64 so that subtracting two moments is stable in flat areas.
fn horizontal<const D: usize>(src: &[[f32; D]], row: &mut [[f64; D]], r: usize) {
    let last = src.len() - 1;
    let mut sum = [0.0; D];
    for j in 0..=2 * r {
        let v = src[j.abs_diff(r)];
        for k in 0..D {
            sum[k] += f64::from(v[k]);
        }
    }
    row[0] = sum;
    for x in 1..src.len() {
        let add = src[last - (x + r).abs_diff(last)];
        let sub = src[x.abs_diff(r + 1)];
        for k in 0..D {
            sum[k] += f64::from(add[k]) - f64::from(sub[k]);
        }
        row[x] = sum;
    }
}

pub(super) fn blur<const D: usize>(data: &mut [[f32; D]], w: usize, r: usize) {
    let h = data.len() / w;
    let span = 2 * r + 1;
    let norm = 1.0 / (span * span) as f64;
    // Keep the outgoing row one more step. This avoids a tile-sized f64
    // image per pass and allows the source rows to be overwritten in place.
    let capacity = span + 1;
    let mut ring = vec![[0.0; D]; capacity * w];
    let mut sums = vec![[0.0; D]; w];
    for y in 0..h + r {
        if y < h {
            let start = (y % capacity) * w;
            horizontal(&data[y * w..(y + 1) * w], &mut ring[start..start + w], r);
        }
        if y < r {
            continue;
        }
        if y == r {
            for j in 0..span {
                for (sum, v) in sums.iter_mut().zip(&ring[j.abs_diff(r) * w..]) {
                    for k in 0..D {
                        sum[k] += v[k];
                    }
                }
            }
        }
        let add = (reflect(y as isize, h) % capacity) * w;
        let sub = (y.abs_diff(span) % capacity) * w;
        let row = &mut data[(y - r) * w..(y - r + 1) * w];
        for x in 0..w {
            for k in 0..D {
                if y != r {
                    sums[x][k] += ring[add + x][k] - ring[sub + x][k];
                }
                row[x][k] = (sums[x][k] * norm) as f32;
            }
        }
    }
}

// Compare RMS gradients over four and eight sensor pixels. A soft edge
// keeps its direction across adjacent intervals, unlike fine texture.
// Measure the frame once so adjacent tiles use the same prior.
fn smoothness(base: &[Base], w: usize, noise: &Noise) -> f32 {
    let (mut power, mut near, mut far) = (0.0, 0.0, 0.0);
    for rows in base.windows(5 * w).step_by(w) {
        for x in 2..w - 2 {
            let i = 2 * w + x;
            let delta = |d: usize| (rows[i + d][0] - rows[i - d][0]).powi(2);
            power += f64::from(rows[i][0].powi(2));
            near += f64::from(delta(1) + delta(w));
            far += f64::from(delta(2) + delta(2 * w));
        }
    }
    let contrast = (near / power.max(f64::EPSILON)).sqrt() as f32;
    let soft = ((0.11 - contrast) / 0.035).clamp(0.0, 1.0);
    // For neighboring gradients A and B with similar energy,
    // E[(A+B)^2] = 2 E[A^2] (1 + corr). Only adjust mixed scenes.
    let coherence = (far / (2.0 * near).max(f64::EPSILON) - 1.0).clamp(0.0, 1.0) as f32;
    let prior = soft + soft * (1.0 - soft) * coherence.powi(2);
    // Large smooth contours can dominate RMS contrast. In a high-SNR
    // scene judge their smoothness by direction instead of amplitude.
    let cells = (base.len() / w - 4) * (w - 4);
    let snr2 = (near / cells as f64) as f32 / variance(0.4, noise);
    let contours = ((snr2 - 1.0) * 0.5).clamp(0.0, 1.0) * (2.0 * coherence).min(0.7);
    prior.max(contours)
}

// Suppress luminance fluctuations only where neighborhood energy is
// consistent with noise. Texture thresholds decrease with spatial scale.
fn light_pass(model: &mut [Model], v: &[f32], w: usize, r: usize, soft: f32, recovery: f32) {
    let mut diff: Vec<_> = model.iter().map(|m| [m[0]]).collect();
    blur(&mut diff, w, r);
    for (x, m) in diff.iter_mut().zip(&*model) {
        x[0] = m[0] - x[0];
    }
    let mut power: Vec<_> = diff.iter().map(|d| [d[0] * d[0]]).collect();
    blur(&mut power, w, r);
    let scale = (0.08 / r as f32).powi(2);
    let smooth_scale = (0.175 / (r as f32).powf(1.25)).powi(2);
    for i in 0..model.len() {
        // With strong texture, quickly turn off smoothing at edges. On
        // smoother subjects, shrink high-frequency outliers more gradually.
        let relative = power[i][0].max(0.0) / v[i];
        let texture = 1.0 / (1.0 + (relative / scale).powi(2));
        // In low-contrast scenes, the sensor fit alone can be much smaller
        // than the residual from interpolation. Set a floor of ~0.003 in
        // square-root light at the finest scale, decreasing with radius.
        let level = v[i].max(1.0 / 4096.0);
        let smooth = 1.0 / (1.0 + (power[i][0].max(0.0) / (level * smooth_scale)).sqrt());
        let shrink = texture + soft * (smooth - texture);
        // Fade at large steps to avoid ringing and in featureless areas
        // to avoid undoing noise suppression.
        let restore = recovery * (1.0 - shrink) / (1.0 + relative / (0.7 * r as f32));
        model[i][0] -= diff[i][0] * (shrink - restore);
    }
}

fn color_pass(base: &[Base], model: &mut [Model], v: &[f32], w: usize, r: usize) {
    let mut moments: Vec<_> = base
        .iter()
        .zip(&*model)
        .map(|(p, m)| {
            let (y, a, b) = (p[0], m[1], m[2]);
            [y, y * y, a, b, a * y, b * y]
        })
        .collect();
    blur(&mut moments, w, r);
    let mut error = vec![[0.0]; base.len()];
    for i in 0..base.len() {
        let [mean, second, a, b, ay, by] = moments[i];
        let eps = 0.07 * v[i];
        let denom = (second - mean * mean).max(0.0) + eps;
        // In flat areas favor constant channel ratios over a free intercept.
        let prior = eps / (mean + FLOOR);
        let ar = (ay - a * mean + prior * a) / denom;
        let ab = (by - b * mean + prior * b) / denom;
        let br = a - ar * mean;
        let bb = b - ab * mean;
        let y = base[i][0];
        error[i][0] = energy(model[i][1] - ar * y - br, model[i][2] - ab * y - bb);
        moments[i] = [ar, ab, br, bb, 1.0, 0.0];
    }
    blur(&mut error, w, r);
    // Average overlapping regressions with less weight on poor predictions.
    for i in 0..base.len() {
        let trust = 1.0 / (1.0 + error[i][0].max(0.0) / (v[i] * 0.015_f32.powi(2)));
        for value in &mut moments[i] {
            *value *= trust;
        }
    }
    blur(&mut moments, w, r);
    for i in 0..base.len() {
        let [ar, ab, br, bb, weight, _] = moments[i];
        let y = base[i][0];
        let dr = model[i][1] - (ar * y + br) / weight;
        let db = model[i][2] - (ab * y + bb) / weight;
        error[i][0] = energy(dr, db);
        moments[i] = [dr, db, ar / weight, ab / weight, 0.0, 0.0];
    }
    blur(&mut error, w, r.min(3));
    let scale = (0.21 * (4.0 / (2 * r + 1) as f32).powf(0.7)).powi(2);
    for i in 0..base.len() {
        let q = error[i][0].max(0.0) / (v[i] * scale);
        let gain = 1.0 / (1.0 + q * q);
        let m = &mut model[i];
        let [dr, db, ar, ab, _, _] = moments[i];
        m[1] -= gain * dr;
        m[2] -= gain * db;
        m[3] += gain * (ar - m[3]);
        m[4] += gain * (ab - m[4]);
    }
}

// A small fluctuation can survive match filtering if similar outliers are
// nearby. Average it only when the wider field is also featureless. Use
// the unsmoothed guide to protect thin lines and isolated points.
fn flat_pass(base: &[Base], model: &mut [Model], v: &[f32], w: usize) {
    let mut mean: Vec<_> = base
        .iter()
        .zip(&*model)
        .map(|(p, m)| [p[0], p[0] * p[0], m[1], m[2], energy(m[1], m[2])])
        .collect();
    blur(&mut mean, w, FLAT_RADIUS);
    for i in 0..model.len() {
        // Different hues can have the same intensity at an edge.
        let [y, second, a, b, color] = mean[i];
        let variation = (second - y * y).max(0.0) + (color - energy(a, b)).max(0.0);
        let q = variation / (v[i] * 0.17_f32.powi(2));
        let amount = 1.0 / (1.0 + q * q * q);
        let m = &mut model[i];
        // Compensate attenuation of mid-scale color detail only above
        // the noise floor. Taper at strong transitions to avoid halos.
        let da = m[1] - a;
        let db = m[2] - b;
        let e = energy(da, db) / v[i];
        let restore = 0.08 * e / (e + 0.05_f32.powi(2)) / (1.0 + e / 0.70_f32.powi(2));
        let blend = amount - restore * (1.0 - amount);
        m[0] += amount * (y - m[0]);
        m[1] -= blend * da;
        m[2] -= blend * db;
        m[5] = 1.0 - amount;
    }
}

// Average along the tangent to an edge, not across it. For a corner or
// fine texture both eigenvalues are large and we keep the original model.
fn along_edges(model: &mut [Model], v: &[f32], w: usize) {
    let h = model.len() / w;
    let mut tensor = vec![[0.0; 3]; model.len()];
    for y in 1..h - 1 {
        for x in 1..w - 1 {
            let i = y * w + x;
            // Include chroma in the structure tensor. A brightness edge
            // can cross an equally strong boundary between two hues.
            let gradient = |d: usize| {
                let delta = |c: usize| 0.5 * (model[i + d][c] - model[i - d][c]);
                [delta(0), delta(1), delta(2)]
            };
            let [dx, rx, bx] = gradient(1);
            let [dy, ry, by] = gradient(w);
            let cross = (rx * ry + bx * by + 0.75_f32.powi(2) * (rx + bx) * (ry + by)) / 3.0;
            tensor[i] = [
                dx * dx + energy(rx, bx),
                dx * dy + cross,
                dy * dy + energy(ry, by),
            ];
        }
    }
    blur(&mut tensor, w, 2);
    let src: Vec<_> = model.iter().map(|m| [m[0], m[1], m[2]]).collect();
    let margin = LINE + 1;
    for y in margin..h - margin {
        for x in margin..w - margin {
            let i = y * w + x;
            let [xx, xy, yy] = tensor[i];
            let gap = ((xx - yy).powi(2) + 4.0 * xy * xy).sqrt();
            let major = 0.5 * (xx + yy + gap);
            let minor = (0.5 * (xx + yy - gap)).max(0.0);
            let floor = v[i] * 0.12_f32.powi(2);
            let weight = gap / (major + floor) / (1.0 + (minor / floor).powi(2));
            if weight < 0.01 {
                continue;
            }
            // Step along the longer axis of the unit tangent. Interpolate
            // on the other axis to avoid snapping to a compass direction.
            let (step, cross) = if xx >= yy { (w, 1) } else { (1, w) };
            let slope = (-xy / (major - xx.min(yy))).clamp(-1.0, 1.0);
            let mut sum = [0.0; 3];
            for j in 1..=LINE {
                let t = slope * j as f32;
                let n = t.floor();
                let fraction = t - n;
                let a = (j * step) as isize + n as isize * cross as isize;
                let b = a + cross as isize;
                // The margin reserves LINE + 1 cells on every side.
                let pair = |d: isize, k: usize| {
                    src[(i as isize + d) as usize][k] + src[(i as isize - d) as usize][k]
                        - 2.0 * src[i][k]
                };
                for (k, s) in sum.iter_mut().enumerate() {
                    *s += (LINE + 1 - j) as f32
                        * ((1.0 - fraction) * pair(a, k) + fraction * pair(b, k));
                }
            }
            for (out, residual) in model[i].iter_mut().zip(sum) {
                *out += weight / ((LINE + 1).pow(2) as f32) * residual;
            }
        }
    }
}

fn fit(base: &[Base], w: usize, params: &Refinement, soft: f32) -> Vec<Model> {
    let mut v: Vec<_> = base.iter().map(|x| variance(x[0], &params.noise)).collect();
    let mut model: Vec<_> = base
        .iter()
        .map(|&[y, _, r, b]| [y, r, b, 0.0, 0.0, 1.0])
        .collect();
    // Mixed scenes use both texture priors. Compensate the resulting loss
    // of fine detail only at high noise. A frame triggered by dark shadows
    // alone does not need extra contrast in its already clean midtones.
    let noisy = (params.noise.midtone_power() - 1.0).clamp(0.0, 1.0);
    let clipped = params.clipped_black;
    let mixed = 0.75 * soft * (1.0 - soft);
    let extra = noisy * (mixed + clipped * (0.12 - mixed));
    for r in [1, 2, 4, 8] {
        let recovery = 0.05 * params.imbalance + extra / r as f32;
        light_pass(&mut model, &v, w, r, soft, recovery);
    }
    // With a truncated noise tail the unconstrained model smooths too far
    // across dark color boundaries. Halve the chroma threshold at most.
    if clipped > 0.0 {
        for value in &mut v {
            *value *= 1.0 - 0.75 * clipped;
        }
    }
    for r in RADII {
        color_pass(base, &mut model, &v, w, r);
    }
    flat_pass(base, &mut model, &v, w);
    along_edges(&mut model, &v, w);
    model
}

fn apply(
    rgb: &mut [u16],
    [l, texture, _, _]: Base,
    [light, red, blue, ar, ab, gain]: Model,
    threshold: f32,
) {
    let [y, _, _] = components(rgb);
    let detail = gain * (y - l);
    let lum = light + detail * texture / (texture + threshold);
    // Reconstruct chroma detail from the intensity slopes. Reintroducing
    // the original RGB residual here also restores demosaicing artifacts.
    let a = red + ar * detail;
    let b = blue + ab * detail;
    for (value, delta) in rgb.iter_mut().zip([a, -0.75 * (a + b), b]) {
        if *value != u16::MAX {
            let linear = (lum + delta).max(0.0).powi(2) - FLOOR;
            *value = (linear * 65535.0).round() as u16;
        }
    }
}

pub(super) fn finish(rgb: &mut [u16], width: usize, height: usize, params: &Refinement) -> f32 {
    let base = half_resolution(rgb, width, height, &params.noise);
    let (w, h) = (width.div_ceil(2), height.div_ceil(2));
    let soft = smoothness(&base, w, &params.noise);
    let threshold = 0.07 + 0.13 * soft - 0.045 * params.imbalance;
    // Keep a single read-only half-resolution frame. All regression scratch
    // is tile-local; output RGB can be updated in place without read races.
    rgb.par_chunks_mut(2 * BAND * width * 3)
        .enumerate()
        .for_each(|(i, rows)| {
            let top = i * BAND;
            let y0 = top.saturating_sub(HALO);
            let y1 = (top + BAND + HALO).min(h);
            for left in (0..w).step_by(TILE) {
                let x0 = left.saturating_sub(HALO);
                let x1 = (left + TILE + HALO).min(w);
                let stride = x1 - x0;
                let mut tile = Vec::with_capacity((y1 - y0) * stride);
                for y in y0..y1 {
                    tile.extend_from_slice(&base[y * w + x0..y * w + x1]);
                }
                let model = fit(&tile, stride, params, soft);
                for (j, row) in rows.chunks_exact_mut(3 * width).enumerate() {
                    let y = 2 * (top - y0) + j;
                    let end = width.min(2 * (left + TILE));
                    for (col, rgb) in row[6 * left..3 * end]
                        .as_chunks_mut::<3>()
                        .0
                        .iter_mut()
                        .enumerate()
                    {
                        let x = 2 * (left - x0) + col;
                        apply(
                            rgb,
                            upsample(&tile, stride, x, y),
                            upsample(&model, stride, x, y),
                            threshold,
                        );
                    }
                }
            }
        });
    soft
}

// A demosaiced two-pixel ripple is concentrated at the Nyquist frequency.
// Subtract a normalized sixth difference, with response sin^6(ω/2).
// Flat fields and smooth gradients stay unchanged. Limit to the neighbor
// range to prevent ringing at clipped lights and high-contrast boundaries.
pub(super) fn suppress_aliases(rgb: &mut [u16], width: usize) {
    let stride = 3 * width;
    let pass = |src: &[u16], dst: &mut [u16], d: usize| {
        assert_eq!(src.len(), dst.len() + 6 * d);
        let rows: [&[u16]; 7] = std::array::from_fn(|j| &src[j * d..][..dst.len()]);
        for (i, out) in dst.iter_mut().enumerate() {
            let p = |j: usize| i32::from(rows[j][i]);
            let a = p(2);
            let b = p(3);
            let c = p(4);
            let filtered = (44 * b + 15 * (a + c) - 6 * (p(1) + p(5)) + p(0) + p(6) + 32) >> 6;
            // Both intervals contain b. Use min/max before the saturation
            // check so the compiler can vectorize even across clipped lights.
            let peak = a.max(b).max(c);
            let floor = a.min(b).min(c);
            let limit = 256 + (b >> 3);
            let result = filtered.max(floor.max(b - limit)).min(peak.min(b + limit)) as u16;
            *out = if peak == 65535 { b as u16 } else { result };
        }
    };
    rgb.par_chunks_mut(stride).for_each_init(
        || vec![0; stride - 18],
        |temp, row| {
            pass(row, temp, 3);
            row[9..stride - 9].copy_from_slice(temp);
        },
    );
    // The vertical pass needs three unmodified rows on either side of
    // each band. Save just those borders instead of a second RGB frame.
    let band = 128 * stride;
    let margin = 3 * stride;
    let end = rgb.len() - margin;
    let borders: Vec<_> = (margin..end)
        .step_by(band)
        .map(|top| {
            let bottom = (top + band).min(end);
            (
                rgb[top - margin..top].to_vec(),
                rgb[bottom..bottom + margin].to_vec(),
            )
        })
        .collect();
    rgb[margin..end]
        .par_chunks_mut(band)
        .zip(borders)
        .for_each_init(
            || Vec::with_capacity(band + 2 * margin),
            |temp, (rows, (above, below))| {
                temp.clear();
                temp.extend_from_slice(&above);
                temp.extend_from_slice(rows);
                temp.extend_from_slice(&below);
                pass(temp, rows, stride);
            },
        );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gradient_direction_distinguishes_a_ramp_from_fine_texture() {
        let score = |level: fn(f32) -> f32| {
            let data: Vec<_> = (0..81)
                .map(|i| [level((i % 9) as f32), 0.0, 0.0, 0.0])
                .collect();
            smoothness(
                &data,
                9,
                &Noise {
                    shot: 0.01,
                    read: 0.0,
                },
            )
        };
        // Both have an absolute two-cell difference of 0.02.
        let ramp = score(|x| 0.16 + 0.01 * x);
        let texture = score(|x| if x % 4.0 < 2.0 { 0.19 } else { 0.21 });
        assert!(ramp > texture && texture > 0.0 && ramp < 1.0);
        assert_eq!(score(|_| 0.0), 1.0);
    }

    #[test]
    fn directional_pass_smooths_along_a_line_and_keeps_its_contrast() {
        let (w, h) = (45, 37);
        let mut model: Vec<_> = (0..w * h)
            .map(|i| {
                let y = if i % w < 20 { 0.2 } else { 0.6 };
                [
                    y,
                    if (i / w) % 2 == 0 { 0.01 } else { -0.01 },
                    0.0,
                    0.0,
                    0.0,
                    1.0,
                ]
            })
            .collect();
        let original = model.clone();
        along_edges(&mut model, &vec![0.01; w * h], w);
        for y in 8..h - 8 {
            for x in [19, 20] {
                let i = y * w + x;
                assert_eq!(model[i][0], original[i][0]);
                assert!(model[i][1].abs() < 0.002);
            }
        }
        assert_eq!(model[11 * w + 8], original[11 * w + 8]);
    }

    #[test]
    fn crossing_an_equal_light_hue_boundary_stops_directional_smoothing() {
        let w = 41;
        let mut model: Vec<_> = (0..w * w)
            .map(|i| {
                let y = if i % w < 20 { 0.2 } else { 0.6 };
                let color = if i / w < 20 { 0.12 } else { -0.12 };
                [y, color, -color, 0.0, 0.0, 1.0]
            })
            .collect();
        along_edges(&mut model, &vec![0.01; w * w], w);
        assert!(model[19 * w + 19][1] > 0.115 && model[20 * w + 20][1] < -0.115);
    }

    #[test]
    fn rolling_mean_matches_mirrored_windows_on_all_borders() {
        let (w, h) = (35, 32);
        let source: Vec<_> = (0..w * h)
            .map(|i| [(i % 31) as f32 / 31.0, (i % 19) as f32 / -19.0])
            .collect();
        for r in [1, 2, 3, 4, 5, 8, 11] {
            let mut actual = source.clone();
            blur(&mut actual, w, r);
            for (i, values) in actual.iter().enumerate() {
                let mut sum = [0.0_f64; 2];
                for y in 0..=2 * r {
                    for x in 0..=2 * r {
                        let sy = reflect((i / w + y) as isize - r as isize, h);
                        let sx = reflect((i % w + x) as isize - r as isize, w);
                        let pixel = source[sy * w + sx];
                        for k in 0..2 {
                            sum[k] += f64::from(pixel[k]);
                        }
                    }
                }
                for k in 0..2 {
                    let expected = (sum[k] / (2 * r + 1).pow(2) as f64) as f32;
                    assert!((values[k] - expected).abs() < 1e-7);
                }
            }
        }
    }

    #[test]
    fn equal_light_different_hues_do_not_merge() {
        let (w, h) = (129, 81);
        let noise = Noise {
            shot: 0.005,
            read: 0.0001,
        };
        let mut rgb: Vec<_> = (0..w * h)
            .flat_map(|i| {
                if i % w < 64 {
                    [18000, 14000, 9000]
                } else {
                    [9000, 14000, 18000]
                }
            })
            .collect();
        finish(
            &mut rgb,
            w,
            h,
            &Refinement {
                noise,
                imbalance: 0.0,
                clipped_black: 0.0,
            },
        );
        let red = &rgb[3 * (40 * w + 60)..];
        let blue = &rgb[3 * (40 * w + 67)..];
        assert!(red[0] > red[2] + 7500 && blue[2] > blue[0] + 7500);
    }
}
