//! Separable Metal blur for texture, clarity, sharpening, defringe and noise.
use crate::color::gpu;
use anyhow::{Result, anyhow};
use image::Rgba32FImage;

const BAND_PIXELS: u32 = 4 * 1024 * 1024;

#[repr(C)]
struct Filter {
    width: u32,
    height: u32,
    radius: u32,
    weights: [f32; 40],
}

impl Filter {
    // Match image 0.25's odd kernel size and f32 normalization. The shader
    // combines equidistant taps in the same order as its CPU implementation.
    fn new(width: u32, sigma: f32) -> Option<Self> {
        let radius = ((((sigma - 0.8) / 0.3 + 1.) * 2. + 1.).max(3.) as u32) / 2;
        let mut weights = [0.; 40];
        if radius as usize >= weights.len() {
            return None;
        }
        let scale = 1. / ((2. * std::f32::consts::PI).sqrt() * sigma);
        let mut sum = 0.;
        for distance in -(radius as i32)..=radius as i32 {
            let value = (-0.5 * (distance as f32 / sigma).powi(2)).exp() * scale;
            weights[distance.unsigned_abs() as usize] = value;
            sum += value;
        }
        weights.iter_mut().for_each(|w| *w *= sum.recip());
        Some(Self {
            width,
            height: 0,
            radius,
            weights,
        })
    }
}

// None means the CPU should handle this blur. Cancellation is terminal.
pub(crate) fn blur(
    pixels: &Rgba32FImage,
    sigma: f32,
    cancelled: &(dyn Fn() -> bool + Sync),
) -> Option<Result<Rgba32FImage>> {
    // At small radii the parallel CPU filter costs less than a GPU round
    // trip. Larger frames also have to assemble the individual bands.
    let count = pixels.len() / 4;
    let minimum_sigma = if count > BAND_PIXELS as usize {
        3.
    } else {
        1.5
    };
    if count < 512 * 512 || sigma < minimum_sigma || gpu::disabled() {
        return None;
    }
    dispatch(pixels, sigma, cancelled)
}

fn dispatch(
    pixels: &Rgba32FImage,
    sigma: f32,
    cancelled: &(dyn Fn() -> bool + Sync),
) -> Option<Result<Rgba32FImage>> {
    let (width, height) = pixels.dimensions();
    let mut filter = Filter::new(width, sigma)?;
    // Use one dispatch pair for a fit preview. Cap the private intermediate
    // for large sensors at 64 MiB plus the neighboring rows read by the filter.
    let rows = BAND_PIXELS.checked_div(width)?;
    // On very wide panoramas, the overlap alone can exceed the band budget.
    if rows < height && rows < 2 * filter.radius {
        return None;
    }
    let stride = width as usize * 4;
    let mut frame = None;
    for y in (0..height).step_by(rows as usize) {
        if cancelled() {
            return Some(Err(anyhow!("現像対象が変更されました。")));
        }
        let end = (y + rows).min(height);
        let top = y.saturating_sub(filter.radius);
        let bottom = (end + filter.radius).min(height);
        filter.height = bottom - top;
        let input = top as usize * stride..bottom as usize * stride;
        let mut result = Rgba32FImage::from_raw(
            width,
            filter.height,
            crate::frame_buffer(width, filter.height),
        )?;
        // SAFETY: Filter matches GaussianFilter. Both images have exactly
        // width × filter.height float4 pixels, including both halos.
        if !unsafe {
            gpu::project(
                gpu::Projection::Gaussian,
                pixels.as_raw(),
                input,
                &mut result,
                &filter,
            )
        } {
            return None;
        }
        if rows >= height {
            return Some(Ok(result));
        }
        let out = frame.get_or_insert_with(|| Rgba32FImage::new(width, height));
        let dest = &mut out.as_mut()[y as usize * stride..end as usize * stride];
        let start = (y - top) as usize * stride;
        dest.copy_from_slice(&result.as_raw()[start..start + dest.len()]);
    }
    frame.map(Ok)
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{DynamicImage, Rgba};

    #[test]
    fn cancelling_does_not_retry_the_blur_on_cpu() {
        let image = Rgba32FImage::new(7, 5);
        assert!(matches!(dispatch(&image, 3., &|| true), Some(Err(_))));
        assert!(dispatch(&image, 30., &|| false).is_none());
    }

    #[test]
    #[ignore = "requires Metal"]
    fn gaussian_matches_float_cpu_including_edges_and_stripes() {
        for (w, h, sigmas) in [
            (769, 513, &[0.3, 0.5, 0.91, 1., 1.2, 2., 3.2, 5., 12.][..]),
            (2933, 1453, &[1.2, 12.][..]),
        ] {
            let input = Rgba32FImage::from_fn(w, h, |x, y| {
                let c = ((x * 109 + y * 57) % 137) as f32 / 37.;
                Rgba([
                    x as f32 / 57. - 0.2,
                    y as f32 / 31.,
                    c,
                    f32::from(x % 5 == 0),
                ])
            });
            let source = DynamicImage::ImageRgba32F(input);
            for &sigma in sigmas {
                let start = std::time::Instant::now();
                let actual = dispatch(source.as_rgba32f().unwrap(), sigma, &|| false)
                    .unwrap()
                    .unwrap();
                let elapsed = start.elapsed();
                let start = std::time::Instant::now();
                let expected = source.blur(sigma).into_rgba32f();
                eprintln!(
                    "Gaussian {w}×{h}, sigma {sigma}, Metal {elapsed:?}, CPU {:?}",
                    start.elapsed()
                );
                assert_eq!(actual.dimensions(), expected.dimensions());
                let mismatch = actual
                    .iter()
                    .zip(expected.iter())
                    .enumerate()
                    .find(|(_, (a, b))| a != b);
                assert!(
                    mismatch.is_none(),
                    "sigma {sigma}, first differing channel {mismatch:?}"
                );
            }
        }
    }
}
