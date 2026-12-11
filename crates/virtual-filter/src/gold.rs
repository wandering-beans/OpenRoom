//! Local scatter from recorded specular reflections and warm, nearly clipped light sources.
use super::{Field, LinearRgb, Pixel, areas, luma, unit};
use std::array::from_fn;

// Linear RGB tints with unit Rec.709 luminance, so color is independent of scatter energy.
pub(super) const PALE_GOLD: Pixel = [1.23, 0.984, 0.482];
const SUNSET_GOLD: Pixel = [2.80, 0.56, 0.035];

pub(super) fn veil(source: &LinearRgb, grid: &LinearRgb, contrast: f32) -> LinearRgb {
    // Detect glints at native resolution: averaging to the scatter grid first can erase them.
    let emitters = source
        .map(|[r, g, b]| {
            let white = unit((r.min(g).min(b) - 0.65) / 0.32).powi(2);
            let amber = unit((r - 0.76) / 0.23).powi(2)
                * unit((g - 0.45) / 0.50).powi(2)
                * unit((r - b) / 0.32);
            let clipped_core = unit((r - 0.82) / 0.16).powi(2)
                * unit((g - 0.82) / 0.12).powi(3)
                * unit((b - 0.48) / 0.40).powi(2);
            let silver =
                unit((r.min(g).min(b) - 0.23) / 0.55) * unit((0.96 - r.max(g).max(b)) / 0.20);
            [white.max(amber), amber, clipped_core, r - g, silver]
        })
        .resize(grid.w, grid.h);

    let local = emitters.map(|e| [e[0]]).blur(0.018, true);
    let surround = emitters.map(|e| [e[0], e[1], e[3]]).blur(0.035, true);
    let local_luma = grid.map(|p| [luma(p)]).blur(0.0035, true);
    let clipped = areas(
        grid.w,
        grid.h,
        emitters.pixels.iter().map(|e| e[2] > 0.25).collect(),
    );
    let long_edge = grid.w.max(grid.h) as f32;
    let fill = emitters.pixels.iter().map(|e| e[2]).sum::<f32>() / emitters.pixels.len() as f32;
    // A frame full of clipped sky gives less evidence of a concentrated backlight.
    let concentration = 1.0 / (1.0 + (fill / 0.045).powi(3));
    let cores = Field {
        w: grid.w,
        h: grid.h,
        pixels: emitters
            .pixels
            .iter()
            .enumerate()
            .map(|(i, e)| {
                let [coverage, warmth, red_excess] = surround.pixels[i];
                // A broad, bright surface has little local prominence. A sun disc also
                // needs warm neighbours; white clouds alone must not generate a broad flare.
                let reflection =
                    (e[0] - local.pixels[i][0]).max(0.).powf(1.6) / (1. + 6. * coverage);
                let sun = e[2] * warmth * unit(1. - coverage + warmth).powi(2);
                // A clipped window and a clipped sunset can have the same white core.
                // Carry the colour of the surrounding light through the same diffusion.
                let amber = unit((red_excess - 0.03) / 0.14);
                let window = sun * (1.0 - amber);
                let size = unit(clipped[i] as f32 / (0.0038 * long_edge * long_edge));
                let extended = window * coverage * size * size * unit((coverage - 0.10) / 0.18);
                // Sub-clipping glints on textured surfaces carry a softer, warmer surround.
                let sharp = unit((luma(grid.pixels[i]) - local_luma.pixels[i][0] - 0.025) / 0.45);
                [
                    reflection,
                    window,
                    extended,
                    sun * amber,
                    sharp * sharp * e[4],
                ]
            })
            .collect(),
    };
    let reflections = cores.map(|e| [e[0]]);
    let rim = reflections.blur(0.0065, false);
    let glint = reflections.blur(0.041, false);
    let disc = cores.map(|e| [e[1], e[3]]).blur(0.019, false);
    let broad = cores.map(|e| [e[2], e[3], e[4]]).blur(0.105, false);
    let pixels = (0..grid.pixels.len())
        .map(|i| {
            let [window, sun] = disc.pixels[i];
            let [extended, sunset, glints] = broad.pixels[i];
            // The wide component is visible around a dense backlight, but vanishes smoothly at its edge.
            let extended = 6200.0 * extended * extended / (extended + 0.000022);
            let reflection = 0.20 * rim.pixels[i][0] + 9.0 * glint.pixels[i][0];
            let pale = reflection + 22.0 * window + extended + 9.0 * sun;
            // Reserve the saturated golden wing for tones where it can remain visible.
            let gold = 150.0 * sunset * (1.0 - 0.86 * unit(local_luma.pixels[i][0]));
            let glints = 55.0 * glints * glints / (glints + 0.0008);
            let scatter = pale + gold + glints;
            let gain = concentration
                * contrast
                * (1.0 + 1.8 * scatter / ((scatter + 0.08) * (1.0 + scatter)));
            from_fn(|c| {
                gain * (PALE_GOLD[c] * pale + SUNSET_GOLD[c] * gold + [1.57, 0.9, 0.35][c] * glints)
            })
        })
        .collect();
    Field {
        w: grid.w,
        h: grid.h,
        pixels,
    }
}
