//! Photo properties are read on selection, never during catalog scans or scrolling.
use anyhow::{Result, ensure};
use image::ImageDecoder;
use rawler::{
    bits::Endian,
    exif::Exif,
    formats::tiff::{GenericTiffReader, Rational, Value, reader::TiffReader},
};
use std::{
    collections::BTreeMap,
    io::{BufReader, Cursor},
    path::Path,
};
pub type PhotoMetadata = BTreeMap<String, String>;

pub fn read(path: &Path) -> Result<PhotoMetadata> {
    ensure!(
        std::fs::metadata(path)?.len() <= 1024 * 1024 * 1024,
        "Metadata input exceeds 1 GiB"
    );
    let ext = crate::source_format(path)?;
    let (exif, make, model) = match ext.as_str() {
        ext if crate::RAW_EXTENSIONS.contains(&ext) => {
            let source = rawler::rawsource::RawSource::new_preview(path)?;
            let metadata =
                rawler::get_decoder(&source)?.raw_metadata(&source, &Default::default())?;
            (metadata.exif, metadata.make, metadata.model)
        }
        _ => match raster_metadata(path, &ext, false)? {
            Some((metadata, _)) => metadata,
            None => return Ok(PhotoMetadata::new()),
        },
    };
    Ok(properties(exif, make, model))
}

type ExifData = (Exif, String, String);

/// Missing and malformed maker notes must not prevent raster development.
pub fn raster_temperature(path: &Path) -> Result<Option<f32>> {
    ensure!(
        path.metadata()?.len() <= 1024 * 1024 * 1024,
        "Metadata input exceeds 1 GiB"
    );
    let format = crate::source_format(path)?;
    Ok(
        std::panic::catch_unwind(|| raster_metadata(path, &format, true))
            .ok()
            .and_then(Result::ok)
            .flatten()
            .and_then(|(_, temp)| temp),
    )
}

fn raster_metadata(
    path: &Path,
    ext: &str,
    temperature: bool,
) -> Result<Option<(ExifData, Option<f32>)>> {
    let read_bytes = |bytes: &[u8]| {
        ensure!(bytes.len() <= 16 * 1024 * 1024, "EXIF exceeds 16 MiB");
        let bytes = bytes.strip_prefix(b"Exif\0\0").unwrap_or(bytes);
        ensure!(bytes.len() >= 8, "Truncated EXIF");
        let mut file = Cursor::new(bytes);
        let reader = GenericTiffReader::new(&mut file, 0, 0, Some(1), &[34665, 34853])?;
        parse_raster(&reader, &mut file, temperature)
    };
    match ext {
        "tif" | "tiff" => {
            let mut file = BufReader::new(std::fs::File::open(path)?);
            let reader = GenericTiffReader::new(&mut file, 0, 0, Some(1), &[34665, 34853])?;
            parse_raster(&reader, &mut file, temperature)
        }
        "heic" | "heif" | "hif" | "avif" => {
            let stream = libheif_rs::StreamReader::new(
                std::fs::File::open(path)?,
                std::fs::metadata(path)?.len(),
            );
            let ctx = libheif_rs::HeifContext::read_from_reader(Box::new(stream))?;
            let handle = ctx.primary_image_handle()?;
            let mut ids = [0; 1];
            if handle.metadata_block_ids(&mut ids, b"Exif") == 0 {
                return Ok(None);
            }
            ensure!(
                handle.metadata_size(ids[0]) <= 16 * 1024 * 1024,
                "EXIF exceeds 16 MiB"
            );
            let bytes = handle.metadata(ids[0])?;
            ensure!(bytes.len() >= 4, "Truncated HEIF EXIF");
            let offset = 4usize
                .checked_add(u32::from_be_bytes(bytes[..4].try_into()?) as usize)
                .ok_or_else(|| anyhow::anyhow!("Invalid HEIF EXIF offset"))?;
            read_bytes(
                bytes
                    .get(offset..)
                    .ok_or_else(|| anyhow::anyhow!("Invalid HEIF EXIF offset"))?,
            )
        }
        "jpg" | "jpeg" | "png" => {
            let mut reader = image::ImageReader::open(path)?.with_guessed_format()?;
            reader.limits(image::Limits::default());
            let mut decoder = reader.into_decoder()?;
            let Some(bytes) = decoder.exif_metadata()? else {
                return Ok(None);
            };
            read_bytes(&bytes)
        }
        _ => Ok(None),
    }
}

fn parse_raster<R: std::io::Read + std::io::Seek>(
    reader: &GenericTiffReader,
    file: &mut R,
    temperature: bool,
) -> Result<Option<(ExifData, Option<f32>)>> {
    use rawler::formats::tiff::ifd::OffsetMode;
    let metadata = from_tiff(reader)?;
    let mut kelvin = || -> Option<f32> {
        let exif = reader.root_ifd().get_sub_ifd(34665)?;
        let entry = exif.get_entry(37500)?;
        if !(16..=16 * 1024 * 1024).contains(&entry.count()) {
            return None;
        }
        let Value::Undefined(data) = &entry.value else {
            return None;
        };
        let make = metadata.1.to_ascii_lowercase();
        // Canon and Fuji store an unused manual temperature even in automatic mode.
        let value = if make.contains("fujifilm") {
            let offset =
                u32::from_le_bytes(*data.strip_prefix(b"FUJIFILM")?.first_chunk()?) as usize;
            if offset < 12 {
                return None;
            }
            let ifd = maker_ifd(data.get(offset..)?, Endian::Little)?;
            if maker_short(ifd, Endian::Little, 0x1002)? != 0xff0 {
                return None;
            }
            maker_short(ifd, Endian::Little, 0x1005)?
        } else if make.contains("olympus")
            || make.contains("om digital")
            || make.contains("om system")
        {
            olympus_temperature(data, entry.offset()?, exif.endian)?
        } else {
            let note = exif
                .parse_makernote(file, OffsetMode::Absolute, &[])
                .ok()??;
            let get = |tag: u16, i| note.get_entry(tag)?.value.get_u32(i).ok().flatten();
            if make.contains("canon") && get(4, 7) == Some(9) {
                get(0xae, 0).or_else(|| get(0xa0, 10))?
            } else if make.contains("pentax") || make.contains("ricoh") {
                get(0x50, 0)?
            } else if make.contains("sony") {
                get(0xb021, 0)?
            } else {
                return None;
            }
        };
        (2000..=60000).contains(&value).then_some(value as f32)
    };
    let temp = if temperature { kelvin() } else { None };
    Ok(Some((metadata, temp)))
}

// These directories use their own byte order and offsets within the maker note.
fn maker_ifd(data: &[u8], order: Endian) -> Option<&[[u8; 12]]> {
    let (count, entries) = data.split_first_chunk::<2>()?;
    let count = order.read_u16(count, 0) as usize;
    entries.as_chunks::<12>().0.get(..count)
}

fn maker_short(ifd: &[[u8; 12]], order: Endian, tag: u16) -> Option<u32> {
    let entry = ifd.iter().find(|e| order.read_u16(*e, 0) == tag)?;
    (order.read_u16(entry, 2) == 3 && order.read_u32(entry, 4) == 1)
        .then(|| u32::from(order.read_u16(entry, 8)))
}

fn olympus_temperature(data: &[u8], offset: usize, tiff_order: Endian) -> Option<u32> {
    let byte_order = |pos| match data.get(pos..pos + 2)? {
        b"II" => Some(Endian::Little),
        b"MM" => Some(Endian::Big),
        _ => None,
    };
    let (start, base, order) = if data.starts_with(b"OLYMPUS\0") {
        (12, 0, byte_order(8)?)
    } else if data.starts_with(b"OM SYSTEM\0\0\0") {
        (16, 0, byte_order(12)?)
    } else if data.starts_with(b"OLYMP\0") {
        // The older header uses TIFF-relative offsets.
        (8, offset, tiff_order)
    } else {
        return None;
    };
    let ifd = maker_ifd(data.get(start..)?, order)?;
    let settings = ifd.iter().find(|e| order.read_u16(*e, 0) == 0x2020)?;
    let pos = (order.read_u32(settings, 8) as usize).checked_sub(base)?;
    if pos < start + 2 + ifd.len() * 12 {
        return None;
    }
    let bytes = data.get(pos..)?;
    let directory = maker_ifd(bytes, order)?;
    let count = order.read_u32(settings, 4) as usize;
    match (order.read_u16(settings, 2), count) {
        (4 | 13, 1) => {} // LONG or IFD
        (2 | 7, len) if len <= bytes.len() => {
            // Older Olympus bodies may omit the two-byte entry count from the length.
            let entries = directory.len() * 12;
            if len < entries + 2 && !(base != 0 && len == entries) {
                return None;
            }
        }
        _ => return None,
    }
    maker_short(directory, order, 0x0501)
}

#[cfg(test)]
fn parse_exif(bytes: &[u8]) -> Result<ExifData> {
    let reader = GenericTiffReader::new(&mut Cursor::new(bytes), 0, 0, Some(1), &[34665, 34853])?;
    from_tiff(&reader)
}

fn from_tiff(reader: &GenericTiffReader) -> Result<(Exif, String, String)> {
    let ifd = reader.root_ifd();
    let text = |tag: u16| {
        ifd.get_entry(tag)
            .and_then(|e| e.value.as_string())
            .cloned()
            .unwrap_or_default()
    };
    Ok((Exif::new(ifd)?, text(271), text(272)))
}
fn number(r: Rational) -> Option<f64> {
    (r.d != 0).then(|| f64::from(r.n) / f64::from(r.d))
}
fn properties(exif: Exif, make: String, model: String) -> PhotoMetadata {
    let mut fields = PhotoMetadata::new();
    let mut add = |key: &str, value: Option<String>| {
        if let Some(value) = value.filter(|s| !s.trim().is_empty()) {
            fields.insert(
                key.into(),
                value
                    .trim()
                    .chars()
                    .filter(|c| !c.is_control())
                    .take(256)
                    .collect(),
            );
        }
    };
    add("メーカー", Some(make));
    add("カメラ", Some(model));
    add("レンズ", exif.lens_model);
    add("撮影日時", exif.date_time_original.or(exif.create_date));
    add("タイムゾーン", exif.offset_time_original);
    add(
        "ISO",
        exif.iso_speed
            .or(exif.iso_speed_ratings.map(u32::from))
            .map(|v| v.to_string()),
    );
    add(
        "絞り",
        exif.fnumber.and_then(number).map(|v| format!("f/{v:.1}")),
    );
    add(
        "焦点距離",
        exif.focal_length
            .and_then(number)
            .map(|v| format!("{v:.1} mm")),
    );
    add(
        "シャッター速度",
        exif.exposure_time.and_then(|r| {
            number(r).map(|v| {
                if v > 0. && v < 1. {
                    format!("1/{:.0} 秒", 1. / v)
                } else {
                    format!("{v:.3} 秒")
                }
            })
        }),
    );
    add("撮影者", exif.artist);
    add("著作権", exif.copyright);
    if let Some(gps) = exif.gps {
        let coordinate =
            |values: Option<[Rational; 3]>, reference: Option<String>| -> Option<String> {
                let [d, m, s] = values?;
                Some(format!(
                    "{:.6} {}",
                    number(d)? + number(m)? / 60. + number(s)? / 3600.,
                    reference.unwrap_or_default()
                ))
            };
        add(
            "GPS 緯度",
            coordinate(gps.gps_latitude, gps.gps_latitude_ref),
        );
        add(
            "GPS 経度",
            coordinate(gps.gps_longitude, gps.gps_longitude_ref),
        );
    }
    fields
}

#[cfg(test)]
mod tests {
    use super::*;

    fn be_entry(tag: u16, kind: u16, count: u32, value: u32) -> Vec<u8> {
        [u32::from(tag) << 16 | u32::from(kind), count, value]
            .map(u32::to_be_bytes)
            .concat()
    }

    fn le_entry(tag: u16, kind: u16, value: u32) -> Vec<u8> {
        [u32::from(kind) << 16 | u32::from(tag), 1, value]
            .map(u32::to_le_bytes)
            .concat()
    }

    fn jpeg_temperature(make: &str, note: &[u8]) -> Option<f32> {
        use image::ImageEncoder;
        // Big-endian TIFF, with the maker note immediately after the EXIF directory.
        let mut bytes = b"MM\0*\0\0\0\x08\0\x02".to_vec();
        let len = note.len() as u32;
        bytes.extend(be_entry(271, 2, make.len() as u32 + 1, 56 + len));
        bytes.extend(be_entry(34665, 4, 1, 38));
        bytes.extend([0, 0, 0, 0, 0, 1]);
        bytes.extend(be_entry(37500, 7, len, 56));
        bytes.extend([0; 4]);
        bytes.extend(note);
        bytes.extend(make.as_bytes());
        bytes.push(0);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("test.jpg");
        let mut encoder =
            image::codecs::jpeg::JpegEncoder::new(std::fs::File::create(&path).unwrap());
        encoder.set_exif_metadata(bytes).unwrap();
        encoder
            .encode(&[128; 3], 1, 1, image::ExtendedColorType::Rgb8)
            .unwrap();
        raster_temperature(&path).unwrap()
    }

    #[test]
    fn jpeg_fuji_uses_little_endian_and_declared_directory_offset() {
        for (offset, mode, expected) in [
            (16, 0xff0, Some(5200.)),
            (16, 0, None),
            (u32::MAX, 0xff0, None),
        ] {
            let mut note = b"FUJIFILM".to_vec();
            note.extend(offset.to_le_bytes());
            note.resize(16, 0);
            note.extend(2u16.to_le_bytes());
            note.extend(le_entry(0x1002, 3, mode));
            note.extend(le_entry(0x1005, 3, 5200));
            note.extend([0; 4]);
            assert_eq!(jpeg_temperature("FUJIFILM", &note), expected);
        }
    }

    #[test]
    fn jpeg_olympus_uses_full_camera_settings_offset_and_note_byte_order() {
        let mut note = b"OLYMPUS\0II\x03\0\x01\0".to_vec();
        note.extend(le_entry(0x2020, 13, 420));
        note.resize(420, 0);
        note.extend(1u16.to_le_bytes());
        note.extend(le_entry(0x0501, 3, 5200));
        note.extend([0; 4]);
        assert_eq!(jpeg_temperature("OLYMPUS", &note), Some(5200.));
        note[16] = 4; // LONG instead of IFD
        assert_eq!(jpeg_temperature("OLYMPUS", &note), Some(5200.));
        assert_eq!(jpeg_temperature("OLYMPUS", &note[..432]), None);
        for (kind, offset) in [(3, 420), (13, u32::MAX)] {
            note[14..26].copy_from_slice(&le_entry(0x2020, kind, offset));
            assert_eq!(jpeg_temperature("OLYMPUS", &note), None);
        }
    }

    #[test]
    fn jpeg_olympus_legacy_and_om_system_use_distinct_offset_bases() {
        let old = &b"OLYMP\0\x01\0"[..];
        let om = &b"OM SYSTEM\0\0\0MM\0\x04"[..];
        for (make, header, kind, count, base) in [
            ("OLYMPUS", old, 7, 12, 56),
            ("OLYMPUS", old, 2, 18, 56),
            ("OM Digital Solutions", om, 13, 1, 0),
        ] {
            let mut note = header.to_vec();
            note.extend(1u16.to_be_bytes());
            note.extend(be_entry(0x2020, kind, count, base + 40));
            note.resize(40, 0);
            note.extend(1u16.to_be_bytes());
            note.extend(be_entry(0x0501, 3, 1, 5200 << 16));
            note.extend([0; 4]);
            assert_eq!(jpeg_temperature(make, &note), Some(5200.));
        }
    }

    #[test]
    fn photo_properties_without_decoding_or_modifying_pixels() {
        use rawler::formats::tiff::TiffWriter;
        let mut data = Cursor::new(Vec::new());
        let mut writer = TiffWriter::new(&mut data).unwrap();
        let mut exif = writer.new_directory();
        exif.add_tag(36867u16, "2020:01:02 03:04:05");
        exif.add_tag(33437u16, Rational { n: 28, d: 10 });
        exif.add_tag(34855u16, 400u16);
        let offset = exif.build(&mut writer).unwrap();
        let mut root = writer.new_directory();
        root.add_tag(271u16, "Test camera maker");
        root.add_tag(272u16, "Test camera");
        root.add_tag(34665u16, offset);
        writer.build(root).unwrap();
        let bytes = data.into_inner();
        let (exif, make, model) = parse_exif(&bytes).unwrap();
        let values = properties(exif, make, model);
        assert_eq!(values["カメラ"], "Test camera");
        assert_eq!(values["ISO"], "400");
        assert_eq!(values["絞り"], "f/2.8");
        assert_eq!(values["撮影日時"], "2020:01:02 03:04:05");
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("photo.tiff");
        std::fs::write(&path, &bytes).unwrap();
        assert_eq!(read(&path).unwrap(), values);
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
        use image::ImageEncoder;
        let pixels = [32u8; 8 * 8 * 3];
        for extension in ["jpg", "png"] {
            let file = dir.path().join(format!("photo.{extension}"));
            let mut output = Vec::new();
            if extension == "jpg" {
                let mut encoder = image::codecs::jpeg::JpegEncoder::new(&mut output);
                encoder.set_exif_metadata(bytes.clone()).unwrap();
                encoder
                    .write_image(&pixels, 8, 8, image::ExtendedColorType::Rgb8)
                    .unwrap();
            } else {
                let mut encoder = image::codecs::png::PngEncoder::new(&mut output);
                encoder.set_exif_metadata(bytes.clone()).unwrap();
                encoder
                    .write_image(&pixels, 8, 8, image::ExtendedColorType::Rgb8)
                    .unwrap();
            }
            std::fs::write(&file, &output).unwrap();
            assert_eq!(read(&file).unwrap(), values);
            assert_eq!(std::fs::read(&file).unwrap(), output);
        }

        assert!(parse_exif(b"invalid").is_err());
        assert!(number(Rational { n: 1, d: 0 }).is_none());
    }
}
