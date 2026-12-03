use image::{DynamicImage, RgbaImage};

/// Downsample large, byte-oriented inputs without expanding full-size RGB to RGBA.
/// Small inputs and busy or unsupported devices use the caller's CPU thumbnail.
pub fn library_thumbnail(image: &DynamicImage, bound: u32) -> Option<RgbaImage> {
    let (pixels, channels) = match image {
        DynamicImage::ImageRgb8(rgb) => (rgb.as_raw(), 3),
        DynamicImage::ImageRgba8(rgba) => (rgba.as_raw(), 4),
        _ => return None,
    };
    let (width, height) = (image.width(), image.height());
    if bound != 1600
        || u64::from(width) * u64::from(height) < 8_000_000
        || pixels.len() > 1 << 27
        || std::env::var("OPENROOM_DISABLE_GPU").as_deref() == Ok("1")
    {
        return None;
    }
    let ratio = f64::from(bound) / f64::from(width.max(height));
    let out_width = (f64::from(width) * ratio).round().max(1.) as u32;
    let out_height = (f64::from(height) * ratio).round().max(1.) as u32;
    if width > 64 * out_width || height > 64 * out_height {
        return None;
    }
    let _stage = crate::timing::start("d3d-thumbnail-attempt");
    let mut output = RgbaImage::new(out_width, out_height);
    let source = include_bytes!("../native/thumbnail.hlsl");
    unsafe extern "C" {
        fn openroom_d3d_thumbnail(
            input: *const u8,
            input_bytes: usize,
            width: u32,
            height: u32,
            channels: u32,
            output: *mut u8,
            output_bytes: usize,
            out_width: u32,
            out_height: u32,
            source: *const u8,
            source_bytes: usize,
        ) -> bool;
    }
    // The bridge copies the packed result only after synchronous readback succeeds.
    let rendered = unsafe {
        openroom_d3d_thumbnail(
            pixels.as_ptr(),
            pixels.len(),
            width,
            height,
            channels,
            output.as_mut_ptr(),
            output.len(),
            out_width,
            out_height,
            source.as_ptr(),
            source.len(),
        )
    };
    rendered.then_some(output)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "requires a Direct3D device"]
    fn library_thumbnail_matches_cpu_for_rgb_and_alpha() {
        let rgba = RgbaImage::from_fn(3997, 2011, |x, y| {
            image::Rgba([
                (x ^ y) as u8,
                (x * y) as u8,
                (x + y) as u8,
                (3 * x + y) as u8,
            ])
        });
        let rgba = DynamicImage::ImageRgba8(rgba);
        let rgb = DynamicImage::ImageRgb8(rgba.rotate90().into_rgb8());
        for image in [rgba, rgb] {
            let expected = image.thumbnail(1600, 1600).into_rgba8();
            assert!(library_thumbnail(&image, 1600).expect("hardware thumbnail") == expected);
        }
    }
}
