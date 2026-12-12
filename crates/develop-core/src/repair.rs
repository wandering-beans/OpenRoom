//! Normalized spots are applied before crop and rotation, at the working image resolution.
use anyhow::{Result, ensure};
use image::Rgba32FImage;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    Heal,
    Clone,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Spot {
    pub mode: Mode,
    pub target: [f32; 2],
    pub source: [f32; 2],
    /// Offsets from the target anchor; an empty stroke is a circular spot.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub stroke: Vec<[f32; 2]>,
    /// Fraction of the shorter image dimension.
    pub radius: f32,
    pub feather: f32,
    pub opacity: f32,
}

// Bounds are inclusive in the full, unrotated sensor. Compute all stroke
// coordinates there so tile origins cannot affect rounding or healing offsets.
pub(crate) struct SpotLayout<'a> {
    spot: &'a Spot,
    w: i32,
    h: i32,
    dx: i32,
    dy: i32,
    radius: f32,
    points: Vec<[f32; 2]>,
    bounds: [i32; 4],
}

impl Spot {
    pub(crate) fn validate(&self) -> Result<()> {
        ensure!(
            self.target
                .iter()
                .chain(&self.source)
                .chain([&self.feather, &self.opacity])
                .all(|v| (0.0..=1.).contains(v))
                && (0.001..=0.25).contains(&self.radius)
                && self.stroke.len() <= 512
                && self
                    .stroke
                    .iter()
                    .flatten()
                    .all(|v| (-1.0..=1.).contains(v)),
            "Invalid repair spot"
        );
        Ok(())
    }

    pub(crate) fn apply(
        &self,
        pixels: &mut Rgba32FImage,
        cancelled: &(dyn Fn() -> bool + Sync),
    ) -> Result<()> {
        if let Some(layout) = self.layout(pixels.dimensions()) {
            layout.apply(pixels, [0, 0], cancelled)?;
        }
        Ok(())
    }

    pub(crate) fn layout(&self, size: (u32, u32)) -> Option<SpotLayout<'_>> {
        let (w, h) = (size.0 as i32, size.1 as i32);
        let center = |[x, y]: [f32; 2]| ((x * w as f32) as i32, (y * h as f32) as i32);
        let (tx, ty) = center(self.target);
        let (sx, sy) = center(self.source);
        let (tx, ty, sx, sy) = (tx.min(w - 1), ty.min(h - 1), sx.min(w - 1), sy.min(h - 1));
        let (dx, dy) = (sx - tx, sy - ty);
        if dx == 0 && dy == 0 {
            return None;
        }
        let radius = (self.radius * w.min(h) as f32).max(0.5);
        let first = [tx as f32, ty as f32];
        let mut points = vec![first];
        points.extend(
            self.stroke
                .iter()
                .map(|p| [first[0] + p[0] * w as f32, first[1] + p[1] * h as f32]),
        );
        if points.len() == 1 {
            points.push(first);
        }
        let top = (points.iter().map(|p| p[1]).fold(first[1], f32::min) - radius).floor() as i32;
        let bottom = (points.iter().map(|p| p[1]).fold(first[1], f32::max) + radius).ceil() as i32;
        let (top, bottom) = (top.max(0).max(-dy), bottom.min(h - 1).min(h - 1 - dy));
        let left = (points.iter().map(|p| p[0]).fold(first[0], f32::min) - radius).floor() as i32;
        let right = (points.iter().map(|p| p[0]).fold(first[0], f32::max) + radius).ceil() as i32;
        let (left, right) = (left.max(0).max(-dx), right.min(w - 1).min(w - 1 - dx));
        if top > bottom || left > right {
            return None;
        }

        Some(SpotLayout {
            spot: self, w, h, dx, dy, radius, points, bounds: [left, top, right, bottom],
        })
    }
}

impl SpotLayout<'_> {
    /// Work backwards through the edits. If this destination is needed, include
    /// its source and the full perimeter sampled by Heal, including earlier repairs.
    #[cfg(all(desktop_rtengine, feature = "rtengine"))]
    pub(crate) fn include_if_needed(&self, rect: &mut [u32; 4]) -> bool {
        let [x, y, w, h] = rect.map(|v| v as i32);
        let [left, top, right, bottom] = self.bounds;
        if left >= x + w || top >= y + h || right < x || bottom < y {
            return false;
        }
        let x0 = x.min(left + self.dx.min(0));
        let y0 = y.min(top + self.dy.min(0));
        let x1 = (x + w).max(right + self.dx.max(0) + 1);
        let y1 = (y + h).max(bottom + self.dy.max(0) + 1);
        *rect = [x0 as u32, y0 as u32, (x1 - x0) as u32, (y1 - y0) as u32];
        true
    }

    pub(crate) fn apply(
        &self,
        pixels: &mut Rgba32FImage,
        [ox, oy]: [u32; 2],
        cancelled: &(dyn Fn() -> bool + Sync),
    ) -> Result<()> {
        let Self { spot, w, h, dx, dy, radius, ref points, bounds: [left, top, right, bottom] } = *self;
        // Match the tone at the perimeter, keeping texture from the source intact.
        let tone_at = |&[cx, cy]: &[f32; 2]| {
            let mut offset = [0f32; 3];
            if spot.mode == Mode::Clone {
                return offset;
            }
            let mut count = 0;
            for i in 0..48 {
                let angle = i as f32 * std::f32::consts::TAU / 48.;
                let x = (cx + angle.cos() * radius).round() as i32;
                let y = (cy + angle.sin() * radius).round() as i32;
                if !(0..w).contains(&x)
                    || !(0..h).contains(&y)
                    || !(0..w).contains(&(x + dx))
                    || !(0..h).contains(&(y + dy))
                {
                    continue;
                }
                let a = pixels.get_pixel(x as u32 - ox, y as u32 - oy);
                let b = pixels.get_pixel((x + dx) as u32 - ox, (y + dy) as u32 - oy);
                if a[3] <= 0. || b[3] <= 0. {
                    continue;
                }
                for c in 0..3 {
                    offset[c] += a[c] - b[c];
                }
                count += 1;
            }
            for v in &mut offset {
                *v /= count.max(1) as f32;
            }
            offset
        };
        let offsets: Vec<_> = points.iter().map(tone_at).collect();

        // Visit destinations before their sources, even when the two brush paths overlap.
        // One distance row also keeps self-crossings from applying opacity twice.
        let mut distances = vec![(f32::INFINITY, [0f32; 3]); (right - left + 1) as usize];
        for row in top..=bottom {
            ensure!(!cancelled(), "現像対象が変更されました。");
            let y = if dy < 0 { bottom - (row - top) } else { row };
            let fy = y as f32;
            let (mut start, mut end) = (right, left);
            for (index, pair) in points.windows(2).enumerate() {
                let ([ax, ay], [bx, by]) = (pair[0], pair[1]);
                if fy < ay.min(by) - radius || fy > ay.max(by) + radius {
                    continue;
                }
                let (vx, vy) = (bx - ax, by - ay);
                let (x1, x2) = if vy == 0. {
                    (ax, bx)
                } else {
                    let x_at = |yy: f32| ax + vx * ((yy - ay) / vy).clamp(0., 1.);
                    (x_at(fy - radius), x_at(fy + radius))
                };
                let lo = left.max((x1.min(x2) - radius).ceil() as i32);
                let hi = right.min((x1.max(x2) + radius).floor() as i32);
                let length_squared = vx * vx + vy * vy;
                for x in lo..=hi {
                    let px = x as f32 - ax;
                    let py = fy - ay;
                    let u = if length_squared == 0. {
                        0.
                    } else {
                        ((px * vx + py * vy) / length_squared).clamp(0., 1.)
                    };
                    let d2 = (px - u * vx).powi(2) + (py - u * vy).powi(2);
                    let dist = &mut distances[(x - left) as usize];
                    if d2 < dist.0 {
                        dist.0 = d2;
                        if spot.mode == Mode::Heal {
                            let a = offsets[index];
                            let b = offsets[index + 1];
                            dist.1 = std::array::from_fn(|c| a[c] + u * (b[c] - a[c]));
                        }
                    }
                }
                start = start.min(lo);
                end = end.max(hi);
            }
            for col in start..=end {
                let x = if dy == 0 && dx < 0 {
                    end - (col - start)
                } else {
                    col
                };
                let (squared, offset) = std::mem::replace(
                    &mut distances[(x - left) as usize],
                    (f32::INFINITY, [0.; 3]),
                );
                if squared > radius * radius {
                    continue;
                }
                let distance = squared.sqrt() / radius;
                let coverage = if spot.feather == 0. {
                    1.
                } else {
                    ((1. - distance) / spot.feather).min(1.)
                };
                let src = *pixels.get_pixel((x + dx) as u32 - ox, (y + dy) as u32 - oy);
                let dst = pixels.get_pixel_mut(x as u32 - ox, y as u32 - oy);
                let alpha = spot.opacity * src[3] * coverage * coverage * (3. - 2. * coverage);
                for c in 0..3 {
                    dst[c] += (src[c] + offset[c] - dst[c]) * alpha;
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::Rgba;
    #[test]
    fn healing_preserves_target_tone_and_clone_preserves_source_tone() {
        let mut original = Rgba32FImage::from_fn(40, 40, |x, _| {
            Rgba(if x < 20 {
                [0.3, 0.2, 0.1, 1.]
            } else {
                [0.7, 0.8, 0.9, 1.]
            })
        });
        original.put_pixel(10, 20, Rgba([0., 0., 0., 1.]));
        for (mode, expected) in [
            (Mode::Heal, [0.3, 0.2, 0.1]),
            (Mode::Clone, [0.7, 0.8, 0.9]),
        ] {
            let spot = Spot {
                mode,
                stroke: Vec::new(),
                target: [0.25, 0.5],
                source: [0.75, 0.5],
                radius: 0.1,
                feather: 0.5,
                opacity: 1.,
            };
            let mut result = original.clone();
            spot.apply(&mut result, &|| false).unwrap();
            for c in 0..3 {
                assert!((result[(10, 20)][c] - expected[c]).abs() < 0.00001);
            }
            assert_eq!(result[(14, 20)], original[(14, 20)]);
            assert_eq!(result[(30, 20)], original[(30, 20)]);
        }
    }
    #[test]
    fn stroke_crossing_itself_samples_original_pixels_once_in_both_directions() {
        let original = Rgba32FImage::from_fn(64, 32, |x, y| {
            Rgba([((x + 3 * y) % 19) as f32 / 19., 0., 0., 1.])
        });
        for (dx, dy) in [(3, 0), (-3, 0), (2, 2), (-2, -2)] {
            let spot = Spot {
                mode: Mode::Clone,
                target: [0.25, 0.5],
                source: [(16 + dx) as f32 / 64., (16 + dy) as f32 / 32.],
                stroke: vec![[0.5, 0.], [0., 0.]],
                radius: 0.1,
                feather: 0.,
                opacity: 0.5,
            };
            let mut actual = original.clone();
            spot.apply(&mut actual, &|| false).unwrap();
            for x in 16..=48 {
                let before = original[(x, 16)][0];
                let from = original[((x as i32 + dx) as u32, (16 + dy) as u32)][0];
                assert!((actual[(x, 16)][0] - (before + from) * 0.5).abs() < 1e-6);
            }
            assert_eq!(original[(32, 2)], actual[(32, 2)]);
        }
    }

    #[test]
    fn healed_stroke_follows_the_surrounding_tone() {
        let mut image = Rgba32FImage::from_fn(80, 80, |x, y| {
            Rgba([if y < 40 { x as f32 / 80. } else { 0.5 }, 0., 0., 1.])
        });
        let spot = Spot {
            mode: Mode::Heal,
            target: [0.25, 0.25],
            source: [0.25, 0.75],
            stroke: vec![[0.5, 0.]],
            radius: 0.05,
            feather: 0.,
            opacity: 1.,
        };
        for x in 20..=60 {
            image[(x, 20)][0] = 0.;
        }
        spot.apply(&mut image, &|| false).unwrap();
        for x in [20, 40, 60] {
            assert!((image[(x, 20)][0] - x as f32 / 80.).abs() < 0.05);
        }
    }

    #[test]
    fn repaired_preview_and_export_keep_source_outside_rotated_crop() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("input.png");
        image::RgbImage::from_fn(80, 40, |x, _| {
            image::Rgb(if x < 40 {
                [50, 50, 50]
            } else {
                [190, 190, 190]
            })
        })
        .save(&path)
        .unwrap();
        let base = crate::prepare(&path, 0).unwrap();
        let legacy: crate::Settings = serde_json::from_str(r#"{"version":1}"#).unwrap();
        assert!(!legacy.preview_cache_recipe().unwrap().contains("repairs"));
        let mut s = crate::Settings {
            quarter_turns: 1,
            crop: [0., 0., 1., 0.5],
            ..legacy
        };
        s.repairs.push(Spot {
            mode: Mode::Clone,
            target: [0.25, 0.5],
            source: [0.75, 0.5],
            stroke: vec![],
            radius: 0.1,
            feather: 0.,
            opacity: 1.,
        });
        let saved: crate::Settings = serde_json::from_str(&s.catalog_recipe().unwrap()).unwrap();
        assert_eq!(s, saved);
        assert!(saved.preview_cache_recipe().unwrap().contains("repairs"));
        assert!(saved.can_render_region());
        assert!(!saved.can_render_draft_region());
        let preview = crate::render(&base, &saved, &|| false).unwrap().image;
        let out = dir.path().join("repair.png");
        crate::export(&base, &saved, &out, "png").unwrap();
        let exported = image::open(out).unwrap().into_rgba8();
        for image in [&preview, &exported] {
            assert_eq!(image.dimensions(), (40, 40));
            assert!(image[(19, 20)][0] > image[(10, 20)][0] + 40);
        }
        assert!(preview[(19, 20)][0].abs_diff(exported[(19, 20)][0]) <= 2);
    }
}
