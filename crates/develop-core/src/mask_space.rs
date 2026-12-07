//! Geometry of the full canvas on which a manual mask component was drawn.
use crate::Settings;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct MaskSpace {
    #[serde(skip_serializing_if = "zero")]
    pub quarter_turns: u8,
    #[serde(skip_serializing_if = "zero")]
    pub flip_h: bool,
    #[serde(skip_serializing_if = "zero")]
    pub flip_v: bool,
    #[serde(skip_serializing_if = "zero")]
    pub angle: f32,
    #[serde(skip_serializing_if = "zero")]
    pub perspective_h: f32,
    #[serde(skip_serializing_if = "zero")]
    pub perspective_v: f32,
    #[serde(skip_serializing_if = "unit_scale")]
    pub scale: f32,
    #[serde(skip_serializing_if = "zero")]
    pub distortion: f32,
    #[serde(skip_serializing_if = "zero")]
    pub aspect: f32,
    #[serde(skip_serializing_if = "zero")]
    pub aspect_vertical: bool,
    #[serde(skip_serializing_if = "zero")]
    pub offset_x: f32,
    #[serde(skip_serializing_if = "zero")]
    pub offset_y: f32,
}

fn zero<T: Default + PartialEq>(v: &T) -> bool {
    *v == T::default()
}
fn unit_scale(v: &f32) -> bool {
    *v == 100.
}

impl Default for MaskSpace {
    fn default() -> Self {
        Self::from(&Settings::default())
    }
}

impl From<&Settings> for MaskSpace {
    fn from(s: &Settings) -> Self {
        Self {
            quarter_turns: s.quarter_turns,
            flip_h: s.flip_h,
            flip_v: s.flip_v,
            angle: s.angle,
            perspective_h: s.perspective_h,
            perspective_v: s.perspective_v,
            scale: s.scale,
            distortion: s.distortion,
            aspect: s.aspect,
            aspect_vertical: s.aspect_vertical,
            offset_x: s.offset_x,
            offset_y: s.offset_y,
        }
    }
}

impl MaskSpace {
    pub(crate) fn orient(self, point: [f32; 2]) -> [f32; 2] {
        self.flip(turn(point, self.quarter_turns))
    }
    pub(crate) fn unorient(self, point: [f32; 2]) -> [f32; 2] {
        turn(self.flip(point), 4 - self.quarter_turns)
    }
    fn flip(self, [x, y]: [f32; 2]) -> [f32; 2] {
        [
            if self.flip_h { 1. - x } else { x },
            if self.flip_v { 1. - y } else { y },
        ]
    }
    /// Express the warp in original axes so crop-tool rotations need no inverse warp or CPU fallback.
    pub(crate) fn original_axes(mut self) -> Self {
        if self.flip_h {
            self.offset_x = -self.offset_x;
            self.perspective_h = -self.perspective_h;
        }
        if self.flip_v {
            self.offset_y = -self.offset_y;
            self.perspective_v = -self.perspective_v;
        }
        if self.flip_h != self.flip_v {
            self.angle = -self.angle;
        }
        for _ in 0..self.quarter_turns {
            (self.offset_x, self.offset_y) = (self.offset_y, -self.offset_x);
            (self.perspective_h, self.perspective_v) = (self.perspective_v, -self.perspective_h);
            self.aspect_vertical = !self.aspect_vertical;
        }
        self.aspect_vertical &= self.aspect != 0.;
        self.flip_h = false;
        self.flip_v = false;
        self.quarter_turns = 0;
        self
    }
    pub(crate) fn valid(self) -> bool {
        self.quarter_turns < 4
            && (-45.0..=45.).contains(&self.angle)
            && (50.0..=200.).contains(&self.scale)
            && [
                self.perspective_h,
                self.perspective_v,
                self.distortion,
                self.aspect,
                self.offset_x,
                self.offset_y,
            ]
            .iter()
            .all(|v| (-100.0..=100.).contains(v))
    }
}

fn turn([x, y]: [f32; 2], turns: u8) -> [f32; 2] {
    match turns % 4 {
        1 => [1. - y, x],
        2 => [1. - x, 1. - y],
        3 => [y, 1. - x],
        _ => [x, y],
    }
}

pub(crate) struct CanvasMap {
    space: MaskSpace,
    pub aspect: f32,
    sine: f32,
    cosine: f32,
    zoom: f32,
    stretch: [f32; 2],
}
impl CanvasMap {
    pub fn new(space: MaskSpace, width: f32, height: f32) -> Self {
        let (sine, cosine) = (-space.angle.to_radians()).sin_cos();
        let pixel_aspect = (width - 1.).max(1.) / (height - 1.).max(1.);
        let cover = if space.angle == 0. {
            1.
        } else {
            (cosine.abs() + sine.abs() * pixel_aspect.max(1. / pixel_aspect)) * 1.000001
        };
        Self {
            space,
            aspect: width / height,
            sine,
            cosine,
            zoom: space.scale / 100. * cover,
            stretch: if space.aspect_vertical {
                [1., 2f32.powf(space.aspect / 100.)]
            } else {
                [2f32.powf(space.aspect / 100.), 1.]
            },
        }
    }
    pub fn unwarp(&self, [x, y]: [f32; 2]) -> [f32; 2] {
        let s = self.space;
        let nx = (2. * x - 1. - s.offset_x / 100.) / self.stretch[0];
        let ny = (2. * y - 1. - s.offset_y / 100.) / self.stretch[1];
        let k = (1. + s.distortion / 200. * (nx * nx + ny * ny))
            / self.zoom
            / (1. + s.perspective_h / 250. * nx + s.perspective_v / 250. * ny);
        [
            0.5 + (self.cosine * nx - self.sine * ny / self.aspect) * k * 0.5,
            0.5 + (self.sine * nx * self.aspect + self.cosine * ny) * k * 0.5,
        ]
    }
    pub fn source(&self, point: [f32; 2]) -> [f32; 2] {
        self.space.unorient(self.unwarp(point))
    }
    pub fn sample(&self, source: [f32; 2], mut weight: impl FnMut([f32; 2]) -> f32) -> f32 {
        let [x, y] = self.space.orient(source).map(|n| 2. * n - 1.);
        let u = (self.cosine * x + self.sine * y / self.aspect) * self.zoom;
        let v = (-self.sine * x * self.aspect + self.cosine * y) * self.zoom;
        let s = self.space;
        let a = s.distortion / 200. * (u * u + v * v);
        let b = 1. - s.perspective_h / 250. * u - s.perspective_v / 250. * v;
        let point = |k: f32| {
            [
                0.5 * (1. + s.offset_x / 100. + u * k * self.stretch[0]),
                0.5 * (1. + s.offset_y / 100. + v * k * self.stretch[1]),
            ]
        };
        if a == 0. {
            return weight(point(1. / b));
        }
        // Solve a*k^3 + b*k = 1. Strong barrel distortion can show the same source
        // pixel more than once; retain coverage painted on any visible copy.
        let p = f64::from(b) / (3. * f64::from(a));
        let q = 0.5 / f64::from(a);
        let disc = q * q + p * p * p;
        if disc > 0. {
            let root = (q + disc.sqrt().copysign(q)).cbrt();
            return weight(point((root - p / root) as f32));
        }
        let r = (-p).sqrt();
        let theta = (q / (r * r * r)).clamp(-1., 1.).acos() / 3.;
        let first = 2. * r * theta.cos();
        let side = 3f64.sqrt() * r * theta.sin();
        let roots = [first, -0.5 * first + side, -0.5 * first - side];
        let mut coverage: Option<f32> = None;
        for k in roots {
            let pos = point(k as f32);
            if pos.iter().all(|n| (0.0..=1.).contains(n)) {
                coverage = Some(coverage.unwrap_or(0.).max(weight(pos)));
            }
        }
        coverage.unwrap_or_else(|| {
            let central = roots
                .into_iter()
                .filter(|k| *k >= 0.)
                .reduce(f64::min)
                .unwrap_or(first);
            weight(point(central as f32))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn selection_on_outer_branch_of_barrel_distortion_returns_to_the_source() {
        let drawing = CanvasMap::new(
            MaskSpace {
                distortion: -100.,
                ..Default::default()
            },
            500.,
            500.,
        );
        let origin = [0.92, 0.86];
        let hit = drawing.sample(drawing.source(origin), |[x, y]| {
            if (x - origin[0]).abs() < 0.001 && (y - origin[1]).abs() < 0.001 {
                1.
            } else {
                0.
            }
        });
        assert_eq!(hit, 1.);
    }
}
