//! Project only the sensor rectangle needed by a visible, oriented RAW tile.
use crate::{Settings, WorkingImage, geometry_mapping, orient_pixels};
use anyhow::Result;
use rayon::prelude::*;
use std::borrow::Cow;

// Distortion and perspective can turn between the corners. Inspect all sample
// coordinates, but don't allocate a second full map. Include both bilinear taps.
fn sample_bounds(
    [x, y, w, h]: [u32; 4],
    (width, height): (u32, u32),
    map: &(impl Fn(f32, f32) -> (f32, f32) + Sync),
) -> [u32; 4] {
    let empty = [width, height, 0, 0];
    let [left, top, right, bottom] = (y..y + h).into_par_iter().fold(
        || empty,
        |mut bounds, row| {
            for col in x..x + w {
                let (sx, sy) = map(col as f32, row as f32);
                if sx < -1. || sy < -1. || sx >= width as f32 || sy >= height as f32 {
                    continue;
                }
                let ix = sx as u32;
                let iy = sy as u32;
                bounds[0] = bounds[0].min(ix);
                bounds[1] = bounds[1].min(iy);
                bounds[2] = bounds[2].max((ix + 2).min(width));
                bounds[3] = bounds[3].max((iy + 2).min(height));
            }
            bounds
        },
    ).reduce(|| empty, |a, b| [a[0].min(b[0]), a[1].min(b[1]), a[2].max(b[2]), a[3].max(b[3])]);
    if left >= right || top >= bottom {
        // Even a fully transparent view needs the source's color metadata.
        [0, 0, 1, 1]
    } else {
        [left, top, right - left, bottom - top]
    }
}

// A raw full frame still needs geometry and repairs. A containing tile has
// already applied them, so its coordinates are in the output canvas.
pub(super) fn slice(
    base: &WorkingImage, outer: Option<[u32; 4]>, settings: &Settings,
    size: Option<(u32, u32)>, rect: [u32; 4],
) -> Result<WorkingImage> {
    let copy = |area @ [_, _, w, h]: [u32; 4]| -> Result<_> {
        super::validate_region(area, [0, 0, base.pixels.width(), base.pixels.height()])?;
        Ok((WorkingImage {
            pixels: crate::crop_pixels(&base.pixels, area),
            info: crate::BaseInfo { width: w, height: h, ..base.info.clone() },
        }, ()))
    };
    let (tile, ()) = if let Some([left, top, ..]) = outer {
        let [x, y, w, h] = rect;
        copy([x - left, y - top, w, h])?
    } else {
        project(settings, size, rect, copy)?
    };
    Ok(tile)
}

pub(super) fn project<T>(
    settings: &Settings,
    size: Option<(u32, u32)>,
    rect: [u32; 4],
    load: impl FnOnce([u32; 4]) -> Result<(WorkingImage, T)>,
) -> Result<(WorkingImage, T)> {
    let Some((sw, sh)) = size else { return load(rect) };
    let canvas = settings.canvas_size(sw, sh);
    let mapping = geometry_mapping(settings, canvas.0 as f32, canvas.1 as f32);
    let samples = mapping.as_ref().map_or(rect, |map| sample_bounds(rect, canvas, map));
    let needed = settings.source_rect(samples, sw, sh);
    let mut source = needed;
    let repairs: Vec<_> = settings.repairs.iter().rev()
        .filter(|spot| spot.opacity > 0.)
        .filter_map(|spot| spot.layout((sw, sh)))
        .filter(|layout| layout.include_if_needed(&mut source))
        .collect();
    let (mut base, extra) = load(source)?;
    for layout in repairs.iter().rev() {
        layout.apply(&mut base.pixels, [source[0], source[1]], &|| false)?;
    }
    if source != needed {
        let [x, y, w, h] = needed;
        base.pixels = crate::crop_pixels(&base.pixels, [x - source[0], y - source[1], w, h]);
    }
    base.pixels = if let Some(map) = mapping {
        crate::orientation::warp(&base.pixels, settings, rect, |x, y| {
            let (sx, sy) = map(x, y);
            (sx - samples[0] as f32, sy - samples[1] as f32)
        })
    } else {
        orient_pixels(Cow::Owned(base.pixels), settings).into_owned()
    };
    (base.info.width, base.info.height) = base.pixels.dimensions();
    Ok((base, extra))
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{Rgba, Rgba32FImage, imageops};
    use crate::repair::{Mode, Spot};

    #[test]
    fn projected_repairs_and_warps_match_full_float_pixels_at_edges() {
        let image = Rgba32FImage::from_fn(467, 341, |x, y| {
            Rgba([((x * 37 + y) % 23) as f32 / 11., y as f32 / 278., x as f32 / 314., 1.])
        });
        let size = image.dimensions();
        let info: crate::BaseInfo = serde_json::from_value(serde_json::json!({
            "width":467, "height":341, "source_width":467, "source_height":341,
            "source_kind":"test", "color_note":""
        })).unwrap();
        let spot = Spot {
            mode: Mode::Heal, target: [0.62, 0.52], source: [0.27, 0.18],
            stroke: vec![[0.05, -0.03], [0.12, 0.14]], radius: 0.061, feather: 0.49, opacity: 0.84,
        };
        let downstream = Spot {
            mode: Mode::Clone, target: [0.36, 0.34], source: spot.target, ..spot.clone()
        };
        let at_edge = Spot {
            target: [0.013, 0.984], source: [0.015, 0.92], ..spot.clone()
        };
        let repairs = vec![spot, downstream, at_edge];
        let mut repaired = image.clone();
        for spot in &repairs {
            spot.apply(&mut repaired, &|| false).unwrap();
        }
        for (turns, angle, distortion, scale) in [
            (0, 0., 0., 100.), (0, -13.7, 35., 105.), (1, 0.02, -16., 75.),
            (2, 34., 80., 50.), (3, -45., -62., 180.),
        ] {
            let settings = Settings {
                quarter_turns: turns, flip_h: turns == 1, flip_v: turns >= 2, angle, distortion, scale,
                perspective_h: if angle == 0. { 0. } else { -57. }, aspect: f32::from(turns) * 17.,
                offset_y: -f32::from(turns) * 8., repairs: repairs.clone(), ..Default::default()
            };
            let expected = crate::geometry(Cow::Borrowed(&repaired), &settings);
            let (w, h) = expected.dimensions();
            for rect @ [x, y, rw, rh] in [
                [0, 0, 71, 51], [2, h - 50, 59, 50], [w - 49, h - 63, 49, 63], [152, 100, 47, 61],
                [w / 2, h / 2, 111, 77], [w - 1, 0, 1, 1],
            ] {
                let (tile, ()) = project(&settings, Some(size), rect, |[sx, sy, sw, sh]| {
                    assert!(sw < size.0 || sh < size.1, "unexpected full read");
                    let pixels = imageops::crop_imm(&image, sx, sy, sw, sh).to_image();
                    Ok((WorkingImage { pixels, info: info.clone() }, ()))
                }).unwrap();
                let slice = imageops::crop_imm(expected.as_ref(), x, y, rw, rh).to_image();
                assert!(tile.pixels == slice, "projection mismatch turns={turns} angle={angle} rect={rect:?}");
            }
        }
    }
}
