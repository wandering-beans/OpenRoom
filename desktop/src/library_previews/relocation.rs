use super::{Images, Store, VERSION};
use openroom_catalog::{
    Catalog,
    previews::PreviewRecord,
    relink::{FolderSelection, RelinkReport},
};
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::{fs::File, io::Read, path::Path};

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Binding {
    pub(super) file_id: String,
    // Include the photo ID so importing a replacement at the old path owns separate files.
    pub(super) storage_stamp: String,
    pub(super) thumbnail_crc: u32,
    pub(super) large_crc: u32,
}

impl Binding {
    pub(super) fn new(path: &Path, id: i64, stamp: &str) -> Option<Self> {
        Some(Self {
            file_id: file_id(path)?,
            storage_stamp: format!("{id}:{stamp}"),
            thumbnail_crc: 0,
            large_crc: 0,
        })
    }

    pub(super) fn matches(&self, path: &Path) -> bool {
        file_id(path).as_ref() == Some(&self.file_id)
    }
}

pub(crate) fn file_id(path: &Path) -> Option<String> {
    let version = openroom_media::FileVersion::read(path).ok()?;
    let (volume, index) = version.id?;
    // Keep existing bindings valid across moves: renames can change ctime.
    let system = if cfg!(windows) { "win" } else { "unix" };
    let modified = openroom_catalog::unix_nanos(version.modified);
    let birth = version.created.map(openroom_catalog::unix_nanos);
    Some(format!("{system}:{volume}:{index}:{}:{modified}:{birth:?}", version.bytes))
}

impl Store {
    pub(crate) fn restore(&self, catalog: &mut Catalog, report: &mut RelinkReport, cache: &Path) -> Result<()> {
        let _workspace = self.workspace.write().unwrap();
        catalog.confirm_restorations(report)?;
        self.finish_trash_cleanup(catalog, cache, false)
    }

    pub(crate) fn relink_folder(
        &self,
        catalog: &mut Catalog,
        selection: &FolderSelection,
        directory: &Path,
        cancelled: impl Fn() -> bool,
    ) -> Result<RelinkReport> {
        let _workspace = self.workspace.write().unwrap();
        catalog.relink_selection_with_previews(selection, directory, cancelled, |record, path| {
            self.reusable_images(record, path)
        })
    }

    pub(super) fn reusable_images(&self, record: &PreviewRecord, path: &Path) -> Option<String> {
        let mut images: Images = serde_json::from_str(record.data.as_ref()?).ok()?;
        let binding = images.binding.as_ref()?;
        if !binding.matches(path)
            || images.version != VERSION
            || !["avif", "jpg"].contains(&images.extension.as_str())
            || (images.extension == "avif" && !self.avif.load(std::sync::atomic::Ordering::SeqCst))
        {
            return None;
        }
        if images.outdated(openroom_media::is_raw(path)) {
            return None;
        }
        let complete = |bound, bytes, crc| {
            let path = self.path(
                &binding.storage_stamp,
                &images.extension,
                bound,
                &images.render_version,
            );
            preview_intact(&path, &self.directory, bytes, crc)
        };
        if !complete(1600, images.large_bytes, binding.large_crc) {
            return None;
        }
        if !complete(384, images.thumbnail_bytes, binding.thumbnail_crc) {
            images.thumbnail_bytes = 0;
        }
        serde_json::to_string(&images).ok()
    }
}

fn preview_intact(path: &Path, directory: &Path, bytes: u64, crc: u32) -> bool {
    fn verify(path: &Path, directory: &Path, bytes: u64, crc: u32) -> std::io::Result<bool> {
        let meta = std::fs::symlink_metadata(path)?;
        if !meta.is_file()
            || bytes == 0
            || meta.len() != bytes
            || !path.canonicalize()?.starts_with(directory.canonicalize()?)
        {
            return Ok(false);
        }
        let mut file = File::open(path)?;
        let mut sum = crc32fast::Hasher::new();
        let mut buf = [0; 16384];
        loop {
            let read = file.read(&mut buf)?;
            if read == 0 {
                break;
            }
            sum.update(&buf[..read]);
        }
        Ok(sum.finalize() == crc)
    }
    verify(path, directory, bytes, crc).unwrap_or(false)
}
