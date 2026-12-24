//! In each 3×3 X-Trans cell the red and blue pairs straddle a central
//! green. Their axes swap at every neighboring cell. Average opposite
//! measurements before matching patches so their centers coincide.
use super::{Noise, collaborative, color};
use rayon::prelude::*;

pub(super) const PATTERN: &str = "RBGBRGGGRGGBGGBGGRBRGRBGGGBGGRGGRGGB";

// Coordinates of a green with two horizontal red neighbors. There are two
// equivalent choices per 6×6 repeat, separated by (3, 3).
pub(super) fn origin(cfa: &str) -> Option<[usize; 2]> {
    if cfa.len() != 36 {
        return None;
    }
    for y in 0..6 {
        for x in 0..6 {
            if cfa
                .bytes()
                .enumerate()
                .all(|(i, v)| v == PATTERN.as_bytes()[((y + i / 6) % 6) * 6 + (x + i % 6) % 6])
            {
                return Some([5 - x, (6 - y) % 6]);
            }
        }
    }
    None
}

pub(super) fn reconstruct(
    input: &[f32],
    width: usize,
    height: usize,
    [rx, ry]: [usize; 2],
    noise: &Noise,
) -> Vec<u16> {
    let (left, top) = (rx % 3, ry % 3);
    let (w, h) = ((width - left).div_ceil(3), (height - top).div_ceil(3));
    let mut grid = vec![0.0; 4 * w * h];
    let at = |x: usize, y: usize| input[y * width + x];
    // At a partial cell reflect around its green center, keeping each
    // opposite pair on its own color even when the crop starts mid-cell.
    let pair = |i: usize, n: usize| {
        let lo = if i == 0 { 1 } else { i - 1 };
        (lo, if i + 1 < n { i + 1 } else { lo })
    };
    grid.par_chunks_mut(4 * w)
        .enumerate()
        .for_each(|(j, rows)| {
            let y = top + 3 * j;
            let (a, b) = pair(y, height);
            for i in 0..w {
                let x = left + 3 * i;
                let (l, r) = pair(x, width);
                let horizontal = (at(l, y) + at(r, y)) * 0.5;
                let vertical = (at(x, a) + at(x, b)) * 0.5;
                let (red, blue) = if (i + j + rx / 3 + ry / 3).is_multiple_of(2) {
                    (horizontal, vertical)
                } else {
                    (vertical, horizontal)
                };
                let center = 0.5 * at(x, y);
                rows[2 * i] = red;
                rows[2 * i + 1] = (at(l, a) + at(r, b) + center) * 0.4;
                rows[2 * w + 2 * i] = (at(r, a) + at(l, b) + center) * 0.4;
                rows[2 * w + 2 * i + 1] = blue;
            }
        });
    // Red and blue have half the variance. Each green has 0.36, with
    // covariance 0.04 from the shared center. The light axis has gain
    // (2 × 0.5 + 2 × 0.36 + 2 × 0.04) / 4 in noise power.
    let pooled = Noise {
        shot: 0.45 * noise.shot,
        read: 0.45 * noise.read,
    };
    let (filtered, params) = collaborative::filter_cells(&grid, w * 2, h * 2, &pooled, false);
    drop(grid);
    let mut cells: Vec<_> = filtered
        .chunks_exact(4 * w)
        .flat_map(|rows| {
            (0..w).map(move |i| {
                let p = &rows[2 * i..];
                [p[0], (p[1] + p[2 * w]) * 0.5, p[2 * w + 1]]
            })
        })
        .collect();
    drop(filtered);
    compensate(&mut cells, w, &params.noise);

    let mut rgb = vec![0; width * height * 3];
    rgb.par_chunks_mut(3 * width).enumerate().for_each_init(
        || vec![[0.0; 3]; w],
        |line, (y, row)| {
            for (x, p) in line.iter_mut().enumerate() {
                *p = interpolate(y.saturating_sub(top), h, |j| cells[j * w + x]);
            }
            for (x, p) in row.as_chunks_mut::<3>().0.iter_mut().enumerate() {
                let pixel = interpolate(x.saturating_sub(left), w, |i| line[i]);
                *p = pixel.map(|v| (v * 65535.0).round() as u16);
            }
        },
    );
    drop(cells);
    color::finish(&mut rgb, width, height, &params);
    rgb
}

// Averaging the nine measurements softens edges before interpolation.
// Use the two centered differences as evidence for a slope. Each has
// half the noise variance of one cell. Never create a new local extremum.
fn compensate(cells: &mut [[f32; 3]], width: usize, noise: &Noise) {
    let light: Vec<_> = cells
        .iter()
        .map(|[r, g, b]| (r + 2.0 * g + b) * 0.25)
        .collect();
    let h = cells.len() / width;
    cells
        .par_chunks_mut(width)
        .enumerate()
        .for_each(|(y, row)| {
            if y == 0 || y + 1 == h {
                return;
            }
            for (x, p) in row.iter_mut().enumerate().take(width - 1).skip(1) {
                let i = y * width + x;
                let v = light[i];
                let [a, b, c, d] = [i - 1, i + 1, i - width, i + width].map(|j| light[j]);
                let power = 0.25 * ((a - b).powi(2) + (c - d).powi(2));
                let weight = power / (power + 0.5 * noise.variance(v) + 1e-15);
                let lo = v.min(a.min(b).min(c).min(d));
                let hi = v.max(a.max(b).max(c).max(d));
                let residual = v - 0.25 * (a + b + c + d);
                let delta = (0.45 * weight * residual).clamp(0.75 * (lo - v), 0.75 * (hi - v));
                let gain = 1.0 + delta / (v + 0.001).max(delta.abs());
                *p = p.map(|u| (u * gain).min(1.0));
            }
        });
}

// Between two centers the fraction is always 1/3 or 2/3. At 1/3 the
// Catmull-Rom correction to linear interpolation is (3b - 2a - d) / 27.
// Mirror the taps for 2/3 and limit both passes to the endpoints.
fn interpolate(pos: usize, len: usize, at: impl Fn(usize) -> [f32; 3]) -> [f32; 3] {
    let i = pos / 3;
    if pos.is_multiple_of(3) || i + 1 == len {
        return at(i);
    }
    let mut taps = [i.saturating_sub(1), i, i + 1, (i + 2).min(len - 1)];
    if pos % 3 == 2 {
        taps.reverse();
    }
    let [a, b, c, d] = taps.map(at);
    std::array::from_fn(|k| {
        let base = (2.0 * b[k] + c[k]) / 3.0;
        let correction = (3.0 * b[k] - 2.0 * a[k] - d[k]) * (0.7 / 27.0);
        (base + correction).clamp(b[k].min(c[k]), b[k].max(c[k]))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cubic_preserves_centers_and_stays_between_neighbors_in_both_directions() {
        let cells = [
            [0.0, 1.0, 0.2],
            [0.3, 1.0, 0.6],
            [0.6, 0.0, 0.6],
            [0.9, 0.0, 0.1],
        ];
        for x in 0..12 {
            let v = interpolate(x, 4, |i| cells[i]);
            let a = cells[x / 3];
            let b = cells[(x / 3 + 1).min(3)];
            for k in 0..3 {
                assert!((a[k].min(b[k])..=a[k].max(b[k])).contains(&v[k]));
            }
            if x % 3 == 0 {
                assert_eq!(v, a);
            }
            if x <= 9 {
                assert_eq!(v, interpolate(9 - x, 4, |i| cells[3 - i]));
            }
            if (3..=6).contains(&x) {
                assert!((v[0] - x as f32 * 0.1).abs() < 1e-6);
            }
        }
    }

    #[test]
    fn cell_correction_steepens_a_blurred_edge_without_changing_hue_or_plateaus() {
        let ramp = [0.02, 0.02, 0.05, 0.17, 0.20, 0.20];
        let mut cells: Vec<_> = ramp
            .into_iter()
            .cycle()
            .take(18)
            .map(|v| [v, 2.0 * v, v])
            .collect();
        let input = cells.clone();
        compensate(
            &mut cells,
            6,
            &Noise {
                shot: 0.003,
                read: 0.00004,
            },
        );
        assert!(cells[8][0] < 0.05 && cells[9][0] > 0.17);
        for (i, p) in cells.iter().enumerate() {
            assert_eq!(p[1], 2.0 * p[0]);
            assert_eq!(p[2], p[0]);
            assert!((0.02..=0.20).contains(&p[0]));
            if !matches!(i, 8 | 9) {
                assert_eq!(*p, input[i]);
            }
        }
    }
}
