//! File identity shared by the catalog, preview workers, and export queue.
use std::{
    fs::File,
    io,
    path::Path,
    time::{SystemTime, UNIX_EPOCH},
};

pub const SUPPORTED_EXTENSIONS: &[&str] = &[
    "dng", "cr2", "cr3", "crw", "arw", "sr2", "srf", "raf", "nef", "nrw", "rw2", "orf", "pef",
    "rwl", "srw", "3fr", "fff", "iiq", "heic", "heif", "hif", "jpg", "jpeg", "png", "tif", "tiff",
    "avif", "psd", "psb",
];
pub const RAW_EXTENSIONS: &[&str] = &[
    "dng", "cr2", "cr3", "crw", "arw", "sr2", "srf", "raf", "nef", "nrw", "rw2", "orf", "pef",
    "rwl", "srw", "3fr", "fff", "iiq",
];
pub fn supported(s: &str) -> bool {
    SUPPORTED_EXTENSIONS.contains(&s)
}

/// Signed nanoseconds for catalog timestamps and source fingerprints.
pub fn unix_nanos(time: SystemTime) -> i128 {
    match time.duration_since(UNIX_EPOCH) {
        Ok(duration) => duration.as_nanos() as i128,
        Err(error) => -(error.duration().as_nanos() as i128),
    }
}
/// Size in bytes, modification time (Unix nanoseconds), and persistent filesystem identity.
pub type FileStamp = (i64, i64, String);

/// Include change time in short-lived cache keys so an in-place save with a restored
/// modification time does not reuse an earlier image.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct FileVersion {
    pub bytes: u64,
    pub modified: SystemTime,
    pub created: Option<SystemTime>,
    pub id: Option<(u64, u128)>,
    #[cfg(unix)]
    change: (i64, i64),
    #[cfg(windows)]
    change: i64,
    #[cfg(windows)]
    catalog_id: Option<(u32, u64, u64)>,
}

impl FileVersion {
    /// Keep the identity format used by existing catalogs on each platform.
    pub fn stamp(&self, path: &Path) -> io::Result<FileStamp> {
        let bytes = i64::try_from(self.bytes).map_err(|_| io::Error::other("File too large"))?;
        let modified = unix_nanos(self.modified).clamp(i64::MIN.into(), i64::MAX.into()) as i64;
        #[cfg(unix)]
        let identity = self.id.map(|(dev, ino)| {
            let birth = self
                .created
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            format!("{dev}:{ino}:{birth}")
        });
        #[cfg(windows)]
        let identity = self
            .catalog_id
            .map(|(volume, index, created)| format!("win:{volume}:{index}:{created}"));
        #[cfg(not(any(unix, windows)))]
        let identity = None;
        Ok((
            bytes,
            modified,
            identity.unwrap_or_else(|| format!("path:{}", path.display())),
        ))
    }

    pub fn read(path: &Path) -> io::Result<Self> {
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            use windows_sys::Win32::Storage::FileSystem::FILE_READ_ATTRIBUTES;
            Self::from_file(
                &File::options()
                    .access_mode(FILE_READ_ATTRIBUTES)
                    .open(path)?,
            )
        }
        #[cfg(not(windows))]
        Self::from_metadata(path.metadata()?)
    }

    /// Inspect the actual open handle, even if another file has already taken the path.
    pub fn from_file(file: &File) -> io::Result<Self> {
        #[cfg(not(windows))]
        return Self::from_metadata(file.metadata()?);

        #[cfg(windows)]
        {
            use std::os::windows::io::AsRawHandle;
            use windows_sys::Win32::Storage::FileSystem::{
                BY_HANDLE_FILE_INFORMATION, FILE_BASIC_INFO, FILE_ID_INFO, FileBasicInfo,
                FileIdInfo, GetFileInformationByHandle, GetFileInformationByHandleEx,
            };
            let metadata = file.metadata()?;
            if !metadata.is_file() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "Not a regular photo file",
                ));
            }
            let mut id = FILE_ID_INFO::default();
            let mut info = BY_HANDLE_FILE_INFORMATION::default();
            let mut basic = FILE_BASIC_INFO::default();
            // The writable structures and the borrowed handle stay live throughout the calls.
            // Network filesystems may not implement FileIdInfo or the NT change time.
            unsafe {
                if GetFileInformationByHandle(file.as_raw_handle(), &mut info) == 0 {
                    info = BY_HANDLE_FILE_INFORMATION::default();
                }
                if GetFileInformationByHandleEx(
                    file.as_raw_handle(),
                    FileIdInfo,
                    (&raw mut id).cast(),
                    size_of::<FILE_ID_INFO>() as u32,
                ) == 0
                {
                    id = FILE_ID_INFO::default();
                }
                if GetFileInformationByHandleEx(
                    file.as_raw_handle(),
                    FileBasicInfo,
                    (&raw mut basic).cast(),
                    size_of::<FILE_BASIC_INFO>() as u32,
                ) == 0
                {
                    basic.ChangeTime = 0;
                }
            }
            let index = u128::from_le_bytes(id.FileId.Identifier);
            let legacy = (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow);
            let created = (u64::from(info.ftCreationTime.dwHighDateTime) << 32)
                | u64::from(info.ftCreationTime.dwLowDateTime);
            let catalog_id = (legacy != 0).then_some((info.dwVolumeSerialNumber, legacy, created));
            Ok(Self {
                bytes: metadata.len(),
                modified: metadata.modified()?,
                created: metadata.created().ok(),
                id: (index != 0 && id.VolumeSerialNumber != 0)
                    .then_some((id.VolumeSerialNumber, index))
                    .or_else(|| catalog_id.map(|(v, i, _)| (v.into(), i.into()))),
                catalog_id,
                change: basic.ChangeTime,
            })
        }
    }

    #[cfg(not(windows))]
    fn from_metadata(meta: std::fs::Metadata) -> io::Result<Self> {
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt;
        if !meta.is_file() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Not a regular photo file",
            ));
        }
        Ok(Self {
            bytes: meta.len(),
            modified: meta.modified()?,
            created: meta.created().ok(),
            #[cfg(unix)]
            id: (meta.ino() != 0).then_some((meta.dev(), meta.ino().into())),
            #[cfg(unix)]
            change: (meta.ctime(), meta.ctime_nsec()),
            #[cfg(not(unix))]
            id: None,
        })
    }
}
