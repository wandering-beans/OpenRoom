//! Publish only a complete AppImage. Even an interrupted write leaves the old path runnable.
use std::{
    fs,
    io::{self, Write},
    os::unix::fs::PermissionsExt,
    path::Path,
};

pub(super) fn install(image: &Path, bytes: &[u8]) -> io::Result<()> {
    let image = image.canonicalize()?;
    let mode = fs::metadata(&image)?.permissions().mode() & 0o777;
    if mode & 0o111 == 0 || !super::linux_appimage_header(bytes) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Invalid AppImage",
        ));
    }
    let mut staged = tempfile::NamedTempFile::new_in(image.parent().unwrap())?;
    staged.write_all(bytes)?;
    staged
        .as_file()
        .set_permissions(fs::Permissions::from_mode(mode))?;
    staged.as_file().sync_all()?;
    staged.persist(image)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failed_install_preserves_original_and_success_keeps_permissions_and_symlink() {
        let dir = tempfile::tempdir().unwrap();
        let image = dir.path().join("OpenRoom.AppImage");
        let link = dir.path().join("Open Room");
        std::os::unix::fs::symlink(&image, &link).unwrap();
        fs::write(&image, b"old").unwrap();
        fs::set_permissions(&image, fs::Permissions::from_mode(0o750)).unwrap();
        let mut header = [0; 64];
        header[..11].copy_from_slice(b"\x7fELF\x02\x01\x01\0AI\x02");
        header[18] = 62;
        assert!(install(&link, &header[..63]).is_err());
        assert_eq!(fs::read(&link).unwrap(), b"old");
        install(&link, &header).unwrap();
        assert!(link.is_symlink());
        assert_eq!(fs::read(image).unwrap(), header);
        assert_eq!(
            fs::metadata(link).unwrap().permissions().mode() & 0o777,
            0o750
        );
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 2);
    }
}
