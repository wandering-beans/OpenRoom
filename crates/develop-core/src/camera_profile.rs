//! Bounded DCP reader. User profiles take precedence over the packaged camera data.
use anyhow::{Result, ensure};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
};

pub type Matrix = [[f32; 3]; 3];
#[derive(Clone, Debug)]
pub struct HsvTable {
    pub dimensions: [usize; 3],
    pub values: Vec<[f32; 3]>,
    pub srgb_encoding: bool,
}
#[derive(Clone, Debug)]
pub struct CameraProfile {
    pub name: String,
    pub calibration_signature: String,
    pub color: [Matrix; 2],
    pub forward: Option<[Matrix; 2]>,
    pub temperatures: [f32; 2],
    pub hue_sat: [Option<HsvTable>; 2],
    pub look: Option<HsvTable>,
    pub curve: Vec<[f32; 2]>,
    pub exposure_offset: f32,
}

fn candidates(camera: &str) -> Vec<PathBuf> {
    if camera.contains(['/', '\\']) {
        return Vec::new();
    }
    let mut roots = Vec::new();
    if let Some(path) = std::env::var_os("OPENROOM_CAMERA_PROFILES") {
        roots.push(PathBuf::from(path));
    }
    if cfg!(target_os = "macos") {
        roots.push(PathBuf::from(
            "/Library/Application Support/Adobe/CameraRaw/CameraProfiles/Adobe Standard",
        ));
    }
    if let Some(path) = std::env::var_os("PROGRAMDATA") {
        roots.push(PathBuf::from(path).join("Adobe/CameraRaw/CameraProfiles/Adobe Standard"));
    }
    if let Some(path) = std::env::var_os("HOME") {
        roots.push(PathBuf::from(path).join(".local/share/OpenRoom/CameraProfiles"));
    }
    roots
        .into_iter()
        .flat_map(|root| {
            [
                root.join(format!("{camera} Adobe Standard.dcp")),
                root.join(format!("{camera}.dcp")),
                root.join(format!("{}.dcp", camera.to_uppercase())),
                root.join(format!("{camera}.icc")),
            ]
        })
        .collect()
}

pub enum InputProfile {
    Matrix,
    Dcp(Box<CameraProfile>),
    Icc(std::sync::Arc<moxcms::TransformF32Executor>),
}

impl InputProfile {
    pub fn dcp(&self) -> Option<&CameraProfile> {
        if let Self::Dcp(profile) = self {
            Some(profile)
        } else {
            None
        }
    }

    fn decode(name: &str, data: &[u8]) -> Option<Self> {
        if name.to_ascii_lowercase().ends_with(".dcp") {
            return parse(data).ok().map(Box::new).map(Self::Dcp);
        }
        let source = moxcms::ColorProfile::new_from_slice(data).ok()?;
        let mut dest = moxcms::ColorProfile::new_srgb();
        let linear = Some(moxcms::ToneReprCurve::Parametric(vec![1.]));
        dest.red_trc = linear.clone();
        dest.green_trc = linear.clone();
        dest.blue_trc = linear;
        dest.cicp = None;
        source
            .create_transform_f32(
                moxcms::Layout::Rgba,
                &dest,
                moxcms::Layout::Rgba,
                moxcms::TransformOptions {
                    allow_extended_range_rgb_xyz: true,
                    prefer_fixed_point: false,
                    ..Default::default()
                },
            )
            .ok()
            .map(Self::Icc)
    }
}

fn archive_path() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("OPENROOM_CAMERA_ARCHIVE") {
        return Some(path.into());
    }
    let exe = std::env::current_exe().ok()?;
    Some(exe.parent()?.join(if cfg!(target_os = "macos") {
        "../Resources/camera.zip"
    } else if cfg!(target_os = "linux") {
        "../share/openroom/camera.zip"
    } else {
        "camera.zip"
    }))
}

const MAX_PROFILE: u64 = 4 * 1024 * 1024;

fn bounded(reader: impl std::io::Read) -> Option<Vec<u8>> {
    use std::io::Read;
    let mut bytes = Vec::new();
    reader.take(MAX_PROFILE + 1).read_to_end(&mut bytes).ok()?;
    (bytes.len() as u64 <= MAX_PROFILE).then_some(bytes)
}

// The archive keeps repeated DCP tables only once. Offsets always address
// already allocated bytes in a bounded profile, and no member is extracted to disk.
fn member(archive: &mut zip::ZipArchive<std::fs::File>, name: &str) -> Option<Vec<u8>> {
    let entry = archive.by_name(name).ok()?;
    if entry.comment().is_empty() {
        return bounded(entry);
    }
    let parts: Vec<(usize, String)> = serde_json::from_str(entry.comment()).ok()?;
    if parts.len() > 2 {
        return None;
    }
    let mut bytes = bounded(entry)?;
    for (start, id) in parts {
        if id.len() != 64 || !id.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        let table = bounded(archive.by_name(&format!("tables/{id}")).ok()?)?;
        bytes
            .get_mut(start..start.checked_add(table.len())?)?
            .copy_from_slice(&table);
    }
    Some(bytes)
}

#[derive(serde::Deserialize)]
struct Area {
    frame: [usize; 2],
    crop: [i32; 4],
}

#[derive(serde::Deserialize)]
pub(crate) struct Calibration {
    area: Vec<Area>,
    matrix: Option<[i32; 9]>,
}

impl Calibration {
    pub fn matrix(&self) -> Option<Matrix> {
        let values = self.matrix?;
        Some(std::array::from_fn(|i| {
            std::array::from_fn(|j| values[3 * i + j] as f32 / 10000.)
        }))
    }

    pub fn area(&self, width: usize, height: usize) -> Option<[usize; 4]> {
        let row = self
            .area
            .iter()
            .find(|a| a.frame == [width, height])
            .or_else(|| self.area.iter().find(|a| a.frame == [0, 0]))?;
        let [x, y, w, h] = row.crop;
        let extent = |start: i32, len: i32, max: usize| {
            let remaining = i32::try_from(max).ok()?.checked_sub(start)?;
            let length = if len > 0 {
                len
            } else {
                remaining.checked_add(len)?
            };
            (start >= 0 && (6..=remaining).contains(&length)).then_some(length as usize)
        };
        Some([
            x as usize,
            y as usize,
            extent(x, w, width)?,
            extent(y, h, height)?,
        ])
    }
}

fn model_key(v: &str) -> String {
    v.chars()
        .filter(|c| !c.is_ascii_whitespace())
        .map(|c| c.to_ascii_uppercase())
        .collect()
}

// Rawler uses display names. The bundled indexes use manufacturer spellings.
fn camera_key(camera: &str) -> String {
    let key = model_key(camera);
    match key.as_str() {
        "NIKONZ62" | "NIKONZ6II" => "NIKONZ6_2",
        "NIKONZ72" | "NIKONZ7II" => "NIKONZ7_2",
        "PANASONICDMC-GX7II" => "PANASONICDMC-GX7MK2",
        "PENTAXK-1" => "RICOHPENTAXK-1",
        "PENTAXK-3" => "RICOHPENTAXK-3",
        "CANONEOS400D" => "CANONEOS400DDIGITAL",
        "CANONEOSR5MARKII" => "CANONEOSR5M2",
        "CANONEOSR6MARKII" => "CANONEOSR6M2",
        _ => return key,
    }
    .into()
}

pub(crate) fn calibration(camera: &str) -> Option<Calibration> {
    let mut archive = zip::ZipArchive::new(std::fs::File::open(archive_path()?).ok()?).ok()?;
    let bytes = member(&mut archive, "calibration.json")?;
    let mut models: HashMap<String, Calibration> = serde_json::from_slice(&bytes).ok()?;
    models.remove(&camera_key(camera))
}

fn bundled(camera: &str) -> Option<InputProfile> {
    let mut archive = zip::ZipArchive::new(std::fs::File::open(archive_path()?).ok()?).ok()?;
    let mut id = camera_key(camera);
    if let Ok(entry) = archive.by_name("dcpprofiles/camera_model_aliases.json")
        && let Some(bytes) = bounded(entry)
        && let Ok(aliases) = serde_json::from_slice::<HashMap<String, Vec<String>>>(&bytes)
        && let Some((model, _)) = aliases
            .iter()
            .find(|(_, names)| names.iter().any(|name| model_key(name) == id))
    {
        id = model_key(model);
    }
    for extension in ["dcp", "icc", "icm"] {
        let name = archive
            .file_names()
            .find(|name| {
                let path = Path::new(name);
                !name.starts_with("iccprofiles/output/")
                    && path
                        .extension()
                        .is_some_and(|ext| ext.eq_ignore_ascii_case(extension))
                    && path
                        .file_stem()
                        .and_then(|file| file.to_str())
                        .is_some_and(|model| model_key(model) == id)
            })
            .map(str::to_owned);
        if let Some(name) = name
            && let Some(data) = member(&mut archive, &name)
            && let Some(profile) = InputProfile::decode(&name, &data)
        {
            return Some(profile);
        }
    }
    None
}

pub fn installed(camera: &str) -> InputProfile {
    candidates(camera)
        .into_iter()
        .find_map(|path| {
            let data = bounded(std::fs::File::open(&path).ok()?)?;
            InputProfile::decode(path.to_str()?, &data)
        })
        .or_else(|| bundled(camera))
        .unwrap_or(InputProfile::Matrix)
}

pub fn signature(camera: &str) -> String {
    use std::hash::{DefaultHasher, Hash, Hasher};
    // A cache identifier must not expose a user's installation or home directory.
    let mut hasher = DefaultHasher::new();
    let mut found = false;
    let archive = archive_path();
    let packaged = std::env::var_os("OPENROOM_CAMERA_ARCHIVE").is_none();
    for path in candidates(camera).into_iter().chain(archive.clone()) {
        let Ok(meta) = path.metadata() else { continue };
        found = true;
        if packaged && Some(&path) == archive.as_ref() {
            // An AppImage has a different temporary mount point on each launch.
            (
                include_str!("../../../native/camera/source.json"),
                meta.len(),
            )
                .hash(&mut hasher);
            continue;
        }
        (&path, meta.len(), meta.modified().ok()).hash(&mut hasher);
        // Profile installers can replace a file while preserving its modification time.
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            (meta.dev(), meta.ino(), meta.ctime(), meta.ctime_nsec()).hash(&mut hasher);
        }
        #[cfg(not(unix))]
        if meta.is_file() && meta.len() <= MAX_PROFILE {
            std::fs::File::open(&path)
                .ok()
                .and_then(bounded)
                .hash(&mut hasher);
        }
    }
    if found {
        format!("{:016x}", hasher.finish())
    } else {
        String::new()
    }
}

fn parse(data: &[u8]) -> Result<CameraProfile> {
    ensure!(data.len() >= 8, "Truncated DCP header");
    let little = &data[..2] == b"II";
    ensure!(little || &data[..2] == b"MM", "Invalid DCP byte order");
    let word = |offset: usize| -> Result<u16> {
        let bytes: [u8; 2] = data
            .get(offset..offset + 2)
            .ok_or_else(|| anyhow::anyhow!("Truncated DCP"))?
            .try_into()?;
        Ok(if little {
            u16::from_le_bytes(bytes)
        } else {
            u16::from_be_bytes(bytes)
        })
    };
    let long = |offset: usize| -> Result<u32> {
        let bytes: [u8; 4] = data
            .get(offset..offset + 4)
            .ok_or_else(|| anyhow::anyhow!("Truncated DCP"))?
            .try_into()?;
        Ok(if little {
            u32::from_le_bytes(bytes)
        } else {
            u32::from_be_bytes(bytes)
        })
    };
    ensure!([42, 0x4352].contains(&word(2)?), "Not a DCP/TIFF profile");
    let offset = long(4)? as usize;
    let count = word(offset)? as usize;
    ensure!(count <= 256, "Too many DCP tags");
    let mut tags = HashMap::<u16, Vec<f32>>::new();
    let mut name = String::from("Camera profile");
    let mut calibration_signature = String::new();
    for i in 0..count {
        let entry = offset + 2 + i * 12;
        let tag = word(entry)?;
        let kind = word(entry + 2)?;
        let count = long(entry + 4)? as usize;
        let size = match kind {
            1 | 2 => 1,
            3 => 2,
            4 | 9 | 11 => 4,
            5 | 10 => 8,
            _ => continue,
        };
        let length = count
            .checked_mul(size)
            .ok_or_else(|| anyhow::anyhow!("DCP size overflow"))?;
        ensure!(length <= data.len(), "DCP tag exceeds file");
        let start = if length <= 4 {
            entry + 8
        } else {
            long(entry + 8)? as usize
        };
        ensure!(
            start
                .checked_add(length)
                .is_some_and(|end| end <= data.len()),
            "DCP tag out of bounds"
        );
        if tag == 50932 {
            calibration_signature = String::from_utf8_lossy(&data[start..start + length])
                .trim_end_matches('\0')
                .to_string();
        }
        if tag == 50936 {
            name = String::from_utf8_lossy(&data[start..start + length])
                .trim_end_matches('\0')
                .to_string();
        }
        if ![
            50721, 50722, 50778, 50779, 50964, 50965, 50937, 50938, 50939, 50940, 50981, 50982,
            51107, 51108, 51109,
        ]
        .contains(&tag)
        {
            continue;
        }
        let mut values = Vec::with_capacity(count);
        for n in 0..count {
            let pos = start + n * size;
            let value = match kind {
                3 => word(pos)? as f32,
                4 => long(pos)? as f32,
                9 => (long(pos)? as i32) as f32,
                11 => f32::from_bits(long(pos)?),
                5 => long(pos)? as f32 / long(pos + 4)? as f32,
                10 => (long(pos)? as i32) as f32 / (long(pos + 4)? as i32) as f32,
                _ => anyhow::bail!("Invalid DCP numeric type"),
            };
            ensure!(value.is_finite(), "Non-finite DCP value");
            values.push(value);
        }
        tags.insert(tag, values);
    }
    let matrix = |tag| -> Result<Matrix> {
        let values = tags
            .get(&tag)
            .ok_or_else(|| anyhow::anyhow!("Missing DCP matrix {tag}"))?;
        ensure!(
            values.len() == 9 && values.iter().all(|v| v.abs() <= 100.),
            "Invalid DCP matrix"
        );
        let m: Matrix = std::array::from_fn(|i| std::array::from_fn(|j| values[i * 3 + j]));
        let [a, b, c] = m;
        let det = a[0] * (b[1] * c[2] - b[2] * c[1]) - a[1] * (b[0] * c[2] - b[2] * c[0])
            + a[2] * (b[0] * c[1] - b[1] * c[0]);
        ensure!(det.abs() > 1e-10, "Singular DCP matrix");
        Ok(m)
    };
    let scalar = |tag, default| {
        tags.get(&tag)
            .and_then(|v| v.first())
            .copied()
            .unwrap_or(default)
    };
    let temperature = |tag| -> Result<f32> {
        Ok(match scalar(tag, 21.) as u16 {
            // EXIF LightSource codes. For fluorescent lamps use the midpoint
            // of each color-temperature range, as in the DNG reference model.
            3 | 17 => 2856.,
            10 | 19 | 21 => 6504.,
            23 => 5003.,
            1 | 4 | 9 | 18 | 20 => 5503.,
            11 | 22 => 7504.,
            12 => 6400.,
            13 => 5050.,
            2 | 14 => 4150.,
            15 => 3525.,
            16 => 2925.,
            24 => 3200.,
            _ => anyhow::bail!("Unsupported DCP illuminant"),
        })
    };
    let table = |dims, entries, encoding| -> Result<Option<HsvTable>> {
        let Some(values) = tags.get(&entries) else {
            return Ok(None);
        };
        let dims = tags
            .get(&dims)
            .ok_or_else(|| anyhow::anyhow!("Missing DCP table dimensions"))?;
        ensure!(
            dims.len() == 3
                && dims
                    .iter()
                    .all(|v| *v >= 1. && *v <= 256. && v.fract() == 0.)
                && dims[1] >= 2.,
            "Invalid DCP table dimensions"
        );
        let dimensions = [dims[0] as usize, dims[1] as usize, dims[2] as usize];
        ensure!(
            values.len() == dimensions.iter().product::<usize>() * 3,
            "DCP table length mismatch"
        );
        ensure!(
            [0., 1.].contains(&scalar(encoding, 0.)),
            "Unsupported DCP table encoding"
        );
        Ok(Some(HsvTable {
            dimensions,
            values: values.as_chunks::<3>().0.to_vec(),
            srgb_encoding: scalar(encoding, 0.) == 1.,
        }))
    };
    let points = tags.get(&50940).cloned().unwrap_or_default();
    ensure!(
        points.len() % 2 == 0 && points.iter().all(|v| (0. ..=1.).contains(v)),
        "Invalid DCP tone curve"
    );
    let curve = points.as_chunks::<2>().0.to_vec();
    ensure!(
        curve.windows(2).all(|p| p[0][0] < p[1][0]),
        "Unordered DCP tone curve"
    );
    let color1 = matrix(50721)?;
    Ok(CameraProfile {
        name,
        calibration_signature,
        color: [
            color1,
            if tags.contains_key(&50722) {
                matrix(50722)?
            } else {
                color1
            },
        ],
        forward: if tags.contains_key(&50964) {
            let first = matrix(50964)?;
            Some([
                first,
                if tags.contains_key(&50965) {
                    matrix(50965)?
                } else {
                    first
                },
            ])
        } else {
            None
        },
        temperatures: [temperature(50778)?, temperature(50779)?],
        hue_sat: [table(50937, 50938, 51107)?, table(50937, 50939, 51107)?],
        look: table(50981, 50982, 51108)?,
        curve,
        exposure_offset: scalar(51109, 0.).clamp(-10., 10.),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "requires OPENROOM_CAMERA_ARCHIVE pointing to the packaged calibration files"]
    fn every_packaged_input_profile_decodes() {
        let file = std::fs::File::open(archive_path().unwrap()).unwrap();
        let mut archive = zip::ZipArchive::new(file).unwrap();
        let mut failed = Vec::new();
        let mut tested = 0;
        for index in 0..archive.len() {
            let name = archive.by_index(index).unwrap().name().to_owned();
            if name.ends_with(".dcp") || name.starts_with("iccprofiles/input/") {
                tested += 1;
                let data = member(&mut archive, &name).unwrap();
                if let Some(source) = std::env::var_os("OPENROOM_CAMERA_SOURCE") {
                    let original =
                        std::fs::read(Path::new(&source).join("rtdata").join(&name)).unwrap();
                    assert!(original == data, "Profile did not round trip: {name}");
                }
                if InputProfile::decode(&name, &data).is_none() {
                    failed.push((name, parse(&data).err()));
                }
            }
        }
        assert!(tested > 0);
        assert!(failed.is_empty(), "{failed:?}");
        for camera in [
            "Canon EOS M50",
            "Canon EOS 400D",
            "Nikon Z 6 2",
            "Panasonic DMC-GX7 II",
            "Pentax K-1",
            "Pentax K-3",
        ] {
            assert!(
                matches!(bundled(camera), Some(InputProfile::Dcp(_))),
                "{camera}"
            );
        }
        eprintln!("Decoded {tested} input profiles");
    }

    #[test]
    fn readout_uses_the_matching_sensor_size_and_checks_margins() {
        let info = Calibration {
            matrix: None,
            area: vec![
                Area {
                    frame: [0, 0],
                    crop: [10, 20, -5, 0],
                },
                Area {
                    frame: [800, 600],
                    crop: [16, 24, 750, 530],
                },
            ],
        };
        assert_eq!(info.area(800, 600), Some([16, 24, 750, 530]));
        assert_eq!(info.area(640, 480), Some([10, 20, 625, 460]));
        assert_eq!(info.area(12, 480), None);
    }

    #[test]
    fn reads_both_byte_orders_and_rejects_singular_matrices() {
        for little in [true, false] {
            let word = |v: u16| {
                if little {
                    v.to_le_bytes()
                } else {
                    v.to_be_bytes()
                }
            };
            let long = |v: u32| {
                if little {
                    v.to_le_bytes()
                } else {
                    v.to_be_bytes()
                }
            };
            let mut bytes = if little {
                b"II".to_vec()
            } else {
                b"MM".to_vec()
            };
            bytes.extend(word(0x4352));
            bytes.extend(long(8));
            bytes.extend(word(1));
            bytes.extend(word(50721));
            bytes.extend(word(11));
            bytes.extend(long(9));
            bytes.extend(long(26));
            bytes.extend(long(0));
            for value in [1f32, 0., 0., 0., 1., 0., 0., 0., 1.] {
                bytes.extend(long(value.to_bits()));
            }
            let profile = parse(&bytes).unwrap();
            assert_eq!(profile.color[0], [[1., 0., 0.], [0., 1., 0.], [0., 0., 1.]]);
            assert_eq!(profile.color[0], profile.color[1]);
            bytes[26..30].fill(0);
            assert!(parse(&bytes).is_err());
        }
    }
    #[test]
    fn rejects_truncated_and_oversized_profile_entries() {
        for bytes in [
            vec![],
            b"IIRC\x08\0\0\0\xff\xff".to_vec(),
            b"IIRC\xff\xff\xff\xff".to_vec(),
        ] {
            assert!(parse(&bytes).is_err());
        }
        let mut bytes = b"IIRC\x08\0\0\0\x01\0".to_vec();
        bytes.extend_from_slice(&50721u16.to_le_bytes());
        bytes.extend_from_slice(&10u16.to_le_bytes());
        bytes.extend_from_slice(&u32::MAX.to_le_bytes());
        bytes.extend_from_slice(&0u32.to_le_bytes());
        assert!(parse(&bytes).is_err());
    }
}
