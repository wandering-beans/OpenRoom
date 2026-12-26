//! Read only the saved composite. Seek past layers and keep the source sample depth.
use crate::{MAX_ICC_BYTES, develop_input::DecodedPhoto};
use anyhow::{Context, Result, ensure};
use flate2::{Decompress, FlushDecompress, Status};
use image::{DynamicImage, ImageBuffer, Luma, Pixel, Rgb};
use std::{
    fs::File,
    io::{BufRead, BufReader, Read, Seek, SeekFrom},
    path::Path,
};

fn integer(input: &mut impl Read, bytes: usize) -> Result<u64> {
    let mut value = [0; 8];
    input.read_exact(&mut value[8 - bytes..])?;
    Ok(u64::from_be_bytes(value))
}

fn section(input: &mut BufReader<File>, bytes: usize, limit: u64) -> Result<u64> {
    let length = integer(input, bytes)?;
    let end = input
        .stream_position()?
        .checked_add(length)
        .context("PSD section overflow")?;
    ensure!(end <= limit, "Truncated PSD section");
    Ok(end)
}

fn resources(input: &mut BufReader<File>, limit: u64) -> Result<Option<Vec<u8>>> {
    let end = section(input, 4, limit)?;
    let mut icc = None;
    while input.stream_position()? < end {
        let mut signature = [0; 4];
        input.read_exact(&mut signature)?;
        ensure!(
            matches!(&signature, b"8BIM" | b"MeSa" | b"AgHg" | b"PHUT" | b"DCSR"),
            "Invalid PSD resource signature"
        );
        let id = integer(input, 2)?;
        // Pascal name and resource data are padded to an even length.
        let name = integer(input, 1)? as i64;
        input.seek_relative(name | 1)?;
        let size = integer(input, 4)?;
        ensure!(
            input.stream_position()? + size + size % 2 <= end,
            "Truncated PSD resource"
        );
        if id == 1039 && &signature == b"8BIM" {
            ensure!(size <= MAX_ICC_BYTES as u64, "ICC exceeds 16 MiB");
            let mut data = vec![0; size as usize];
            input.read_exact(&mut data)?;
            icc = Some(data);
        } else {
            input.seek_relative(size as i64)?;
        }
        input.seek_relative((size % 2) as i64)?;
    }
    Ok(icc)
}

fn read_rle(input: &mut BufReader<File>, data: &mut [u8], row: usize, word: usize) -> Result<()> {
    let mut sizes = vec![0; data.len() / row * word];
    input.read_exact(&mut sizes)?;
    let mut sizes = sizes.as_slice();
    for decoded in data.chunks_exact_mut(row) {
        let mut encoded = input.by_ref().take(integer(&mut sizes, word)?);
        let mut rest = decoded;
        while encoded.limit() > 0 {
            let code = integer(&mut encoded, 1)? as i8;
            if code == -128 {
                continue;
            }
            let n = usize::from(code.unsigned_abs()) + 1;
            let (run, tail) = rest
                .split_at_mut_checked(n)
                .context("PSD run exceeds row length")?;
            if code < 0 {
                run.fill(integer(&mut encoded, 1)? as u8);
            } else {
                encoded.read_exact(run)?;
            }
            rest = tail;
        }
        ensure!(rest.is_empty(), "Short PSD row");
    }
    Ok(())
}

// Some writers emit one stream per channel, others one stream for all channels.
// A spare output byte lets the decoder verify the trailer even when the last row is full.
fn inflate(input: &mut impl BufRead, out: &mut [u8], zlib: bool) -> Result<usize> {
    let mut decoder = Decompress::new(zlib);
    loop {
        let before = decoder.total_in();
        let offset = decoder.total_out() as usize;
        let status =
            decoder.decompress(input.fill_buf()?, &mut out[offset..], FlushDecompress::None)?;
        let read = (decoder.total_in() - before) as usize;
        input.consume(read);
        let written = decoder.total_out() as usize;
        ensure!(written < out.len(), "Oversized PSD ZIP stream");
        if status == Status::StreamEnd {
            return Ok(written);
        }
        ensure!(read > 0 || written > offset, "Incomplete PSD ZIP stream");
    }
}

fn read_zip(input: &mut BufReader<File>, out: &mut [u8], plane: usize) -> Result<()> {
    let expected = out.len() - 1;
    let mut offset = 0;
    while offset < expected {
        let start = input.stream_position()?;
        let size = inflate(input, &mut out[offset..], true).or_else(|_| {
            // Older writers also use raw DEFLATE.
            input.seek(SeekFrom::Start(start))?;
            inflate(input, &mut out[offset..], false)
        })?;
        ensure!(
            size == plane || size == expected,
            "Invalid PSD ZIP channel size"
        );
        offset += size;
    }
    Ok(())
}

fn undo_prediction(data: &mut [u8], row_bytes: usize, depth: usize) {
    let mut scratch = Vec::new();
    for row in data.chunks_exact_mut(row_bytes) {
        if depth == 16 {
            let mut previous = 0u16;
            for pair in row.as_chunks_mut::<2>().0 {
                previous = u16::from_be_bytes(*pair).wrapping_add(previous);
                *pair = previous.to_be_bytes();
            }
        } else {
            for i in 1..row.len() {
                row[i] = row[i].wrapping_add(row[i - 1]);
            }
            if depth == 32 {
                scratch.clear();
                scratch.extend_from_slice(row);
                let width = row_bytes / 4;
                for (x, pixel) in row.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                    *pixel = std::array::from_fn(|byte| scratch[byte * width + x]);
                }
            }
        }
    }
}

fn interleave<P: Pixel>(
    width: u32,
    height: u32,
    sample: impl Fn(usize, usize) -> P::Subpixel,
) -> ImageBuffer<P, Vec<P::Subpixel>> {
    let mut buffer = ImageBuffer::<P, _>::new(width, height);
    for (i, pixel) in buffer.pixels_mut().enumerate() {
        for (channel, out) in pixel.channels_mut().iter_mut().enumerate() {
            *out = sample(i, channel);
        }
    }
    buffer
}

pub fn decode(path: &Path, check: fn(u32, u32) -> Result<()>) -> Result<DecodedPhoto> {
    let file = File::open(path)?;
    let limit = file.metadata()?.len();
    let mut input = BufReader::new(file);
    let mut signature = [0; 4];
    input.read_exact(&mut signature)?;
    ensure!(&signature == b"8BPS", "Invalid Photoshop header");
    let word = match integer(&mut input, 2)? {
        1 => 2,
        2 => 4,
        _ => anyhow::bail!("Invalid Photoshop version"),
    };
    input.seek_relative(6)?;
    let channels = integer(&mut input, 2)? as usize;
    let height = integer(&mut input, 4)? as u32;
    let width = integer(&mut input, 4)? as u32;
    check(width, height)?;
    let depth = integer(&mut input, 2)? as usize;
    let mode = integer(&mut input, 2)?;
    let colors = match (mode, depth) {
        (0, 1) | (2, 8) if channels == 1 => 1,
        (1, 8 | 16 | 32) => 1,
        (3, 8 | 16 | 32) => 3,
        _ => anyhow::bail!("Unsupported PSD color mode or depth"),
    };
    ensure!(
        (colors..=16).contains(&channels),
        "Invalid PSD channel count"
    );
    let color_end = section(&mut input, 4, limit)?;
    let mut palette = [0; 768];
    if mode == 2 {
        ensure!(
            color_end - input.stream_position()? >= 768,
            "Missing PSD palette"
        );
        input.read_exact(&mut palette)?;
    }
    input.seek(SeekFrom::Start(color_end))?;
    let icc = resources(&mut input, limit)?;
    let layers_end = section(&mut input, 2 * word, limit)?;
    // A negative layer count marks a saved transparency channel with a white matte.
    let matted = input.stream_position()? < layers_end
        && section(&mut input, 2 * word, layers_end)? >= input.stream_position()? + 2
        && (integer(&mut input, 2)? as i16) < 0;
    input.seek(SeekFrom::Start(layers_end))?;
    let compression = integer(&mut input, 2)?;
    let row = (width as usize * depth).div_ceil(8);
    let plane = row * height as usize;
    let size = plane
        .checked_mul(channels)
        .context("PSD allocation overflow")?;
    ensure!(size <= 1024 * 1024 * 1024, "PSD composite exceeds 1 GiB");
    let remaining = limit.saturating_sub(input.stream_position()?) as usize;
    let minimum = match compression {
        0 => size,
        1 => height as usize * channels * (word + 2),
        2 | 3 => 1,
        _ => anyhow::bail!("Unsupported PSD compression"),
    };
    ensure!(remaining >= minimum, "Truncated PSD composite");
    let mut data = vec![0u8; size + 1];
    match compression {
        0 => input.read_exact(&mut data[..size])?,
        1 => read_rle(&mut input, &mut data[..size], row, word)?,
        _ => {
            read_zip(&mut input, &mut data, plane)?;
            if compression == 3 {
                undo_prediction(&mut data[..size], row, depth);
            }
        }
    }
    let index = |x: u32, y: u32| y as usize * width as usize + x as usize;
    let alpha = channels > colors;
    let image = match (mode, depth) {
        (0, _) => DynamicImage::ImageLuma8(ImageBuffer::from_fn(width, height, |x, y| {
            let b = data[y as usize * row + x as usize / 8];
            Luma([if b & (128 >> (x % 8)) == 0 { 255 } else { 0 }])
        })),
        (2, _) => DynamicImage::ImageRgb8(ImageBuffer::from_fn(width, height, |x, y| {
            let i = data[index(x, y)] as usize;
            Rgb([palette[i], palette[i + 256], palette[i + 512]])
        })),
        (_, 8) => {
            if matted && alpha {
                for i in 0..plane {
                    let a = data[colors * plane + i];
                    if !matches!(a, 0 | 255) {
                        let scale = 255. / f64::from(a);
                        for c in 0..colors {
                            let value = &mut data[c * plane + i];
                            *value = (f64::from(*value) * scale + 255. * (1. - scale)) as u8;
                        }
                    }
                }
            }
            let sample = |i: usize, c: usize| data[c * plane + i];
            match (colors, alpha) {
                (1, false) => DynamicImage::ImageLuma8(interleave(width, height, sample)),
                (1, true) => DynamicImage::ImageLumaA8(interleave(width, height, sample)),
                (_, false) => DynamicImage::ImageRgb8(interleave(width, height, sample)),
                (_, true) => DynamicImage::ImageRgba8(interleave(width, height, sample)),
            }
        }
        (_, 16) => {
            let words = data.as_chunks::<2>().0;
            let sample = |i: usize, c: usize| u16::from_be_bytes(words[c * plane / 2 + i]);
            match (colors, alpha) {
                (1, false) => DynamicImage::ImageLuma16(interleave(width, height, sample)),
                (1, true) => DynamicImage::ImageLumaA16(interleave(width, height, sample)),
                (_, false) => DynamicImage::ImageRgb16(interleave(width, height, sample)),
                (_, true) => DynamicImage::ImageRgba16(interleave(width, height, sample)),
            }
        }
        _ => {
            let words = data.as_chunks::<4>().0;
            let sample = |i: usize, c: usize| {
                let channel = if colors == 1 { usize::from(c == 3) } else { c };
                f32::from_be_bytes(words[channel * plane / 4 + i])
            };
            if alpha {
                DynamicImage::ImageRgba32F(interleave(width, height, sample))
            } else {
                DynamicImage::ImageRgb32F(interleave(width, height, sample))
            }
        }
    };
    Ok(DecodedPhoto {
        image,
        raw: None,
        linear: depth == 32,
        icc,
    })
}
#[cfg(test)]
mod tests {
    use super::*;
    fn fixture(depth: u16, compression: u16, values: &[u8]) -> Vec<u8> {
        let mut bytes = b"8BPS".to_vec();
        bytes.extend(1u16.to_be_bytes());
        bytes.extend([0; 6]);
        bytes.extend(3u16.to_be_bytes());
        bytes.extend(1u32.to_be_bytes());
        bytes.extend(2u32.to_be_bytes());
        bytes.extend(depth.to_be_bytes());
        bytes.extend(3u16.to_be_bytes());
        bytes.extend([0; 12]);
        bytes.extend(compression.to_be_bytes());
        bytes.extend(values);
        bytes
    }
    #[test]
    fn composites_keep_sub_8bit_values_and_hdr_headroom() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("precision.psd");
        let values: Vec<u8> = [10000u16, 10001, 20000, 20001, 30000, 30001]
            .into_iter()
            .flat_map(u16::to_be_bytes)
            .collect();
        for compression in [0, 2, 3] {
            let mut raw = values.clone();
            if compression == 3 {
                for row in raw.as_chunks_mut::<4>().0 {
                    let a = u16::from_be_bytes([row[0], row[1]]);
                    let b = u16::from_be_bytes([row[2], row[3]]);
                    row[2..].copy_from_slice(&b.wrapping_sub(a).to_be_bytes());
                }
            }
            if compression > 0 {
                use std::io::Write;
                let mut encoder = flate2::write::ZlibEncoder::new(Vec::new(), Default::default());
                encoder.write_all(&raw).unwrap();
                raw = encoder.finish().unwrap();
            }
            std::fs::write(&path, fixture(16, compression, &raw)).unwrap();
            let decoded = decode(&path, crate::check_dimensions)
                .unwrap()
                .image
                .into_rgba32f();
            assert!(decoded.get_pixel(1, 0)[0] > decoded.get_pixel(0, 0)[0]);
            assert!((decoded.get_pixel(0, 0)[0] - 10000. / 65535.).abs() < 1e-7);
        }
        let values: Vec<u8> = [0.5f32, 2., 0.4, 3., 0.3, 4.]
            .into_iter()
            .flat_map(f32::to_be_bytes)
            .collect();
        std::fs::write(&path, fixture(32, 0, &values)).unwrap();
        let decoded = decode(&path, crate::check_dimensions).unwrap();
        assert!(decoded.linear);
        assert_eq!(decoded.image.into_rgba32f().get_pixel(1, 0)[2], 4.);
        let mut broken = fixture(16, 0, &[0; 3]);
        std::fs::write(&path, &broken).unwrap();
        assert!(decode(&path, crate::check_dimensions).is_err());
        broken[24..26].copy_from_slice(&4u16.to_be_bytes());
        std::fs::write(&path, broken).unwrap();
        assert!(decode(&path, crate::check_dimensions).is_err());
    }

    #[test]
    fn bitmap_padding_indexed_palette_and_matted_alpha() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("modes.psd");
        let read = |bytes| {
            std::fs::write(&path, bytes).unwrap();
            decode(&path, crate::check_dimensions).unwrap().image
        };
        let mut bitmap = fixture(1, 0, &[0x81, 0x80]);
        bitmap[12..14].copy_from_slice(&1u16.to_be_bytes());
        bitmap[18..22].copy_from_slice(&9u32.to_be_bytes());
        bitmap[24..26].copy_from_slice(&0u16.to_be_bytes());
        assert_eq!(
            read(bitmap).into_luma8().as_raw(),
            &[0, 255, 255, 255, 255, 255, 255, 0, 0]
        );

        let mut indexed = fixture(8, 1, &[0, 3, 1, 0, 1]);
        indexed[12..14].copy_from_slice(&1u16.to_be_bytes());
        indexed[24..26].copy_from_slice(&2u16.to_be_bytes());
        indexed[26..30].copy_from_slice(&768u32.to_be_bytes());
        let mut palette = [0; 768];
        palette[0] = 255;
        palette[257] = 255;
        indexed.splice(30..30, palette);
        assert_eq!(read(indexed).into_rgb8().as_raw(), &[255, 0, 0, 0, 255, 0]);

        let mut rgba = fixture(8, 0, &[255, 25, 127, 26, 127, 27, 128, 255]);
        rgba[12..14].copy_from_slice(&4u16.to_be_bytes());
        rgba[34..38].copy_from_slice(&6u32.to_be_bytes());
        rgba.splice(38..38, [0, 0, 0, 2, 255, 255]);
        assert_eq!(
            read(rgba).into_rgba8().as_raw(),
            &[255, 0, 0, 128, 25, 26, 27, 255]
        );
    }

    #[test]
    fn grayscale_removes_white_matte_only_for_marked_partial_alpha() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("gray.psd");
        let mut gray = fixture(8, 0, &[127, 191, 42, 88, 128, 128, 0, 255]);
        gray[12..14].copy_from_slice(&2u16.to_be_bytes());
        gray[18..22].copy_from_slice(&4u32.to_be_bytes());
        gray[24..26].copy_from_slice(&1u16.to_be_bytes());
        gray[34..38].copy_from_slice(&6u32.to_be_bytes());
        gray.splice(38..38, [0, 0, 0, 2, 255, 255]);
        for (count, expected) in [
            (-1i16, [0, 128, 127, 128, 42, 0, 88, 255]),
            (1, [127, 128, 191, 128, 42, 0, 88, 255]),
        ] {
            gray[42..44].copy_from_slice(&count.to_be_bytes());
            std::fs::write(&path, &gray).unwrap();
            let image = decode(&path, crate::check_dimensions).unwrap().image;
            assert_eq!(image.as_luma_alpha8().unwrap().as_raw(), &expected);
        }
    }

    #[test]
    fn per_channel_float_prediction_keeps_big_endian_values() {
        use std::io::Write;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("predicted.psd");
        for zlib in [false, true] {
            let mut data = fixture(32, 3, &[]);
            for v in [1., 2., 3.] {
                let a = f32::to_be_bytes(v);
                let b = f32::to_be_bytes(v + 0.25);
                let mut row: Vec<_> = (0..4).flat_map(|i| [a[i], b[i]]).collect();
                for i in (1..row.len()).rev() {
                    row[i] = row[i].wrapping_sub(row[i - 1]);
                }
                if zlib {
                    let mut zip = flate2::write::ZlibEncoder::new(&mut data, Default::default());
                    zip.write_all(&row).unwrap();
                    zip.finish().unwrap();
                } else {
                    let mut zip = flate2::write::DeflateEncoder::new(&mut data, Default::default());
                    zip.write_all(&row).unwrap();
                    zip.finish().unwrap();
                }
            }
            std::fs::write(&path, &data).unwrap();
            let image = decode(&path, crate::check_dimensions).unwrap().image;
            assert_eq!(
                image.into_rgb32f().as_raw(),
                &[1., 2., 3., 1.25, 2.25, 3.25]
            );
            data.pop();
            std::fs::write(&path, data).unwrap();
            assert!(decode(&path, crate::check_dimensions).is_err());
        }
    }
}
