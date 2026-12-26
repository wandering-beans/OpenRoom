//! A single monotone camera response is shared by every size and crop of a photo.
use crate::color::{linear, luma};
use image::{RgbImage, Rgba32FImage};
use rayon::prelude::*;

pub(super) struct Tone(Box<[f32; 8193]>);

impl Tone {
    pub fn estimate(raw: &Rgba32FImage, jpeg: &RgbImage) -> Option<Self> {
        let aspect = |(w, h): (u32, u32)| w.max(h) as f32 / w.min(h).max(1) as f32;
        if (aspect(raw.dimensions()) / aspect(jpeg.dimensions()) - 1.).abs() > 0.05 {
            return None;
        }
        let mut source: Vec<_> = raw
            .pixels()
            .map(|p| luma([p[0], p[1], p[2]]).max(0.))
            .collect();
        let mut target: Vec<_> = jpeg
            .pixels()
            .map(|p| luma(p.0.map(|v| linear(v as f32 / 255.))))
            .collect();
        if source.len().min(target.len()) < 256 {
            return None;
        }
        source.sort_unstable_by(f32::total_cmp);
        target.sort_unstable_by(f32::total_cmp);
        let quantile = |v: &[f32], i: usize| v[(v.len() - 1) * i / 128];
        if quantile(&source, 127) - quantile(&source, 1) < 0.002
            || quantile(&target, 127) - quantile(&target, 1) < 0.01
        {
            return None;
        }
        // Quantiles are insensitive to the embedded JPEG's orientation and small framing differences.
        // Average adjacent samples to suppress JPEG banding in flat skies and deep shadows.
        let mut points = vec![(0., 0.)];
        for i in 2..127 {
            let mean = |v: &[f32]| (quantile(v, i - 1) + quantile(v, i) + quantile(v, i + 1)) / 3.;
            let x = mean(&source);
            let y = mean(&target);
            let &(a, b) = points.last().unwrap();
            if x > a + 0.0002 && x < 1. && y >= b {
                points.push((x, y.min(b + 24. * (x - a))));
            }
        }
        if points.len() < 5 {
            return None;
        }
        points.push((1., 1.));
        let mut segment = 0;
        let lut = std::array::from_fn(|i| {
            let x = i as f32 / 8192.;
            while x > points[segment + 1].0 {
                segment += 1;
            }
            let ((a, b), (c, d)) = (points[segment], points[segment + 1]);
            b + (x - a) / (c - a) * (d - b)
        });
        Some(Self(Box::new(lut)))
    }

    #[inline]
    fn sample(&self, x: f32) -> f32 {
        let t = x.clamp(0., 1.) * 8192.;
        let i = (t as usize).min(8191);
        self.0[i] + (t - i as f32) * (self.0[i + 1] - self.0[i]) + (x - 1.).max(0.)
    }
}

#[inline]
fn adjusted([r, g, b, a]: [f32; 4], gain: f32, tone: Option<&Tone>) -> [f32; 4] {
    let rgb = [r * gain, g * gain, b * gain];
    let [r, g, b] = if let Some(tone) = tone {
        let low = rgb[0].min(rgb[1]).min(rgb[2]).max(0.);
        let high = rgb[0].max(rgb[1]).max(rgb[2]).max(0.);
        let base = tone.sample(low);
        let slope = (tone.sample(high) - base) / (high - low).max(1e-8);
        rgb.map(|v| base + (v.max(0.) - low) * slope)
    } else {
        rgb
    };
    [r, g, b, a]
}

pub(super) fn expose(source: &Rgba32FImage, exposure: f32, tone: Option<&Tone>) -> Rgba32FImage {
    let (w, h) = source.dimensions();
    let mut output = Rgba32FImage::from_raw(w, h, crate::frame_buffer(w, h)).unwrap();
    let gain = exposure.exp2();
    #[cfg(all(target_os = "macos", feature = "metal"))]
    if let Some(curve) = tone
        && w * h >= 512 * 512
        && curve.project(source, gain, &mut output)
    {
        return output;
    }
    output
        .as_mut()
        .par_chunks_mut(4096)
        .zip(source.as_raw().par_chunks(4096))
        .for_each(|(out, input)| {
            for (dest, &pixel) in out
                .as_chunks_mut::<4>()
                .0
                .iter_mut()
                .zip(input.as_chunks::<4>().0)
            {
                *dest = adjusted(pixel, gain, tone);
            }
        });
    output
}

#[cfg(all(target_os = "macos", feature = "metal"))]
impl Tone {
    fn project(&self, source: &Rgba32FImage, gain: f32, out: &mut Rgba32FImage) -> bool {
        use crate::color::gpu;
        if gpu::disabled() {
            return false;
        }
        #[repr(C)]
        struct Exposure {
            width: u32,
            height: u32,
            gain: f32,
            values: [f32; 8193],
        }
        let (width, height) = source.dimensions();
        let params = Exposure {
            width,
            height,
            gain,
            values: *self.0,
        };
        let pixels = source.as_raw();
        let _time = crate::timing::start("gpu-exposure");
        // SAFETY: Metal reads these curves and the entire RGBA source synchronously.
        unsafe {
            gpu::project(
                gpu::Projection::Exposure,
                pixels,
                0..pixels.len(),
                out,
                &params,
            )
        }
    }
}

pub(super) fn apply(image: &mut Rgba32FImage, exposure: f32, tone: Option<&Tone>) {
    if exposure == 0. && tone.is_none() {
        return;
    }
    let gain = exposure.exp2();
    image.as_mut().par_chunks_mut(4096).for_each(|block| {
        for pixel in block.as_chunks_mut::<4>().0 {
            *pixel = adjusted(*pixel, gain, tone);
        }
    });
}

#[cfg(all(target_os = "macos", feature = "metal"))]
#[test]
#[ignore = "requires Metal"]
fn metal_exposure_retains_neutrals_and_headroom() {
    let curve = Tone(Box::new(std::array::from_fn(|i| (i as f32 / 8192.).sqrt())));
    for (w, h) in [(641, 481), (1600, 1067), (2048, 1365)] {
        let mut source = Rgba32FImage::from_raw(w, h, crate::frame_buffer(w, h)).unwrap();
        for (i, pixel) in source.pixels_mut().enumerate() {
            let x = ((i * 313) % 65536) as f32 / 32768. - 0.125;
            *pixel = image::Rgba([x, x * 0.5, if i % 3 == 0 { x * 1.5 } else { x }, 0.7]);
        }
        let mut output = Rgba32FImage::from_raw(w, h, crate::frame_buffer(w, h)).unwrap();
        let mut reference = source.clone();
        for exposure in [-2.0_f32, 0., 0.65, 1.5] {
            let gain = exposure.exp2();
            assert!(curve.project(&source, gain, &mut output));
            reference.as_mut().copy_from_slice(source.as_raw());
            apply(&mut reference, exposure, Some(&curve));
            assert!(
                output == reference,
                "Metal exposure differs at {exposure} EV"
            );
        }
    }
}
