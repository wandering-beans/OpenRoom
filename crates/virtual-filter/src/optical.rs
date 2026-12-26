//! Energy-conserving scatter for dim frames and explicit --no-point-sources.
use super::{LinearRgb, areas, luma, unit};
use rayon::prelude::*;
use std::array::from_fn;

fn psf(source: &LinearRgb, lobes: &[(f32, f32)]) -> LinearRgb {
    let edge = source.w.max(source.h) as f32;
    let radius = (3. * lobes.iter().map(|p| p.0).fold(0f32, f32::max) * edge).ceil() as usize;
    let center = 1. - lobes.iter().map(|p| p.1).sum::<f32>();
    let mut result = source.map(|p| p.map(|v| v * center));
    for &(width, weight) in lobes {
        let blur = source.blur_axes(width * edge, true, Some(radius));
        result
            .pixels
            .par_iter_mut()
            .zip(blur.pixels)
            .for_each(|(p, q)| {
                *p = from_fn(|c| p[c] + weight * q[c]);
            });
    }
    result
}

pub(super) fn scatter(source: &LinearRgb) -> LinearRgb {
    const MIST: &[(f32, f32)] = &[(0.006, 0.33), (0.025, 0.065)];
    const WIDTHS: [f32; 4] = [0.0025, 0.009, 0.025, 0.075];
    let edge = source.w.max(source.h) as f32;
    let bright: Vec<_> = source
        .pixels
        .par_iter()
        .map(|&p| unit((luma(p) - 0.55) / 0.4))
        .collect();
    if !bright.iter().any(|v| *v > 0.) {
        return psf(source, MIST);
    }
    let sizes = areas(source.w, source.h, bright.iter().map(|v| *v > 0.).collect());
    let mut background = source.clone();
    background
        .pixels
        .par_iter_mut()
        .zip(&bright)
        .for_each(|(p, b)| *p = p.map(|v| v * (1. - b)));
    // Each baseline pixel can be overwritten by its core once its luminance is read.
    let mut core = psf(&background, &[(0.018, 1.)]);
    let mut feathered = source.clone();
    let mut scattered = source.clone();
    let mut bins = Vec::with_capacity(bright.len());
    for (i, (&p, size)) in source.pixels.iter().zip(sizes).enumerate() {
        let sigma =
            (0.45 * (size as f32 / std::f32::consts::PI).sqrt() / edge).clamp(WIDTHS[0], WIDTHS[3]);
        let upper = WIDTHS.partition_point(|width| *width <= sigma).clamp(1, 3);
        let (lo, hi) = (WIDTHS[upper - 1], WIDTHS[upper]);
        let mix = (sigma * sigma - lo * lo) / (hi * hi - lo * lo);
        bins.push((upper as u8, mix));
        let y = luma(p);
        let bg = (3. * luma(core.pixels[i])).clamp(0., 0.55);
        let emitted = bright[i].min((y - bg).max(0.) / y.max(1e-6));
        let fraction = 0.395 + 0.3 * (sigma - WIDTHS[0]) / (WIDTHS[3] - WIDTHS[0]);
        let feather = 0.75 * unit((sigma - WIDTHS[0]) / (WIDTHS[1] - WIDTHS[0]));
        for (c, &v) in p.iter().enumerate() {
            let e = v * emitted;
            let s = e * fraction;
            let f = (e - s) * feather;
            background.pixels[i][c] = v - e;
            core.pixels[i][c] = e - s - f;
            scattered.pixels[i][c] = s;
            feathered.pixels[i][c] = f;
        }
    }
    let mut result = psf(&background, MIST);
    let soft = psf(&feathered, &[(0.003, 1.)]);
    drop(feathered);
    for ((p, a), b) in result.pixels.iter_mut().zip(core.pixels).zip(soft.pixels) {
        *p = from_fn(|c| p[c] + a[c] + b[c]);
    }
    for (bin, width) in WIDTHS.into_iter().enumerate() {
        let weight = |(upper, mix): (u8, f32)| {
            let upper = usize::from(upper);
            if upper == bin {
                mix
            } else if upper == bin + 1 {
                1. - mix
            } else {
                0.
            }
        };
        if !bins
            .iter()
            .zip(&bright)
            .any(|(&b, &v)| v > 0. && weight(b) > 0.)
        {
            continue;
        }
        for ((dst, p), &b) in background
            .pixels
            .iter_mut()
            .zip(&scattered.pixels)
            .zip(&bins)
        {
            *dst = p.map(|v| v * weight(b));
        }
        let halo = psf(&background, &[(1.15 * width, 0.65), (1.9 * width, 0.35)]);
        result
            .pixels
            .par_iter_mut()
            .zip(halo.pixels)
            .for_each(|(p, h)| *p = from_fn(|c| p[c] + h[c]));
    }
    result
}
