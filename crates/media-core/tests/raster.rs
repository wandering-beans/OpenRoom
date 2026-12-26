use image::{DynamicImage, ImageBuffer, ImageEncoder, Rgb, Rgba};
use openroom_media::{develop_input::decode, render};
use std::{fs::File, path::Path};
use tiff::{
    encoder::{
        TiffEncoder, TiffValue,
        colortype::{CMYK8, CMYK16, ColorType, RGBA8},
    },
    tags::{ExtraSamples, Tag},
};

fn preview(source: &Path) -> [u8; 4] {
    let output = source.with_extension("preview.png");
    render(source, &output, 1).unwrap();
    image::open(output).unwrap().into_rgba8().get_pixel(0, 0).0
}

fn linear_icc() -> Vec<u8> {
    moxcms::ColorProfile::new_from_cicp(moxcms::CicpProfile {
        color_primaries: moxcms::CicpColorPrimaries::Bt709,
        transfer_characteristics: moxcms::TransferCharacteristics::Linear,
        matrix_coefficients: moxcms::MatrixCoefficients::Identity,
        full_range: true,
    })
    .encode()
    .unwrap()
}

#[test]
fn integer_previews_apply_embedded_linear_rgb_profile() {
    let dir = tempfile::tempdir().unwrap();
    let icc = linear_icc();
    let rgb = DynamicImage::ImageRgb8(ImageBuffer::from_pixel(1, 1, Rgb([46; 3])));
    let rgba = DynamicImage::ImageRgba16(ImageBuffer::from_pixel(
        1,
        1,
        Rgba([11822, 11822, 11822, 32768]),
    ));
    let jpeg = dir.path().join("gray.jpg");
    let mut encoder =
        image::codecs::jpeg::JpegEncoder::new_with_quality(File::create(&jpeg).unwrap(), 100);
    encoder.set_icc_profile(icc.clone()).unwrap();
    rgb.write_with_encoder(encoder).unwrap();
    assert_eq!(preview(&jpeg), [118, 118, 118, 255]);
    for (name, pixels, alpha) in [("rgb", &rgb, 255), ("rgba", &rgba, 128)] {
        let png = dir.path().join(format!("{name}-png.png"));
        let mut encoder = image::codecs::png::PngEncoder::new(File::create(&png).unwrap());
        encoder.set_icc_profile(icc.clone()).unwrap();
        pixels.write_with_encoder(encoder).unwrap();
        let tif = dir.path().join(format!("{name}-tiff.tif"));
        let mut encoder = image::codecs::tiff::TiffEncoder::new(File::create(&tif).unwrap());
        encoder.set_icc_profile(icc.clone()).unwrap();
        pixels.write_with_encoder(encoder).unwrap();
        for path in [png, tif] {
            assert_eq!(preview(&path), [118, 118, 118, alpha], "{name}");
            let photo = decode(&path).unwrap();
            assert_eq!(photo.icc.as_ref(), Some(&icc));
            assert_eq!(&photo.image, pixels);
        }
    }
}

#[test]
fn accelerated_resize_sees_color_corrected_premultiplied_pixels() {
    let dir = tempfile::tempdir().unwrap();
    let png = dir.path().join("alpha.png");
    let pixels = image::RgbaImage::from_raw(2, 1, vec![46, 46, 46, 255, 255, 255, 255, 0]).unwrap();
    let mut encoder = image::codecs::png::PngEncoder::new(File::create(&png).unwrap());
    encoder.set_icc_profile(linear_icc()).unwrap();
    pixels.write_with_encoder(encoder).unwrap();

    let mut accelerated = false;
    let (image, info) = openroom_media::preview_pixels(&png, "png", 1, |input, bound| {
        accelerated = true;
        assert_eq!(input.as_bytes(), &[118, 118, 118, 255, 0, 0, 0, 0]);
        Some(input.thumbnail(bound, bound).into_rgba8())
    })
    .unwrap();
    assert!(accelerated);
    assert_eq!((info.width, info.height), (2, 1));
    assert_eq!(image.as_bytes(), &[118, 118, 118, 128]);
    assert_eq!(image.as_bytes(), preview(&png));
}

#[test]
fn cmyk_tiff_keeps_decoder_rgb_in_preview_and_development() {
    fn write<C: ColorType>(path: &Path, pixel: &[C::Inner], icc: &[u8])
    where
        [C::Inner]: TiffValue,
    {
        let mut encoder = TiffEncoder::new(File::create(path).unwrap()).unwrap();
        let mut image = encoder.new_image::<C>(1, 1).unwrap();
        image.encoder().write_tag(Tag::IccProfile, icc).unwrap();
        image.write_data(pixel).unwrap();
    }

    let dir = tempfile::tempdir().unwrap();
    let mut profile = moxcms::ColorProfile::default();
    profile.color_space = moxcms::DataColorSpace::Cmyk;
    profile.profile_class = moxcms::ProfileClass::OutputDevice;
    let icc = profile.encode().unwrap();
    let eight = dir.path().join("cmyk8.tif");
    let sixteen = dir.path().join("cmyk16.tif");
    write::<CMYK8>(&eight, &[0, 127, 255, 0], &icc);
    write::<CMYK16>(&sixteen, &[0, 127 * 257, 65535, 0], &icc);
    for path in [&eight, &sixteen] {
        assert_eq!(preview(path), [255, 128, 0, 255]);
        let photo = decode(path).unwrap();
        assert!(photo.icc.is_none());
        assert_eq!(photo.image.into_rgb8().as_raw(), &[255, 128, 0]);
    }

    // A CMYK signature alone must not hide a truncated profile.
    write::<CMYK8>(&eight, &[0; 4], &icc[..128]);
    assert!(decode(&eight).is_err());
    assert!(render(&eight, &dir.path().join("bad.png"), 1).is_err());
}

#[test]
fn grayscale_alpha_png_keeps_coverage_and_gray_profile() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("gray.png");
    let mut encoder = image::codecs::png::PngEncoder::new(File::create(&source).unwrap());
    encoder
        .set_icc_profile(
            moxcms::ColorProfile::new_gray_with_gamma(1.)
                .encode()
                .unwrap(),
        )
        .unwrap();
    encoder
        .write_image(&[46, 255, 255, 0], 2, 1, image::ExtendedColorType::La8)
        .unwrap();
    assert_eq!(preview(&source), [118, 118, 118, 128]);
}

#[test]
fn integer_resizing_ignores_hidden_colors() {
    let dir = tempfile::tempdir().unwrap();
    for width in [2, 256] {
        let rgba = DynamicImage::ImageRgba8(ImageBuffer::from_fn(width, 1, |x, _| {
            if x < width / 2 {
                Rgba([255, 0, 0, 255])
            } else {
                Rgba([0, 0, 255, 0])
            }
        }));
        for pixels in [&rgba, &DynamicImage::ImageRgba16(rgba.to_rgba16())] {
            for ext in ["png", "tif"] {
                let source = dir
                    .path()
                    .join(format!("{width}-{:?}-{ext}.{ext}", pixels.color()));
                pixels.save(&source).unwrap();
                assert_eq!(preview(&source), [255, 0, 0, 128], "{source:?}");
            }
        }
    }
}

#[test]
fn associated_tiff_is_straight_before_icc_and_develop() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("red.tif");
    let mut encoder = TiffEncoder::new_big(File::create(&source).unwrap()).unwrap();
    let mut image = encoder.new_image::<RGBA8>(1, 1).unwrap();
    image
        .encoder()
        .write_tag(Tag::ExtraSamples, ExtraSamples::AssociatedAlpha.to_u16())
        .unwrap();
    image
        .encoder()
        .write_tag(Tag::IccProfile, linear_icc().as_slice())
        .unwrap();
    image.write_data(&[128, 23, 0, 128]).unwrap();
    assert_eq!(preview(&source), [255, 118, 0, 128]);
    assert_eq!(
        decode(&source).unwrap().image.into_rgba8().as_raw(),
        &[255, 46, 0, 128]
    );
}

#[test]
fn oversized_tiff_profile_is_rejected_in_both_paths() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("oversized.tif");
    let output = dir.path().join("preview.png");
    let mut encoder = TiffEncoder::new(File::create(&source).unwrap()).unwrap();
    let mut image = encoder.new_image::<RGBA8>(1, 1).unwrap();
    image
        .encoder()
        .write_tag(Tag::IccProfile, vec![0u8; 16 * 1024 * 1024 + 1].as_slice())
        .unwrap();
    image.write_data(&[0; 4]).unwrap();
    assert!(
        decode(&source)
            .err()
            .unwrap()
            .to_string()
            .contains("16 MiB")
    );
    assert!(
        render(&source, &output, 1)
            .unwrap_err()
            .to_string()
            .contains("16 MiB")
    );
    assert!(!output.exists());
}
