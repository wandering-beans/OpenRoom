//! Reduce noise in the sensor mosaic and save camera-linear RGB in a lossless DNG.
use anyhow::{Result, bail, ensure};
use openroom_develop::timing;
use rayon::prelude::*;
use rawler::{
    RawImage, RawImageData,
    cfa::{CFA, PlaneColor},
    decoders::{RawDecodeParams, RawMetadata},
    dng::{
        CropMode, DNG_VERSION_V1_4, DngCompression, DngPhotometricConversion, writer::DngWriter,
    },
    imgop::{
        Dim2, Point, Rect,
        sensor::{Demosaic, bayer::ppg::PPGDemosaic, xtrans::markesteijn::XTransMarkesteijnDemosaic},
    },
    pixarray::PixF32,
    rawimage::{BlackLevel, RawPhotometricInterpretation, WhiteLevel},
    rawsource::RawSource,
    tags::ExifTag,
};
use std::{
    fs::File,
    io::{BufWriter, Read, Write},
    path::Path,
};

fn reflect(position: isize, length: usize) -> usize {
    let last = length as isize - 1;
    let offset = position.rem_euclid(last * 2);
    offset.min(last * 2 - offset) as usize
}

struct Mosaic {
    pixels: Vec<f32>,
    width: usize,
    height: usize,
    bayer: bool,
}

// Match the one-pass Markesteijn tiles so every strip processes complete tile rows.
const XTRANS_BORDER: usize = 12;
const DEMOSAIC_ROWS: usize = 12 * (64 - 2 * XTRANS_BORDER);

// Some files declare a much larger odd/even black-level difference than
// the sensor's shielded columns show. Check each half of the strip separately
// and use only its middle columns, away from readout and image boundaries.
fn masked_row_offset(
    pixels: &[u16], width: usize, strip: &Rect, black: &[f32], white: f32,
) -> f32 {
    let &[a, b, c, d] = black else { return 0.0 };
    let gap = 0.5 * (a + b - c - d);
    let mean = 0.25 * (a + b + c + d);
    let range = white - mean;
    if gap.abs() <= 2.0 * (a - b).abs().max((c - d).abs()).max(2.0)
        || gap.abs() > 0.01 * range
        || strip.width() < 32 || strip.height() < 256
        || strip.x().saturating_add(strip.width()) > width
        || strip.y().saturating_add(strip.height()) > pixels.len() / width
    {
        return 0.0;
    }
    let left = strip.x() + strip.width() / 4;
    let span = strip.width() / 4 * 2;
    let rows = strip.height() / 4 * 2;
    for start in [strip.y(), strip.y() + rows] {
        let mut sums = [0u64; 2];
        for y in start..start + rows {
            let i = y * width + left;
            sums[y % 2] += pixels[i..i + span].iter().map(|&v| u64::from(v)).sum::<u64>();
        }
        let [even, odd] = sums.map(|s| s as f32 / (rows / 2 * span) as f32);
        if (even - odd).abs() > 0.5 * gap.abs()
            || (0.5 * (even + odd) - mean).abs() > 2.0 * gap.abs()
        {
            return 0.0;
        }
    }
    // Halve the disputed row difference without changing the shared black.
    gap / (4.0 * range)
}

fn row_offset(raw: &RawImage, area: Rect) -> f32 {
    let (RawImageData::Integer(data), Some(active), &[white]) =
        (&raw.data, raw.active_area, raw.whitelevel.0.as_slice())
    else { return 0.0 };
    if (raw.blacklevel.width, raw.blacklevel.height) != (2, 2) {
        return 0.0;
    }
    let Some(strip) = raw.blackareas.iter().find(|r| r.x().saturating_add(r.width()) <= active.x())
    else { return 0.0 };
    let offset = masked_row_offset(data, raw.width, strip, &raw.blacklevel.as_vec(), white as f32);
    if area.y().is_multiple_of(2) { offset } else { -offset }
}

// The demosaicer assumes the X-Trans neighborhood geometry. A 6×6
// repeat alone is insufficient. Active-area offsets can shift the pattern.
fn is_xtrans(cfa: &CFA) -> bool {
    (cfa.width, cfa.height) == (6, 6) && openroom_noise_reduction::is_xtrans(&cfa.name)
}

impl Mosaic {
    fn from_raw(raw: &RawImage, area: Rect, preserve_shadows: bool) -> Result<Self> {
        let RawPhotometricInterpretation::Cfa(config) = &raw.photometric else {
            bail!("ノイズ除去にはBayerまたはX-Trans配列のRAWが必要です。");
        };
        let cfa = config.cfa.shift(area.x(), area.y());
        let bayer = match cfa.name.as_str() {
            "RGGB" | "GRBG" | "GBRG" | "BGGR" => true,
            _ if is_xtrans(&cfa) => false,
            _ => bail!("ノイズ除去にはBayerまたはX-Trans配列のRAWが必要です。"),
        };
        let black = &raw.blacklevel;
        let levels = black.as_vec();
        ensure!(
            raw.whitelevel.0.len() == 1 || (bayer && raw.whitelevel.0.len() == 4),
            "Unsupported RAW white levels"
        );
        let white = raw.whitelevel.as_bayer_array();
        ensure!(
            black.width > 0
                && black.height > 0
                && black.cpp == 1
                && levels.len() == black.width * black.height
                && levels
                    .iter()
                    .all(|b| b.is_finite() && white.iter().all(|w| w > b)),
            "Invalid RAW black/white levels"
        );
        // The mathematical model estimates read noise on both sides of black.
        let floor = if preserve_shadows { -1.0 } else { 0.0 };
        let mut pixels = Vec::with_capacity(area.width() * area.height());
        for y in area.y()..area.y() + area.height() {
            for x in area.x()..area.x() + area.width() {
                let i = y * raw.width + x;
                let sample = match &raw.data {
                    RawImageData::Integer(data) => f32::from(data[i]),
                    RawImageData::Float(data) => data[i],
                };
                ensure!(sample.is_finite(), "Invalid RAW sample");
                let b = levels[(y % black.height) * black.width + x % black.width];
                pixels.push(((sample - b) / (white[(y % 2) * 2 + x % 2] - b)).clamp(floor, 1.));
            }
        }
        Ok(Self {
            pixels,
            width: area.width(),
            height: area.height(),
            bayer,
        })
    }

    fn blend_with_original(
        self,
        cfa: &CFA,
        colors: &PlaneColor,
        pixels: &mut [u16],
        strength: u8,
        mut reference: Option<&mut Vec<u16>>,
    ) {
        let width = self.width.max(7);
        let height = self.height.max(7);
        // PPG needs a three-pixel border, including for miniature crops.
        let input = if width == self.width && height == self.height {
            self.pixels
        } else {
            (0..height)
                .flat_map(|y| (0..width).map(move |x| (x, y)))
                .map(|(x, y)| {
                    self.pixels[reflect(y as isize, self.height) * self.width
                        + reflect(x as isize, self.width)]
                })
                .collect()
        };
        let input = PixF32::new_with(input, width, height);
        let stride = self.width * 3;
        let mix = |(row, originals): (&mut [u16], &[[f32; 3]]), mut reference: Option<&mut [u16]>| {
            for (i, (pixel, original)) in row.as_chunks_mut::<3>().0.iter_mut().zip(originals).enumerate() {
                let base = original.map(|v| (v.clamp(0., 1.) * 65535.).round() as u16);
                if let Some(before) = reference.as_deref_mut() {
                    before[3 * i..3 * i + 3].copy_from_slice(&base);
                }
                if strength == 0 {
                    *pixel = base;
                } else if strength < 100 {
                    *pixel = openroom_noise_reduction::blend(base, *pixel, strength);
                }
            }
        };
        if let Some(before) = reference.as_deref_mut() {
            before.resize(self.width * self.height * 3, 0);
        }
        // Bound the temporary float RGB and X-Trans green bounds to one strip.
        // PPG needs at least seven input rows even for a one-row tail.
        let margin = if self.bayer { 6 } else { XTRANS_BORDER };
        for start in (0..height - margin).step_by(DEMOSAIC_ROWS) {
            let top = if start == 0 { 0 } else { start + margin };
            let end = (start + DEMOSAIC_ROWS + margin).min(self.height);
            let bottom = (end + margin).min(height);
            let roi = Rect::new(Point::new(0, start), Dim2::new(width, bottom - start));
            let baseline = if self.bayer {
                PPGDemosaic::new().demosaic(&input, cfa, colors, roi)
            } else {
                XTransMarkesteijnDemosaic::new_pass_1().demosaic(&input, cfa, colors, roi)
            };
            let originals = &baseline.pixels()[(top - start) * width..];
            let rows = pixels[top * stride..end * stride].par_chunks_exact_mut(stride)
                .zip(originals.par_chunks_exact(width));
            if let Some(before) = reference.as_deref_mut() {
                rows.zip(before[top * stride..end * stride].par_chunks_exact_mut(stride))
                    .for_each(|(row, dst)| mix(row, Some(dst)));
            } else {
                rows.for_each(|row| mix(row, None));
            }
        }
    }

    fn analytic(&self, cfa: &CFA, colors: &PlaneColor, offset: f32) -> Result<Vec<u16>> {
        use openroom_noise_reduction::denoise_rgb;
        let mut stage = timing::start("denoise-analytic");
        denoise_rgb(&self.pixels, self.width, self.height, &cfa.name, |mut pixels| {
            // Correct only the estimate, never the original used for comparison.
            if offset != 0.0 {
                for (y, row) in pixels.chunks_exact_mut(self.width).enumerate() {
                    let shift = if y % 2 == 0 { offset } else { -offset };
                    for v in row {
                        *v = (*v + (1.0 - *v) * shift).clamp(0.0, 1.0);
                    }
                }
            }
            drop(stage.take());
            let interpolation = timing::start("denoise-demosaic");
            let filtered = Self { pixels, ..*self };
            // Use the same interpolation and rounding as the untreated reference.
            let mut rgb = vec![0; self.width * self.height * 3];
            filtered.blend_with_original(cfa, colors, &mut rgb, 0, None);
            drop(interpolation);
            stage = timing::start("denoise-color");
            rgb
        })
    }
}

// This file belongs to one dialog and is shared only between trials of the same source.
fn cached_pixels(path: &Path, samples: usize) -> Option<Vec<u16>> {
    let mut file = File::open(path).ok()?;
    if file.metadata().ok()?.len() != (samples * 2) as u64 { return None; }
    let mut pixels = Vec::with_capacity(samples);
    let mut bytes = [0u8; 64 * 1024];
    while pixels.len() < samples {
        let count = ((samples - pixels.len()) * 2).min(bytes.len());
        file.read_exact(&mut bytes[..count]).ok()?;
        pixels.extend(bytes[..count].as_chunks::<2>().0.iter().copied().map(u16::from_ne_bytes));
    }
    Some(pixels)
}

pub(super) fn denoise(
    source: &Path,
    destination: &Path,
    crop: bool,
    strength: u8,
    cache: Option<&Path>,
    reference_dng: Option<(&Path, &openroom_develop::Settings)>,
) -> Result<(&'static str, Option<tempfile::TempPath>)> {
    ensure!(strength <= 100, "Invalid denoise strength");
    let decode = timing::start("denoise-decode");
    ensure!(
        source.metadata()?.len() <= 1024 * 1024 * 1024,
        "Photo exceeds 1 GiB"
    );
    let input = RawSource::new(source)?;
    let decoder = rawler::get_decoder(&input)?;
    let params = RawDecodeParams::default();
    let header = decoder.raw_image(&input, &params, true)?;
    ensure!(
        header
            .width
            .checked_mul(header.height)
            .is_some_and(|n| n > 0 && n <= openroom_media::MAX_DEVELOP_PIXELS as usize),
        "Development input exceeds 120 megapixels or is empty"
    );
    let xtrans = matches!(&header.photometric, RawPhotometricInterpretation::Cfa(c) if is_xtrans(&c.cfa));
    ensure!(
        header.cpp == 1 && (xtrans
            || matches!(&header.photometric, RawPhotometricInterpretation::Cfa(c) if c.cfa.width == 2 && c.cfa.height == 2)),
        "ノイズ除去にはBayerまたはX-Trans配列のRAWが必要です。"
    );
    // Some cameras (e.g. EOS D30 in Auto) store no usable as-shot multipliers.
    // Use the editor's whole-frame estimate even for cropped denoise trials.
    let valid_wb = |raw: &RawImage| raw.wb_coeffs[..3].iter().all(|v| v.is_finite() && *v > 0.);
    let estimated = if valid_wb(&header) {
        None
    } else {
        let base = openroom_develop::prepare(source, 384)?;
        openroom_develop::release_raw_source()?;
        base.info.raw.map(|color| color.neutral.map(f32::recip))
    };
    let mut raw = decoder.raw_image(&input, &params, false)?;
    ensure!(
        raw.dim() == header.dim() && raw.cpp == 1,
        "RAW dimensions changed"
    );
    if !valid_wb(&raw) && let Some(wb) = estimated {
        raw.wb_coeffs[..3].copy_from_slice(&wb);
    }
    ensure!(
        valid_wb(&raw)
            && !raw.color_matrix.is_empty()
            && raw
                .color_matrix
                .values()
                .all(|m| m.len() == 9 && m.iter().all(|v| v.is_finite())),
        "Missing three-channel camera color calibration"
    );
    let metadata = decoder.raw_metadata(&input, &params)?;
    let (area, default_crop) = if crop {
        // The standalone --crop benchmark uses the center of the decoder's active area.
        let mut area = raw.active_area.unwrap_or(Rect::new(Point::zero(), raw.dim()));
        ensure!(
            area.width() >= 2
                && area.height() >= 2
                && area.x().saturating_add(area.width()) <= raw.width
                && area.y().saturating_add(area.height()) <= raw.height,
            "Invalid active sensor area"
        );
        let side = 766.min(area.width()).min(area.height());
        area.p.x += (area.width() - side) / 2;
        area.p.y += (area.height() - side) / 2;
        area.d = Dim2::new(side, side);
        (area, None)
    } else {
        let (active, visible) = openroom_develop::denoise_areas(&raw, decoder.format_hint())?;
        // The linear DNG starts at the first processed sample, not the sensor origin.
        (active, Some(visible.adapt(&active)))
    };
    let mut mosaic = Mosaic::from_raw(&raw, area, strength > 0)?;
    ensure!(mosaic.bayer != xtrans, "RAW sensor pattern changed");
    ensure!(!xtrans || area.width().min(area.height()) >= 64, "X-Trans active area too small");
    let offset = if !xtrans && strength > 0 { row_offset(&raw, area) } else { 0.0 };
    raw.data = RawImageData::Integer(Vec::new());
    let RawPhotometricInterpretation::Cfa(config) = &raw.photometric else {
        bail!("Expected a RAW mosaic");
    };
    let cfa = config.cfa.shift(area.x(), area.y());
    drop(decode);
    let samples = area.width() * area.height() * 3;
    let (mut pixels, provider) = if strength == 0 {
        (vec![0; samples], "none")
    } else if let Some(pixels) = cache.and_then(|p| cached_pixels(p, samples)) {
        (pixels, "cached")
    } else {
        let filtered = mosaic.analytic(&cfa, &config.colors, offset)?;
        if let Some(path) = cache && let Ok(mut file) = File::create_new(path) {
            use image::EncodableLayout;
            if file.write_all(filtered.as_slice().as_bytes()).is_err() {
                drop(file);
                let _ = std::fs::remove_file(path);
            }
        }
        (filtered, "analytic")
    };
    let mut reference_pixels = reference_dng.map(|_| Vec::with_capacity(pixels.len()));
    if strength < 100 || reference_pixels.is_some() {
        let _blend = timing::start("denoise-reference-blend");
        if strength > 0 {
            for sample in &mut mosaic.pixels {
                *sample = sample.max(0.0);
            }
        }
        // Mix in camera-linear space before white balance, tone curves and display conversion.
        mosaic.blend_with_original(
            &cfa, &config.colors, &mut pixels, strength, reference_pixels.as_mut(),
        );
    } else {
        drop(mosaic);
    }
    let _encode = timing::start("denoise-dng");
    raw.width = area.width();
    raw.height = area.height();
    raw.cpp = 3;
    raw.bps = 16;
    raw.blackareas.clear();
    raw.active_area = None;
    raw.crop_area = default_crop;
    raw.blacklevel = BlackLevel::zero(1, 1, 3);
    raw.whitelevel = WhiteLevel::new(vec![65535; 3]);
    raw.photometric = RawPhotometricInterpretation::LinearRaw;
    // The development engine fits its tone curve to the camera's embedded JPEG.
    // Keep a small unrotated reference; the DNG orientation applies to every frame.
    let reference = if crop {
        None
    } else {
        decoder
            .preview_image(&input, &params)
            .ok()
            .flatten()
            .or_else(|| decoder.full_image(&input, &params).ok().flatten())
            .map(|image| image.thumbnail(1024, 1024))
    };
    if let Some(((path, settings), original)) = reference_dng.zip(reference_pixels) {
        raw.data = RawImageData::Integer(original);
        // Film grain depends on the file bytes. Use the same encoding as a
        // zero-strength save so the cached original has the same grain.
        let grain = settings.film_look.is_some() && settings.film_grain > 0.;
        let compression = if !grain { DngCompression::Uncompressed } else { DngCompression::Lossless };
        write_linear_dng(File::create_new(path)?, &raw, &metadata, reference.as_ref(), compression)?;
    }
    raw.data = RawImageData::Integer(pixels);
    write_linear_dng(File::create_new(destination)?, &raw, &metadata, reference.as_ref(), DngCompression::Lossless)?;
    // A session immediately reopens the image for both camera matching and
    // full-size rendering. Keep the saved DNG compressed, and use a disposable
    // linear copy for those reads. Missing scratch space must not block a save.
    let preview = if !crop && strength > 0 && cache.is_some() {
        destination.parent().and_then(|dir| {
            let (file, path) = tempfile::Builder::new().suffix(".dng").tempfile_in(dir).ok()?.into_parts();
            write_linear_dng(file, &raw, &metadata, reference.as_ref(), DngCompression::Uncompressed).ok()?;
            Some(path)
        })
    } else {
        None
    };
    Ok((provider, preview))
}

fn write_linear_dng(
    file: File,
    raw: &RawImage,
    metadata: &RawMetadata,
    reference: Option<&image::DynamicImage>,
    compression: DngCompression,
) -> Result<()> {
    let mut writer = BufWriter::new(file);
    let mut dng = DngWriter::new(&mut writer, DNG_VERSION_V1_4)?;
    dng.load_base_tags(raw)?;
    dng.load_metadata(metadata)?;
    let orientation = metadata.exif.orientation
        .filter(|value| (1..=8).contains(value))
        .unwrap_or_else(|| raw.orientation.to_u16().max(1));
    dng.root_ifd_mut().add_tag(ExifTag::Orientation, orientation);
    let mut frame = if let Some(reference) = reference {
        dng.thumbnail(reference)?;
        dng.subframe(0)
    } else {
        dng.subframe_on_root(0)
    };
    frame.raw_image(
        raw,
        CropMode::Best,
        compression,
        DngPhotometricConversion::Original,
        1,
    )?;
    frame.finalize()?;
    if let Some(reference) = reference {
        let mut preview = dng.subframe(1);
        preview.preview(reference, 0.92)?;
        preview.finalize()?;
    }
    dng.close()?;
    writer.flush()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn denoise_row_offset_requires_two_consistent_masked_sections() {
        let strip = Rect::new(Point::new(4, 1), Dim2::new(32, 256));
        let levels = [2032., 2032., 2064., 2064.];
        let mut data = vec![2048; 40 * 257];
        let offset = |data: &[u16], levels: &[f32]| masked_row_offset(data, 40, &strip, levels, 10240.);
        assert_eq!(offset(&data, &levels), -8.0 / 8192.0);
        assert_eq!(offset(&data, &[2032., 2064., 2064., 2064.]), 0.0);
        assert_eq!(offset(&data[..40 * 256], &levels), 0.0);
        for row in data.as_chunks_mut::<40>().0.iter_mut().skip(129).step_by(2) {
            row.fill(2080);
        }
        assert_eq!(offset(&data, &levels), 0.0);
        data.fill(0);
        assert_eq!(offset(&data, &levels), 0.0);
    }

    #[test]
    fn xtrans_requires_the_sensor_pattern_even_after_cropping() {
        let cfa = CFA::new("GGRGGBGGBGGRBRGRBGGGBGGRGGRGGBRBGBRG");
        for y in 0..6 {
            for x in 0..6 {
                assert!(is_xtrans(&cfa.shift(x, y)));
            }
        }
        assert!(!is_xtrans(&CFA::new("RGGB")));
        assert!(!is_xtrans(&CFA::new("GRGGGBGGBGGRBRGRBGGGBGGRGGRGGBRBGBRG")));
    }

    #[test]
    fn xtrans_preview_preserves_corner_samples_for_every_crop_phase() {
        let sensor = CFA::new("GGRGGBGGBGGRBRGRBGGGBGGRGGRGGBRBGBRG");
        let (width, height) = (64, 65);
        let levels = [0.25, 0.5, 0.75];
        for y in 0..6 {
            for x in 0..6 {
                let cfa = sensor.shift(x, y);
                let pixels = (0..width * height)
                    .map(|i| levels[cfa.color_at(i / width, i % width)])
                    .collect();
                let mosaic = Mosaic { pixels, width, height, bayer: false };
                let mut output = vec![0; width * height * 3];
                mosaic.blend_with_original(&cfa, &PlaneColor::default(), &mut output, 0, None);
                for i in [0, width - 1, width * (height - 1), width * height - 1] {
                    assert_eq!(&output[i * 3..i * 3 + 3], &[16384, 32768, 49151], "phase {x},{y}");
                }
            }
        }
    }

    #[test]
    fn strip_demosaic_matches_the_whole_sensor_through_a_one_row_tail() {
        let colors = PlaneColor::default();
        for pattern in ["RGGB", "GRBG", "GBRG", "BGGR", "GGRGGBGGBGGRBRGRBGGGBGGRGGRGGBRBGBRG"] {
            let cfa = CFA::new(pattern);
            let bayer = cfa.width == 2;
            let margin = if bayer { 6 } else { XTRANS_BORDER };
            let (width, height) = (73, 2 * DEMOSAIC_ROWS + margin + 1);
            let mut seed = 37u32;
            let pixels = (0..width * height).map(|_| {
                seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                (seed >> 8) as f32 / 16777216.
            }).collect();
            let input = PixF32::new_with(pixels, width, height);
            let roi = Rect::new(Point::zero(), input.dim());
            let whole = if bayer {
                PPGDemosaic::new().demosaic(&input, &cfa, &colors, roi)
            } else {
                XTransMarkesteijnDemosaic::new_pass_1().demosaic(&input, &cfa, &colors, roi)
            };
            let mosaic = Mosaic { pixels: input.data, width, height, bayer };
            let mut output = vec![32768; width * height * 3];
            let mut reference = Vec::new();
            mosaic.blend_with_original(&cfa, &colors, &mut output, 50, Some(&mut reference));
            for (i, pixel) in whole.pixels().iter().enumerate() {
                let base = pixel.map(|v| (v.clamp(0., 1.) * 65535.).round() as u16);
                assert_eq!(&reference[3 * i..][..3], &base, "{pattern} at {i}");
                assert_eq!(&output[3 * i..][..3], &openroom_noise_reduction::blend(base, [32768; 3], 50));
            }
        }
    }

    #[test]
    fn strength_mixes_linear_channels_for_every_bayer_phase() {
        for pattern in ["RGGB", "GRBG", "GBRG", "BGGR"] {
            let cfa = CFA::new(pattern);
            for (width, height) in [(3, 2), (15, 9)] {
                let values = [0.2, 0.4, 0.6];
                for amount in [0, 50, 100] {
                    let samples = (0..width * height)
                        .map(|i| values[cfa.color_at(i / width, i % width)])
                        .collect();
                    let mosaic = Mosaic {
                        pixels: samples,
                        width,
                        height,
                        bayer: true,
                    };
                    let mut output = vec![65535; width * height * 3];
                    let mut reference = Vec::new();
                    mosaic.blend_with_original(
                        &cfa, &PlaneColor::default(), &mut output, amount, Some(&mut reference),
                    );
                    assert_eq!(reference.len(), output.len());
                    for (sample, value) in reference.iter().zip(values.into_iter().cycle()) {
                        assert!((f32::from(*sample) - value * 65535.).abs() <= 1.);
                    }
                    for (pixel, base) in output.as_chunks::<3>().0.iter().zip(reference.as_chunks::<3>().0) {
                        assert_eq!(*pixel, openroom_noise_reduction::blend(*base, [65535; 3], amount));
                    }
                }
            }
        }
    }
}
