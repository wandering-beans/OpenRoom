use libheif_rs::{
    Channel, ColorProfileRaw, ColorSpace, CompressionFormat, EncoderQuality, HeifContext, Image,
    LibHeif, RgbChroma, color_profile_types,
};
use openroom_media::{develop_input, render};
use std::{fs, path::Path};

fn write_avif<const N: usize>(
    path: &Path,
    halves: [[u8; N]; 2],
    premultiplied: bool,
    icc: Option<&[u8]>,
) {
    let lib = LibHeif::new();
    let mut encoder = lib.encoder_for_format(CompressionFormat::Av1).unwrap();
    encoder.set_quality(EncoderQuality::LossLess).unwrap();
    let (chroma, depth) = match N {
        4 => (RgbChroma::Rgba, 8),
        8 => (RgbChroma::HdrRgbaLe, 10),
        _ => unreachable!(),
    };
    let mut image = Image::new(32, 16, ColorSpace::Rgb(chroma)).unwrap();
    image
        .create_plane(Channel::Interleaved, 32, 16, depth)
        .unwrap();
    image.set_premultiplied_alpha(premultiplied);
    if let Some(icc) = icc {
        image
            .set_color_profile_raw(&ColorProfileRaw::new(
                color_profile_types::PROF,
                icc.to_vec(),
            ))
            .unwrap();
    }
    let plane = image.planes_mut().interleaved.unwrap();
    for row in plane.data.chunks_mut(plane.stride) {
        for (x, pixel) in row[..32 * N].as_chunks_mut::<N>().0.iter_mut().enumerate() {
            *pixel = halves[x / 16];
        }
    }
    let mut context = HeifContext::new().unwrap();
    context.encode_image(&image, &mut encoder, None).unwrap();
    fs::write(path, context.write_to_bytes().unwrap()).unwrap();
}

#[test]
fn avif_decodes_straight_and_premultiplied_alpha_once() {
    let dir = tempfile::tempdir().unwrap();
    for premultiplied in [true, false] {
        let source = dir.path().join(format!("{premultiplied}.avif"));
        let halves = if premultiplied {
            [[128, 0, 0, 128], [0; 4]]
        } else {
            [[255, 0, 0, 128], [0, 0, 255, 0]]
        };
        write_avif(&source, halves, premultiplied, None);
        let photo = develop_input::decode(&source).unwrap().image.into_rgba8();
        let red = photo.get_pixel(8, 8).0;
        assert!(red[0] >= 252 && red[3] == 128, "{premultiplied}: {red:?}");
        for bound in [32, 1] {
            let output = dir.path().join(format!("{premultiplied}-{bound}.png"));
            render(&source, &output, bound).unwrap();
            let preview = image::open(output).unwrap().into_rgba8();
            let pixel = preview.get_pixel(0, 0).0;
            assert!(
                pixel[0] >= 250 && pixel[2] <= 4,
                "{premultiplied}: {pixel:?}"
            );
            assert_eq!(pixel[3], if bound == 1 { 64 } else { 128 });
        }
    }
}

#[test]
fn avif_preserves_icc_and_unassociates_before_srgb_conversion() {
    let dir = tempfile::tempdir().unwrap();
    let icc = moxcms::ColorProfile::new_from_cicp(moxcms::CicpProfile {
        color_primaries: moxcms::CicpColorPrimaries::Bt709,
        transfer_characteristics: moxcms::TransferCharacteristics::Linear,
        matrix_coefficients: moxcms::MatrixCoefficients::Identity,
        full_range: true,
    })
    .encode()
    .unwrap();
    let source = dir.path().join("linear.avif");
    let output = dir.path().join("preview.png");
    write_avif(
        &source,
        [[23, 23, 23, 128], [46, 46, 46, 255]],
        true,
        Some(&icc),
    );
    let photo = develop_input::decode(&source).unwrap();
    assert_eq!(photo.icc.as_deref(), Some(icc.as_slice()));
    render(&source, &output, 32).unwrap();
    let preview = image::open(output).unwrap().into_rgba8();
    for (x, alpha) in [(24, 255), (8, 128)] {
        let pixel = preview.get_pixel(x, 8).0;
        assert!(pixel[..3].iter().all(|v| v.abs_diff(118) <= 2), "{pixel:?}");
        assert_eq!(pixel[3], alpha);
        assert_eq!(
            photo.image.as_rgba8().unwrap().get_pixel(x, 8).0,
            [46, 46, 46, alpha]
        );
    }
}

#[test]
fn avif_preview_uses_linear_nclx_and_keeps_hdr_fallback() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("tagged.avif");
    let mut bytes = *include_bytes!("fixtures/alpha.avif");
    let nclx = bytes.windows(4).position(|v| v == b"nclx").unwrap();
    for transfer in [8u16, 16, 18] {
        bytes[nclx + 6..nclx + 8].copy_from_slice(&transfer.to_be_bytes());
        fs::write(&source, bytes).unwrap();
        let output = dir.path().join(format!("{transfer}.png"));
        render(&source, &output, 64).unwrap();
        let photo = develop_input::decode(&source);
        if transfer == 8 {
            assert!(photo.unwrap().linear);
            let preview = image::open(output).unwrap().into_rgba8();
            assert_eq!(preview.get_pixel(24, 16).0, [248, 96, 133, 128]);
        } else {
            assert!(photo.err().unwrap().to_string().contains("HDR"));
        }
    }
}

#[test]
fn avif_ten_bit_unassociates_before_quantizing_to_eight_bits() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("ten-bit.avif");
    let output = dir.path().join("preview.png");
    // A gray level of 6/20 becomes 1/5 if rounded to 8 bits before division.
    write_avif(&source, [[6, 0, 6, 0, 6, 0, 20, 0]; 2], true, None);
    let photo = develop_input::decode(&source).unwrap().image.into_rgba16();
    let pixel = photo.get_pixel(8, 8).0;
    assert!(pixel[0].abs_diff(19_660) < 32, "{pixel:?}");
    render(&source, &output, 32).unwrap();
    let pixel = image::open(output).unwrap().into_rgba8().get_pixel(8, 8).0;
    assert!(pixel[0].abs_diff(76) <= 1 && pixel[3] == 5, "{pixel:?}");
}

#[test]
fn avif_preview_rejects_invalid_icc_before_writing_output() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("bad-icc.avif");
    let output = dir.path().join("preview.png");
    write_avif(&source, [[255; 4]; 2], false, Some(b"broken ICC"));
    let error = render(&source, &output, 32).unwrap_err();
    assert!(error.to_string().contains("ICC"), "{error:#}");
    assert!(!output.exists());
}
