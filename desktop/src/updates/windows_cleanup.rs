use std::{fs, path::Path};

fn plain_type(path: &Path) -> std::io::Result<fs::FileType> {
    let metadata = fs::symlink_metadata(path)?;
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        use windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
        if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 {
            return Err(std::io::ErrorKind::InvalidInput.into());
        }
    }
    Ok(metadata.file_type())
}

// The Tauri updater leaves its NSIS installer in %TEMP% when it exits to run setup.
pub(super) fn remove_installers(temp: &Path, package: &tauri::PackageInfo) -> bool {
    let Ok(entries) = fs::read_dir(temp) else {
        return false;
    };
    let prefix = format!("{}-", package.name);
    let mut locked = false;
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some((version, random)) = name
            .to_str()
            .and_then(|name| name.strip_prefix(&prefix))
            .and_then(|name| name.rsplit_once("-updater-"))
        else {
            continue;
        };
        if random.len() != 6 || !random.bytes().all(|c| c.is_ascii_alphanumeric()) {
            continue;
        }
        let Ok(installer_version) = version.parse() else {
            continue;
        };
        if package.version < installer_version {
            continue;
        }
        let dir = entry.path();
        if !plain_type(&dir).is_ok_and(|kind| kind.is_dir()) {
            continue;
        }
        let installer = dir.join(format!("{prefix}{version}-installer.exe"));
        let removed = plain_type(&installer).and_then(|kind| {
            if kind.is_file() {
                fs::remove_file(&installer)?;
            }
            Ok(())
        });
        if let Err(error) = removed {
            locked |= error.kind() == std::io::ErrorKind::PermissionDenied
                || error.raw_os_error() == Some(32);
        }
        // Only an empty updater directory belongs to this cleanup.
        let _ = fs::remove_dir(dir);
    }
    locked
}
