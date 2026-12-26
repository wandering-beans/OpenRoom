//! Keep the mosaic in decoder precision. Only the selected area becomes RGBA.
use anyhow::{Result, ensure};
use image::{DynamicImage, Rgb32FImage, Rgba32FImage, metadata::Orientation};
use openroom_media::develop_input::SensorInput;
use rawler::{
    RawImage, RawImageData,
    decoders::FormatHint,
    imgop::{Dim2, Point, Rect},
    rawimage::RawPhotometricInterpretation,
};
use rayon::prelude::*;

#[cfg(all(target_os = "macos", feature = "metal"))]
mod metal;

pub(super) enum Sensor {
    Mosaic(Box<Mosaic>),
    Linear(Rgb32FImage),
}

#[derive(Clone, Copy, Default)]
struct Site {
    channel: usize,
    black: f32,
    scale: f32,
}

pub(super) struct Mosaic {
    samples: RawImageData,
    stride: usize,
    area: [usize; 4],
    active: [usize; 4],
    orientation: Orientation,
    sites: [[Site; 6]; 6],
    neutral: [f32; 3],
    period: usize,
}

// Sensor coordinates are also catalog coordinates. Some bodies record only the
// smaller in-camera JPEG crop. Keep the measured active area for those native
// readouts. DNG crops and other resolutions must always use their own metadata.
fn calibrated_area(raw: &RawImage, format: FormatHint) -> Option<[usize; 4]> {
    use rawler::decoders::FormatHint::*;
    let model = raw.clean_model.as_str();
    Some(match (format, model, raw.width, raw.height) {
        (CRW, "EOS D30", 2224, 1456) => [48, 6, 2176, 1448],
        (CR3, "EOS M50", 6288, 4056) => [264, 36, 6024, 4020],
        (RAF, "X-T2", 6048, 4038) => [0, 5, 6032, 4026],
        (RAF, "GFX 100 II", 11808, 8754) => [0, 10, 11662, 8734],
        (TFR, "H4D-H3D", 7262, 5456) => [8, 4, 7247, 5444],
        (TFR, "H4D-40", 7410, 5586) => [42, 4, 7327, 5502],
        (TFR, "X1D" | "X1D II 50C", 8384, 6304) => [48, 96, 8278, 6208],
        (RW2, "D-LUX 5", 4088, 2250) => [0, 0, 3984, 2250],
        (RW2, "DMC-FZ28", 3724, 2074) => [0, 0, 3664, 2074],
        (RW2, "DC-S5M2", 6008, 4008) => [0, 0, 6008, 4008],
        (PEF, "K10D", 3936, 2624) => [0, 0, 3896, 2616],
        (IIQ, "P65+", 4544, 3416) => [36, 6, 4490, 3364],
        (SRW, "NX500", 6496, 4336) => [0, 0, 6496, 4336],
        (ARW, "DSC-F828", 3360, 2460) => [6, 0, 3287, 2460],
        (ARW, "NEX-6", 4928, 3276) => [0, 0, 4920, 3276],
        (ARW, "ILCE-7M3", 6048, 4024) => [0, 0, 6024, 4024],
        (ARW, "ILCE-7M4", 7040, 4688) => [0, 0, 7028, 4688],
        (ARW, "ILCE-7RM3", 8000, 5320) => [0, 0, 7968, 5320],
        _ => return None,
    })
}

/// Active samples and the editor's visible crop, both in unrotated sensor coordinates.
pub fn denoise_areas(raw: &RawImage, format: FormatHint) -> Result<(Rect, Rect)> {
    let RawPhotometricInterpretation::Cfa(config) = &raw.photometric else {
        anyhow::bail!("Expected a RAW mosaic");
    };
    ensure!(
        matches!(config.cfa.width, 2 | 6) && config.cfa.width == config.cfa.height,
        "Invalid sensor pattern"
    );
    mosaic_areas(raw, format, config.cfa.width, || {
        let camera = format!("{} {}", raw.clean_make, raw.clean_model);
        crate::camera_profile::calibration(&camera)?.area(raw.width, raw.height)
    })
}

fn mosaic_areas(
    raw: &RawImage,
    format: FormatHint,
    period: usize,
    profile_area: impl FnOnce() -> Option<[usize; 4]>,
) -> Result<(Rect, Rect)> {
    let calibration = if format == FormatHint::DNG {
        None
    } else {
        calibrated_area(raw, format).or_else(profile_area)
    };
    let active = calibration
        .map(|[x, y, w, h]| Rect::new(Point::new(x, y), Dim2::new(w, h)))
        .or(raw.active_area)
        .unwrap_or(Rect::new(Point::zero(), raw.dim()));
    ensure!(
        active.width() <= raw.width
            && active.height() <= raw.height
            && active.x() <= raw.width - active.width()
            && active.y() <= raw.height - active.height(),
        "Invalid sensor active area"
    );
    // The decoder already translated DNG DefaultCropOrigin from ActiveArea to sensor coordinates.
    let crop = raw.crop_area.filter(|_| {
        format == FormatHint::DNG || (calibration.is_none() && raw.active_area.is_none())
    });
    let Rect {
        p: Point { x, y },
        d: Dim2 { w, h },
    } = crop.unwrap_or(active);
    ensure!(
        w >= period
            && h >= period
            && w <= active.width()
            && h <= active.height()
            && x >= active.x()
            && y >= active.y()
            && x - active.x() <= active.width() - w
            && y - active.y() <= active.height() - h,
        "Invalid sensor crop"
    );
    // Leave the optical border available for interpolation, including at the outermost tile.
    let margin = if crop.is_some() {
        0
    } else if period == 2 {
        4
    } else {
        7
    };
    let margin = margin.min((w.min(h) - period) / 2);
    let visible = Rect::new(
        Point::new(x + margin, y + margin),
        Dim2::new(w - 2 * margin, h - 2 * margin),
    );
    Ok((active, visible))
}

#[test]
fn denoise_areas_use_native_margins_only_for_the_original_format() {
    use rawler::{
        CFA,
        decoders::Camera,
        rawimage::{CFAConfig, WhiteLevel},
    };

    let camera = Camera {
        clean_model: "EOS M50".into(),
        active_area: Some([264, 36, 2, 2]),
        crop_area: Some([276, 48, 12, 8]),
        cfa: CFA::new("RGGB"),
        ..Default::default()
    };
    let cfa = CFAConfig::new_from_camera(&camera);
    let mut raw = RawImage::new_with_data(
        camera,
        RawImageData::Integer(Vec::new()),
        6288,
        4056,
        1,
        [1.; 4],
        RawPhotometricInterpretation::Cfa(cfa),
        None,
        Some(WhiteLevel::new([16383])),
        true,
    );
    let (active, visible) = denoise_areas(&raw, FormatHint::CR3).unwrap();
    assert_eq!(active.as_ltrb(), [264, 36, 6288, 4056]);
    assert_eq!(visible.as_ltrb(), [268, 40, 6284, 4052]);

    let (active, visible) = denoise_areas(&raw, FormatHint::DNG).unwrap();
    assert_eq!(Some(active), raw.active_area);
    assert_eq!(Some(visible), raw.crop_area);
    raw.crop_area.as_mut().unwrap().p.x = 300;
    assert!(denoise_areas(&raw, FormatHint::DNG).is_err());
}

impl Sensor {
    pub fn new(mut input: SensorInput, area: Option<[usize; 4]>) -> Result<Self> {
        let raw = &mut input.raw;
        // Normalize uncommon repeat sizes once instead of expanding the 6×6
        // calibration grid. This keeps the same mosaic crop and tile handling.
        let fits = |n: usize| matches!(n, 1 | 2 | 3 | 6);
        if raw.cpp == 1
            && matches!(raw.photometric, RawPhotometricInterpretation::Cfa(_))
            && (!fits(raw.blacklevel.width) || !fits(raw.blacklevel.height))
        {
            raw.apply_scaling()?;
        }
        let (RawPhotometricInterpretation::Cfa(cfa), Some(color)) =
            (&raw.photometric, &input.color)
        else {
            return Self::linear(input);
        };
        let pattern = &cfa.cfa;
        let period = pattern.width;
        if raw.fuji_rotation_width.is_some()
            || raw.cpp != 1
            || !pattern.is_rgb()
            || !matches!(period, 2 | 6)
            || period != pattern.height
        {
            return Self::linear(input);
        }
        let levels = &raw.blacklevel;
        let black = levels.as_vec();
        let white = raw.whitelevel.as_vec();
        ensure!(
            !white.is_empty() && black.len() == levels.width * levels.height,
            "Invalid sensor levels"
        );
        let mut sites = [[Site::default(); 6]; 6];
        for (y, row) in sites.iter_mut().enumerate() {
            for (x, site) in row.iter_mut().enumerate() {
                let channel = pattern.color_at(y, x);
                let b = black[(y % levels.height) * levels.width + x % levels.width];
                let w = white.get(channel).copied().unwrap_or(white[0]);
                ensure!(
                    channel < 3 && b.is_finite() && w > b,
                    "Invalid sensor calibration"
                );
                *site = Site {
                    channel,
                    black: b,
                    scale: (w - b).recip(),
                };
            }
        }
        let (active, visible) = mosaic_areas(raw, input.format, period, || area)?;
        let stride = raw.width;
        let neutral = color.neutral.map(|v| v.clamp(0.125, 8.));
        let samples = input.raw.data;
        #[cfg(all(target_os = "macos", feature = "metal"))]
        let samples = metal::align(samples);
        Ok(Self::Mosaic(Box::new(Mosaic {
            stride,
            area: [visible.x(), visible.y(), visible.width(), visible.height()],
            active: active.as_ltrb(),
            orientation: input.orientation,
            samples,
            sites,
            neutral,
            period,
        })))
    }

    fn linear(mut input: SensorInput) -> Result<Self> {
        if let Some([x, y, w, h]) = calibrated_area(&input.raw, input.format) {
            input.raw.active_area = None;
            input.raw.crop_area = Some(Rect {
                p: Point { x: x + 4, y: y + 4 },
                d: Dim2 { w: w - 8, h: h - 8 },
            });
        }
        let pixels = input.develop()?.image.into_rgb32f();
        ensure!(!pixels.is_empty(), "Empty RAW");
        Ok(Self::Linear(pixels))
    }

    pub fn set_neutral(&mut self, neutral: [f32; 3]) -> bool {
        if let Self::Mosaic(grid) = self
            && grid.neutral != neutral
        {
            grid.neutral = neutral;
            return true;
        }
        false
    }

    pub fn size(&self) -> (u32, u32) {
        match self {
            Self::Linear(image) => image.dimensions(),
            Self::Mosaic(m) => {
                let [_, _, w, h] = m.area;
                if m.orientation.to_exif() >= 5 {
                    (h as u32, w as u32)
                } else {
                    (w as u32, h as u32)
                }
            }
        }
    }

    pub fn project(&self, rect: [u32; 4], size: (u32, u32)) -> Result<Rgba32FImage> {
        let (w, h) = self.size();
        super::validate_region(rect, [0, 0, w, h])?;
        ensure!(
            size.0 > 0 && size.1 > 0 && size.0 <= rect[2] && size.1 <= rect[3],
            "Invalid RAW projection"
        );
        let image = match self {
            Self::Linear(image) => return linear_projection(image, rect, size),
            Self::Mosaic(m) => m.project(rect, size),
        };
        if image.dimensions() == size {
            return Ok(image);
        }
        let mut result = Rgba32FImage::new(size.0, size.1);
        let options = fast_image_resize::ResizeOptions::new().use_alpha(false);
        fast_image_resize::Resizer::new().resize(&image, &mut result, &options)?;
        Ok(result)
    }
}

// Keep linear DNG and four-channel camera conversions in RGB. Expand only the
// requested pixels to RGBA, after resizing, without a full-frame copy.
fn linear_projection(
    image: &Rgb32FImage,
    [x, y, w, h]: [u32; 4],
    size: (u32, u32),
) -> Result<Rgba32FImage> {
    let mut resized;
    let (src, x, y) = if size == (w, h) {
        (image, x, y)
    } else {
        resized = Rgb32FImage::new(size.0, size.1);
        let options =
            fast_image_resize::ResizeOptions::new().crop(x.into(), y.into(), w.into(), h.into());
        fast_image_resize::Resizer::new().resize(image, &mut resized, &options)?;
        (&resized, 0, 0)
    };
    let mut out = crate::frame_buffer(size.0, size.1);
    let source = src.as_raw().as_chunks::<3>().0;
    out.as_chunks_mut::<4>()
        .0
        .par_chunks_mut(size.0 as usize)
        .enumerate()
        .for_each(|(row, dst)| {
            let start = (y as usize + row) * src.width() as usize + x as usize;
            for (pixel, &[r, g, b]) in dst.iter_mut().zip(&source[start..]) {
                *pixel = [r, g, b, 1.];
            }
        });
    Ok(Rgba32FImage::from_raw(size.0, size.1, out).unwrap())
}

impl Mosaic {
    // Estimate color differences at a common sensitivity. Return sensor values
    // afterwards so a WB edit never requires interpolating the mosaic again.
    fn balanced_sites(&self) -> [[Site; 6]; 6] {
        self.sites.map(|row| {
            row.map(|s| Site {
                scale: s.scale / self.neutral[s.channel],
                ..s
            })
        })
    }

    fn project(&self, view: [u32; 4], (dw, dh): (u32, u32)) -> Rgba32FImage {
        let (swap, flip_x, flip_y) =
            rawler::decoders::Orientation::from_u16(self.orientation.to_exif().into()).to_flips();
        let [left, top, width, height] = self.area;
        let [x, y, w, h] = view.map(|v| v as usize);
        let (x, y, w, h, dw, dh) = if swap {
            (y, x, h, w, dh, dw)
        } else {
            (x, y, w, h, dw, dh)
        };
        let x = left + if flip_x { width - x - w } else { x };
        let y = top + if flip_y { height - y - h } else { y };
        let rect = [x, y, w, h];
        // A 2x2 X-Trans window can contain only green sites.
        let reduced =
            w >= dw as usize * 2 && h >= dh as usize * 2 && (self.period == 2 || w.min(h) >= 3);
        let (ow, oh) = if reduced {
            (dw, dh)
        } else {
            (w as u32, h as u32)
        };
        let mut image = Rgba32FImage::from_raw(ow, oh, crate::frame_buffer(ow, oh)).unwrap();
        #[cfg(all(target_os = "macos", feature = "metal"))]
        if let RawImageData::Integer(data) = &self.samples
            && metal::project(self, data, rect, &mut image)
        {
            // The GPU writes directly in display order, including transposed sensor tiles.
            return if swap {
                Rgba32FImage::from_raw(oh, ow, image.into_raw()).unwrap()
            } else {
                image
            };
        }
        match &self.samples {
            RawImageData::Integer(data) => self.fill(data, rect, &mut image),
            RawImageData::Float(data) => self.fill(data, rect, &mut image),
        }
        self.orient(image)
    }

    fn orient(&self, image: Rgba32FImage) -> Rgba32FImage {
        if self.orientation == Orientation::NoTransforms {
            return image;
        }
        let mut oriented = DynamicImage::ImageRgba32F(image);
        oriented.apply_orientation(self.orientation);
        oriented.into_rgba32f()
    }

    fn fill<T: Copy + Into<f32> + Sync>(
        &self,
        data: &[T],
        rect: [usize; 4],
        image: &mut Rgba32FImage,
    ) {
        if image.width() as usize == rect[2] {
            self.demosaic(data, rect, image);
        } else {
            self.reduce(data, rect, image);
        }
    }

    // Integrate the sensor once. Green variance in the spare lane measures how
    // much the different CFA positions can disagree within this footprint.
    fn reduce<T: Copy + Into<f32> + Sync>(
        &self,
        data: &[T],
        [x, y, w, h]: [usize; 4],
        image: &mut Rgba32FImage,
    ) {
        let dw = image.width() as usize;
        let dh = image.height() as usize;
        let radius = if self.period == 2 { 2. } else { 2.5 };
        let axis = |offset: usize, len: usize, out: usize| {
            let scale = len as f32 / out as f32;
            let extent = (scale * 0.85).max(radius);
            (0..out)
                .map(|i| {
                    let center = (i as f32 + 0.5) * scale - 0.5;
                    let first = (center - extent).ceil() as usize;
                    let last = ((center + extent) as usize + 1).min(len);
                    let weights: Vec<_> = (first..last)
                        .map(|j| (extent - (j as f32 - center).abs()).max(0.))
                        .collect();
                    (offset + first, weights)
                })
                .collect::<Vec<_>>()
        };
        let xs = axis(x, w, dw);
        let ys = axis(y, h, dh);
        // Group horizontal taps by channel in sensor order. Six phases cover
        // both CFA patterns and the per-site black levels, even on Bayer.
        let mut widths = [0; 6];
        for (sx, wx) in &xs {
            widths[sx % 6] = widths[sx % 6].max(wx.len());
        }
        let sites = self.balanced_sites();
        let taps = std::array::from_fn::<_, 6, _>(|phase| {
            sites.map(|row| {
                let mut channels: [Vec<_>; 3] = Default::default();
                for i in 0..widths[phase] {
                    let site = row[(phase + i) % 6];
                    channels[site.channel].push((i, site.black, site.scale));
                }
                channels
            })
        });
        image
            .as_mut()
            .par_chunks_mut(dw * 4)
            .zip(ys)
            .for_each(|(row, (sy, wy))| {
                for (pixel, (sx, wx)) in row.as_chunks_mut::<4>().0.iter_mut().zip(&xs) {
                    let mut weights = [0f32; 3];
                    let mut samples = [0f32; 3];
                    let mut squares = [0.; 3];
                    for (j, &v) in wy.iter().enumerate() {
                        let start = (sy + j) * self.stride + sx;
                        let line = &data[start..start + wx.len()];
                        let channels = &taps[sx % 6][(sy + j) % 6];
                        for c in 0..3 {
                            for &(i, black, scale) in &channels[c] {
                                let Some(&u) = wx.get(i) else { break };
                                let weight = u * v;
                                let sample = (line[i].into() - black) * scale;
                                weights[c] += weight;
                                samples[c] += weight * sample;
                                squares[c] += weight * sample * sample;
                            }
                        }
                    }
                    for c in 0..3 {
                        pixel[c] = samples[c] / weights[c].max(1e-12);
                    }
                    pixel[3] = (squares[1] / weights[1].max(1e-12) - pixel[1] * pixel[1]).max(0.);
                }
            });
        self.filter_chroma(image, w * h);
    }

    // Match filter_sensor in sensor.metal. Fit color differences to one
    // luminance, trusting flat patches most at sharp intensity edges.
    fn filter_chroma(&self, image: &mut Rgba32FImage, area: usize) {
        let width = image.width() as usize;
        let pixels = image.as_mut().as_chunks_mut::<4>().0;
        let height = pixels.len() / width;
        let fraction = if self.period == 2 { 0.25 } else { 2. / 9. };
        let luma = |[r, g, b, _]: [f32; 4]| g + fraction * ((r - g) + (b - g));
        // The separable 1:2:2:2:1 filter cancels alternating and four-pixel chroma.
        let blur = |a: [f32; 4], b: [f32; 4], c: [f32; 4], d: [f32; 4], e: [f32; 4]| {
            std::array::from_fn(|k| (a[k] + e[k]) + 2. * (b[k] + d[k] + c[k]))
        };
        let reflect = |i: usize, len: usize| {
            if i < len {
                i
            } else {
                i.abs_diff(2 * (len - 1)).min(len - 1)
            }
        };

        // More samples per output pixel reduce the expected CFA error.
        let threshold = (36. * pixels.len() as f32 / area as f32).min(6.);
        // Save just the two rows on either side of each in-place strip boundary.
        const ROWS: usize = 64;
        let mut edges = Vec::with_capacity(height.div_ceil(ROWS) * 4 * width);
        for start in (0..height).step_by(ROWS) {
            let end = (start + ROWS).min(height);
            for row in [start.abs_diff(2), start.abs_diff(1), end, end + 1] {
                let y = reflect(row, height);
                edges.extend_from_slice(&pixels[y * width..(y + 1) * width]);
            }
        }
        pixels
            .par_chunks_mut(ROWS * width)
            .zip(edges.par_chunks_exact(4 * width))
            .for_each_init(
                || vec![[0.; 4]; (ROWS.min(height) + 4) * width],
                |scratch, (block, border)| {
                    let (top, bottom) = border.split_at(2 * width);
                    let rows = top
                        .chunks_exact(width)
                        .chain(block.chunks_exact(width))
                        .chain(bottom.chunks_exact(width));
                    for (dst, row) in scratch.chunks_exact_mut(width).zip(rows) {
                        let tap = |x: usize| {
                            let p @ [r, g, b, variance] = row[x];
                            let weight = 1. / (variance + 0.0001);
                            [
                                (r - g) * weight,
                                luma(p).max(0.01) * weight,
                                (b - g) * weight,
                                0.,
                            ]
                        };
                        let mut c = tap(0);
                        let mut d = tap(1.min(width - 1));
                        let mut b = d;
                        let mut a = tap(reflect(2, width));
                        for (x, out) in dst.iter_mut().enumerate() {
                            let e = tap(reflect(x + 2, width));
                            *out = blur(a, b, c, d, e);
                            (a, b, c, d) = (b, c, d, e);
                        }
                    }

                    for (j, row) in block.chunks_exact_mut(width).enumerate() {
                        let [a0, a1, a2, a3, a4] =
                            std::array::from_fn(|i| &scratch[(j + i) * width..(j + i + 1) * width]);
                        for (i, p) in row.iter_mut().enumerate() {
                            let [r, g, b, variance] = *p;
                            let [red, light, blue, _] = blur(a0[i], a1[i], a2[i], a3[i], a4[i]);
                            let scale = luma(*p).max(0.01) / light;
                            let dr = red * scale - (r - g);
                            let db = blue * scale - (b - g);
                            // Keep color edges whose signal exceeds the local sampling error.
                            let spread = dr.max(db).max(0.) - dr.min(db).min(0.);
                            let keep = (spread * spread / (threshold * variance + 1e-12)).min(1.);
                            let blend = 1. - keep * keep * keep;
                            let offset = fraction * (dr + db);
                            *p = [
                                (r + blend * (dr - offset)) * self.neutral[0],
                                (g - blend * offset) * self.neutral[1],
                                (b + blend * (db - offset)) * self.neutral[2],
                                1.,
                            ];
                        }
                    }
                },
            );
    }

    // Scratch covers two pixels for green interpolation and two for color differences.
    // Index in sensor space so a cropped tile and a full export use exactly the same taps.
    fn demosaic<T: Copy + Into<f32> + Sync>(
        &self,
        data: &[T],
        [x, y, w, h]: [usize; 4],
        image: &mut Rgba32FImage,
    ) {
        const ROWS: usize = 48;
        let stride = w + 8;
        let kernels = self.kernels(stride);
        let sites = self.balanced_sites();
        let [left, top, right, bottom] = self.active;
        // Repeat the closest complete CFA period, never the optical-black border.
        let wrap = |v: usize, start: usize, end: usize| {
            if v < start + 4 {
                start + (v - start + self.period * 2 - 4) % self.period
            } else if v >= end + 4 {
                end - self.period + (v - 4 - end) % self.period
            } else {
                v - 4
            }
        };
        image
            .as_mut()
            .par_chunks_mut(ROWS * w * 4)
            .enumerate()
            .for_each_init(
                || {
                    (
                        vec![0f32; (ROWS + 8) * stride],
                        vec![0f32; (ROWS + 8) * stride],
                    )
                },
                |(values, green), (block, out)| {
                    let start_y = y + block * ROWS;
                    let rows = (h - block * ROWS).min(ROWS);
                    for (j, row) in values.chunks_mut(stride).take(rows + 8).enumerate() {
                        let sy = wrap(start_y + j, top, bottom);
                        let sites = &sites[sy % 6];
                        let input = &data[sy * self.stride..(sy + 1) * self.stride];
                        for (i, p) in row.iter_mut().enumerate() {
                            let sx = wrap(x + i, left, right);
                            let site = sites[sx % 6];
                            *p = (input[sx].into() - site.black) * site.scale;
                        }
                    }
                    for j in 2..rows + 6 {
                        let row = &kernels[(start_y + j + 2) % 6];
                        for i in 2..w + 6 {
                            let n = j * stride + i;
                            let kernel = &row[(x + i + 2) % 6];
                            green[n] = if kernel.channel == 1 {
                                values[n]
                            } else if self.period == 2 {
                                bayer_green(values, n, stride)
                            } else if kernel.axis != 0 {
                                xtrans_green(values, n, stride, kernel.axis)
                            } else {
                                kernel.taps[1].average(values, n)
                            };
                        }
                    }
                    for (j, line) in out.chunks_exact_mut(w * 4).enumerate() {
                        let row = &kernels[(start_y + j) % 6];
                        for (i, p) in line.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                            let n = (j + 4) * stride + i + 4;
                            let k = &row[(x + i) % 6];
                            p[1] = green[n] * self.neutral[1];
                            for c in [0, 2] {
                                p[c] = self.neutral[c]
                                    * if k.channel == c {
                                        values[n]
                                    } else {
                                        k.taps[c].interpolate(values, green, n)
                                    };
                            }
                            p[3] = 1.;
                        }
                    }
                },
            );
    }

    fn kernels(&self, stride: usize) -> [[Kernel; 6]; 6] {
        std::array::from_fn(|y| {
            std::array::from_fn(|x| {
                let channel = self.sites[y][x].channel;
                // On X-Trans one axis crosses two pairs of green sites. The
                // sign of the other axis points at its single adjacent green.
                let axis = if self.period == 6 && channel != 1 {
                    let row = stride as isize;
                    let green = |i: usize, j: usize| self.sites[j % 6][i % 6].channel == 1;
                    match (
                        green(x + 5, y),
                        green(x + 1, y),
                        green(x, y + 5),
                        green(x, y + 1),
                    ) {
                        (true, true, false, true) => row,
                        (true, true, true, false) => -row,
                        (false, true, true, true) => 1,
                        (true, false, true, true) => -1,
                        _ => 0,
                    }
                } else {
                    0
                };
                // Distance and tie order do not depend on the tile's pitch.
                // Collect the nearest samples in one pass, without per-site allocation.
                let mut taps: [Taps; 3] = Default::default();
                let radius_sq = if self.period == 2 { 2 } else { 5 };
                for &(dist, dy, dx) in NEIGHBORS.iter() {
                    if dist > radius_sq {
                        break;
                    }
                    let c = self.sites[(y + 6).wrapping_add_signed(dy) % 6]
                        [(x + 6).wrapping_add_signed(dx) % 6]
                        .channel;
                    let t = &mut taps[c];
                    if c == channel || t.len == t.items.len() {
                        continue;
                    }
                    t.items[t.len] = (dy * stride as isize + dx, 1. / dist as f32);
                    t.len += 1;
                }
                Kernel {
                    channel,
                    taps,
                    axis,
                }
            })
        })
    }
}

static NEIGHBORS: std::sync::LazyLock<[(isize, isize, isize); 25]> =
    std::sync::LazyLock::new(|| {
        let mut points = std::array::from_fn(|i| {
            let (y, x) = (i as isize / 5 - 2, i as isize % 5 - 2);
            (x * x + y * y, y, x)
        });
        points.sort_unstable();
        points
    });

struct Kernel {
    channel: usize,
    taps: [Taps; 3],
    axis: isize,
}

#[derive(Default)]
struct Taps {
    items: [(isize, f32); 4],
    len: usize,
}

impl Taps {
    fn average(&self, values: &[f32], n: usize) -> f32 {
        let (mut sum, mut norm) = (0., 0.);
        for &(offset, weight) in &self.items[..self.len] {
            sum += weight * values[n.wrapping_add_signed(offset)];
            norm += weight;
        }
        sum / norm.max(1e-9)
    }

    fn interpolate(&self, values: &[f32], green: &[f32], n: usize) -> f32 {
        let (mut sum, mut norm) = (0., 0.);
        for &(offset, weight) in &self.items[..self.len] {
            let neighbor = n.wrapping_add_signed(offset);
            let weight = weight / (0.002 + (green[n] - green[neighbor]).abs());
            sum += weight * (values[neighbor] - green[neighbor]);
            norm += weight;
        }
        green[n] + sum / norm.max(1e-9)
    }
}

fn bayer_green(v: &[f32], n: usize, row: usize) -> f32 {
    let direction = |d: usize| {
        let laplace = (v[n] - v[n - 2 * d]) + (v[n] - v[n + 2 * d]);
        let g = 0.5 * (v[n - d] + v[n + d]) + 0.25 * laplace;
        let gradient = (v[n - d] - v[n + d]).abs() + laplace.abs();
        (g, gradient + 1e-5)
    };
    let (h, dx) = direction(1);
    let (g, dy) = direction(row);
    let center = v[n];
    let delta = (h * dy + g * dx) / (dx + dy) - center;
    center + delta * (delta.abs() * (dx + dy) / (0.75 * dx * dy)).min(1.)
}

fn xtrans_green(v: &[f32], n: usize, row: usize, axis: isize) -> f32 {
    let across = if axis.unsigned_abs() == 1 { row } else { 1 };
    let pair = |m: usize| 0.5 * (v[m - across] + v[m + across]);
    let center = v[n];
    let up = n.wrapping_add_signed(axis);
    let down = n.wrapping_add_signed(-axis);
    let upper = up.wrapping_add_signed(axis);
    let top = v[upper];
    let bottom = down.wrapping_add_signed(-axis);
    let left = v[n - across];
    let right = v[n + across];
    let far_left = v[n - 2 * across];
    let far_right = v[n + 2 * across];
    let curve = (left + right) - (far_left + far_right);
    let h = 0.5 * (left + right) + curve / 6.;
    let dx = (left - right).abs() + 0.5 * ((far_left - far_right).abs() + curve.abs()) + 1e-5;
    let low = pair(bottom);
    let g = (2. * v[up] + v[bottom]) / 3. + 0.25 * ((center - top) + (center - low));
    let dy = (v[up] - v[bottom]).abs() + (center - top).abs() + (center - low).abs() + 1e-5;
    let delta = (h * dy + g * dx) / (dx + dy) - center;
    // Compare green and the measured color across the full 5x5 neighborhood.
    // The two outer rows distinguish a color change from alternating luma.
    let outer = |m: usize| 0.5 * (v[m - 2 * across] + v[m + 2 * across]);
    let greens =
        left + right + v[up] + pair(down) + pair(upper) + 0.5 * (v[bottom] + outer(bottom));
    let guide = (greens - (center + 2. * (top + low) + outer(up))) / 6.;
    let confidence = (guide * delta.signum()).max(0.) + 0.125 * delta.abs();
    let variation = dx * dy / (dx + dy);
    let strength = (confidence / (0.75 * variation)).min(1.);
    // Reject unsupported chroma spikes only where both directions vary.
    let chroma = delta.abs() + 1e-5;
    let excess = (delta.abs() - 1.5 * guide.abs()).max(0.);
    let alias = 8. * excess / chroma * (variation / (0.75 * chroma)).min(1.);
    center + delta * strength / (1. + alias * alias)
}
