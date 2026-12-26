use super::{
    lens::{self, Optics, Profile},
    sensor::Sensor,
    tone::{self, Tone},
};
use crate::{
    BaseInfo, Settings, WorkingImage,
    camera_profile::{self, InputProfile},
    color::luma,
    raw_color::{self, RawTransform},
};
use anyhow::{Result, ensure};
use image::{DynamicImage, Rgba32FImage};
use openroom_media::develop_input::{RawColor, decode_sensor};
use rayon::prelude::*;
use std::{borrow::Cow, path::Path};

type Rect = [u32; 4];
type Size = (u32, u32);

pub(super) struct Session {
    sensor: Sensor,
    // Camera matching and whole-frame histograms use the same neutral samples.
    overview: Rgba32FImage,
    info: BaseInfo,
    camera: InputProfile,
    lenses: Vec<Profile>,
    tone: Option<Tone>,
    auto_ca: Option<[f32; 2]>,
    // Keep the active view and the smaller drag preview independent.
    previews: [Option<Preview>; 2],
}

#[derive(PartialEq)]
struct Projection {
    source: Rect,
    partial_draft: Option<(Rect, u32)>,
    canvas: Size,
    padded: Rect,
    output: Rect,
    optics: Optics,
}

struct Preview {
    geometry: Projection,
    sensor: Rgba32FImage,
    settings: Settings,
    linear: Rgba32FImage,
}

fn fit((w, h): Size, bound: u32) -> Size {
    if bound == 0 || w.max(h) <= bound {
        return (w, h);
    }
    // Preserve the catalog preview grid. The previous renderer rounded up the
    // dimensions of the subsampled mosaic before fitting the longest edge.
    let step = w.max(h) / bound;
    let (w, h) = (w.div_ceil(step), h.div_ceil(step));
    let ratio = bound as f64 / w.max(h) as f64;
    let side = |n: u32| (n as f64 * ratio).round().max(1.) as u32;
    (side(w), side(h))
}

#[test]
fn fit_preserves_preview_grid_in_both_orientations() {
    assert_eq!(fit((4912, 3268), 1600), (1600, 1065));
    assert_eq!(fit((3268, 4912), 1600), (1065, 1600));
    assert_eq!(fit((4912, 3268), 0), (4912, 3268));
    assert_eq!(fit((120, 96), 384), (120, 96));
}

impl Session {
    pub fn open(path: &Path) -> Result<Self> {
        let decode = || {
            let _time = crate::timing::start("sensor-decode");
            decode_sensor(path)
        };
        #[cfg(all(target_os = "macos", feature = "metal"))]
        let decode = || rayon::join(decode, crate::color::gpu::prepare_metal).0;
        let (input, jpeg) = rayon::join(decode, || {
            let _time = crate::timing::start("camera-preview");
            std::panic::catch_unwind(|| openroom_media::embedded_raw_preview(path))
                .ok()?
                .ok()
                .map(DynamicImage::into_rgb8)
        });
        let input = input?;
        // Auto CA measures RGB edges after interpolation. This also works for
        // 2x2 RGBE sensors that use the decoder's four-channel conversion.
        let auto_ca_supported = matches!(
            &input.raw.photometric,
            rawler::rawimage::RawPhotometricInterpretation::Cfa(pattern)
                if pattern.cfa.width == 2 && pattern.cfa.height == 2
        );
        let lenses = lens::candidates(&input);
        let mut raw = input.color.clone().unwrap_or_else(|| RawColor {
            camera: format!("{} {}", input.raw.clean_make, input.raw.clean_model),
            neutral: [1.; 3],
            // Four-channel sensors are already converted to linear sRGB by the decoder.
            xyz_to_camera: [
                [3.2404542, -1.5371385, -0.4985314],
                [-0.969266, 1.8760108, 0.041556],
                [0.0556434, -0.2040259, 1.0572252],
            ],
            calibration: [[[1., 0., 0.], [0., 1., 0.], [0., 0., 1.]]; 2],
            calibration_signature: String::new(),
            analog_balance: [1.; 3],
            baseline_exposure: 0.,
            as_shot: [0.; 2],
            profile_signature: String::new(),
        });
        raw.validate()?;
        let auto_wb = input.color.is_some()
            && input.raw.wb_coeffs[..3]
                .iter()
                .any(|v| !v.is_finite() || *v <= 0.);
        // Never label old pixels with a profile installed during the read.
        // Retry just the calibration, keeping the decoded sensor.
        let load = || {
            let revision = camera_profile::signature(&raw.camera);
            let profile = input.color.as_ref().map_or(InputProfile::Matrix, |c| {
                camera_profile::installed(&c.camera)
            });
            let calibration = (input.format != rawler::decoders::FormatHint::DNG
                && input.color.is_some())
            .then(|| camera_profile::calibration(&raw.camera))
            .flatten();
            (revision == camera_profile::signature(&raw.camera)).then_some((
                revision,
                profile,
                calibration,
            ))
        };
        let (revision, camera, calibration) = load()
            .or_else(load)
            .ok_or_else(|| anyhow::anyhow!("Camera calibration changed while opening RAW"))?;
        raw.profile_signature = revision;
        let mut area = None;
        if let Some(calibration) = calibration {
            area = calibration.area(input.raw.width, input.raw.height);
            if let Some(matrix) = calibration.matrix()
                && matches!(camera, InputProfile::Matrix)
            {
                let mut candidate = raw.clone();
                candidate.xyz_to_camera = matrix;
                if candidate.validate().is_ok() {
                    raw = candidate;
                }
            }
        }
        let mut sensor = Sensor::new(input, area)?;
        let (w, h) = sensor.size();
        let overview_size = fit((w, h), 384);
        let mut overview = sensor.project([0, 0, w, h], overview_size)?;
        if auto_wb {
            raw.neutral = estimate_neutral(&overview);
            if sensor.set_neutral(raw.neutral) {
                overview = sensor.project([0, 0, w, h], overview_size)?;
            }
        }
        let mut color_note = raw_color::describe_with(&mut raw, &camera);
        raw.as_shot[0] = raw.as_shot[0].clamp(2000., 60000.);
        raw.as_shot[1] = raw.as_shot[1].clamp(-150., 150.);
        let mut tone = None;
        let mut saturation = 1.;
        if let Some(jpeg) = jpeg {
            let mut reference = overview.clone();
            let _time = crate::timing::start("camera-tone");
            convert(
                &mut reference,
                &raw,
                &camera,
                &Settings::default(),
                (384, 384),
            )?;
            tone = Tone::estimate(&reference, &jpeg);
            if tone.is_some() {
                color_note = format!("{} / 撮影時JPEGに階調を合わせたRAW", raw.camera);
            }
            tone::apply(&mut reference, 0., tone.as_ref());
            saturation = crate::camera_saturation::estimate(&reference, &jpeg);
        }
        let info = BaseInfo {
            grain_seed: crate::film::source_seed(path)?,
            auto_ca_supported: Some(auto_ca_supported),
            lens_profiles: Vec::new(),
            camera_saturation: Some(saturation),
            native_source: Some(path.to_owned()),
            raw: Some(raw),
            raster_wb_temperature: None,
            source_width: w,
            source_height: h,
            width: w,
            height: h,
            source_kind: "raw-fast-linear".into(),
            color_note,
        };
        Ok(Self {
            sensor,
            overview,
            info,
            camera,
            lenses,
            tone,
            auto_ca: None,
            previews: [None, None],
        })
    }

    pub fn source_size(&self) -> Size {
        self.sensor.size()
    }

    pub fn profile_is_current(&self) -> bool {
        crate::raw_profile_is_current(&self.info)
    }

    fn optics(&mut self, s: &Settings) -> Optics {
        let (w, h) = self.sensor.size();
        Optics::select(&self.lenses, s, || {
            if self.info.auto_ca_supported != Some(true) {
                return [0.; 2];
            }
            *self.auto_ca.get_or_insert_with(|| {
                self.sensor
                    .project([0, 0, w, h], fit((w, h), 1024))
                    .map_or([0.; 2], |frame| lens::estimate_ca(&frame))
            })
        })
    }

    pub(super) fn draft_step(&mut self, s: &Settings, rect: Rect) -> u32 {
        let spatial = s.needs_native_detail() || self.optics(s).active();
        draft_step(self.sensor.size(), rect, spatial)
    }

    pub fn render(
        &mut self,
        s: &Settings,
        bound: u32,
        region: Option<Rect>,
        gain: Option<f32>,
    ) -> Result<(WorkingImage, bool)> {
        self.render_padded(s, bound, region, gain, None)
    }

    pub(super) fn render_padded(
        &mut self,
        s: &Settings,
        bound: u32,
        region: Option<Rect>,
        gain: Option<f32>,
        draft: Option<Rect>,
    ) -> Result<(WorkingImage, bool)> {
        let (w, h) = self.sensor.size();
        let all = [0, 0, w, h];
        ensure!(
            bound <= 4096 && (region.is_none() || matches!(bound, 0 | 384)),
            "Invalid RAW preview size"
        );
        ensure!(
            gain.is_none_or(|v| v.is_finite() && (0.75..=1.8).contains(&v)),
            "Invalid camera saturation"
        );
        if let Some(rect) = region {
            super::validate_region(rect, all)?;
        }
        let geometry = Projection::new((w, h), s, bound, region, self.optics(s), draft)?;
        let [_, _, width, height] = geometry.output;
        let draft = bound == 384;
        let cache = &mut self.previews[usize::from(draft)];
        let mut settings = super::projection_key(s, true);
        settings.exposure = 0.;
        let pixels = if let Some(hit) = cache
            .as_ref()
            .filter(|p| p.geometry == geometry && p.settings == settings)
        {
            tone::expose(&hit.linear, s.exposure, self.tone.as_ref())
        } else {
            // Keep at most one display buffer and one draft. Never retain full exports.
            let area = u64::from(geometry.padded[2]) * u64::from(geometry.padded[3]);
            let cacheable = (bound > 0 || region.is_some())
                && area <= if draft { 1_800_000 } else { 2_800_000 };
            let sensor = match cache.take().filter(|p| p.geometry == geometry) {
                Some(hit) => hit.sensor,
                None => geometry.sample(&self.sensor, &self.overview)?,
            };
            let (mut linear, retained) = if cacheable {
                let pixels = crate::crop_pixels(&sensor, [0, 0, sensor.width(), sensor.height()]);
                (pixels, Some(sensor))
            } else {
                (sensor, None)
            };
            convert(
                &mut linear,
                self.info.raw.as_ref().unwrap(),
                &self.camera,
                &settings,
                geometry.canvas,
            )?;
            linear = geometry.detail(linear, &settings, (w, h))?;
            if let Some(sensor) = retained {
                let pixels = tone::expose(&linear, s.exposure, self.tone.as_ref());
                *cache = Some(Preview {
                    geometry,
                    sensor,
                    settings,
                    linear,
                });
                pixels
            } else {
                tone::apply(&mut linear, s.exposure, self.tone.as_ref());
                linear
            }
        };
        let info = BaseInfo {
            width,
            height,
            lens_profiles: self
                .lenses
                .iter()
                .filter(|p| p.visible(s))
                .map(|p| (p.name.to_owned(), p.flags))
                .collect(),
            camera_saturation: gain.or(self.info.camera_saturation),
            ..self.info.clone()
        };
        Ok((WorkingImage { pixels, info }, self.tone.is_some()))
    }
}

fn draft_step((w, h): Size, [_, _, rw, rh]: Rect, spatial: bool) -> u32 {
    let skip = rw.max(rh).div_ceil(384);
    if spatial {
        skip.max(w.max(h).div_ceil(1600))
    } else {
        skip
    }
}

impl Projection {
    fn new(
        (w, h): Size,
        s: &Settings,
        bound: u32,
        region: Option<Rect>,
        optics: Optics,
        draft: Option<Rect>,
    ) -> Result<Self> {
        let all = [0, 0, w, h];
        let spatial = optics.active() || s.needs_native_detail();
        let mut partial_draft = None;
        let (canvas, output, source) = match region {
            Some(rect @ [x, y, rw, rh]) if bound == 384 => {
                // Padding must never change the sampling grid at a 384-pixel boundary.
                let n = draft_step((w, h), draft.unwrap_or(rect), spatial);
                let (ow, oh) = (rw.div_ceil(n), rh.div_ceil(n));
                if spatial {
                    ((w.div_ceil(n), h.div_ceil(n)), [x / n, y / n, ow, oh], all)
                } else {
                    if !rw.is_multiple_of(n) || !rh.is_multiple_of(n) {
                        partial_draft = draft.map(|center| (center, n));
                    }
                    ((ow, oh), [0, 0, ow, oh], [x, y, rw, rh])
                }
            }
            Some(rect) => ((w, h), rect, all),
            None => {
                let size = fit((w, h), bound);
                (size, [0, 0, size.0, size.1], all)
            }
        };
        let canvas_rect = [0, 0, canvas.0, canvas.1];
        let tile = region.is_some() && bound == 0;
        let padded = if tile {
            super::padded_region(output, all, margin(s), 1)?
        } else {
            canvas_rect
        };
        Ok(Self {
            source,
            partial_draft,
            canvas,
            padded,
            output,
            optics,
        })
    }

    // Work backwards from the padded output only on a cache miss. In
    // particular, exposure and WB edits never rescan the lens footprint.
    fn sample(&self, sensor: &Sensor, overview: &Rgba32FImage) -> Result<Rgba32FImage> {
        let (w, h) = sensor.size();
        let canvas = [0, 0, self.canvas.0, self.canvas.1];
        let map = self.optics.map(self.canvas);
        let (source, size, window) = if self.padded != canvas {
            let bounds = map.bounds(self.padded);
            (bounds, (bounds[2], bounds[3]), bounds)
        } else {
            (self.source, self.canvas, canvas)
        };
        let mut frame = if source == [0, 0, w, h] && size == overview.dimensions() {
            overview.clone()
        } else {
            sensor.project(source, size)?
        };
        // The local sampler fits an odd extent to its rounded output size.
        // Preserve those exact sample centers when the halo changes that ratio.
        if let Some((center @ [x, y, width, height], n)) = self.partial_draft {
            use image::GenericImage;
            let visible = sensor.project(center, (width.div_ceil(n), height.div_ceil(n)))?;
            frame.copy_from(&visible, (x - source[0]) / n, (y - source[1]) / n)?;
        }
        if !self.optics.active() {
            return Ok(frame);
        }
        let _time = crate::timing::start("optics");
        Ok(map.apply(&frame, window, self.padded))
    }

    fn detail(&self, frame: Rgba32FImage, s: &Settings, (w, h): Size) -> Result<Rgba32FImage> {
        let scale = self.canvas.0.max(self.canvas.1) as f32 / w.max(h) as f32;
        let linear = detail(frame, s, scale)?;
        if self.output == self.padded {
            return Ok(linear);
        }
        let [x, y, width, height] = self.output;
        Ok(crate::crop_pixels(
            &linear,
            [x - self.padded[0], y - self.padded[1], width, height],
        ))
    }
}

// With no recorded WB, estimate the illuminant from bright unsaturated
// patches. Sum in a fixed order so selection and export always agree.
fn estimate_neutral(frame: &Rgba32FImage) -> [f32; 3] {
    let mut squares = [0f64; 3];
    for p in frame.pixels() {
        let [r, g, b, _] = p.0;
        if r.min(g).min(b) > 0.005 && r.max(g).max(b) < 0.95 {
            for (s, v) in squares.iter_mut().zip([r, g, b]) {
                *s += f64::from(v * v);
            }
        }
    }
    if squares[1] < 1e-6 {
        return [1.; 3];
    }
    squares.map(|v| (v / squares[1]).sqrt().clamp(0.125, 8.) as f32)
}

fn convert(
    frame: &mut Rgba32FImage,
    raw: &RawColor,
    profile: &InputProfile,
    s: &Settings,
    _canvas: Size,
) -> Result<()> {
    let _time = crate::timing::start("camera-color");
    let transform = RawTransform::for_sensor(raw, s, profile.dcp());
    if let InputProfile::Icc(icc) = profile {
        return frame.as_mut().par_chunks_mut(16384).try_for_each_init(
            || (vec![0.; 16384], vec![0.; 16384]),
            |(scratch, result), block| -> Result<()> {
                let tmp = &mut scratch[..block.len()];
                for (p, v) in block
                    .as_chunks_mut::<4>()
                    .0
                    .iter_mut()
                    .zip(tmp.as_chunks_mut::<4>().0)
                {
                    let rgb = raw_color::recover_sensor(*p, raw.neutral);
                    let balanced: [f32; 3] = std::array::from_fn(|i| rgb[i] * transform.balance[i]);
                    // Keep values inside a LUT profile's domain and restore scene headroom afterwards.
                    let gain = balanced.into_iter().fold(1., f32::max);
                    *v = [
                        balanced[0] / gain,
                        balanced[1] / gain,
                        balanced[2] / gain,
                        1.,
                    ];
                    p[3] = gain;
                }
                let result = &mut result[..block.len()];
                icc.transform(tmp, result)?;
                for (p, rgb) in block
                    .as_chunks_mut::<4>()
                    .0
                    .iter_mut()
                    .zip(result.as_chunks::<4>().0)
                {
                    let gain = p[3];
                    *p = [rgb[0] * gain, rgb[1] * gain, rgb[2] * gain, 1.];
                }
                Ok(())
            },
        );
    }
    // Choose the backend from the full canvas, so small tiles and full renders agree.
    #[cfg(any(
        all(target_os = "macos", feature = "metal"),
        all(target_os = "windows", feature = "direct3d"),
        all(target_os = "linux", feature = "vulkan")
    ))]
    if u64::from(_canvas.0) * u64::from(_canvas.1) >= 512 * 512
        && crate::color::gpu::apply_camera(frame, &transform, raw.neutral)
    {
        return Ok(());
    }
    let matrix = transform.sensor_matrix();
    frame.as_mut().par_chunks_mut(4096).for_each(|block| {
        for pixel in block.as_chunks_mut::<4>().0 {
            let rgb = raw_color::recover_sensor(*pixel, raw.neutral);
            let out = match matrix {
                Some(m) => raw_color::mul(m, rgb),
                None => transform.sensor_pixel(rgb),
            };
            *pixel = [out[0], out[1], out[2], 1.];
        }
    });
    Ok(())
}

fn margin(s: &Settings) -> u32 {
    u32::from(s.defringe) * crate::blur_halo(s.defringe_radius)
        + u32::from(s.sharpen > 0.) * crate::blur_halo(s.sharpen_radius)
        + u32::from(s.noise_luma > 0. || s.noise_color > 0.) * crate::blur_halo(1.2)
}

fn detail(mut pixels: Rgba32FImage, s: &Settings, scale: f32) -> Result<Rgba32FImage> {
    if s.defringe {
        let mut image = DynamicImage::ImageRgba32F(pixels);
        let blurred = crate::blur(&image, (s.defringe_radius * scale).max(0.6), &|| false)?;
        let threshold = s.defringe_threshold / 255.;
        image
            .as_mut_rgba32f()
            .unwrap()
            .as_mut()
            .par_chunks_mut(4)
            .zip(blurred.as_raw().par_chunks(4))
            .for_each(|(p, b)| {
                let y = luma([p[0], p[1], p[2]]);
                let dy = y - luma([b[0], b[1], b[2]]);
                let edge = (p[0] - b[0] - dy).abs().max((p[2] - b[2] - dy).abs());
                let strength = ((edge - threshold) * 12.).clamp(0., 1.);
                for c in 0..3 {
                    p[c] += strength * (b[c] + dy - p[c]);
                }
            });
        pixels = image.into_rgba32f();
    }
    crate::detail(pixels, s, scale, &|| false)
}

pub(super) fn raster(
    mut pixels: Cow<'_, Rgba32FImage>,
    s: &Settings,
    scale: f32,
) -> Result<Rgba32FImage> {
    let settings = super::projection_key(s, false);
    let optics = Optics::select(&[], &settings, || [0.; 2]);
    if optics.active() {
        let (w, h) = pixels.dimensions();
        let all = [0, 0, w, h];
        pixels = Cow::Owned(optics.map((w, h)).apply(&pixels, all, all));
    }
    detail(pixels.into_owned(), &settings, scale)
}
