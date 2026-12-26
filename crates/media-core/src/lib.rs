pub mod develop_input;
pub mod metadata;
mod photoshop_input;
pub mod preview;
// Shared bounded media rendering; no desktop or OS UI dependencies.
use anyhow::{Context, Result, ensure};
use image::{DynamicImage, ImageEncoder, metadata::Orientation};
use serde::{Deserialize, Serialize};
use std::path::Path;

// Allows 102 MP sensors with optical margins. A full RGBA32F buffer stays below 2 GiB.
pub const MAX_DEVELOP_PIXELS: u64 = 120_000_000;

pub const RAW_EXTENSIONS: &[&str] = &[
    "dng", "cr2", "cr3", "crw", "arw", "sr2", "srf", "raf", "nef", "nrw", "rw2", "orf", "pef",
    "rwl", "srw", "3fr", "fff", "iiq",
];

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
    ensure!((1..=4096).contains(&bound), "Invalid render size");
    ensure!(
        std::fs::metadata(source)?.len() <= 1024 * 1024 * 1024,
        "Media exceeds 1 GiB decoding limit"
    );
    let ext = source_format(source)?;
    let (image, kind) = match ext.as_str() {
        ext if RAW_EXTENSIONS.contains(&ext) => raw(source, bound, true)?,
        "heic" | "heif" | "hif" | "avif" => {
            (heif(source, bound, None)?, "heif-avif-primary-or-thumbnail")
        }
        "jpg" | "jpeg" | "png" | "tif" | "tiff" => (raster(source)?, "raster-first-image"),
        "psd" | "psb" => (photoshop(source)?, "photoshop-saved-composite"),
        _ => anyhow::bail!("Unsupported media format: {ext}"),
    };
    let (width, height) = (image.width(), image.height());
    let limit = bound.min(image.width().max(image.height()));
    let thumb = image.thumbnail(limit, limit).to_rgba8();
    write_preview(destination, &thumb)?;
    Ok(RenderInfo {
        width: width as usize,
        height: height as usize,
        render_width: thumb.width() as usize,
        render_height: thumb.height() as usize,
        source_kind: kind.into(),
    })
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

fn raster(path: &Path) -> Result<DynamicImage> {
    let pool = rayon::ThreadPoolBuilder::new().num_threads(2).build()?;
    pool.install(|| raster_decode(path))
}

fn set_raster_limits(decoder: &mut impl image::ImageDecoder) -> Result<()> {
    let mut limits = image::Limits::default();
    // TIFF charges the output buffer against its budget before decoding any strips.
    let bytes = decoder.total_bytes();
    ensure!(bytes <= MAX_DEVELOP_PIXELS * 16, "Decoded image exceeds working buffer limit");
    limits.max_alloc = Some((bytes + 64 * 1024 * 1024).max(512 * 1024 * 1024));
    decoder.set_limits(limits)?;
    Ok(())
}

fn raster_decode(path: &Path) -> Result<DynamicImage> {
    use image::ImageDecoder;
    let mut reader = image::ImageReader::open(path)?.with_guessed_format()?;
    reader.limits(image::Limits::default());
    let mut decoder = reader.into_decoder()?;
    let (width, height) = decoder.dimensions();
    check_dimensions(width, height)?;
    let orientation = decoder.orientation()?;
    set_raster_limits(&mut decoder)?;
    let mut image = DynamicImage::from_decoder(decoder)?;
    image.apply_orientation(orientation);
    Ok(image)
}

fn photoshop(path: &Path) -> Result<DynamicImage> {
    use std::io::Read;
    let mut header = [0u8; 26];
    std::fs::File::open(path)?.read_exact(&mut header)?;
    ensure!(&header[..4] == b"8BPS", "Invalid Photoshop header");
    let height = u32::from_be_bytes(header[14..18].try_into()?);
    let width = u32::from_be_bytes(header[18..22].try_into()?);
    check_dimensions(width, height)?;
    let bytes = std::fs::read(path)?;
    validate_photoshop_composite(&bytes)?;
    let psd = ag_psd::read_psd(
        &bytes,
        &ag_psd::psd::ReadOptions {
            skip_layer_image_data: Some(true),
            skip_linked_files_data: Some(true),
            skip_thumbnail: Some(true),
            use_image_data: Some(true),
            total_memory_limit: Some(512 * 1024 * 1024),
            ..Default::default()
        },
    )
    .context("Cannot decode saved PSD/PSB composite")?;
    let pixels = psd
        .image_data
        .or(psd.canvas)
        .context("PSD/PSB has no saved composite; save with Maximize Compatibility")?;
    Ok(DynamicImage::ImageRgba8(
        image::RgbaImage::from_raw(pixels.width, pixels.height, pixels.data)
            .context("Invalid PSD/PSB composite dimensions")?,
    ))
}

// ag-psd's permissive metadata parser accepts unknown Photoshop records, but it
// zero-pads truncated raw pixel reads. Check composite boundaries before decoding.
fn validate_photoshop_composite(bytes: &[u8]) -> Result<()> {
    use std::io::{Cursor, Read, Seek, SeekFrom};
    fn integer(input: &mut Cursor<&[u8]>, size: usize) -> Result<u64> {
        let mut value = [0u8; 8];
        input.read_exact(&mut value[8 - size..])?;
        Ok(u64::from_be_bytes(value))
    }
    ensure!(
        bytes.len() >= 26 && &bytes[..4] == b"8BPS",
        "Truncated Photoshop header"
    );
    let version = u16::from_be_bytes(bytes[4..6].try_into()?);
    ensure!(matches!(version, 1 | 2), "Invalid Photoshop version");
    let channels = u16::from_be_bytes(bytes[12..14].try_into()?) as u64;
    let height = u32::from_be_bytes(bytes[14..18].try_into()?) as u64;
    let width = u32::from_be_bytes(bytes[18..22].try_into()?) as u64;
    let depth = u16::from_be_bytes(bytes[22..24].try_into()?) as u64;
    check_dimensions(width as u32, height as u32)?;
    ensure!(
        (1..=16).contains(&channels) && matches!(depth, 1 | 8 | 16 | 32),
        "Unsupported Photoshop channels/depth"
    );
    let mut cursor = Cursor::new(bytes);
    cursor.set_position(26);
    for length_size in [4, 4, if version == 2 { 8 } else { 4 }] {
        let length = integer(&mut cursor, length_size)?;
        ensure!(
            length <= bytes.len() as u64 - cursor.position(),
            "Truncated Photoshop section"
        );
        cursor.seek(SeekFrom::Current(length as i64))?;
    }
    let compression = integer(&mut cursor, 2)?;
    let required = match compression {
        0 => (width * depth).div_ceil(8) * height * channels,
        1 => {
            let mut sum = 0u64;
            for _ in 0..height * channels {
                sum += integer(&mut cursor, if version == 2 { 4 } else { 2 })?;
            }
            sum
        }
        // ZIP decoder itself verifies exact expanded size and stream termination.
        2 | 3 => 1,
        _ => anyhow::bail!("Unsupported Photoshop compression"),
    };
    ensure!(
        required <= bytes.len() as u64 - cursor.position(),
        "Truncated Photoshop composite"
    );
    Ok(())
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
        // Keep each worker bounded instead of giving every thumbnail all CPU cores.
        let pool = rayon::ThreadPoolBuilder::new().num_threads(2).build()?;
        pool.install(move || -> Result<DynamicImage> {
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

fn heif(path: &Path, bound: u32, max_edge: Option<u32>) -> Result<DynamicImage> {
    use libheif_rs::{ColorSpace, HeifContext, LibHeif, RgbChroma};
    let lib = LibHeif::new();
    // File-backed reader supports Unicode paths on Windows without narrow C filename APIs.
    let reader =
        libheif_rs::StreamReader::new(std::fs::File::open(path)?, std::fs::metadata(path)?.len());
    let mut ctx = HeifContext::read_from_reader(Box::new(reader))?;
    ctx.set_max_decoding_threads(2);
    let primary = ctx.primary_image_handle()?;
    ensure!(
        (primary.width() as u64) * (primary.height() as u64) <= 150_000_000,
        "HEIF exceeds 150 megapixels"
    );
    if let Some(limit) = max_edge {
        ensure!(
            primary.width().max(primary.height()) <= limit,
            "Oversized cached thumbnail"
        );
    }
    let color = ColorSpace::Rgb(RgbChroma::Rgba);
    let thumbnail = if bound <= 384 {
        let mut ids = vec![0; primary.number_of_thumbnails()];
        primary.thumbnail_ids(&mut ids);
        ids.into_iter().find_map(|id| primary.thumbnail(id).ok())
    } else {
        None
    };
    let decoded = thumbnail
        .filter(|image| check_dimensions(image.width(), image.height()).is_ok()
            && max_edge.is_none_or(|limit| image.width().max(image.height()) <= limit))
        .and_then(|image| lib.decode(&image, color, None).ok());
    // A missing or unreadable embedded thumbnail need not affect the primary image.
    let decoded = match decoded {
        Some(image) => image,
        None => lib.decode(&primary, color, None).context("HEIF/AVIF decoding failed")?,
    };
    let planes = decoded.planes();
    let plane = planes.interleaved.context("HEIF RGBA plane missing")?;
    let row = decoded.width() as usize * 4;
    let mut pixels = Vec::with_capacity(row * decoded.height() as usize);
    for y in 0..decoded.height() as usize {
        pixels.extend_from_slice(&plane.data[y * plane.stride..y * plane.stride + row]);
    }
    Ok(DynamicImage::ImageRgba8(
        image::RgbaImage::from_raw(decoded.width(), decoded.height(), pixels)
            .context("Invalid HEIF dimensions")?,
    ))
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
