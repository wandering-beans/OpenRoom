//! Manual selections use normalized coordinates on the transformed, uncropped photo.
use crate::{CanvasMap, MaskSpace, Settings, color::ColorTransform};
use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Mask {
    pub name: String,
    pub enabled: bool,
    pub invert: bool,
    pub amount: f32,
    pub shapes: Vec<Shape>,
    /// Only the explicitly supported local adjustments can enter the renderer.
    pub adjustments: std::collections::BTreeMap<String, f32>,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Shape {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub space: Option<MaskSpace>,
    pub kind: String,
    pub operation: String,
    pub start: [f32; 2],
    pub end: [f32; 2],
    /// Clockwise radians in image pixel space.
    #[serde(default, skip_serializing_if = "zero_angle")]
    pub rotation: f32,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub on_inverted: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<Box<Mask>>,
    pub radius: f32,
    pub feather: f32,
    pub opacity: f32,
    pub points: Vec<[f32; 2]>,
    pub color: [f32; 3],
    pub range: [f32; 2],
}
fn zero_angle(value: &f32) -> bool {
    *value == 0.
}

pub const LOCAL_KEYS: &[&str] = &[
    "exposure",
    "temperature",
    "tint",
    "contrast",
    "highlights",
    "shadows",
    "whites",
    "blacks",
    "texture",
    "clarity",
    "dehaze",
    "saturation",
    "vibrance",
    "monochrome",
    "sharpen",
    "noise_luma",
    "noise_color",
];
impl Mask {
    pub(crate) fn anchor(&mut self, space: MaskSpace) {
        for shape in &mut self.shapes {
            if let Some(group) = &mut shape.group {
                group.anchor(space);
            } else if matches!(shape.kind.as_str(), "brush" | "radial" | "linear") {
                shape.space.get_or_insert(space);
            }
        }
    }

    pub(crate) fn oriented(&self, current: MaskSpace, aspect: f32) -> std::borrow::Cow<'_, Self> {
        let axes = current.original_axes();
        if !self.any_space(&|s| s != current && s.original_axes() == axes) {
            return std::borrow::Cow::Borrowed(self);
        }
        let mut mask = self.clone();
        mask.orient_shapes(current, axes, aspect);
        std::borrow::Cow::Owned(mask)
    }

    fn orient_shapes(&mut self, current: MaskSpace, axes: MaskSpace, aspect: f32) {
        for shape in &mut self.shapes {
            if let Some(group) = &mut shape.group {
                group.orient_shapes(current, axes, aspect);
            }
            let Some(saved) = shape.space else { continue };
            if saved == current || saved.original_axes() != axes {
                continue;
            }
            let map = |p| current.orient(saved.unorient(p));
            let swap = (saved.quarter_turns ^ current.quarter_turns) & 1 != 0;
            let radii = [shape.end[0] - shape.start[0], shape.end[1] - shape.start[1]];
            shape.start = map(shape.start);
            shape.end = map(shape.end);
            if shape.kind == "radial" {
                let [rx, ry] = if swap { [radii[1], radii[0]] } else { radii };
                shape.end = [shape.start[0] + rx, shape.start[1] + ry];
                if saved.flip_h ^ saved.flip_v ^ current.flip_h ^ current.flip_v {
                    shape.rotation = -shape.rotation;
                }
            }
            if shape.kind == "brush" {
                for point in &mut shape.points {
                    *point = map(*point);
                }
                if swap {
                    shape.radius *= aspect;
                }
            }
            shape.space = None;
        }
    }

    #[cfg(any(
        all(target_os = "macos", feature = "metal"),
        all(target_os = "windows", feature = "direct3d"),
        all(target_os = "linux", feature = "vulkan")
    ))]
    pub(crate) fn needs_projection(&self, current: MaskSpace) -> bool {
        self.any_space(&|s| s != current)
    }

    fn any_space(&self, predicate: &impl Fn(MaskSpace) -> bool) -> bool {
        self.shapes.iter().any(|shape| shape.space.is_some_and(predicate)
            || shape.group.as_ref().is_some_and(|group| group.any_space(predicate)))
    }

    pub(crate) fn affects_pixels(&self) -> bool {
        self.enabled && self.amount > 0. && self.adjustments.values().any(|value| *value != 0.)
    }

    pub fn settings(&self) -> Result<Settings> {
        let mut settings = Settings::default();
        for (key, &value) in &self.adjustments {
            match key.as_str() {
                "exposure" => settings.exposure = value,
                "temperature" => settings.temperature = value,
                "tint" => settings.tint = value,
                "contrast" => settings.contrast = value,
                "highlights" => settings.highlights = value,
                "shadows" => settings.shadows = value,
                "whites" => settings.whites = value,
                "blacks" => settings.blacks = value,
                "texture" => settings.texture = value,
                "clarity" => settings.clarity = value,
                "dehaze" => settings.dehaze = value,
                "saturation" => settings.saturation = value,
                "vibrance" => settings.vibrance = value,
                "sharpen" => settings.sharpen = value,
                "noise_luma" => settings.noise_luma = value,
                "noise_color" => settings.noise_color = value,
                "monochrome" => {
                    ensure!(value == 0. || value == 1., "Invalid local monochrome value");
                    settings.monochrome = value == 1.;
                }
                _ => anyhow::bail!("Unsupported local adjustment: {key}"),
            }
        }
        settings.validate()?;
        Ok(settings)
    }
    pub fn validate(&self) -> Result<()> {
        self.validate_tree(0, &mut 0, &mut 0)
    }
    pub(crate) fn validate_tree(
        &self,
        depth: usize,
        shapes: &mut usize,
        points: &mut usize,
    ) -> Result<()> {
        *shapes += self.shapes.len();
        ensure!(depth <= 8 && *shapes <= 256, "Mask combination too large");
        ensure!(
            self.name.len() <= 256 && unit(self.amount),
            "Invalid mask name or amount"
        );
        ensure!(
            !self.shapes.is_empty() && self.shapes.len() <= 256,
            "Invalid mask shape count"
        );
        self.settings()?;
        for shape in &self.shapes {
            ensure!(
                shape.space.is_none_or(MaskSpace::valid),
                "Invalid mask drawing geometry"
            );
            ensure!(
                ["brush", "linear", "radial", "color", "luminance", "group"]
                    .contains(&shape.kind.as_str()),
                "Invalid mask kind"
            );
            ensure!(
                ["add", "subtract", "intersect"].contains(&shape.operation.as_str()),
                "Invalid mask operation"
            );
            ensure!(
                shape
                    .start
                    .iter()
                    .chain(&shape.color)
                    .chain(&shape.range)
                    .all(|v| unit(*v)),
                "Invalid mask coordinates"
            );
            ensure!(
                unit(shape.feather)
                    && unit(shape.opacity)
                    && shape.radius.is_finite()
                    && (0.001..=1.).contains(&shape.radius),
                "Invalid brush"
            );
            let valid_end = if shape.kind == "radial" {
                shape
                    .end
                    .iter()
                    .zip(shape.start)
                    .all(|(end, start)| (end - start).abs() <= 1.00001)
            } else {
                shape.end.iter().all(|v| unit(*v))
            };
            ensure!(valid_end, "Invalid mask endpoint");
            ensure!(
                shape.rotation.is_finite() && shape.rotation.abs() <= std::f32::consts::TAU,
                "Invalid mask rotation"
            );
            ensure!(
                (shape.kind == "group") == shape.group.is_some(),
                "Invalid mask combination"
            );
            if let Some(group) = &shape.group {
                ensure!(
                    group.adjustments.is_empty() && group.amount == 1.,
                    "Expected selection geometry"
                );
                group.validate_tree(depth + 1, shapes, points)?;
            }
            *points += shape.points.len();
            ensure!(*points <= 32768, "Too many brush points");
            ensure!(shape.range[0] <= shape.range[1], "Invalid range");
            ensure!(
                shape.points.len() <= 4096 && shape.points.iter().flatten().all(|v| unit(*v)),
                "Brush stroke too large or invalid"
            );
        }
        Ok(())
    }
    pub fn weights(&self, pixels: &image::Rgba32FImage, crop: [f32; 4], aspect: f32) -> Vec<f32> {
        self.weights_in(pixels, crop, aspect, None, None, 0..pixels.height())
    }

    pub(crate) fn canvas_weights(
        &self,
        pixels: &image::Rgba32FImage,
        crop: [f32; 4],
        current: MaskSpace,
        canvas: (u32, u32),
        viewport: Option<[u32; 4]>,
        rows: std::ops::Range<u32>,
    ) -> Vec<f32> {
        let (w, h) = (canvas.0 as f32, canvas.1 as f32);
        self.weights_in(pixels, crop, w / h, Some((current, w, h)), viewport, rows)
    }

    fn weights_in(
        &self,
        pixels: &image::Rgba32FImage,
        crop: [f32; 4],
        aspect: f32,
        view: Option<(MaskSpace, f32, f32)>,
        viewport: Option<[u32; 4]>,
        rows: std::ops::Range<u32>,
    ) -> Vec<f32> {
        use rayon::prelude::*;
        let width = pixels.width();
        let height = rows.end - rows.start;
        let [left, top, full_w, full_h] = viewport.unwrap_or([0, 0, width, pixels.height()]);
        let top = top + rows.start;
        let mut combined = vec![0f32; width as usize * height as usize];
        if combined.is_empty() {
            return combined;
        }
        for (index, shape) in self.shapes.iter().enumerate() {
            let combine = |total: &mut f32, weight: f32| {
                *total = shape.combine(*total, weight, index);
            };
            if let Some(group) = &shape.group {
                let selection = group.weights_in(pixels, crop, aspect, view, viewport, rows.clone());
                combined
                    .par_iter_mut()
                    .zip(selection)
                    .for_each(|(total, weight)| combine(total, weight));
            } else if let (Some(reference), Some((current, w, h))) = (shape.space, view)
                && reference != current
                && matches!(shape.kind.as_str(), "brush" | "radial" | "linear")
            {
                let screen = CanvasMap::new(current, w, h);
                let drawing = if (reference.quarter_turns ^ current.quarter_turns) & 1 == 0 {
                    CanvasMap::new(reference, w, h)
                } else {
                    CanvasMap::new(reference, h, w)
                };
                let strokes = shape.brush_regions(drawing.aspect);
                combined
                    .par_chunks_mut(width as usize)
                    .enumerate()
                    .for_each(|(y, row)| {
                        let ny = crop[1] + ((top + y as u32) as f32 + 0.5) / full_h as f32 * crop[3];
                        for (x, total) in row.iter_mut().enumerate() {
                            let nx = crop[0] + ((left + x as u32) as f32 + 0.5) / full_w as f32 * crop[2];
                            let weight = drawing.sample(screen.source([nx, ny]), |[dx, dy]| {
                                if !dx.is_finite() || !dy.is_finite() {
                                    0.
                                } else if shape.kind == "brush" {
                                    strokes
                                        .iter()
                                        .filter(|(bounds, _)| {
                                            dx >= bounds[0]
                                                && dy >= bounds[1]
                                                && dx <= bounds[2]
                                                && dy <= bounds[3]
                                        })
                                        .map(|(_, points)| {
                                            shape.brush_weight(points, dx, dy, drawing.aspect)
                                        })
                                        .fold(0., f32::max)
                                } else {
                                    shape.weight(dx, dy, [0.; 3], drawing.aspect)
                                }
                            });
                            combine(total, weight);
                        }
                    });
            } else if shape.kind == "brush" {
                let mut weights = vec![0f32; combined.len()];
                // Rasterize each segment only inside its brush footprint, rather than
                // searching every stroke for every output pixel (O(pixels*points)).
                let mut segment = shape.clone();
                segment.points = vec![[0.; 2]; 2];
                for (i, start) in shape.points.iter().enumerate() {
                    let end = shape.points.get(i + 1).unwrap_or(start);
                    let rx = shape.radius / aspect;
                    let x0 = (((start[0].min(end[0]) - rx - crop[0]) / crop[2] * full_w as f32)
                        .floor()
                        .max(0.) as u32)
                        .saturating_sub(left).min(width);
                    let x1 = (((start[0].max(end[0]) + rx - crop[0]) / crop[2] * full_w as f32)
                        .ceil()
                        .max(0.) as u32)
                        .saturating_sub(left).min(width);
                    let y0 = (((start[1].min(end[1]) - shape.radius - crop[1]) / crop[3]
                        * full_h as f32)
                        .floor()
                        .max(0.) as u32)
                        .saturating_sub(top).min(height);
                    let y1 = (((start[1].max(end[1]) + shape.radius - crop[1]) / crop[3]
                        * full_h as f32)
                        .ceil()
                        .max(0.) as u32)
                        .saturating_sub(top).min(height);
                    segment.points[0] = *start;
                    segment.points[1] = *end;
                    for y in y0..y1 {
                        for x in x0..x1 {
                            let nx = crop[0] + ((left + x) as f32 + 0.5) / full_w as f32 * crop[2];
                            let ny = crop[1] + ((top + y) as f32 + 0.5) / full_h as f32 * crop[3];
                            let slot = &mut weights[(y * width + x) as usize];
                            *slot = slot.max(segment.weight(nx, ny, [0.; 3], aspect));
                        }
                    }
                }
                combined
                    .par_iter_mut()
                    .zip(weights)
                    .for_each(|(total, weight)| combine(total, weight));
            } else {
                let needs_color = matches!(shape.kind.as_str(), "color" | "luminance");
                combined
                    .par_chunks_mut(width as usize)
                    .enumerate()
                    .for_each(|(y, row)| {
                        let ny = crop[1]
                            + (top + y as u32) as f32 / full_h as f32 * crop[3]
                            + 0.5 / full_h as f32 * crop[3];
                        for (x, total) in row.iter_mut().enumerate() {
                            let nx = crop[0]
                                + (left + x as u32) as f32 / full_w as f32 * crop[2]
                                + 0.5 / full_w as f32 * crop[2];
                            let rgb = if needs_color {
                                let offset = ((rows.start as usize + y) * width as usize + x) * 4;
                                let pixel = &pixels.as_raw()[offset..offset + 3];
                                [pixel[0], pixel[1], pixel[2]].map(crate::color::srgb)
                            } else {
                                [0.; 3]
                            };
                            combine(total, shape.weight(nx, ny, rgb, aspect));
                        }
                    });
            }
        }
        combined.par_iter_mut().for_each(|weight| {
            if self.invert {
                *weight = 1. - *weight;
            }
            *weight *= self.amount;
        });
        combined
    }
    pub fn weight(&self, x: f32, y: f32, rgb: [f32; 3], aspect: f32) -> f32 {
        let mut weight: f32 = 0.;
        for (index, shape) in self.shapes.iter().enumerate() {
            weight = shape.combine(weight, shape.weight(x, y, rgb, aspect), index);
        }
        if self.invert {
            weight = 1. - weight;
        }
        weight * self.amount
    }
}
fn unit(value: f32) -> bool {
    value.is_finite() && (0. ..=1.).contains(&value)
}
fn fade(distance: f32, feather: f32) -> f32 {
    ((1. - distance) / feather.max(0.001)).clamp(0., 1.)
}
impl Shape {
    fn brush_regions(&self, aspect: f32) -> Vec<([f32; 4], &[[f32; 2]])> {
        // Bound groups of connected segments so a projected pixel skips distant strokes.
        (0..self.points.len())
            .step_by(16)
            .map(|start| {
                let points = &self.points[start..(start + 17).min(self.points.len())];
                let (rx, ry) = (self.radius / aspect, self.radius);
                let bounds = points.iter().fold(
                    [
                        f32::INFINITY,
                        f32::INFINITY,
                        f32::NEG_INFINITY,
                        f32::NEG_INFINITY,
                    ],
                    |b, &[x, y]| {
                        [
                            b[0].min(x - rx),
                            b[1].min(y - ry),
                            b[2].max(x + rx),
                            b[3].max(y + ry),
                        ]
                    },
                );
                (bounds, points)
            })
            .collect()
    }
    fn brush_weight(&self, points: &[[f32; 2]], x: f32, y: f32, aspect: f32) -> f32 {
        let point = [x * aspect, y];
        let mut distance = f32::INFINITY;
        for (i, sample) in points.iter().enumerate() {
            let a = [sample[0] * aspect, sample[1]];
            let b = points
                .get(i + 1)
                .map(|v| [v[0] * aspect, v[1]])
                .unwrap_or(a);
            let delta = [b[0] - a[0], b[1] - a[1]];
            let t = (((point[0] - a[0]) * delta[0] + (point[1] - a[1]) * delta[1])
                / (delta[0] * delta[0] + delta[1] * delta[1]).max(1e-12))
            .clamp(0., 1.);
            distance = distance.min(
                ((point[0] - a[0] - t * delta[0]).powi(2)
                    + (point[1] - a[1] - t * delta[1]).powi(2))
                .sqrt(),
            );
        }
        fade(distance / self.radius, self.feather)
    }
    fn combine(&self, accumulated: f32, weight: f32, index: usize) -> f32 {
        let base = if self.on_inverted {
            1. - accumulated
        } else {
            accumulated
        };
        let selection = weight * self.opacity;
        let combined = match self.operation.as_str() {
            "subtract" => base * (1. - selection),
            "intersect" if index > 0 => base * selection,
            _ => base.max(selection),
        };
        if self.on_inverted {
            1. - combined
        } else {
            combined
        }
    }
    fn weight(&self, x: f32, y: f32, rgb: [f32; 3], aspect: f32) -> f32 {
        let [sx, sy] = self.start;
        let [ex, ey] = self.end;
        match self.kind.as_str() {
            "linear" => {
                let dx = (ex - sx) * aspect;
                let dy = ey - sy;
                let length = dx * dx + dy * dy;
                if length < 1e-10 {
                    return 0.;
                }
                (1. - (((x - sx) * aspect * dx + (y - sy) * dy) / length)).clamp(0., 1.)
            }
            "group" => self
                .group
                .as_ref()
                .map_or(0., |group| group.weight(x, y, rgb, aspect)),
            "radial" => {
                let (sin, cos) = self.rotation.sin_cos();
                let dx = x - sx;
                let dy = y - sy;
                let u = (dx * cos + dy * sin / aspect) / (ex - sx).abs().max(0.001);
                let v = (dy * cos - dx * sin * aspect) / (ey - sy).abs().max(0.001);
                fade((u * u + v * v).sqrt(), self.feather)
            }
            "color" => {
                let distance = rgb
                    .iter()
                    .zip(self.color)
                    .map(|(a, b)| (a - b).powi(2))
                    .sum::<f32>()
                    .sqrt()
                    / 3f32.sqrt();
                fade(distance / self.radius, self.feather)
            }
            "luminance" => {
                let light = crate::color::luma(rgb);
                let edge = self.feather * 0.25;
                ((light - self.range[0] + edge) / edge.max(0.001)).clamp(0., 1.)
                    * ((self.range[1] + edge - light) / edge.max(0.001)).clamp(0., 1.)
            }
            _ => self.brush_weight(&self.points, x, y, aspect),
        }
    }
}

// Read the unmodified pixels for one local filter. The previous band has
// already been blended in place, so keep its bottom rows for the next blur.
pub(crate) fn detail_input(
    pixels: &image::Rgba32FImage,
    weights: &[f32],
    rows: std::ops::Range<u32>,
    halo: u32,
    previous: &mut Vec<f32>,
) -> Option<(u32, u32, image::Rgba32FImage)> {
    let (width, height) = pixels.dimensions();
    let (mut left, mut top, mut right, mut bottom) = (width, rows.end, 0, rows.start);
    for (y, row) in rows.clone().zip(weights.chunks_exact(width as usize)) {
        if let Some(x) = row.iter().position(|&w| w != 0.) {
            left = left.min(x as u32);
            right = right.max(row.iter().rposition(|&w| w != 0.).unwrap() as u32 + 1);
            top = top.min(y);
            bottom = y + 1;
        }
    }
    if right == 0 {
        previous.clear();
        return None;
    }
    let x = left.saturating_sub(halo);
    let y = top.saturating_sub(halo);
    let w = (right + halo).min(width) - x;
    let h = (bottom + halo).min(height) - y;
    let stride = width as usize * 4;
    let mut input = crate::crop_pixels(pixels, [x, y, w, h]);
    if y < rows.start && !previous.is_empty() {
        let start = previous.len() - (rows.start - y) as usize * stride;
        for (src, dst) in previous[start..].chunks_exact(stride)
            .zip(input.as_mut().chunks_exact_mut(w as usize * 4))
        {
            let col = x as usize * 4;
            dst.copy_from_slice(&src[col..col + dst.len()]);
        }
    }
    previous.clear();
    if rows.end < height && bottom > rows.end - halo {
        // Every non-final band is at least one halo high.
        let end = rows.end as usize * stride;
        previous.extend_from_slice(&pixels.as_raw()[end - halo as usize * stride..end]);
    }
    Some((x, y, input))
}

pub(crate) fn transform(settings: &Settings) -> ColorTransform {
    ColorTransform::new(settings)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_keys_set_only_the_named_field_and_reject_invalid_values() {
        let mut mask = Mask {
            name: "Brush".into(), enabled: true, invert: false, amount: 1.,
            shapes: vec![], adjustments: Default::default(),
        };
        for &key in LOCAL_KEYS {
            mask.adjustments = [(key.to_owned(), 1.)].into();
            let mut expected = serde_json::to_value(Settings::default()).unwrap();
            expected[key] = if key == "monochrome" { true.into() } else { serde_json::json!(1.0) };
            assert_eq!(serde_json::to_value(mask.settings().unwrap()).unwrap(), expected, "{key}");
        }
        for (key, value) in [("monochrome", 0.5), ("angle", 0.), ("exposure", f32::NAN), ("clarity", 101.)] {
            mask.adjustments = [(key.to_owned(), value)].into();
            assert!(mask.settings().is_err(), "{key}");
        }
    }

    #[test]
    fn local_detail_uses_an_expanded_tile() {
        let mut settings = Settings::default();
        settings.masks.push(Mask {
            name: "Brush".into(), enabled: true, invert: false, amount: 1.,
            shapes: vec![], adjustments: Default::default(),
        });
        assert!(settings.can_render_region());
        settings.masks[0].adjustments.insert("exposure".into(), 0.);
        assert!(settings.can_render_region());
        settings.masks[0].adjustments.insert("exposure".into(), 1.);
        assert!(settings.can_render_region());
        settings.masks[0].adjustments.insert("clarity".into(), 40.);
        assert!(settings.can_render_region());
        settings.masks[0].amount = 0.;
        assert!(settings.can_render_region());
    }

    fn linear_shape() -> Shape {
        Shape {
            space: None,
            rotation: 0.,
            on_inverted: false,
            group: None,
            kind: "linear".into(),
            operation: "add".into(),
            start: [0.2, 0.3],
            end: [0.7, 0.8],
            radius: 0.2,
            feather: 0.5,
            opacity: 0.7,
            points: vec![[0.1, 0.3], [0.8, 0.7]],
            color: [0.3, 0.6, 0.2],
            range: [0.3, 0.7],
        }
    }

    #[test]
    fn weight_bands_match_full_frame_across_brush_and_viewport_edges() {
        let pixels = image::Rgba32FImage::from_fn(67, 43, |x, y| {
            image::Rgba([x as f32 / 66., y as f32 / 42., 0.15, 0.5])
        });
        let crop = [0.13, 0.07, 0.74, 0.83];
        let canvas = (91, 52);
        let current = MaskSpace::default();
        let drawing = MaskSpace { quarter_turns: 1, angle: 9., scale: 115., ..current };
        for space in [None, Some(drawing)] {
            let group = Mask {
                name: "Selection".into(), enabled: true, invert: true, amount: 1.,
                shapes: vec![
                    Shape { kind: "brush".into(), space, ..linear_shape() },
                    Shape { kind: "luminance".into(), operation: "subtract".into(), ..linear_shape() },
                    Shape { kind: "color".into(), ..linear_shape() },
                ],
                adjustments: Default::default(),
            };
            let mask = Mask {
                name: "Local".into(), enabled: true, invert: true, amount: 0.8,
                shapes: vec![
                    Shape { kind: "radial".into(), rotation: 0.61, space, ..linear_shape() },
                    Shape {
                        kind: "group".into(), group: Some(Box::new(group)),
                        operation: "intersect".into(), on_inverted: true, ..linear_shape()
                    },
                ],
                adjustments: Default::default(),
            };
            let full = mask.canvas_weights(&pixels, crop, current, canvas, None, 0..43);
            for (left, top, width, height) in [(0, 0, 67, 43), (11, 8, 43, 29)] {
                let tile = image::imageops::crop_imm(&pixels, left, top, width, height).to_image();
                let viewport = (top != 0).then_some([left, top, 67, 43]);
                // The diagonal stroke spans several bands. The final band is one row.
                for first in (0..height).step_by(7) {
                    let end = (first + 7).min(height);
                    let band = mask.canvas_weights(&tile, crop, current, canvas, viewport, first..end);
                    assert_eq!(band.len(), ((end - first) * width) as usize);
                    for (dy, row) in band.chunks_exact(width as usize).enumerate() {
                        let offset = ((top + first + dy as u32) * 67 + left) as usize;
                        assert_eq!(row, &full[offset..offset + width as usize]);
                    }
                }
            }
        }
    }

    #[test]
    fn sparse_detail_reads_original_neighbors_across_multiple_bands() {
        let settings = Settings {
            clarity: 41., texture: -23., sharpen: 68., noise_color: 17.,
            ..Settings::default()
        };
        let halo = crate::detail_halo(&settings, 1.);
        let (width, height) = (257, halo * 5 + 3);
        let mut image = image::Rgba32FImage::from_fn(width, height, |x, y| {
            image::Rgba([((x + y * 3) % 17) as f32 / 17., y as f32 / 170., 0.2, 0.5])
        });
        let expected = crate::detail(image.clone(), &settings, 1., &|| false).unwrap();
        let mut saved = Vec::new();
        for (i, start) in (0..height).step_by(halo as usize).enumerate() {
            let end = (start + halo).min(height);
            let mut weights = vec![0.; ((end - start) * width) as usize];
            // A blank band, a moving narrow brush and a final three-row band.
            let x = 119 + 2 * i as u32;
            if i != 2 {
                for y in start..end {
                    weights[((y - start) * width + x) as usize] = 1.;
                }
            }
            let input = detail_input(&image, &weights, start..end, halo, &mut saved);
            if i == 2 {
                assert!(input.is_none() && saved.is_empty());
                continue;
            }
            let (left, top, patch) = input.unwrap();
            assert!(patch.width() < width && patch.height() <= 3 * halo);
            let adjusted = crate::detail(patch, &settings, 1., &|| false).unwrap();
            for y in start..end {
                assert_eq!(adjusted.get_pixel(x - left, y - top), expected.get_pixel(x, y));
                image.put_pixel(x, y, image::Rgba([0.; 4]));
            }
        }
    }

    #[test]
    fn local_detail_across_a_mask_band_matches_a_single_band_viewport() {
        use std::borrow::Cow;
        // One full 4 MiB weight plane plus one row. The stroke crosses the seam.
        let pixels = image::Rgba32FImage::from_fn(1024, 1025, |x, y| {
            image::Rgba([((x + y * 3) % 17) as f32 / 17., 0.3, 0.2, 0.5])
        });
        let info = serde_json::from_value(serde_json::json!({
            "width":1024, "height":1025, "source_width":2048, "source_height":2050,
            "source_kind":"test", "color_note":""
        })).unwrap();
        let mask = Mask {
            name: "Detail".into(), enabled: true, invert: false, amount: 1.,
            shapes: vec![Shape {
                kind: "brush".into(), radius: 0.012, points: vec![[0.5, 0.98], [0.5, 1.]],
                ..linear_shape()
            }],
            adjustments: [("sharpen".into(), 75.)].into(),
        };
        let settings = Settings { masks: vec![mask], ..Default::default() };
        let full = crate::local_pixels(false, Cow::Borrowed(&pixels), &info, &settings, None, &|| false).unwrap();
        let tile = crate::PreviewTile {
            view: [480, 977, 1024, 1025], output: [0, 0, 64, 48], scale: 0.5,
        };
        let input = image::imageops::crop_imm(&pixels, 480, 977, 64, 48).to_image();
        let single = crate::local_pixels(false, Cow::Owned(input), &info, &settings, Some(tile), &|| false).unwrap();
        assert_ne!(full.get_pixel(512, 1024), pixels.get_pixel(512, 1024));
        assert_eq!(image::imageops::crop_imm(full.as_ref(), 480, 977, 64, 48).to_image(), *single);
    }

    #[test]
    fn combined_weights_match_scalar_selection_with_crop_color_and_inversion() {
        let pixels = image::Rgba32FImage::from_fn(37, 23, |x, y| {
            image::Rgba([x as f32 / 30. - 0.1, y as f32 / 25., 0.3, 0.5])
        });
        let crop = [0.1, 0.2, 0.7, 0.6];
        let shape = linear_shape();
        for kind in ["linear", "radial", "brush", "color", "luminance", "group"] {
            for operation in ["add", "subtract", "intersect"] {
                for invert in [false, true] {
                    let mut second = shape.clone();
                    second.kind = kind.into();
                    second.operation = operation.into();
                    second.rotation = 0.61;
                    second.on_inverted = invert;
                    if kind == "group" {
                        second.group = Some(Box::new(Mask {
                            name: "source".into(),
                            enabled: true,
                            invert: true,
                            amount: 1.,
                            shapes: vec![shape.clone()],
                            adjustments: Default::default(),
                        }));
                    }
                    let mask = Mask {
                        name: "test".into(),
                        enabled: true,
                        invert,
                        amount: 0.8,
                        shapes: vec![shape.clone(), second],
                        adjustments: Default::default(),
                    };
                    let weights = mask.weights(&pixels, crop, 1.7);
                    for (i, pixel) in pixels.pixels().enumerate() {
                        let x =
                            crop[0] + (i as u32 % 37) as f32 / 37. * crop[2] + 0.5 / 37. * crop[2];
                        let y =
                            crop[1] + (i as u32 / 37) as f32 / 23. * crop[3] + 0.5 / 23. * crop[3];
                        let rgb = [pixel[0], pixel[1], pixel[2]].map(crate::color::srgb);
                        let expected = mask.weight(x, y, rgb, 1.7);
                        if kind != "brush" {
                            assert_eq!(
                                weights[i], expected,
                                "{kind} {operation} invert={invert} pixel={i}"
                            );
                        }
                        assert!(
                            (weights[i] - expected).abs() < 1e-5,
                            "{kind} {operation} invert={invert} pixel={i}"
                        );
                    }
                    for (width, height) in [(0, 0), (0, 23), (37, 0)] {
                        assert!(
                            mask.weights(&image::Rgba32FImage::new(width, height), crop, 1.7)
                                .is_empty()
                        );
                    }
                }
            }
        }
    }
}
