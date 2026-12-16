//! OpenRoom's ONNX Runtime model cache. The system's Core ML cache is separate.
use anyhow::{Context, Result};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    fs::{self, File},
    io,
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
};

fn root() -> Result<PathBuf> {
    let caches = std::env::home_dir().context("Missing user cache directory")?.join("Library/Caches");
    let current = caches.join(crate::profile::APP_ID).join("coreml");
    let previous = caches.join(crate::profile::PREVIOUS_ID).join("coreml");
    Ok(if !current.exists() && previous.is_dir() { previous } else { current })
}

fn model_key(model: &Path) -> io::Result<String> {
    // A weight change can preserve the ONNX graph and filename.
    let mut digest = Sha256::new();
    io::copy(&mut File::open(model)?, &mut digest)?;
    Ok(format!("{:x}", digest.finalize()))
}

pub(super) fn in_use() -> Result<File> {
    let root = root()?;
    fs::create_dir_all(&root)?;
    let guard = File::open(root)?;
    guard.lock_shared()?;
    Ok(guard)
}

pub(super) fn prepare(model: &Path) -> Result<(PathBuf, File)> {
    let directory = root()?.join(model_key(model)?);
    fs::create_dir_all(&directory)?;
    let lock = File::options()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(directory.join(".compile.lock"))?;
    lock.lock()?;
    Ok((directory, lock))
}

pub(crate) fn cleanup() {
    if let Ok(root) = root() {
        prune(&root);
    }
}

fn plain_dir(path: &Path) -> bool {
    path.symlink_metadata().is_ok_and(|meta| meta.is_dir())
}

fn local_model(model: &Path) -> bool {
    // An unmounted volume or network share does not imply that its app was removed.
    const LOCAL: &[&str] = &[
        "/Applications",
        "/Users",
        "/private/tmp",
        "/tmp",
        "/private/var/folders",
    ];
    if !LOCAL.iter().any(|base| model.starts_with(base)) {
        return false;
    }
    let bundle = model.ends_with("Contents/MacOS/../Resources/ai-denoise/model_bayer.onnx");
    let parents = model
        .components()
        .filter(|part| *part == std::path::Component::ParentDir)
        .count();
    parents == usize::from(bundle)
        && (bundle
            || model.ends_with("Contents/Resources/ai-denoise/model_bayer.onnx")
            || model.ends_with(".tools/ai-denoise/model_bayer.onnx"))
}

fn cached_model(dir: &Path) -> Option<PathBuf> {
    let name = dir.file_name()?.to_str()?;
    if name.parse::<u64>().ok()?.to_string() != name || !plain_dir(dir) {
        return None;
    }
    let program = dir.join("0_static_mlprogram");
    let package = program.join("model");
    if !plain_dir(&program)
        || !plain_dir(&package)
        || !package
            .join("Manifest.json")
            .symlink_metadata()
            .ok()?
            .is_file()
    {
        return None;
    }
    let marker = dir.join("model.txt");
    let meta = marker.symlink_metadata().ok()?;
    if !meta.is_file() || meta.len() > 4096 {
        return None;
    }
    let model = PathBuf::from(fs::read_to_string(marker).ok()?);
    local_model(&model).then_some(model)
}

fn prune(root: &Path) {
    if !root.parent().is_some_and(plain_dir) || !plain_dir(root) {
        return;
    }
    let Ok(guard) = File::open(root) else { return };
    if guard.try_lock().is_err() {
        return;
    }
    let Ok(versions) = fs::read_dir(root) else {
        return;
    };
    let mut models: HashMap<PathBuf, Vec<PathBuf>> = HashMap::new();
    for version in versions.flatten() {
        let name = version.file_name();
        if !name
            .to_str()
            .is_some_and(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))
            || !version.file_type().is_ok_and(|kind| kind.is_dir())
        {
            continue;
        }
        let Ok(entries) = fs::read_dir(version.path()) else {
            continue;
        };
        for entry in entries.flatten() {
            if let Some(model) = cached_model(&entry.path()) {
                models.entry(model).or_default().push(entry.path());
            }
        }
    }
    for (model, entries) in models {
        // Only hash weights when multiple versions refer to the same installed model.
        let keep = match model.try_exists() {
            Ok(false) => None,
            Ok(true) if entries.len() > 1 && model.is_file() => {
                let Ok(key) = model_key(&model) else { continue };
                let current = root.join(key);
                if !entries.iter().any(|dir| dir.parent() == Some(&current)) {
                    continue;
                }
                Some(current)
            }
            _ => continue,
        };
        for dir in entries {
            let Some(version) = dir.parent() else {
                continue;
            };
            if keep.as_deref() == Some(version) {
                continue;
            }
            // Earlier workers only lock this file during compilation.
            let Ok(lock) = File::options()
                .read(true)
                .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
                .open(version.join(".compile.lock"))
            else {
                continue;
            };
            if !lock.metadata().is_ok_and(|meta| meta.is_file())
                || lock.try_lock().is_err()
                || !plain_dir(version)
                || cached_model(&dir).as_ref() != Some(&model)
                || (keep.is_none() && !matches!(model.try_exists(), Ok(false)))
            {
                continue;
            }
            // Keep unknown siblings, including caches produced by newer runtimes.
            if fs::remove_dir_all(dir.join("0_static_mlprogram")).is_ok() {
                let _ = fs::remove_file(dir.join("model.txt"));
                let _ = fs::remove_dir(dir);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    fn entry(version: &Path, id: u64, model: &Path) -> PathBuf {
        let dir = version.join(id.to_string());
        fs::create_dir_all(dir.join("0_static_mlprogram/model")).unwrap();
        fs::write(dir.join("0_static_mlprogram/model/Manifest.json"), "{}").unwrap();
        fs::write(dir.join("model.txt"), model.to_str().unwrap()).unwrap();
        File::create(version.join(".compile.lock")).unwrap();
        dir
    }

    #[test]
    fn removes_only_unused_local_models_when_no_worker_is_active() -> Result<()> {
        let temp = tempfile::tempdir_in("/private/tmp")?;
        let root = temp.path().join("coreml");
        let version = root.join("a".repeat(64));
        let bundle = "OpenRoom.app/Contents/MacOS/../Resources/ai-denoise/model_bayer.onnx";
        let removed = entry(&version, 1, &temp.path().join(bundle));
        let model = temp.path().join(".tools/ai-denoise/model_bayer.onnx");
        fs::create_dir_all(model.parent().unwrap())?;
        fs::write(&model, "model")?;
        let installed = entry(&version, 2, &model);
        let offline = entry(&version, 3, &Path::new("/Volumes/Offline").join(bundle));
        let invalid = entry(&version, 4, Path::new("unknown"));
        let escaped = entry(
            &version,
            10,
            &temp.path().join("../../../Volumes/Offline").join(bundle),
        );
        let unrecognized = entry(&version, 8, &temp.path().join(bundle));
        fs::remove_file(unrecognized.join("0_static_mlprogram/model/Manifest.json"))?;
        let sibling = entry(&version, 9, &temp.path().join(bundle));
        fs::write(sibling.join("other.txt"), "keep")?;
        let elsewhere = entry(&temp.path().join("other"), 5, &temp.path().join(bundle));
        symlink(elsewhere.parent().unwrap(), root.join("b".repeat(64)))?;
        symlink(&elsewhere, version.join("6"))?;
        let link = entry(&version, 7, &model);
        fs::remove_file(link.join("model.txt"))?;
        symlink(elsewhere.join("model.txt"), link.join("model.txt"))?;
        let reader = File::open(&root)?;
        reader.lock_shared()?;
        prune(&root);
        assert!(removed.exists());
        drop(reader);
        let compiler = File::open(version.join(".compile.lock"))?;
        compiler.lock()?;
        prune(&root);
        assert!(removed.exists());
        drop(compiler);
        prune(&root);
        prune(&root);
        assert!(!removed.exists());
        assert!(unrecognized.join("model.txt").exists());
        assert_eq!(fs::read_to_string(sibling.join("other.txt"))?, "keep");
        for dir in [installed, offline, invalid, escaped, elsewhere, link] {
            assert!(dir.join("0_static_mlprogram/model/Manifest.json").exists());
        }
        Ok(())
    }

    #[test]
    fn keeps_current_weights_and_requires_a_matching_replacement() -> Result<()> {
        let temp = tempfile::tempdir_in("/private/tmp")?;
        let root = temp.path().join("coreml");
        let model = temp.path().join(".tools/ai-denoise/model_bayer.onnx");
        fs::create_dir_all(model.parent().unwrap())?;
        fs::write(&model, "new weights")?;
        let old = entry(&root.join("a".repeat(64)), 12, &model);
        let other = entry(&root.join("b".repeat(64)), 12, &model);
        prune(&root);
        assert!(old.exists() && other.exists());
        let current = entry(&root.join(model_key(&model)?), 12, &model);
        prune(&root);
        assert!(current.exists());
        assert!(!old.exists() && !other.exists());
        Ok(())
    }
}
