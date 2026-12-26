//! Virtual diffusion filters for linear sRGB pixels. All widths are fractions of the frame's long edge.
mod ffi;
mod field;
mod gold;
mod optical;
use anyhow::{Result, ensure};
pub use field::Field;
use field::upsample_axis;
use rayon::prelude::*;
use std::array::from_fn;

pub type LinearRgb = Field<3>;
type Pixel = [f32; 3];

fn unit(x: f32) -> f32 {
    x.clamp(0., 1.)
}
fn luma(p: Pixel) -> f32 {
    p[0] * 0.2126 + p[1] * 0.7152 + p[2] * 0.0722
}
fn peak(p: Pixel) -> f32 {
    p[0].max(p[1]).max(p[2])
}
fn white(x: f32) -> f32 {
    unit((x - 0.68) / 0.28).powi(2)
}

/// Areas of 8-connected highlights, including diagonal reflections.
fn areas(w: usize, h: usize, mut lit: Vec<bool>) -> Vec<usize> {
    let mut sizes = vec![0; lit.len()];
    let mut component = Vec::new();
    for seed in 0..lit.len() {
        if !lit[seed] {
            continue;
        }
        lit[seed] = false;
        component.clear();
        component.push(seed);
        let mut next = 0;
        while next < component.len() {
            let i = component[next];
            next += 1;
            let (x, y) = (i % w, i / w);
            for row in y.saturating_sub(1)..=(y + 1).min(h - 1) {
                for col in x.saturating_sub(1)..=(x + 1).min(w - 1) {
                    let j = row * w + col;
                    if lit[j] {
                        lit[j] = false;
                        component.push(j);
                    }
                }
            }
        }
        for &i in &component {
            sizes[i] = component.len();
        }
    }
    sizes
}

/// Cache this for strength-only changes. Rebuild it when the input pixels change.
pub struct PreparedFilter<'a> {
    source: &'a LinearRgb,
    delta: Vec<Pixel>,
}
/// Compatibility entry point for the original Night Mist API.
pub type NightMist<'a> = PreparedFilter<'a>;

#[derive(Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum VirtualFilter {
    NightMist,
    GoldFlare,
}
impl VirtualFilter {
    pub fn prepare(self, source: &LinearRgb, point_sources: bool) -> PreparedFilter<'_> {
        let mut result = if point_sources {
            photo(source, self)
        } else {
            self.optical(source)
        };
        result
            .pixels
            .par_iter_mut()
            .zip(&source.pixels)
            .for_each(|(p, src)| {
                *p = from_fn(|c| p[c] - src[c]);
            });
        PreparedFilter {
            source,
            delta: result.pixels,
        }
    }
    fn optical(self, source: &LinearRgb) -> LinearRgb {
        let mut result = optical::scatter(source);
        if self == Self::GoldFlare {
            // Without highlight inference, color only the redistributed light.
            result
                .pixels
                .par_iter_mut()
                .zip(&source.pixels)
                .for_each(|(p, src)| {
                    for (c, gain) in gold::PALE_GOLD.into_iter().enumerate() {
                        p[c] += (p[c] - src[c]).max(0.) * (gain - 1.);
                    }
                });
        }
        result
    }
}
impl<'a> PreparedFilter<'a> {
    pub fn prepare(source: &'a LinearRgb, point_sources: bool) -> Self {
        VirtualFilter::NightMist.prepare(source, point_sources)
    }
    pub fn at_strength(&self, strength: f32) -> Result<LinearRgb> {
        ensure!(
            (0.0..=100.0).contains(&strength),
            "Strength must be between 0 and 100"
        );
        let amount = strength / 100.;
        let pixels = self
            .source
            .pixels
            .par_iter()
            .zip(&self.delta)
            .map(|(src, d)| from_fn(|c| src[c] + amount * d[c]))
            .collect();
        LinearRgb::new(self.source.w, self.source.h, pixels)
    }
}

fn photo(source: &LinearRgb, filter: VirtualFilter) -> LinearRgb {
    let (w, h) = source.dimensions();
    let (low, high, peak_rgb) = source
        .pixels
        .par_iter()
        .map(|&p| (luma(p), luma(p), peak(p)))
        .reduce(
            || (f32::INFINITY, f32::NEG_INFINITY, 0.),
            |(a, b, c), (d, e, f)| (a.min(d), b.max(e), c.max(f)),
        );
    let contrast = unit(2. * (high - low));
    if contrast < 1e-5 || (filter == VirtualFilter::NightMist && peak_rgb <= 0.68) {
        return filter.optical(source);
    }
    let scale = (480. / w.max(h) as f64).min(1.);
    let gw = ((w as f64 * scale).round_ties_even() as usize).max(1);
    let gh = ((h as f64 * scale).round_ties_even() as usize).max(1);
    let grid = source.resize(gw, gh);
    let bright = grid.map(|p| [white(p[0].min(p[1]).min(p[2]))]);
    let activity = contrast
        * unit(
            bright.pixels.iter().map(|p| p[0] as f64).sum::<f64>() as f32
                / (gw * gh) as f32
                / 0.008,
        );
    // Extract tiny specular points before reducing the size of the emitter map.
    let nearby = source
        .map_resize(gw, gh, |p| {
            let weight = white(peak(p));
            p.map(|v| v * weight)
        })
        .blur(0.009, false);
    let fraction = nearby.map(|p| [0.84 * unit(luma(p) / 0.13)]);
    let (veil, direct_lift, base_softness) = match filter {
        VirtualFilter::NightMist => (
            night_veil(&grid, &bright, &nearby, contrast, activity),
            0.124 * activity,
            0.10,
        ),
        VirtualFilter::GoldFlare => (gold::veil(source, &grid, contrast), 0., 0.),
    };
    let soft = grid.blur(0.005, true);
    let core_blur = grid.blur(0.0026, true);
    // Pack the four fields so every output pixel uses a single bilinear lookup.
    let maps: Vec<[f32; 10]> = (0..gw * gh)
        .map(|i| {
            let [r, g, b] = soft.pixels[i];
            let [cr, cg, cb] = core_blur.pixels[i];
            [
                r,
                g,
                b,
                cr,
                cg,
                cb,
                fraction.pixels[i][0],
                veil.pixels[i][0],
                veil.pixels[i][1],
                veil.pixels[i][2],
            ]
        })
        .collect();
    let xs = upsample_axis(gw, w);
    let ys = upsample_axis(gh, h);
    let mut result = source.clone();
    result
        .pixels
        .par_chunks_mut(w)
        .zip(&ys)
        .for_each(|(row, &(top, bottom, fy))| {
            for (p, &(left, right, fx)) in row.iter_mut().zip(&xs) {
                let sample = |c: usize| {
                    let a = maps[top * gw + left][c] * (1. - fx) + maps[top * gw + right][c] * fx;
                    let b =
                        maps[bottom * gw + left][c] * (1. - fx) + maps[bottom * gw + right][c] * fx;
                    a * (1. - fy) + b * fy
                };
                let src = *p;
                let preserve = (1. - activity) * unit((peak(src) - 0.9) / 0.1);
                let f = sample(6)
                    * if filter == VirtualFilter::GoldFlare {
                        0.20
                    } else {
                        1.
                    };
                let direct: Pixel = from_fn(|c| {
                    let v = (1. - base_softness) * src[c]
                        + base_softness * sample(c)
                        + f * (sample(3 + c) - src[c]);
                    v + preserve * (src[c] - v).max(0.)
                });
                let added: Pixel = from_fn(|c| (sample(7 + c) + direct_lift * src[c]).max(0.));
                *p = match filter {
                    VirtualFilter::NightMist => {
                        let headroom = (1. - peak(direct)).max(0.);
                        let gain = shoulder_gain(peak(added), headroom);
                        from_fn(|c| direct[c] + added[c] * gain)
                    }
                    // A clipped red channel in a sunset still leaves headroom in green and blue.
                    VirtualFilter::GoldFlare => from_fn(|c| {
                        direct[c] + added[c] * shoulder_gain(added[c], (1. - direct[c]).max(0.))
                    }),
                };
            }
        });
    result
}

fn night_veil(
    grid: &LinearRgb,
    bright: &Field<1>,
    nearby: &LinearRgb,
    contrast: f32,
    activity: f32,
) -> LinearRgb {
    let (gw, gh) = grid.dimensions();
    let sizes = areas(
        gw,
        gh,
        grid.pixels.iter().map(|&p| luma(p) > 0.72).collect(),
    );
    let extended = Field {
        w: gw,
        h: gh,
        pixels: bright
            .pixels
            .iter()
            .zip(sizes)
            .map(|(p, n)| {
                let extent = unit(n as f32 / (0.02 * (gw.max(gh) as f32).powi(2)));
                [p[0] * extent.powi(2)]
            })
            .collect(),
    };
    let shade = grid
        .map(|p| {
            let y = luma(p);
            [unit((0.35 - y) / 0.28) * unit(y / 0.025)]
        })
        .blur(0.024, true);
    let obscured = Field {
        w: gw,
        h: gh,
        pixels: extended
            .pixels
            .iter()
            .zip(&shade.pixels)
            .map(|(p, s)| [p[0] * s[0].powi(2)])
            .collect(),
    };
    let tint = source_tint(grid, bright);
    let broad = extended.blur(0.20, false);
    let medium = obscured.blur(0.04, false);
    let outer = obscured.blur(0.095, false);
    let ambient = grid.blur(0.07, true);
    let pixels = (0..grid.pixels.len())
        .map(|i| {
            let light =
                1.25 * broad.pixels[i][0] + 70. * medium.pixels[i][0] + 260. * outer.pixels[i][0];
            let excess = (light - 0.70).max(0.);
            let bounded = light.min(0.70) + excess / (1. + excess / 0.65);
            from_fn(|c| {
                contrast * (bounded * tint[c] + 0.65 * nearby.pixels[i][c])
                    + activity * 0.05 * ambient.pixels[i][c]
            })
        })
        .collect();
    Field {
        w: grid.w,
        h: grid.h,
        pixels,
    }
}

fn shoulder_gain(added: f32, headroom: f32) -> f32 {
    headroom / (added.powi(2) + headroom.powi(2)).sqrt().max(1e-8)
}

fn source_tint(grid: &LinearRgb, bright: &Field<1>) -> Pixel {
    let near = bright.blur(0.06, true);
    let mut scene = [0f64; 3];
    let mut surround = [0f64; 3];
    for (&p, n) in grid.pixels.iter().zip(near.pixels) {
        let y = luma(p);
        for c in 0..3 {
            if y > 0.10 && y < 0.78 {
                scene[c] += p[c] as f64;
            }
            if y > 0.018 && y < 0.55 {
                surround[c] += (p[c] * n[0]) as f64;
            }
        }
    }
    let normalized = |s: [f64; 3], fallback: Pixel| {
        let p = s.map(|v| v as f32);
        let y = luma(p);
        if y > 1e-5 {
            p.map(|v| (v / y).clamp(0.45, 1.55))
        } else {
            fallback
        }
    };
    let scene = normalized(scene, [1.; 3]);
    let local = normalized(surround, scene);
    from_fn(|c| 0.77 * local[c] + 0.23 * (0.2 + 0.8 * scene[c]).clamp(0.52, 1.14))
}
