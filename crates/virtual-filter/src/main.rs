use anyhow::{Result, ensure};
use clap::Parser;
use image::{ImageDecoder, ImageEncoder, codecs::png::PngEncoder};
use moxcms::{ColorProfile, DataColorSpace, Layout};
use openroom_virtual_filter::{LinearRgb, VirtualFilter};
use rayon::prelude::*;
use std::{
    io::{BufWriter, Write},
    path::{Path, PathBuf},
};

/// Apply a virtual diffusion filter to a JPEG or PNG and write an sRGB PNG.
#[derive(Parser)]
struct Args {
    source: PathBuf,
    output: PathBuf,
    #[arg(long, value_enum, default_value = "night-mist")]
    filter: VirtualFilter,
    #[arg(long, default_value_t = 50.)]
    strength: f32,
    /// Estimate highlight scatter (default).
    #[arg(long, conflicts_with = "no_point_sources")]
    point_sources: bool,
    /// Use optical scatter without estimating clipped highlights.
    #[arg(long)]
    no_point_sources: bool,
}

fn read_srgb(path: &Path) -> Result<(u32, u32, Vec<u8>)> {
    let mut decoder = image::ImageReader::open(path)?
        .with_guessed_format()?
        .into_decoder()?;
    let icc = decoder.icc_profile()?;
    let orientation = decoder.orientation()?;
    let mut photo = image::DynamicImage::from_decoder(decoder)?;
    photo.apply_orientation(orientation);
    let (w, h) = (photo.width(), photo.height());
    let pixels = if let Some(profile) = icc {
        let source = ColorProfile::new_from_slice(&profile)?;
        let (layout, input) = if source.color_space == DataColorSpace::Gray {
            (Layout::Gray, photo.into_luma8().into_raw())
        } else {
            (Layout::Rgb, photo.into_rgb8().into_raw())
        };
        let mut output = vec![0; w as usize * h as usize * 3];
        source
            .create_transform_8bit(
                layout,
                &ColorProfile::new_srgb(),
                Layout::Rgb,
                Default::default(),
            )?
            .transform(&input, &mut output)?;
        output
    } else {
        photo.into_rgb8().into_raw()
    };
    Ok((w, h, pixels))
}

fn main() -> Result<()> {
    let args = Args::parse();
    ensure!(
        (0.0..=100.0).contains(&args.strength),
        "Strength must be between 0 and 100"
    );
    let input = args.source.canonicalize()?;
    let output = args.output.canonicalize().unwrap_or(args.output);
    ensure!(
        output != input,
        "Use a separate path for the developed photo"
    );
    let (w, h, mut bytes) = read_srgb(&input)?;
    if args.strength > 0. {
        let decode: [f32; 256] = std::array::from_fn(|i| {
            let v = i as f32 / 255.;
            if v <= 0.04045 {
                v / 12.92
            } else {
                ((v + 0.055) / 1.055).powf(2.4)
            }
        });
        let source = LinearRgb::new(
            w as usize,
            h as usize,
            bytes
                .par_chunks_exact(3)
                .map(|p| std::array::from_fn(|c| decode[p[c] as usize]))
                .collect(),
        )?;
        let result = args
            .filter
            .prepare(&source, !args.no_point_sources)
            .at_strength(args.strength)?;
        bytes
            .par_chunks_exact_mut(3)
            .zip(result.pixels())
            .for_each(|(out, p)| {
                for (dst, &v) in out.iter_mut().zip(p) {
                    let encoded = if v <= 0.0031308 {
                        12.92 * v
                    } else {
                        1.055 * v.powf(1. / 2.4) - 0.055
                    };
                    *dst = (encoded.clamp(0., 1.) * 255.).round_ties_even() as u8;
                }
            });
    }
    // Publish a finished image without truncating an existing hard link or partial export.
    let directory = output
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let mut pending = tempfile::NamedTempFile::new_in(directory)?;
    {
        let mut writer = BufWriter::new(pending.as_file_mut());
        let mut encoder = PngEncoder::new(&mut writer);
        encoder.set_icc_profile(ColorProfile::new_srgb().encode()?)?;
        encoder.write_image(&bytes, w, h, image::ExtendedColorType::Rgb8)?;
        writer.flush()?;
    }
    pending.persist(output)?;
    Ok(())
}
