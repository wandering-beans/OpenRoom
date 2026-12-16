//! Keep the live bundle in place until its verified replacement is ready on the same volume.
use crate::Reply;
use std::{
    ffi::CString,
    fs, io,
    os::unix::{ffi::OsStrExt, fs::PermissionsExt},
    path::Path,
    process::Command,
};

fn app_info(bundle: &Path) -> Option<plist::Dictionary> {
    if bundle.is_symlink() || bundle.extension()? != "app" {
        return None;
    }
    let info = plist::Value::from_file(bundle.join("Contents/Info.plist"))
        .ok()?
        .into_dictionary()?;
    let id = info.get("CFBundleIdentifier")?.as_string()?;
    if !matches!(id, crate::profile::APP_ID | crate::profile::PREVIOUS_ID)
        || info.get("CFBundleExecutable")?.as_string()? != "OpenRoom"
    {
        return None;
    }
    Some(info)
}

// A development bundle can have an identical executable name but a different identifier.
pub(super) fn installed_bundle(executable: &Path) -> Option<&Path> {
    let bundle = executable.ancestors().nth(3)?;
    (executable.ends_with("Contents/MacOS/OpenRoom")
        && fs::symlink_metadata(executable).is_ok_and(|m| m.is_file())
        && app_info(bundle).is_some())
    .then_some(bundle)
}

pub(super) fn install(executable: &Path, bytes: &[u8], version: &str) -> Reply<()> {
    let live = installed_bundle(executable)
        .ok_or("更新はインストール済みのOpenRoomから実行してください。")?;
    let parent = live.parent().ok_or("Missing application directory")?;
    let staging = tempfile::Builder::new()
        .prefix(".openroom-update-")
        .tempdir_in(parent)
        .map_err(install_error)?;
    let mut archive = tar::Archive::new(flate2::read::GzDecoder::new(bytes));
    archive.unpack(staging.path()).map_err(install_error)?;
    let new = staging.path().join("OpenRoom.app");
    verify_bundle(&new, version)?;
    swap(live, &new).map_err(install_error)
}

fn install_error(error: io::Error) -> String {
    if error.kind() == io::ErrorKind::PermissionDenied {
        "アプリを置き換える権限がありません。管理者に更新を依頼してください。".into()
    } else {
        error.to_string()
    }
}

fn verify_bundle(bundle: &Path, version: &str) -> Reply<()> {
    let invalid = "更新ファイルのアプリ名、バージョン、または署名が一致しません。";
    let info = app_info(bundle).ok_or(invalid)?;
    let field = |key: &str| info.get(key)?.as_string();
    let executable = bundle.join("Contents/MacOS/OpenRoom");
    if field("CFBundleShortVersionString") != Some(version)
        || !fs::symlink_metadata(&executable)
            .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        || !Command::new("/usr/bin/codesign")
            .args(["--verify", "--deep", "--strict"])
            .arg(bundle)
            .output()
            .is_ok_and(|output| output.status.success())
    {
        return Err(invalid.into());
    }
    super::require_macos(field("LSMinimumSystemVersion"))
}

fn swap(live: &Path, staged: &Path) -> io::Result<()> {
    let live = CString::new(live.as_os_str().as_bytes())?;
    let staged = CString::new(staged.as_os_str().as_bytes())?;
    // SAFETY: both paths are NUL-terminated and owned for the entire call. RENAME_SWAP
    // either exchanges the two directories atomically or changes neither.
    if unsafe { libc::renamex_np(live.as_ptr(), staged.as_ptr(), libc::RENAME_SWAP) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failed_swap_keeps_old_application_at_its_original_path() {
        let temp = tempfile::tempdir().unwrap();
        let live = temp.path().join("写真 OpenRoom.app");
        fs::create_dir(&live).unwrap();
        fs::write(live.join("old"), b"installed").unwrap();
        let staged = temp.path().join("staged.app");
        assert!(swap(&live, &staged).is_err());
        assert_eq!(fs::read(live.join("old")).unwrap(), b"installed");
        fs::create_dir(&staged).unwrap();
        fs::write(staged.join("new"), b"verified").unwrap();
        swap(&live, &staged).unwrap();
        assert_eq!(fs::read(live.join("new")).unwrap(), b"verified");
        assert_eq!(fs::read(staged.join("old")).unwrap(), b"installed");
    }
}
