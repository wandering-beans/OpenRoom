pub mod develop_input;
pub use openroom_photo_files::{FileVersion, RAW_EXTENSIONS};
pub mod metadata;
mod photoshop_input;
pub mod preview;
// Shared bounded media rendering; no desktop or OS UI dependencies.
use anyhow::{Context, Result, ensure};
use image::{
    DynamicImage, ImageDecoder, ImageEncoder,
    metadata::{Cicp, Orientation},
};
use serde::{Deserialize, Serialize};
use std::path::Path;

// Allows 102 MP sensors with optical margins. A full RGBA32F buffer stays below 2 GiB.
pub const MAX_DEVELOP_PIXELS: u64 = 120_000_000;

pub fn is_raw(source: &Path) -> bool {
    source
        .extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| RAW_EXTENSIONS.contains(&ext.to_ascii_lowercase().as_str()))
}

/// Pick a decoder by content for rendered photos. Camera RAW keeps its own TIFF/ISO-BMFF routing.
pub fn source_format(path: &Path) -> Result<String> {
    use std::io::{ErrorKind, Read};
    let extension = path.extension().and_then(|s| s.to_str()).unwrap_or("").to_ascii_lowercase();
    if !matches!(
        extension.as_str(),
        "jpg" | "jpeg" | "png" | "heic" | "heif" | "hif" | "avif" | "tif" | "tiff"
    ) {
        return Ok(extension);
    }
    let mut header = [0; 12];
    match std::fs::File::open(path)?.read_exact(&mut header) {
        Ok(()) => {}
        Err(error) if error.kind() == ErrorKind::UnexpectedEof => return Ok(extension),
        Err(error) => return Err(error.into()),
    }
    let format = match image::guess_format(&header) {
        Ok(image::ImageFormat::Jpeg) => "jpeg",
        Ok(image::ImageFormat::Png) => "png",
        Ok(image::ImageFormat::Tiff) => "tiff",
        Ok(image::ImageFormat::Avif) => "avif",
        // libheif reports generic HEIF brands (mif1/mif2) as MayBe.
        _ if matches!(libheif_rs::check_file_type(&header),
            libheif_rs::FileTypeResult::Supported | libheif_rs::FileTypeResult::MayBe
        ) => "heif",
        _ => return Ok(extension),
    };
    Ok(format.into())
}

#[derive(Debug, Serialize, Deserialize)]
pub struct RenderInfo {
    pub width: usize,
    pub height: usize,
    pub render_width: usize,
    pub render_height: usize,
    pub source_kind: String,
}

pub fn render(source: &Path, destination: &Path, bound: u32) -> Result<RenderInfo> {
    let (thumb, info) = preview_pixels(source, &source_format(source)?, bound, |_, _| None)?;
    write_preview(destination, &thumb.into_rgba8())?;
    Ok(info)
}

/// The library can keep pixels in memory and accelerate the resize. Both routes
/// decode profiles and handle alpha before handing the image to the resizer.
pub fn preview_pixels(
    source: &Path,
    format: &str,
    bound: u32,
    accelerate: impl FnOnce(&DynamicImage, u32) -> Option<image::RgbaImage>,
) -> Result<(DynamicImage, RenderInfo)> {
    ensure!((1..=4096).contains(&bound), "Invalid render size");
    ensure!(
        std::fs::metadata(source)?.len() <= 1024 * 1024 * 1024,
        "Media exceeds 1 GiB decoding limit"
    );
    let raw_source = RAW_EXTENSIONS.contains(&format);
    let (image, kind) = match format {
        _ if raw_source => raw(source, bound, true)?,
        "heic" | "heif" | "hif" | "avif" => {
            (heif(source, bound, None)?, "heif-avif-primary-or-thumbnail")
        }
        "jpg" | "jpeg" | "png" | "tif" | "tiff" => (raster(source, format)?, "raster-first-image"),
        "psd" | "psb" => (raster(source, format)?, "photoshop-saved-composite"),
        _ => anyhow::bail!("Unsupported media format: {format}"),
    };
    let (width, height) = (image.width(), image.height());
    let thumb = if raw_source {
        let limit = bound.min(width.max(height));
        image.thumbnail(limit, limit)
    } else {
        raster_preview(image, bound, accelerate)?
    };
    let info = RenderInfo {
        width: width as usize,
        height: height as usize,
        render_width: thumb.width() as usize,
        render_height: thumb.height() as usize,
        source_kind: kind.into(),
    };
    Ok((thumb, info))
}

fn float_raster(color: image::ColorType) -> bool {
    matches!(color, image::ColorType::Rgb32F | image::ColorType::Rgba32F)
}

fn scale_rgb_by_alpha(image: &mut DynamicImage, premultiply: bool) {
    fn integer<T: image::Primitive + Into<u32> + TryFrom<u32>, const N: usize>(
        pixels: &mut [T],
        premultiply: bool,
    ) {
        let max = T::DEFAULT_MAX_VALUE.into();
        for pixel in pixels.as_chunks_mut::<N>().0 {
            let a = pixel[N - 1].into();
            if a == max {
                continue;
            }
            if a == 0 {
                pixel.fill(T::DEFAULT_MIN_VALUE);
                continue;
            }
            let (mul, div) = if premultiply { (a, max) } else { (max, a) };
            for value in &mut pixel[..N - 1] {
                let scaled = ((*value).into() * mul + div / 2) / div;
                *value = T::try_from(scaled).unwrap_or(T::DEFAULT_MAX_VALUE);
            }
        }
    }
    let pixels = match image {
        DynamicImage::ImageRgba8(p) => return integer::<_, 4>(p, premultiply),
        DynamicImage::ImageRgba16(p) => return integer::<_, 4>(p, premultiply),
        DynamicImage::ImageLumaA8(p) => return integer::<_, 2>(p, premultiply),
        DynamicImage::ImageLumaA16(p) => return integer::<_, 2>(p, premultiply),
        DynamicImage::ImageRgba32F(p) => p,
        _ => return,
    };
    for pixel in pixels.pixels_mut() {
        let a = pixel[3];
        if !a.is_finite() || a <= 0. {
            pixel.0 = [0.; 4];
        } else if a >= 1. {
            pixel[3] = 1.;
        } else {
            for value in &mut pixel.0[..3] {
                *value = if premultiply { *value * a } else { *value / a };
            }
        }
    }
}

fn raster_preview(
    mut image: DynamicImage,
    bound: u32,
    accelerate: impl FnOnce(&DynamicImage, u32) -> Option<image::RgbaImage>,
) -> Result<DynamicImage> {
    let edge = image.width().max(image.height());
    if edge > bound {
        // Both filters average channels independently, so weight colors by coverage.
        scale_rgb_by_alpha(&mut image, true);
        // thumbnail adds 0.5 to floats. Its u32 sums can also overflow above 256²
        // 16-bit pixels per box, so leave room for rounding the shorter edge.
        image = if let Some(resized) = accelerate(&image, bound) {
            DynamicImage::ImageRgba8(resized)
        } else if float_raster(image.color()) || edge > 128 * bound {
            image.resize(bound, bound, image::imageops::FilterType::Triangle)
        } else {
            image.thumbnail(bound, bound)
        };
        scale_rgb_by_alpha(&mut image, false);
    }
    if image.color_space() == Cicp::SRGB_LINEAR {
        image.convert_color_space(Cicp::SRGB, Default::default(), image::ColorType::Rgba8)?;
    }
    Ok(image)
}

/// Lossless preview encoding favors interaction latency over compression ratio.
pub fn write_preview(destination: &Path, pixels: &image::RgbaImage) -> Result<()> {
    let file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(destination)?;
    let mut output = std::io::BufWriter::new(file);
    if destination.extension().is_some_and(|ext| ext == "tif") {
        // Library imports immediately decode this intermediate again; compression is wasted work.
        image::codecs::tiff::TiffEncoder::new(&mut output).write_image(
            pixels.as_raw(), pixels.width(), pixels.height(), image::ExtendedColorType::Rgba8,
        )?;
    } else {
        encode_preview(&mut output, pixels)?;
    }
    std::io::Write::flush(&mut output)?;
    Ok(())
}

/// Large editor previews are read immediately by the webview. Store opaque pixels in
/// lossless RGB so the transient working cache needs neither deflate nor an alpha plane.
pub fn write_display_preview(destination: &Path, pixels: image::RgbaImage) -> Result<()> {
    use std::io::Write;
    let file = std::fs::File::create_new(destination)?;
    let mut output = std::io::BufWriter::with_capacity(256 * 1024, file);
    encode_display_preview(&mut output, pixels)?;
    output.flush()?;
    Ok(())
}

/// Drop alpha only for consumers that already require RGB. Preserve the color space.
pub fn into_preview_rgb(pixels: image::RgbaImage) -> Result<image::RgbImage> {
    use rayon::prelude::*;
    let (width, height) = pixels.dimensions();
    let color = pixels.color_space();
    let mut bytes = pixels.into_raw();
    // The first three pixels make room for one more RGB pixel. Each subsequent
    // batch fits entirely before its unread RGBA source, so workers cannot overlap it.
    let count = width as usize * height as usize;
    let mut start = count.min(3);
    for i in 1..start {
        bytes.copy_within(i * 4..i * 4 + 3, i * 3);
    }
    while start < count {
        let end = (start * 4 / 3).min(count);
        let (written, unread) = bytes.split_at_mut(start * 4);
        let rgb = written[start * 3..end * 3].as_chunks_mut::<3>().0;
        let rgba = unread[..(end - start) * 4].as_chunks::<4>().0;
        rgb.par_iter_mut().zip(rgba).with_min_len(128 * 1024).for_each(|(dst, src)| {
            *dst = [src[0], src[1], src[2]];
        });
        start = end;
    }
    bytes.truncate(count * 3);
    let mut rgb = image::RgbImage::from_raw(width, height, bytes).context("Invalid RGB frame")?;
    rgb.set_color_space(color)?;
    Ok(rgb)
}

pub fn encode_display_preview(output: impl std::io::Write, pixels: image::RgbaImage) -> Result<()> {
    use image::codecs::png::{CompressionType, FilterType, PngEncoder};
    use rayon::prelude::*;
    let encoder = PngEncoder::new_with_quality(output, CompressionType::Uncompressed, FilterType::NoFilter);
    let (width, height) = pixels.dimensions();
    if pixels.as_raw().par_chunks(256 * 1024).all(|block| {
        block.as_chunks::<4>().0.iter().fold(true, |opaque, p| opaque & (p[3] == 255))
    }) {
        let rgb = into_preview_rgb(pixels)?;
        encoder.write_image(rgb.as_raw(), width, height, image::ExtendedColorType::Rgb8)?;
    } else {
        encoder.write_image(pixels.as_raw(), width, height, image::ExtendedColorType::Rgba8)?;
    }
    Ok(())
}

/// The interactive preview uses the same lossless encoding without writing a cache file.
pub fn encode_preview(output: impl std::io::Write, pixels: &image::RgbaImage) -> Result<()> {
    encode_png(output, pixels, pixels.width(), pixels.height(), image::ExtendedColorType::Rgba8)
}

pub fn encode_rgb_preview(output: impl std::io::Write, pixels: &image::RgbImage) -> Result<()> {
    encode_png(output, pixels, pixels.width(), pixels.height(), image::ExtendedColorType::Rgb8)
}

fn encode_png(output: impl std::io::Write, pixels: &[u8], width: u32, height: u32, color: image::ExtendedColorType) -> Result<()> {
    image::codecs::png::PngEncoder::new_with_quality(
        output,
        image::codecs::png::CompressionType::Fast,
        image::codecs::png::FilterType::Sub,
    )
    .write_image(pixels, width, height, color)?;
    Ok(())
}

fn check_dimensions(width: u32, height: u32) -> Result<()> {
    ensure!(
        width > 0 && height > 0 && u64::from(width) * u64::from(height) <= 150_000_000,
        "Image dimensions exceed 150 megapixels or are empty"
    );
    Ok(())
}

// Library renders can share a process. Bound the total decoder fan-out there,
// and avoid creating a pair of Rayon threads for every JPEG and PNG.
fn decoder_pool() -> Result<&'static rayon::ThreadPool> {
    static POOL: std::sync::LazyLock<Result<rayon::ThreadPool, rayon::ThreadPoolBuildError>> =
        std::sync::LazyLock::new(|| rayon::ThreadPoolBuilder::new().num_threads(2).build());
    POOL.as_ref().map_err(|error| anyhow::anyhow!("Decoder threads: {error}"))
}

fn raster(path: &Path, format: &str) -> Result<DynamicImage> {
    decoder_pool()?.install(|| {
        let mut photo = develop_input::raster(path, format, check_dimensions)?;
        if let Some(icc) = &photo.icc {
            apply_icc(&mut photo.image, icc)?;
        }
        if photo.linear {
            photo.image.set_color_space(Cicp::SRGB_LINEAR)?;
        }
        Ok(photo.image)
    })
}

fn raster_decoder(path: &Path, format: &str) -> Result<Box<dyn ImageDecoder>> {
    use image::codecs::{jpeg::JpegDecoder, png::PngDecoder, tiff::TiffDecoder};
    let file = std::io::BufReader::new(std::fs::File::open(path)?);
    Ok(match format {
        "tif" | "tiff" => Box::new(TiffDecoder::new(file)?),
        "png" => Box::new(PngDecoder::with_limits(file, image::Limits::default())?),
        "jpg" | "jpeg" => Box::new(JpegDecoder::new(file)?),
        _ => anyhow::bail!("Unsupported raster format: {format}"),
    })
}

fn set_raster_limits(decoder: &mut impl ImageDecoder) -> Result<()> {
    let mut limits = image::Limits::default();
    // TIFF charges the output buffer against its budget before decoding any strips.
    let bytes = decoder.total_bytes();
    ensure!(bytes <= MAX_DEVELOP_PIXELS * 16, "Decoded image exceeds working buffer limit");
    limits.max_alloc = Some((bytes + 64 * 1024 * 1024).max(512 * 1024 * 1024));
    decoder.set_limits(limits)?;
    Ok(())
}

const MAX_ICC_BYTES: usize = 16 * 1024 * 1024;

// image hides ExtraSamples and treats unreadable ICC tags as absent. Inspect only
// the first directory's fixed-size entries, without loading other tag payloads.
fn tiff_tags(path: &Path) -> Result<(bool, Option<Vec<u8>>)> {
    use rawler::{
        bits::Endian,
        formats::tiff::reader::{EndianReader, ReadByteOrder},
        tags::ExifTag,
    };
    use std::io::Read;
    let mut file = std::io::BufReader::new(std::fs::File::open(path)?);
    let mut marker = [0; 2];
    file.read_exact(&mut marker)?;
    let order = match &marker {
        b"II" => Endian::Little,
        b"MM" => Endian::Big,
        _ => anyhow::bail!("Invalid TIFF byte order"),
    };
    let mut reader = EndianReader::new(&mut file, order);
    let big = match reader.read_u16()? {
        42 => false,
        43 => true,
        _ => anyhow::bail!("Invalid TIFF header"),
    };
    let word = |reader: &mut dyn ReadByteOrder| {
        if big {
            reader.read_u64()
        } else {
            reader.read_u32().map(u64::from)
        }
    };
    if big {
        reader.read_u32()?;
    }
    let offset = word(&mut reader)?;
    reader.goto(offset.try_into()?)?;
    let count = if big {
        reader.read_u64()?
    } else {
        u64::from(reader.read_u16()?)
    };
    let mut associated = false;
    let mut profile = None;
    for _ in 0..count {
        let tag = reader.read_u16()?;
        let kind = reader.read_u16()?;
        let len = word(&mut reader)?;
        if tag == ExifTag::ExtraSamples as u16 {
            // An RGBA TIFF stores one inline SHORT, 1 for associated or 2 for straight.
            let mut inline = [0; 8];
            reader.read_u8_into(&mut inline[..if big { 8 } else { 4 }])?;
            associated = kind == 3 && len == 1 && order.read_u16(&inline, 0) == 1;
            continue;
        }
        let offset = word(&mut reader)?;
        if tag == ExifTag::IccProfile as u16 {
            ensure!(profile.is_none(), "Duplicate TIFF ICC profile");
            // Both BYTE and UNDEFINED carry the raw 128-byte header and profile data.
            ensure!(matches!(kind, 1 | 7) && len >= 128, "Invalid TIFF ICC tag");
            ensure!(len <= MAX_ICC_BYTES as u64, "ICC exceeds 16 MiB");
            profile = Some((offset, len));
        }
    }
    let Some((offset, len)) = profile else {
        return Ok((associated, None));
    };
    reader.goto(offset.try_into().context("Invalid ICC offset")?)?;
    let mut icc = vec![0; len as usize];
    reader
        .read_u8_into(&mut icc)
        .context("Cannot read embedded ICC profile")?;
    Ok((associated, Some(icc)))
}

/// HP's widely embedded sRGB IEC61966-2.1 uses rounded matrix coefficients.
/// Recognize the complete profile, not an editable description or device tag.
/// A needless round trip can lose a code value in dark 8-bit channels.
pub fn standard_srgb(icc: &[u8]) -> bool {
    if icc.len() != 3144 || &icc[48..56] != b"IEC sRGB" {
        return false;
    }
    let mut crc = flate2::Crc::new();
    crc.update(icc);
    crc.sum() == 0xf29e_526d
}

/// Transform in place to display sRGB for integer samples, or extended linear sRGB
/// for floating-point previews and the development working image.
pub fn apply_icc(image: &mut DynamicImage, icc: &[u8]) -> Result<()> {
    use moxcms::{CicpProfile, ColorProfile, Layout, TransformOptions};
    ensure!(icc.len() <= MAX_ICC_BYTES, "ICC exceeds 16 MiB");
    if !float_raster(image.color()) && image.color().has_color() && standard_srgb(icc) {
        return Ok(());
    }
    let profile = ColorProfile::new_from_slice(icc).context("Cannot parse embedded ICC profile")?;
    let layout = match image.color().channel_count() {
        1 => Layout::Gray,
        2 => Layout::GrayAlpha,
        3 => Layout::Rgb,
        _ => Layout::Rgba,
    };
    let mut destination = if float_raster(image.color()) {
        ColorProfile::new_from_cicp(CicpProfile {
            color_primaries: moxcms::CicpColorPrimaries::Bt709,
            transfer_characteristics: moxcms::TransferCharacteristics::Linear,
            matrix_coefficients: moxcms::MatrixCoefficients::Identity,
            full_range: true,
        })
    } else {
        ColorProfile::new_srgb()
    };
    if matches!(layout, Layout::Gray | Layout::GrayAlpha) {
        destination.color_space = moxcms::DataColorSpace::Gray;
        destination.gray_trc = destination.red_trc.take();
    }
    let options = TransformOptions {
        allow_extended_range_rgb_xyz: true,
        prefer_fixed_point: false,
        ..Default::default()
    };
    // Retain the decoder's native depth and stage only one block per worker.
    fn convert<T: Copy + Default + Send>(
        pixels: &mut [T],
        input: Layout,
        layout: Layout,
        transform: &(dyn moxcms::TransformExecutor<T> + Sync),
    ) -> Result<()> {
        use rayon::prelude::*;
        let block = (layout.channels() * 16_384).min(pixels.len()).max(1);
        pixels.par_chunks_mut(block).try_for_each_init(
            || vec![T::default(); block],
            |buffer, chunk| -> Result<()> {
                let output = &mut buffer[..chunk.len()];
                // Floating-point grayscale images have already expanded to RGB(A).
                let source = if input == layout {
                    &chunk[..]
                } else {
                    let channels = layout.channels();
                    let n = chunk.len() / channels;
                    for i in 0..n {
                        chunk[i * input.channels()] = chunk[i * channels];
                        if input == Layout::GrayAlpha {
                            chunk[i * 2 + 1] = chunk[i * channels + 3];
                        }
                    }
                    &chunk[..n * input.channels()]
                };
                transform
                    .transform(source, output)
                    .context("ICC transform failed")?;
                chunk.copy_from_slice(output);
                Ok(())
            },
        )
    }
    let eight = |pixels: &mut [u8]| {
        let t = profile.create_transform_8bit(layout, &destination, layout, options)?;
        convert(pixels, layout, layout, t.as_ref())
    };
    let sixteen = |pixels: &mut [u16]| {
        let t = profile.create_transform_16bit(layout, &destination, layout, options)?;
        convert(pixels, layout, layout, t.as_ref())
    };
    let float = |pixels: &mut [f32]| {
        let input = if profile.color_space == moxcms::DataColorSpace::Gray {
            if layout == Layout::Rgba { Layout::GrayAlpha } else { Layout::Gray }
        } else {
            layout
        };
        let t = profile.create_transform_f32(input, &destination, layout, options)?;
        convert(pixels, input, layout, t.as_ref())
    };
    match image {
        DynamicImage::ImageRgb8(p) => eight(p),
        DynamicImage::ImageRgba8(p) => eight(p),
        DynamicImage::ImageLuma8(p) => eight(p),
        DynamicImage::ImageLumaA8(p) => eight(p),
        DynamicImage::ImageRgb16(p) => sixteen(p),
        DynamicImage::ImageRgba16(p) => sixteen(p),
        DynamicImage::ImageLuma16(p) => sixteen(p),
        DynamicImage::ImageLumaA16(p) => sixteen(p),
        DynamicImage::ImageRgb32F(p) => float(p),
        DynamicImage::ImageRgba32F(p) => float(p),
        _ => anyhow::bail!("Unsupported ICC pixel format"),
    }
    .context("Unsupported ICC input profile")
}

/// Camera-rendered reference only; never substitute a sensor decode for a missing JPEG.
pub fn embedded_raw_preview(path: &Path) -> Result<DynamicImage> {
    let (image, _, orientation) = decode_raw(path, 1600, false)?;
    Ok(camera_reference(image, orientation))
}

fn camera_reference(mut image: DynamicImage, orientation: Orientation) -> DynamicImage {
    use image::GenericImageView;

    // Match image::thumbnail's box boundaries. Flipping after rounding would shift the samples.
    fn spans(size: u32, scale: f64, flip: bool) -> Vec<std::ops::Range<usize>> {
        let count = (f64::from(size) * scale).round().max(1.) as usize;
        let ratio = size as f32 / count as f32;
        let size = size as usize;
        (0..count)
            .map(|i| {
                let start = i as f32 * ratio;
                let first = (start.ceil() as usize).min(size - 1);
                let end = ((start + ratio).ceil() as usize).min(size);
                if flip {
                    size - end..size - first
                } else {
                    first..end
                }
            })
            .collect()
    }

    // JPEG's 16-bit dimension limit keeps each RGB8 box sum within u32.
    let (w, h) = image.dimensions();
    let edge = w.max(h);
    let Some(rgb) = image
        .as_rgb8()
        .filter(|_| w.min(h) > 0 && (256..=u16::MAX.into()).contains(&edge))
    else {
        image.apply_orientation(orientation);
        return image.thumbnail(256, 256);
    };
    let (swap, flip_x, flip_y) =
        rawler::decoders::Orientation::from_u16(orientation.to_exif().into()).to_flips();
    let scale = 256. / f64::from(edge);
    let cols = spans(w, scale, flip_x);
    let rows = spans(h, scale, flip_y);
    let mut small = rgb.buffer_with_dimensions(cols.len() as u32, rows.len() as u32);
    let pixels = rgb.as_raw().as_chunks::<3>().0;
    for (row, ys) in small.rows_mut().zip(rows) {
        for (pixel, xs) in row.zip(&cols) {
            let n = (xs.len() * ys.len()) as u32;
            let mut sum = [n / 2; 3];
            for y in ys.clone() {
                let offset = y * w as usize;
                for p in &pixels[offset + xs.start..offset + xs.end] {
                    for c in 0..3 {
                        sum[c] += u32::from(p[c]);
                    }
                }
            }
            pixel.0 = sum.map(|s| (s / n) as u8);
        }
    }
    let mut result = DynamicImage::ImageRgb8(small);
    if swap {
        // The spans already handled both flips. Only the small image needs transposing.
        result.apply_orientation(Orientation::Rotate90FlipH);
    }
    result
}

/// A temporary grid image. A missing camera image must never trigger a second sensor decode.
pub fn camera_thumbnail(path: &Path) -> Result<image::RgbaImage> {
    ensure!(is_raw(path) && std::fs::metadata(path)?.len() <= 1024 * 1024 * 1024, "Invalid RAW thumbnail source");
    let (image, _) = raw(path, 384, false)?;
    let limit = 384.min(image.width().max(image.height()));
    Ok(image.thumbnail(limit, limit).into_rgba8())
}

fn raw(path: &Path, bound: u32, allow_develop: bool) -> Result<(DynamicImage, &'static str)> {
    let (mut image, kind, orientation) = decode_raw(path, bound, allow_develop)?;
    image.apply_orientation(orientation);
    Ok((image, kind))
}

fn decode_raw(
    path: &Path,
    bound: u32,
    allow_develop: bool,
) -> Result<(DynamicImage, &'static str, Orientation)> {
    use rawler::{decoders::RawDecodeParams, imgop::develop::RawDevelop, rawsource::RawSource};
    let source = if bound <= 1600 { RawSource::new_preview(path)? } else { RawSource::new(path)? };
    let decoder = rawler::get_decoder(&source).context("RAW camera/encoding is not supported")?;
    let params = RawDecodeParams::default();
    let orientation = decoder
        .raw_metadata(&source, &params)
        .ok()
        .and_then(|m| m.exif.orientation)
        .and_then(|v| Orientation::from_exif(v as u8))
        .unwrap_or(Orientation::NoTransforms);
    // Embedded previews avoid sensor decoding during scrolling. Detail uses a larger embedded image.
    let mut image = if bound <= 384 {
        decoder.thumbnail_image(&source, &params).ok().flatten()
    } else {
        None
    };
    // Larger requests prefer full_image. Decode the fallback only if the preferred image is absent.
    if bound > 384 {
        image = decoder.full_image(&source, &params).ok().flatten();
    }
    if image.is_none() {
        image = decoder.preview_image(&source, &params).ok().flatten();
    }
    if image.is_none() && bound <= 384 {
        image = decoder.full_image(&source, &params).ok().flatten();
    }
    // Fit-to-window uses the camera preview immediately. Explicit high-resolution
    // requests develop the RAW when the embedded image cannot supply enough pixels.
    if bound >= 4096
        && image
            .as_ref()
            .is_some_and(|i| i.width().max(i.height()) < bound)
    {
        image = None;
    }
    let kind;
    let image = if let Some(image) = image {
        kind = "raw-embedded";
        image
    } else {
        ensure!(allow_develop, "RAW has no embedded camera preview");
        kind = "raw-developed";
        decoder_pool()?.install(move || -> Result<DynamicImage> {
            let dimensions = decoder.raw_image(&source, &params, true)?;
            ensure!(
                dimensions.width.saturating_mul(dimensions.height) <= 150_000_000,
                "RAW exceeds 150 megapixels"
            );
            let raw = decoder.raw_image(&source, &params, false)?;
            ensure!(
                raw.width.saturating_mul(raw.height) <= 150_000_000,
                "RAW exceeds 150 megapixels"
            );
            RawDevelop::default()
                .develop_intermediate(&raw)?
                .to_dynamic_image()
                .context("RAW development failed")
        })?
    };
    Ok((image, kind, orientation))
}

fn heif_context(path: &Path) -> Result<libheif_rs::HeifContext<'static>> {
    // File-backed reader supports Unicode paths on Windows without narrow C filename APIs.
    let file = std::fs::File::open(path)?;
    let len = file.metadata()?.len();
    let reader = libheif_rs::StreamReader::new(file, len);
    let mut ctx = libheif_rs::HeifContext::read_from_reader(Box::new(reader))?;
    ctx.set_max_decoding_threads(2);
    Ok(ctx)
}

fn heif(path: &Path, bound: u32, cached_max_edge: Option<u32>) -> Result<DynamicImage> {
    use libheif_rs::{ColorPrimaries, ImageHandle, LibHeif, TransferCharacteristics};
    let lib = LibHeif::new();
    let ctx = heif_context(path)?;
    let primary = ctx.primary_image_handle()?;
    check_dimensions(primary.width(), primary.height())?;
    if let Some(limit) = cached_max_edge {
        ensure!(
            primary.width().max(primary.height()) <= limit,
            "Oversized cached thumbnail"
        );
    }
    let decode = |handle: &ImageHandle| -> Result<DynamicImage> {
        // Quantizing faint colors before dividing by alpha amplifies rounding errors.
        let high_depth = handle.has_alpha_channel() && handle.luma_bits_per_pixel() > 8;
        let mut image = develop_input::heif_pixels(&lib, handle, high_depth)
            .context("HEIF/AVIF decoding failed")?;
        // preview::encode already stores cached thumbnails in sRGB.
        if cached_max_edge.is_some() {
            return Ok(image);
        }
        if let Some(icc) = handle.color_profile_raw() {
            apply_icc(&mut image, &icc.data)?;
        } else if let Some(profile) = handle.color_profile_nclx() {
            let primaries = profile.color_primaries();
            let transfer = profile.transfer_characteristics();
            let srgb = primaries == ColorPrimaries::ITU_R_BT_709_5
                && transfer == TransferCharacteristics::IEC_61966_2_1;
            // Keep libheif's preview for HDR and other unsupported transfer functions.
            if !srgb && let Ok(Some(icc)) = develop_input::nclx_profile(primaries, transfer) {
                apply_icc(&mut image, &icc)?;
            }
        }
        Ok(image)
    };
    if bound <= 384 {
        let mut ids = vec![0; primary.number_of_thumbnails()];
        primary.thumbnail_ids(&mut ids);
        // A missing or unreadable embedded thumbnail need not affect the primary image.
        if let Some(thumb) = ids.into_iter().find_map(|id| primary.thumbnail(id).ok())
            && check_dimensions(thumb.width(), thumb.height()).is_ok()
            && cached_max_edge.is_none_or(|limit| thumb.width().max(thumb.height()) <= limit)
            && (!primary.has_alpha_channel() || thumb.has_alpha_channel())
            && let Ok(image) = decode(&thumb)
        {
            return Ok(image);
        }
    }
    decode(&primary)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn display_png_preserves_every_channel_across_in_place_pack_boundaries() {
        for (w, h, alpha) in [(1, 1, 255), (2, 1, 255), (3, 1, 255), (4, 1, 255),
                              (97, 67, 255), (1601, 997, 255), (1025, 65, 127), (7, 3, 0)] {
            let mut image = image::RgbaImage::from_fn(w, h, |x, y| {
                image::Rgba([x as u8, y as u8, (x * 17 + y * 31) as u8, 255])
            });
            image.get_pixel_mut(w - 1, h - 1)[3] = alpha;
            let mut png = Vec::new();
            encode_display_preview(&mut png, image.clone()).unwrap();
            let decoded = image::load_from_memory(&png).unwrap();
            assert_eq!(decoded.color().has_alpha(), alpha != 255);
            assert_eq!(decoded.into_rgba8(), image);
            let reference = image::DynamicImage::ImageRgba8(image.clone()).into_rgb8();
            let allocation = image.as_raw().as_ptr();
            let rgb = into_preview_rgb(image).unwrap();
            assert_eq!(rgb.as_raw().as_ptr(), allocation);
            assert_eq!(rgb.color_space(), reference.color_space());
            assert_eq!(rgb, reference);
        }
    }

    #[test]
    fn cr3_and_nef_camera_modes_keep_their_sensor_calibration() {
        use rawler::imgop::xyz::Illuminant;
        let cameras = rawler::global_loader().get_cameras();
        for (make, model, modes, pattern) in [
            ("Canon", "Canon EOS R1", &["raw", "craw"][..], "RGGB"),
            ("Canon", "Canon EOS Ra", &["raw", "craw"], "RGGB"),
            ("NIKON CORPORATION", "NIKON D1H", &["12bit"], "BGGR"),
            ("NIKON CORPORATION", "NIKON D810A", &["12bit", "14bit"], "RGGB"),
        ] {
            for &mode in modes {
                let key = (make.into(), model.into(), mode.into());
                let camera = cameras.get(&key).unwrap_or_else(|| panic!("Missing {key:?}"));
                assert_eq!(camera.cfa.name, pattern, "{key:?}");
                let matrix = &camera.color_matrix[&Illuminant::D65];
                assert_eq!(matrix.len(), 9, "{key:?}");
                assert!(matrix.iter().all(|x| x.is_finite()), "{key:?}");
            }
        }
    }

    #[test]
    fn camera_reference_matches_orient_then_thumbnail() {
        let mut rgb = image::RgbImage::from_fn(731, 503, |x, y| {
            image::Rgb([x as u8, (x ^ y) as u8, (x * 19 + y * 31) as u8])
        });
        rgb.set_color_space(image::metadata::Cicp::DISPLAY_P3)
            .unwrap();
        let image = DynamicImage::ImageRgb8(rgb);
        for exif in 1..=8 {
            let orientation = Orientation::from_exif(exif).unwrap();
            let mut expected = image.clone();
            expected.apply_orientation(orientation);
            let actual = camera_reference(image.clone(), orientation);
            assert_eq!(actual.color_space(), expected.color_space());
            assert!(actual == expected.thumbnail(256, 256), "EXIF {exif}");
        }
    }

    #[test]
    #[ignore = "requires AE_RAW_ASSETS containing the public camera fixtures"]
    fn camera_references_use_embedded_images_across_manufacturers() {
        let directory = std::path::PathBuf::from(std::env::var_os("AE_RAW_ASSETS").unwrap());
        for (name, dimensions) in [
            (
                "Fujifilm - X-T2 - 14bit 14bit compressed (3_2).RAF",
                (1920, 1280),
            ),
            ("Panasonic - DMC-FZ28 - 16_9.RW2", (1920, 1080)),
            ("Olympus - E-3 - 16bit (4_3).ORF", (1600, 1200)),
            (
                "Samsung - NX500 - 12bit 12bit normal compression (3_2).SRW",
                (6480, 4320),
            ),
        ] {
            let path = directory.join(name);
            let (reference, kind) = raw(&path, 1600, false).unwrap();
            assert_eq!(kind, "raw-embedded", "{name}");
            assert_eq!(
                (reference.width(), reference.height()),
                dimensions,
                "{name}"
            );
            assert!(
                embedded_raw_preview(&path).unwrap() == reference.thumbnail(256, 256),
                "{name}"
            );
        }
    }

    #[test]
    fn corrupt_media_and_invalid_requests_fail() {
        let dir = tempfile::tempdir().unwrap();
        for ext in RAW_EXTENSIONS
            .iter()
            .copied()
            .chain(["heic", "heif", "hif"])
        {
            let source = dir.path().join(format!("broken.{ext}"));
            std::fs::write(&source, b"not an image").unwrap();
            assert!(render(&source, &dir.path().join("out.png"), 384).is_err());
            assert!(render(&source, &dir.path().join("out.png"), 0).is_err());
        }
    }
    #[test]
    #[ignore = "requires AE_RAW_ASSETS containing real RAW/HEIF samples"]
    fn real_samples() {
        let dir = std::env::var("AE_RAW_ASSETS").unwrap();
        let out = tempfile::tempdir().unwrap();
        let mut formats = std::collections::BTreeSet::new();
        for (index, entry) in std::fs::read_dir(dir).unwrap().enumerate() {
            let path = entry.unwrap().path();
            if !path.is_file() {
                continue;
            }
            let ext = path
                .extension()
                .unwrap()
                .to_str()
                .unwrap()
                .to_ascii_lowercase();
            if !RAW_EXTENSIONS.contains(&ext.as_str())
                && !["heic", "heif", "hif"].contains(&ext.as_str())
            {
                continue;
            }
            let before = std::fs::read(&path).unwrap();
            for size in [384, 4096] {
                let start = std::time::Instant::now();
                let output = out.path().join(format!("{index}-{size}.png"));
                let result = render(&path, &output, size)
                    .unwrap_or_else(|e| panic!("{}: {e:#}", path.display()));
                assert!(
                    result.render_width <= size as usize && result.render_height <= size as usize
                );
                assert!(result.render_width > 0 && result.render_height > 0);
                assert!(
                    result.render_width <= result.width && result.render_height <= result.height
                );
                // The public F828 capture omits white balance. Unity gains give
                // the high-resolution RGBE render a strong green cast.
                if size == 4096 && path.ends_with("Sony - DSC-F828 - 4_3.SRF") {
                    let camera = embedded_raw_preview(&path).unwrap().into_rgb8();
                    let frame = image::open(&output)
                        .unwrap()
                        .thumbnail_exact(camera.width(), camera.height())
                        .into_rgb8();
                    let error: u64 = frame
                        .iter()
                        .zip(camera.iter())
                        .map(|(a, b)| u64::from(a.abs_diff(*b)))
                        .sum();
                    assert!(error < 18 * camera.len() as u64, "RGBE white balance");
                }
                println!(
                    "{} size={} elapsed_ms={:.1} {:?}",
                    path.file_name().unwrap().to_string_lossy(),
                    size,
                    start.elapsed().as_secs_f64() * 1000.,
                    result
                );
            }
            assert!(
                render(&path, &path, 384).is_err(),
                "Original must never be an output"
            );
            assert_eq!(before, std::fs::read(&path).unwrap());
            formats.insert(ext);
        }
        for ext in RAW_EXTENSIONS
            .iter()
            .copied()
            .filter(|ext| *ext != "dng")
            .chain(["heic"])
        {
            assert!(formats.contains(ext), "Missing sample for {ext}");
        }
    }
}

/// Keep the bundled codecs registered for the lifetime of the desktop process or worker.
#[cfg(target_os = "linux")]
pub fn load_bundled_heif_plugins() -> anyhow::Result<Option<libheif_rs::LibHeif>> {
    let executable = std::env::current_exe()?;
    let directory = executable.parent().unwrap().join("../lib/openroom-heif");
    if !directory.is_dir() {
        return Ok(None);
    }
    let library = libheif_rs::LibHeif::new();
    anyhow::ensure!(library.load_plugins(directory)? > 0, "No bundled HEIF codecs could be loaded");
    Ok(Some(library))
}
