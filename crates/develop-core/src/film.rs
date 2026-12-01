//! Display-referred OpenRoom interpretations. Serialized IDs freeze each look's rendering version.
use crate::{BaseInfo, Settings};
use anyhow::{Result, ensure};
use image::Rgba32FImage;
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use std::{
    io::{Read, Seek, SeekFrom},
    path::Path,
    sync::LazyLock,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum FilmLook {
    #[serde(rename = "portra-400-v1")]
    Portra,
    #[serde(rename = "pro-400h-v1")]
    Pro400H,
    #[serde(rename = "tri-x-400-v1")]
    TriX,
    #[serde(rename = "velvia-50-v1")]
    Velvia,
    #[serde(rename = "provia-100f-v1")]
    Provia,
    #[serde(rename = "ultramax-400-v1")]
    Ultramax,
}

pub(crate) fn source_seed(source: &Path) -> Result<u32> {
    let mut file = std::fs::File::open(source)?;
    let len = file.metadata()?.len();
    file.seek(SeekFrom::Start(len / 2))?;
    let mut sample = [0; 64];
    let count = ((len - len / 2).min(sample.len() as u64)) as usize;
    file.read_exact(&mut sample[..count])?;
    Ok(sample[..count].iter().fold(len as u32, |h, b| {
        (h ^ u32::from(*b)).wrapping_mul(16777619)
    }))
}

struct Profile {
    // Master curve at evenly spaced input levels, relative chroma gains, split tone in sRGB.
    tone: [f32; 5],
    chroma: [f32; 3],
    shadows: [f32; 3],
    lights: [f32; 3],
    grain: f32,
    radius: f32,
}

impl FilmLook {
    fn profile(self) -> Profile {
        match self {
            Self::Portra => Profile {
                tone: [0.024, 0.266, 0.545, 0.784, 0.977],
                chroma: [0.99, 0.92, 0.89],
                shadows: [0.004, 0.002, 0.007],
                lights: [0.022, 0.003, -0.019],
                grain: 0.029,
                radius: 1.65,
            },
            Self::Pro400H => Profile {
                tone: [0.031, 0.26, 0.535, 0.79, 0.989],
                chroma: [0.86, 0.97, 0.91],
                shadows: [-0.010, 0.012, 0.009],
                lights: [-0.009, 0.010, 0.008],
                grain: 0.027,
                radius: 1.50,
            },
            Self::TriX => Profile {
                tone: [0.016, 0.205, 0.49, 0.805, 0.988],
                chroma: [0.; 3],
                shadows: [0.; 3],
                lights: [0.; 3],
                grain: 0.071,
                radius: 2.15,
            },
            Self::Velvia => Profile {
                tone: [0.004, 0.198, 0.49, 0.802, 0.993],
                chroma: [1.30, 1.27, 1.36],
                shadows: [0.002, -0.005, 0.010],
                lights: [0.008, 0.002, -0.003],
                grain: 0.016,
                radius: 1.15,
            },
            Self::Provia => Profile {
                tone: [0.006, 0.236, 0.502, 0.768, 0.99],
                chroma: [1.07, 1.09, 1.11],
                shadows: [-0.004, 0., 0.007],
                lights: [0.; 3],
                grain: 0.014,
                radius: 1.05,
            },
            Self::Ultramax => Profile {
                tone: [0.019, 0.23, 0.541, 0.808, 0.986],
                chroma: [1.18, 1.08, 1.22],
                shadows: [-0.004, 0.003, 0.012],
                lights: [0.024, 0.008, -0.021],
                grain: 0.046,
                radius: 1.80,
            },
        }
    }

    pub(crate) fn apply(
        self,
        pixels: &mut Rgba32FImage,
        info: &BaseInfo,
        settings: &Settings,
        cancelled: &(dyn Fn() -> bool + Sync),
    ) -> Result<()> {
        let p = self.profile();
        let grain_amount = p.grain * (settings.film_grain / 100.);
        let (width, height) = pixels.dimensions();
        let sw = info.source_width.max(1) as f32;
        let sh = info.source_height.max(1) as f32;
        let (rw, rh) = if settings.quarter_turns % 2 == 0 {
            (sw, sh)
        } else {
            (sh, sw)
        };
        let map = crate::geometry_mapping(settings, rw, rh);
        let [cx, cy, cw, ch] = settings.crop;
        let dx = rw * cw / width as f32;
        let dy = rh * ch / height as f32;
        let cell = p.radius * (sw.max(sh) / 3200.).max(0.85);
        let shift = [
            (info.grain_seed & 65535) as f32 / 256.,
            (info.grain_seed >> 16) as f32 / 256.,
        ];
        let curve_points = p
            .tone
            .into_iter()
            .enumerate()
            .map(|(i, y)| [i as f32 * 0.25, y])
            .collect::<Vec<_>>();
        let lut: [f32; 1025] =
            std::array::from_fn(|i| crate::curve::sample(i as f32 / 1024., &curve_points));
        pixels
            .as_mut()
            .par_chunks_mut(width as usize * 4)
            .enumerate()
            .try_for_each(|(y, row)| {
                ensure!(!cancelled(), "Film look render cancelled");
                for (x, rgba) in row.chunks_exact_mut(4).enumerate() {
                    let [r, g, b] = [rgba[0], rgba[1], rgba[2]];
                    let l = if self == Self::TriX {
                        0.30 * r + 0.58 * g + 0.12 * b
                    } else {
                        0.2126 * r + 0.7152 * g + 0.0722 * b
                    };
                    let pos = l.clamp(0., 1.) * 1024.;
                    let i = (pos as usize).min(1023);
                    let tone = lut[i] + (pos - i as f32) * (lut[i + 1] - lut[i]);
                    let shadow = (1. - tone).powi(2);
                    let light = tone * tone;
                    let noise = if grain_amount > 0. && settings.grain == 0. {
                        let mut u = cx * rw + (x as f32 + 0.5) * dx;
                        let mut v = cy * rh + (y as f32 + 0.5) * dy;
                        let (dx, dy) = if let Some(map) = &map {
                            // Map the pixel centre and its two axes back through the same warp as the photo.
                            let (x, y) = (u - 0.5, v - 0.5);
                            let (mx, my) = map(x, y);
                            let (ax, ay) = map(x + dx, y);
                            let (bx, by) = map(x, y + dy);
                            (u, v) = (mx + 0.5, my + 0.5);
                            ((ax - mx).hypot(bx - mx), (ay - my).hypot(by - my))
                        } else {
                            (dx, dy)
                        };
                        if settings.flip_h {
                            u = rw - u;
                        }
                        if settings.flip_v {
                            v = rh - v;
                        }
                        let (sx, sy, fx, fy) = match settings.quarter_turns {
                            1 => (v, sh - u, dy, dx),
                            2 => (sw - u, sh - v, dx, dy),
                            3 => (sw - v, u, dy, dx),
                            _ => (u, v, dx, dy),
                        };
                        let n = grain(sx, sy, fx, fy, cell, shift)
                            + 0.45 * grain(sy, -sx, fy, fx, cell * 0.63, shift);
                        n * grain_amount * (0.30 + 2.8 * tone * (1. - tone))
                    } else {
                        0.
                    };
                    for c in 0..3 {
                        let tint = if settings.monochrome {
                            0.
                        } else {
                            p.shadows[c] * shadow + p.lights[c] * light
                        };
                        rgba[c] = tone + (rgba[c] - l) * p.chroma[c] + tint + noise;
                    }
                }
                Ok(())
            })
    }
}

// The summed area table integrates the same noise field over each output pixel in constant time.
const SIDE: usize = 256;
static INTEGRAL: LazyLock<Vec<f64>> = LazyLock::new(|| {
    let stride = SIDE + 1;
    let mut table = vec![0.; stride * stride];
    let mut seed = 0x982a3b17u32;
    for y in 0..SIDE {
        let mut sum = 0.;
        for x in 0..SIDE {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            sum += seed as f64 / u32::MAX as f64 * 2. - 1.;
            table[(y + 1) * stride + x + 1] = table[y * stride + x + 1] + sum;
        }
    }
    table
});

fn primitive(x: f32, y: f32) -> f64 {
    // Extend the integral across periodic tile boundaries, including negative coordinates.
    let period = SIDE as f32;
    let (tx, ty) = ((x / period).floor() as f64, (y / period).floor() as f64);
    let (u, v) = (x.rem_euclid(period), y.rem_euclid(period));
    let (i, j) = ((u as usize).min(SIDE - 1), (v as usize).min(SIDE - 1));
    let (a, b) = ((u - i as f32) as f64, (v - j as f32) as f64);
    let at = |xx, yy| INTEGRAL[yy * (SIDE + 1) + xx];
    let mix = |a: f64, b: f64, t: f64| a + (b - a) * t;
    let row = |j| mix(at(i, j), at(i + 1, j), a);
    mix(row(j), row(j + 1), b)
        + tx * mix(at(SIDE, j), at(SIDE, j + 1), b)
        + ty * mix(at(i, SIDE), at(i + 1, SIDE), a)
        + tx * ty * at(SIDE, SIDE)
}

fn grain(x: f32, y: f32, dx: f32, dy: f32, cell: f32, shift: [f32; 2]) -> f32 {
    let (x, y) = (x / cell + shift[0], y / cell + shift[1]);
    let (w, h) = ((dx / cell).max(0.8), (dy / cell).max(0.8));
    let (l, r, t, b) = (x - w * 0.5, x + w * 0.5, y - h * 0.5, y + h * 0.5);
    ((primitive(r, b) - primitive(l, b) - primitive(r, t) + primitive(l, t)) / (w * h) as f64)
        as f32
}
