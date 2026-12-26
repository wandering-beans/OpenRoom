use moxcms::ColorProfile;
use openroom_media::{develop_input::decode, render};
use std::{fs::File, path::Path};
use tiff::{
    encoder::{TiffEncoder, colortype::RGBA32Float},
    tags::{ExtraSamples, Tag},
};

fn write_tiff(path: &Path, pixels: &[[f32; 4]], alpha: ExtraSamples, icc: Option<&[u8]>) {
    let mut encoder = TiffEncoder::new(File::create(path).unwrap()).unwrap();
    let mut image = encoder
        .new_image::<RGBA32Float>(pixels.len() as u32, 1)
        .unwrap();
    image
        .encoder()
        .write_tag(Tag::ExtraSamples, alpha.to_u16())
        .unwrap();
    if let Some(icc) = icc {
        image.encoder().write_tag(Tag::IccProfile, icc).unwrap();
    }
    image.write_data(pixels.as_flattened()).unwrap();
}

fn preview(pixels: &[[f32; 4]], alpha: ExtraSamples, icc: Option<&[u8]>) -> [u8; 4] {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("float.tif");
    let output = dir.path().join("preview.png");
    write_tiff(&source, pixels, alpha, icc);
    render(&source, &output, 1).unwrap();
    image::open(output).unwrap().into_rgba8().get_pixel(0, 0).0
}

#[test]
fn float_tiff_uses_embedded_transfer_curve_and_preserves_alpha() {
    let gray = [[0.18, 0.18, 0.18, 0.25]];
    let render_gray = |icc: Option<&[u8]>| preview(&gray, ExtraSamples::UnassociatedAlpha, icc);
    let aces = ColorProfile::new_aces_cg_linear().encode().unwrap();
    let srgb = ColorProfile::new_srgb().encode().unwrap();
    assert_eq!(render_gray(None), [118, 118, 118, 64]);
    assert_eq!(render_gray(Some(&aces)), [118, 118, 118, 64]);
    assert_eq!(render_gray(Some(&srgb)), [46, 46, 46, 64]);
    let red = preview(
        &[[0.18, 0., 0., 1.]],
        ExtraSamples::UnassociatedAlpha,
        Some(&aces),
    );
    assert!(
        red[0] > 140,
        "ACEScg red must use its own primaries: {red:?}"
    );
    let ramp = [[0., 0., 0., 1.], [1., 1., 1., 1.]];
    assert_eq!(
        preview(&ramp, ExtraSamples::UnassociatedAlpha, Some(&srgb)),
        [188, 188, 188, 255]
    );
}

#[test]
fn float_tiff_rejects_invalid_icc_before_writing_output() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("bad.tif");
    let output = dir.path().join("preview.png");
    write_tiff(
        &source,
        &[[0.; 4]],
        ExtraSamples::UnassociatedAlpha,
        Some(b"broken ICC"),
    );
    assert!(
        render(&source, &output, 1)
            .unwrap_err()
            .to_string()
            .contains("ICC")
    );
    assert!(!output.exists());

    // The decoder otherwise reports an unreadable ICC tag as a missing profile.
    let mut encoder = TiffEncoder::new(File::create(&source).unwrap()).unwrap();
    let mut image = encoder.new_image::<RGBA32Float>(1, 1).unwrap();
    image.encoder().write_tag(Tag::IccProfile, 1234u32).unwrap();
    image.write_data(&[0.; 4]).unwrap();
    assert!(decode(&source).is_err());
    assert!(
        render(&source, &output, 1)
            .unwrap_err()
            .to_string()
            .contains("ICC")
    );
    assert!(!output.exists());
}

#[test]
fn float_tiff_resize_weights_color_by_alpha() {
    let red = [1., 0., 0., 1.];
    let hidden = [0., 0., 1., 0.];
    let resize = |pixels: &[[f32; 4]]| preview(pixels, ExtraSamples::UnassociatedAlpha, None);
    assert_eq!(resize(&[red, hidden]), [255, 0, 0, 128]);
    assert_eq!(resize(&[hidden, hidden]), [0; 4]);
    assert_eq!(resize(&[red, [0., 0., 1., f32::NAN]]), [255, 0, 0, 128]);
    assert_eq!(resize(&[red, [0., 0., 1., 0.5]]), [213, 0, 156, 191]);
}

#[test]
fn float_tiff_associated_alpha_is_applied_once() {
    let red = [0.5, 0., 0., 0.5];
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("associated.tif");
    write_tiff(
        &source,
        &[red, [0.; 4]],
        ExtraSamples::AssociatedAlpha,
        None,
    );
    let photo = decode(&source).unwrap();
    assert!(photo.linear);
    assert_eq!(
        photo.image.into_rgba32f().as_raw(),
        &[1., 0., 0., 0.5, 0., 0., 0., 0.]
    );
    let render_red = |pixels: &[[f32; 4]]| preview(pixels, ExtraSamples::AssociatedAlpha, None);
    assert_eq!(render_red(&[red]), [255, 0, 0, 128]);
    assert_eq!(render_red(&[red, [0.; 4]]), [255, 0, 0, 64]);
    assert_eq!(render_red(&[[0.; 4]]), [0; 4]);
    let srgb = ColorProfile::new_srgb().encode().unwrap();
    assert_eq!(
        preview(
            &[[0.25, 0., 0., 0.5]],
            ExtraSamples::AssociatedAlpha,
            Some(&srgb)
        ),
        preview(
            &[[0.5, 0., 0., 0.5]],
            ExtraSamples::UnassociatedAlpha,
            Some(&srgb)
        )
    );
}

#[test]
fn float_tiff_linear_rgb_profile_works_across_conversion_blocks() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("linear.tif");
    let output = dir.path().join("preview.png");
    let linear = ColorProfile::new_from_cicp(moxcms::CicpProfile {
        color_primaries: moxcms::CicpColorPrimaries::Bt709,
        transfer_characteristics: moxcms::TransferCharacteristics::Linear,
        matrix_coefficients: moxcms::MatrixCoefficients::Identity,
        full_range: true,
    });
    let linear = linear.encode().unwrap();
    assert_eq!(
        preview(
            &[[2., 2., 2., 1.], [0., 0., 0., 1.]],
            ExtraSamples::UnassociatedAlpha,
            Some(&linear),
        ),
        [255; 4]
    );
    let mut encoder = TiffEncoder::new_big(File::create(&source).unwrap()).unwrap();
    let mut image = encoder
        .new_image::<tiff::encoder::colortype::RGB32Float>(129, 129)
        .unwrap();
    image
        .encoder()
        .write_tag(Tag::IccProfile, linear.as_slice())
        .unwrap();
    image.write_data(&vec![0.18; 129 * 129 * 3]).unwrap();
    render(&source, &output, 129).unwrap();
    let preview = image::open(output).unwrap().into_rgba8();
    assert!(preview.pixels().all(|p| p.0 == [118, 118, 118, 255]));
}
