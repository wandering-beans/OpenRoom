//! Catalog-owned library images, separate from disposable development working files.
use crate::{AppState, Catalog, Preview};
use anyhow::{Context, Result, ensure};
use openroom_catalog::previews::PreviewSnapshot;
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    hash::{Hash, Hasher},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, Weak,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::SystemTime,
};

mod relocation;
#[cfg(test)]
#[path = "library_previews/relocation_tests.rs"]
mod relocation_tests;
use relocation::Binding;
pub(crate) use relocation::file_id;

const VERSION: &str = "library-avif-srgb-v1";
const IMAGE_LIMIT: u64 = 7_500_000_000;
const TOTAL_LIMIT: u64 = 9_500_000_000; // Stored previews and database only; leave 500 MB for atomic replacements.
pub(crate) const IMPORT_RESERVE: u64 = 64 * 1024 * 1024;

#[derive(Debug)]
struct StorageFull(&'static str);
impl std::fmt::Display for StorageFull {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.0)
    }
}
impl std::error::Error for StorageFull {}

#[derive(Clone, Default, Serialize)]
pub struct Progress {
    pub total: usize,
    pub ready: usize,
    pub generated: usize,
    pub retained: usize,
    pub failed: usize,
    pub cancelled: bool,
    pub paused: bool,
    pub error: Option<String>,
    pub last_ready_id: Option<i64>,
}

#[derive(Serialize, Deserialize)]
struct Images {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    camera_profile: Option<openroom_develop::CameraProfileKey>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    binding: Option<Binding>,
    version: String,
    #[serde(default)]
    render_version: String,
    #[serde(default)]
    raw_developed: bool,
    #[serde(default)]
    camera_fallback: bool,
    #[serde(default)]
    jpeg_fallback: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    rejected_large_avif: bool,
    extension: String,
    width: usize,
    height: usize,
    large: [usize; 2],
    thumbnail: [usize; 2],
    large_bytes: u64,
    thumbnail_bytes: u64,
}

// Read once per check. Never retain a snapshot across a queue wait or a render.
struct StoredPair {
    photo: PreviewSnapshot,
    images: Option<Images>,
}

impl StoredPair {
    fn read(catalog: &Catalog, id: i64) -> Result<Option<Self>> {
        Ok(catalog.preview_snapshot(id)?.map(|photo| {
            let images = photo.record.as_ref()
                .and_then(|record| record.data.as_deref())
                .and_then(|data| serde_json::from_str(data).ok());
            Self { photo, images }
        }))
    }

    fn require(catalog: &Catalog, id: i64) -> Result<Self> {
        Self::read(catalog, id)?.context("Photo not found")
    }

    fn outdated_development(&self) -> bool {
        self.images.as_ref().is_some_and(|images| images.outdated(self.photo.raw))
    }

    fn stamp_changed(&self) -> bool {
        self.photo.record.as_ref().is_some_and(|record| record.stamp != self.photo.stamp)
    }
}

fn dominant_colors(image: &image::RgbImage) -> Vec<u8> {
    let (w, h) = image.dimensions();
    let (nx, ny) = (w.min(64), h.min(64));
    openroom_catalog::photo_colors::extract((0..ny).flat_map(|y| {
        (0..nx).map(move |x| {
            image
                .get_pixel((2 * x + 1) * w / (2 * nx), (2 * y + 1) * h / (2 * ny))
                .0
        })
    }))
}

#[derive(Default, Serialize)]
pub struct ColorBatch {
    after: i64,
    updated: usize,
    failed: usize,
    more: bool,
}

impl Images {
    fn outdated(&self, raw: bool) -> bool {
        if raw {
            (!self.raw_developed && !self.camera_fallback)
                || self.camera_profile.as_ref().is_some_and(|key| !key.is_current())
                || self.render_version != format!("{}-raw-library-v1", openroom_develop::RAW_RENDER_VERSION)
        } else {
            self.render_version != openroom_develop::RENDER_VERSION
        }
    }

    fn disk_stamp<'a>(&'a self, fallback: &'a str) -> &'a str {
        self.binding.as_ref().map_or(fallback, |binding| &binding.storage_stamp)
    }
}

#[cfg(test)]
#[derive(Clone, Copy, Default, Debug, PartialEq)]
struct WorkCounts {
    requests: usize,
    renders: usize,
    encodes: usize,
}

#[derive(Default)]
struct Usage {
    inventoried: bool,
    files: HashMap<PathBuf, u64>,
    bytes: u64,
    // Each decoder reserves IMPORT_RESERVE bytes and may need a cached input until commit.
    reservations: HashMap<i64, Option<PathBuf>>,
}

impl Usage {
    fn inventory(&mut self, directory: &Path) -> Result<()> {
        if self.inventoried {
            return Ok(());
        }
        let mut paths = Vec::new();
        for folder in ["large", "thumbnails"] {
            files(&directory.join(folder), &mut paths)?;
        }
        let mut sizes = HashMap::with_capacity(paths.len());
        let mut total = 0;
        for path in paths {
            let bytes = allocated(&std::fs::symlink_metadata(&path)?)?;
            sizes.insert(path, bytes);
            total += bytes;
        }
        self.files = sizes;
        self.bytes = total;
        self.inventoried = true;
        Ok(())
    }

    fn record(&mut self, path: &Path) -> Result<u64> {
        let metadata = std::fs::symlink_metadata(path)?;
        let bytes = allocated(&metadata)?;
        self.bytes -= self.files.insert(path.to_owned(), bytes).unwrap_or(0);
        self.bytes += bytes;
        Ok(metadata.len())
    }
}

enum PreviewPriority {
    Import,
    Background,
    Interactive(Option<usize>),
}

pub struct Store {
    #[cfg(test)]
    counts: Mutex<HashMap<i64, WorkCounts>>,
    pub updates: crate::deferred_previews::Updates,
    pub directory: PathBuf,
    session: std::fs::File,
    waiters: Mutex<HashMap<(i64, u32), Weak<tokio::sync::Notify>>>,
    pub batch: Arc<tokio::sync::Mutex<()>>,
    pub batch_generation: AtomicUsize,
    pub batch_cancel: Arc<AtomicBool>,
    usage: Mutex<Usage>,
    queue: crate::preview_queue::Queue,
    workspace: std::sync::RwLock<()>,
    // The last displayed PNG and its decoded base, protected during the next handoff.
    shared_outputs: Mutex<Option<[PathBuf; 2]>>,
    early: Mutex<HashMap<i64, (String, serde_json::Value)>>,
    pub(super) last_develop: Mutex<Option<crate::develop::DisplayHandoff>>,
    avif: AtomicBool,
    encoder_available: bool,
    protected: Mutex<Option<PathBuf>>,
}

struct Reservation<'a> {
    store: &'a Store,
    id: i64,
}
impl Drop for Reservation<'_> {
    fn drop(&mut self) {
        self.store.early.lock().unwrap().remove(&self.id);
        self.store.usage.lock().unwrap().reservations.remove(&self.id);
    }
}

pub fn directory(db: &Path) -> PathBuf {
    let mut name = db.file_name().unwrap_or_default().to_os_string();
    name.push(".previews");
    db.with_file_name(name)
}

fn cache_lock(directory: &Path, name: &str) -> Result<std::fs::File> {
    ensure!(std::fs::symlink_metadata(directory)?.is_dir(), "Invalid preview directory");
    let path = directory.join(name);
    if let Ok(metadata) = std::fs::symlink_metadata(&path) {
        ensure!(metadata.is_file(), "Invalid preview lock file");
    }
    Ok(std::fs::OpenOptions::new().read(true).write(true).create(true).truncate(false).open(path)?)
}

fn share(lock: &std::fs::File) -> Result<()> {
    match lock.lock_shared() {
        Err(error) if error.kind() != std::io::ErrorKind::Unsupported => Err(error.into()),
        _ => Ok(()),
    }
}

fn allocated(metadata: &std::fs::Metadata) -> Result<u64> {
    ensure!(
        metadata.is_file(),
        "プレビューの保存領域に通常ファイル以外があります。"
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        Ok(metadata.len().max(metadata.blocks() * 512))
    }
    #[cfg(not(unix))]
    {
        Ok(metadata.len().div_ceil(4096) * 4096)
    }
}

fn files(directory: &Path, output: &mut Vec<PathBuf>) -> Result<()> {
    let metadata = match std::fs::symlink_metadata(directory) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error.into()),
    };
    ensure!(
        metadata.is_dir() && !metadata.file_type().is_symlink(),
        "プレビューの保存領域にシンボリックリンクは使えません。"
    );
    for entry in std::fs::read_dir(directory)? {
        let entry = entry?;
        let kind = entry.file_type()?;
        ensure!(
            !kind.is_symlink(),
            "プレビューの保存領域にシンボリックリンクがあります。"
        );
        if kind.is_dir() {
            files(&entry.path(), output)?;
        } else if kind.is_file() {
            output.push(entry.path());
        }
    }
    Ok(())
}

#[cfg(test)]
fn working_bytes(cache: &Path) -> Result<u64> {
    let mut paths = Vec::new();
    files(cache, &mut paths)?;
    paths
        .iter()
        .try_fold(0, |total, path| Ok(total + allocated(&std::fs::symlink_metadata(path)?)?))
}

fn database_bytes(db: &Path) -> Result<u64> {
    let mut total = allocated(&std::fs::symlink_metadata(db)?)?;
    for suffix in ["-wal", "-shm"] {
        let mut path = db.as_os_str().to_os_string();
        path.push(suffix);
        match std::fs::symlink_metadata(path) {
            Ok(metadata) => total += allocated(&metadata)?,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
    }
    Ok(total)
}

// Direct children are shared render outputs. Subdirectories belong to live TempDir owners
// (imports and prefetch entries), so runtime cleanup must never walk into them.
fn working_files(cache: &Path) -> Result<Vec<PathBuf>> {
    let mut paths = Vec::new();
    match std::fs::symlink_metadata(cache) {
        Ok(metadata) => ensure!(metadata.is_dir(), "作業領域にシンボリックリンクは使えません。"),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(paths),
        Err(error) => return Err(error.into()),
    }
    for entry in std::fs::read_dir(cache)? {
        let entry = entry?;
        let kind = entry.file_type()?;
        ensure!(!kind.is_symlink(), "作業領域にシンボリックリンクは使えません。");
        if kind.is_file() {
            paths.push(entry.path());
        }
    }
    Ok(paths)
}

// Call with the shared output lock held. Private job directories are never pruned here.
fn reclaim_work_space(cache: &Path, published: &[&Path]) -> Result<()> {
    let mut paths = working_files(cache)?;
    paths.sort_by_cached_key(|path| {
        let modified = std::fs::metadata(path)
            .and_then(|m| m.modified())
            .unwrap_or(SystemTime::UNIX_EPOCH);
        // A rename preserves the staging timestamp, which can predate another completed job.
        (published.contains(&path.as_path()), modified)
    });
    let mut retained = std::collections::HashSet::new();
    // Preserve both ends of a display handoff and recently used decoded bases.
    // Counts, rather than bytes, bound disposable history without rejecting large photos.
    for extension in ["png", "tif"] {
        for path in paths.iter().rev().filter(|path| {
            path.extension().is_some_and(|value| value == extension)
        }).take(2) {
            retained.insert(path.clone());
            retained.insert(path.with_extension("json"));
        }
    }
    for path in paths {
        if retained.contains(&path) {
            continue;
        }
        if path.extension().and_then(|value| value.to_str())
            .is_some_and(|value| matches!(value, "png" | "tif" | "json" | "tmp"))
        {
            std::fs::remove_file(path)?;
        }
    }
    Ok(())
}

// Startup has no jobs in this process. Also remove abandoned TempDirs after a crash.
pub(crate) fn clear_work_space(cache: &Path) -> Result<()> {
    let mut paths = Vec::new();
    files(cache, &mut paths)?; // Validate the entire tree before deleting anything.
    for entry in std::fs::read_dir(cache)? {
        let entry = entry?;
        if Some(entry.file_name().as_os_str()) == crate::Renderer::helper_name() {
            continue;
        }
        if entry.file_type()?.is_dir() {
            std::fs::remove_dir_all(entry.path())?;
        } else {
            std::fs::remove_file(entry.path())?;
        }
    }
    Ok(())
}

impl Store {
    pub fn new(db: &Path) -> Result<Self> {
        let directory = directory(db);
        std::fs::create_dir_all(&directory)?;
        ensure!(
            !std::fs::symlink_metadata(&directory)?
                .file_type()
                .is_symlink(),
            "プレビュー保存先にシンボリックリンクは使えません。"
        );
        let encoder_available = openroom_media::preview::avif_available();
        let working = directory.join("working");
        for folder in ["large", "thumbnails", "working"] {
            match std::fs::symlink_metadata(directory.join(folder)) {
                Ok(meta) => ensure!(meta.is_dir(), "プレビュー保存先には通常のフォルダーが必要です。"),
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => (),
                Err(err) => return Err(err.into()),
            }
        }
        let session = cache_lock(&directory, ".workspace.lock")?;
        let exclusive = match session.try_lock() {
            Ok(()) => Some(true),
            Err(std::fs::TryLockError::WouldBlock) => Some(false),
            Err(std::fs::TryLockError::Error(error)) if error.kind() == std::io::ErrorKind::Unsupported => None,
            Err(error) => return Err(error.into()),
        };
        let store = Self {
            #[cfg(test)]
            counts: Mutex::default(),
            directory,
            session,
            waiters: Default::default(),
            batch: Default::default(),
            batch_generation: Default::default(),
            batch_cancel: Default::default(),
            usage: Mutex::default(),
            queue: Default::default(),
            workspace: Default::default(),
            shared_outputs: Default::default(),
            early: Default::default(),
            last_develop: Default::default(),
            updates: Default::default(),
            avif: AtomicBool::new(encoder_available),
            encoder_available,
            protected: Mutex::new(None),
        };
        // Only the first session may remove abandoned job directories and obsolete helpers.
        // On filesystems without advisory locks, retain the existing startup cleanup.
        if exclusive != Some(false) {
            if db.is_file() {
                let catalog = Catalog::open_existing(db)?;
                if let Err(err) = store.finish_trash_cleanup(&catalog, &working, true) {
                    eprintln!("Pending trash preview cleanup: {err:#}");
                }
            }
            if working.is_dir() && let Err(error) = clear_work_space(&working) {
                eprintln!("Could not clear abandoned development files: {error:#}");
            }
        }
        if exclusive == Some(true) {
            store.session.unlock()?;
        }
        share(&store.session)?;
        Ok(store)
    }

    pub fn index_colors(&self, catalog: &Catalog, after: i64) -> Result<ColorBatch> {
        let candidates = catalog.unindexed_colors(after)?;
        let mut batch = ColorBatch {
            after,
            more: candidates.len() == 32,
            ..Default::default()
        };
        for (id, stamp, data) in candidates {
            batch.after = id;
            let update = || -> Result<bool> {
                let images: Images = serde_json::from_str(&data)?;
                ensure!(
                    images.version == VERSION
                        && matches!(images.extension.as_str(), "jpg" | "avif")
                        && images.thumbnail_bytes > 0,
                    "Unsupported thumbnail"
                );
                let path = self.path(
                    images.disk_stamp(&stamp),
                    &images.extension,
                    384,
                    &images.render_version,
                );
                let pixels = openroom_media::preview::read_thumbnail(&path)?;
                catalog.backfill_colors(id, &stamp, &data, &dominant_colors(&pixels))
            };
            match update() {
                Ok(true) => batch.updated += 1,
                Err(_) => batch.failed += 1,
                _ => {}
            }
        }
        Ok(batch)
    }

    pub fn set_avif_supported(&self, supported: bool) {
        self.avif
            .store(supported && self.encoder_available, Ordering::SeqCst);
    }

    fn key(stamp: &str, render_version: &str) -> String {
        let mut hash = std::collections::hash_map::DefaultHasher::new();
        (VERSION, stamp).hash(&mut hash);
        if !render_version.is_empty() {
            render_version.hash(&mut hash);
        }
        format!("{:016x}", hash.finish())
    }

    fn path(&self, stamp: &str, extension: &str, bound: u32, render_version: &str) -> PathBuf {
        let key = Self::key(stamp, render_version);
        self.directory
            .join(if bound == 384 { "thumbnails" } else { "large" })
            .join(&key[..2])
            .join(format!("{key}.{extension}"))
    }

    pub fn lookup(&self, catalog: &Catalog, id: i64, bound: u32) -> Result<Option<Preview>> {
        self.lookup_recipe(catalog, id, bound, None, false)
    }

    // Only viewing a preview should refresh its eviction age, not a background import check.
    #[cfg(test)]
    fn lookup_stored(&self, catalog: &Catalog, id: i64, bound: u32) -> Result<Option<Preview>> {
        self.find_recipe(catalog, id, bound, None, false)
    }

    pub(super) fn lookup_recipe(&self, catalog: &Catalog, id: i64, bound: u32, revision: Option<i64>, allow_previous_renderer: bool) -> Result<Option<Preview>> {
        let preview = self.find_recipe(catalog, id, bound, revision, allow_previous_renderer)?;
        // Only large previews participate in age-based eviction.
        if bound == 1600 && let Some(preview) = &preview {
            let _ = std::fs::File::options().write(true).open(&preview.path)
                .and_then(|file| file.set_modified(SystemTime::now()));
        }
        Ok(preview)
    }

    fn find_recipe(&self, catalog: &Catalog, id: i64, bound: u32, revision: Option<i64>, allow_previous_renderer: bool) -> Result<Option<Preview>> {
        ensure!(
            [384, 1600].contains(&bound),
            "ライブラリの表示サイズが不正です。"
        );
        let Some(pair) = StoredPair::read(catalog, id)? else { return Ok(None) };
        self.checked_preview(catalog, &pair, bound, revision, allow_previous_renderer)
    }

    fn browser_rejects(&self, pair: &StoredPair, bound: u32) -> bool {
        pair.images.as_ref().is_some_and(|images| images.extension == "avif"
            && (!self.avif.load(Ordering::SeqCst) || (bound == 1600 && images.rejected_large_avif)))
    }

    fn checked_preview(
        &self, catalog: &Catalog, pair: &StoredPair, bound: u32,
        revision: Option<i64>, allow_previous_renderer: bool,
    ) -> Result<Option<Preview>> {
        if self.browser_rejects(pair, bound) { return Ok(None); }
        self.stored_preview(catalog, pair, bound, revision, allow_previous_renderer)
    }

    fn stored_preview(
        &self, catalog: &Catalog, pair: &StoredPair, bound: u32,
        revision: Option<i64>, allow_previous_renderer: bool,
    ) -> Result<Option<Preview>> {
        let photo = &pair.photo;
        let id = photo.id;
        let (Some(record), Some(images)) = (&photo.record, &pair.images) else {
            return Ok(None);
        };
        if record.stamp != photo.stamp {
            if revision.is_some() || photo.update.is_none() {
                return Ok(None);
            }
            let mut old: Vec<serde_json::Value> = serde_json::from_str(&record.stamp)?;
            let mut current: Vec<serde_json::Value> = serde_json::from_str(&photo.stamp)?;
            old.pop();
            current.pop();
            if old != current {
                return Ok(None);
            }
        }
        if images.version != VERSION || !["avif", "jpg"].contains(&images.extension.as_str()) {
            return Ok(None);
        }
        if let Some(revision) = revision {
            // A navigation placeholder may use an older renderer until the original is ready.
            if images.camera_fallback || photo.revision.unwrap_or(0) != revision
                || (!allow_previous_renderer && images.outdated(photo.raw))
            {
                return Ok(None);
            }
            let source = catalog.source_path(id)?;
            if !images.binding.as_ref().is_some_and(|binding| binding.matches(&source)) {
                return Ok(None);
            }
        }
        // A completed library image can be displayed while the selected photo is refreshed.
        if !images.raw_developed && !images.camera_fallback
            && photo.raw
            && catalog.source_path(id).is_ok()
        {
            return Ok(None);
        }
        let dimensions = if bound == 384 {
            images.thumbnail
        } else {
            images.large
        };
        // Old imports resized both axes to 384, stretching every non-square photo.
        let aspect_error = (images.thumbnail[0] as u128 * images.large[1] as u128)
            .abs_diff(images.thumbnail[1] as u128 * images.large[0] as u128);
        if bound == 384 && aspect_error > images.large[0].max(images.large[1]) as u128 {
            return Ok(None);
        }
        ensure!(
            dimensions.iter().all(|v| *v > 0 && *v <= bound as usize),
            "プレビューの寸法情報が不正です。"
        );
        let path = self.path(
            images.disk_stamp(&record.stamp),
            &images.extension,
            bound,
            &images.render_version,
        );
        let expected_bytes = if bound == 384 {
            images.thumbnail_bytes
        } else {
            images.large_bytes
        };
        if expected_bytes == 0 { return Ok(None); }
        let Ok(metadata) = std::fs::symlink_metadata(&path) else { return Ok(None) };
        ensure!(!metadata.is_symlink(), "プレビュー保存先の外にはアクセスできません。");
        if !metadata.is_file() || metadata.len() != expected_bytes {
            return Ok(None);
        }
        ensure!(
            std::fs::canonicalize(&path)?.starts_with(std::fs::canonicalize(&self.directory)?),
            "プレビュー保存先の外にはアクセスできません。"
        );
        Ok(Some(Preview {
            path: path.to_string_lossy().into_owned(),
            width: images.width,
            height: images.height,
            render_width: dimensions[0],
            render_height: dimensions[1],
        }))
    }

    pub fn protect(&self, preview: &Preview) {
        *self.protected.lock().unwrap() = Some(PathBuf::from(&preview.path));
    }

    fn check_cache_path(&self, path: &Path) -> Result<()> {
        let mut current = self.directory.clone();
        ensure!(std::fs::symlink_metadata(&current)?.is_dir(), "Invalid preview directory");
        for component in path.strip_prefix(&self.directory)?.components() {
            ensure!(matches!(component, std::path::Component::Normal(_)), "Invalid preview path");
            current.push(component);
            match std::fs::symlink_metadata(&current) {
                Ok(meta) => ensure!(if current == path { meta.is_file() } else { meta.is_dir() },
                    "プレビュー保存先に通常ファイル以外の項目があります。"),
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => break,
                Err(err) => return Err(err.into()),
            }
        }
        Ok(())
    }

    fn remove(&self, usage: &mut Usage, path: &Path) -> Result<()> {
        self.check_cache_path(path)?;
        match std::fs::remove_file(path) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
        if let Some(bytes) = usage.files.remove(path) {
            usage.bytes = usage.bytes.saturating_sub(bytes);
        }
        Ok(())
    }

    fn reclaim_orphans(&self, catalog: &Catalog, usage: &mut Usage) -> Result<()> {
        // Keep unfamiliar records intact. They may refer to images written by another version.
        let Ok(retained) = self.referenced_images(catalog) else { return Ok(()) };
        let protected = self.protected.lock().unwrap().clone();
        let mut paths = Vec::new();
        for folder in ["large", "thumbnails"] {
            files(&self.directory.join(folder), &mut paths)?;
        }
        for path in paths {
            if retained.contains(&path) || protected.as_ref() == Some(&path) { continue }
            let Some(key) = path.file_stem().and_then(|s| s.to_str()) else { continue };
            if key.len() != 16 || !key.bytes().all(|b| b.is_ascii_hexdigit())
                || path.parent().and_then(Path::file_name).is_none_or(|shard| shard != &key[..2])
                || !matches!(path.extension().and_then(|s| s.to_str()), Some("avif" | "jpg"))
            {
                continue;
            }
            // Older releases publish without the lock. Leave their newest files alone.
            if std::fs::metadata(&path)?.modified()?.elapsed().unwrap_or_default().as_secs() >= 60
                && let Err(error) = self.remove(usage, &path)
            {
                eprintln!("Could not remove unreferenced preview: {error:#}");
            }
        }
        Ok(())
    }

    fn reserve(
        &self, state: &AppState, usage: &mut Usage, id: i64, stored: Option<&Preview>, evict: bool,
    ) -> Result<std::fs::File> {
        let bytes = (usage.reservations.len() as u64 + 1) * IMPORT_RESERVE;
        let input = stored.map(|preview| PathBuf::from(&preview.path));
        let limit = IMAGE_LIMIT.min(TOTAL_LIMIT.saturating_sub(database_bytes(&state.db)?));
        let lock = cache_lock(&self.directory, ".publication.lock")?;
        usage.inventory(&self.directory)?;
        if usage.bytes + bytes > limit && usage.reservations.is_empty() && lock.try_lock().is_ok() {
            self.reclaim_orphans(&Catalog::open_existing(&state.db)?, usage)?;
            lock.unlock()?;
        }
        // Hold a shared lock until publication or rollback completes. Volumes without
        // advisory locks can still store images and never undertake exclusive reclamation.
        share(&lock)?;
        if usage.bytes + bytes > limit && evict {
            let large_dir = self.directory.join("large");
            let mut candidates: Vec<_> = usage
                .files
                .keys()
                .filter(|path| path.starts_with(&large_dir))
                .filter(|path| input.as_ref() != Some(*path)
                    && !usage.reservations.values().flatten().any(|other| other == *path))
                .filter_map(|path| {
                    std::fs::metadata(path)
                        .and_then(|m| m.modified())
                        .ok()
                        .map(|time| (path.clone(), time))
                })
                .filter(|(_, time)| time.elapsed().unwrap_or_default().as_secs() >= 60)
                .collect();
            candidates.sort_by_key(|(_, time)| *time);
            for (path, _) in candidates {
                if self.protected.lock().unwrap().as_ref() == Some(&path) {
                    continue;
                }
                self.remove(usage, &path)?;
                if usage.bytes + bytes <= limit {
                    break;
                }
            }
        }
        ensure!(
            usage.bytes + bytes <= limit,
            StorageFull(
                "プレビューの保存容量が上限に達しました。カタログを分けて取り込んでください。"
            )
        );
        usage.reservations.insert(id, input);
        Ok(lock)
    }

    pub(crate) fn discard_work_directory(&self, path: &Path) {
        let _workspace = self.workspace.read().unwrap();
        let _ = std::fs::remove_dir_all(path);
    }

    // Backup and removal take the exclusive guard. Independent job directories can run together.
    pub(crate) fn with_private_workspace<T>(
        &self,
        operation: impl FnOnce() -> Result<T>,
    ) -> Result<T> {
        let wait = openroom_develop::timing::start("foreground-workspace-lock");
        let _workspace = self.workspace.read().unwrap();
        drop(wait);
        operation()
    }

    #[cfg(test)]
    pub fn with_work_space<T>(
        &self,
        state: &AppState,
        operation: impl FnOnce() -> Result<T>,
    ) -> Result<T> {
        self.with_private_workspace(|| self.publish_work(state, None, operation))
    }

    pub(crate) fn read_displayed_work<T>(&self, paths: [&Path; 2], read: impl FnOnce() -> Option<T>) -> Option<T> {
        // A resident render on a cache miss must not wait for another job to publish.
        if !paths[0].is_file() { return None; }
        let mut displayed = self.shared_outputs.lock().unwrap();
        let frame = read()?;
        *displayed = Some(paths.map(Path::to_owned));
        Some(frame)
    }

    // Caller holds a workspace read guard. Only publication and pruning touch shared render files.
    pub(crate) fn publish_work<T>(
        &self,
        state: &AppState,
        published: Option<[&Path; 2]>,
        operation: impl FnOnce() -> Result<T>,
    ) -> Result<T> {
        let wait = openroom_develop::timing::start("publish-lock");
        let mut displayed = self.shared_outputs.lock().unwrap();
        drop(wait);
        let before = working_files(&state.cache)?
            .into_iter()
            .map(|path| {
                let metadata = std::fs::metadata(&path)?;
                Ok((path, (metadata.len(), metadata.modified()?)))
            })
            .collect::<Result<HashMap<_, _>>>()?;
        let result = operation();
        if result.is_err() {
            // Never remove a prefetch entry or another TempDir owner's files on failure.
            for path in working_files(&state.cache)? {
                let metadata = std::fs::metadata(&path)?;
                if before.get(&path) != Some(&(metadata.len(), metadata.modified()?)) {
                    std::fs::remove_file(path)?;
                }
            }
        }
        let published = published.filter(|_| result.is_ok());
        let keep: Vec<_> = displayed.iter().flatten().map(PathBuf::as_path)
            .chain(published.iter().flatten().copied()).collect();
        reclaim_work_space(&state.cache, &keep)?;
        if let Some(paths) = published {
            *displayed = Some(paths.map(Path::to_owned));
        }
        result
    }

    pub fn invalidate(&self, catalog: &Catalog, id: i64, bound: u32) -> Result<()> {
        let _workspace = self.workspace.write().unwrap();
        ensure!([384, 1600].contains(&bound), "Invalid library preview size");
        let mut usage = self.usage.lock().unwrap();
        let Some(record) = catalog.library_preview(id)? else {
            return Ok(());
        };
        let Some(data) = record.data else {
            return Ok(());
        };
        let mut images: Images = serde_json::from_str(&data)?;
        ensure!(
            ["avif", "jpg"].contains(&images.extension.as_str()),
            "Invalid preview format"
        );
        if images.extension == "avif" {
            // A decodable AVIF can still be rejected by the browser; remember its JPEG fallback.
            images.jpeg_fallback = true;
            images.rejected_large_avif |= bound == 1600;
            catalog.save_library_preview(
                id,
                &record.stamp,
                Some(&serde_json::to_string(&images)?),
                None,
            )?;
            // The native decoder can use this file to repair the pair with the original offline.
            if bound == 1600 { return Ok(()); }
        }
        self.remove(
            &mut usage,
            &self.path(
                images.disk_stamp(&record.stamp),
                &images.extension,
                bound,
                &images.render_version,
            ),
        )
    }

    #[cfg(test)]
    pub fn remove_catalog_items(
        &self, state: &AppState, selection: &openroom_catalog::removal::Removal,
    ) -> Result<usize> {
        self.remove_catalog_items_at_generation(state, selection, None)
    }

    pub fn remove_catalog_items_at_generation(
        &self,
        state: &AppState,
        selection: &openroom_catalog::removal::Removal,
        generation: Option<i64>,
    ) -> Result<usize> {
        let _workspace = self.workspace.write().unwrap();
        let mut usage = self.usage.lock().unwrap();
        Catalog::open_existing(&state.db)?.remove_catalog_items_at_generation(selection, generation, |catalog| {
            let full = !matches!(selection, openroom_catalog::removal::Removal::Photos { .. });
            self.clean_removed_previews(&state.cache, catalog, &mut usage, full)
        })
    }

    pub fn trash_photos(
        &self,
        state: &AppState,
        plan: &openroom_catalog::removal::TrashPlan,
        recycle: impl FnMut(&Path) -> Result<()>,
    ) -> Result<openroom_catalog::removal::TrashReport> {
        let _workspace = self.workspace.write().unwrap();
        let catalog = Catalog::open_existing(&state.db)?;
        let result = catalog.trash_photos(plan, recycle);
        let cleanup = self.finish_trash_cleanup(&catalog, &state.cache, false);
        let mut report = result?;
        if let Err(error) = cleanup {
            report.errors.push(error.to_string());
        }
        Ok(report)
    }

    fn finish_trash_cleanup(&self, catalog: &Catalog, cache: &Path, recovering: bool) -> Result<()> {
        catalog.finish_trash_cleanup(|catalog| {
            self.clean_removed_previews(cache, catalog, &mut self.usage.lock().unwrap(), recovering)
        }).map_err(|err| anyhow::anyhow!("プレビューを削除できませんでした。次回このカタログを開くときに再試行します。{err:#}"))
    }

    fn referenced_images(&self, catalog: &Catalog) -> Result<std::collections::HashSet<PathBuf>> {
        let mut retained = std::collections::HashSet::new();
        catalog.visit_stored_previews(|stamp, data| {
            let images: Images = serde_json::from_str(data)?;
            ensure!(
                (images.version == VERSION || images.version.is_empty())
                    && ["avif", "jpg"].contains(&images.extension.as_str()),
                "Invalid preview format"
            );
            for bound in [384, 1600] {
                retained.insert(self.path(
                    images.disk_stamp(stamp),
                    &images.extension,
                    bound,
                    &images.render_version,
                ));
            }
            Ok(())
        })?;
        Ok(retained)
    }

    fn removed_image_paths(&self, catalog: &Catalog) -> Result<Option<Vec<PathBuf>>> {
        let Some(records) = catalog.removed_preview_data()? else { return Ok(None) };
        let mut paths = Vec::new();
        for record in records {
            let Some(data) = record.data else { continue };
            let Ok(images) = serde_json::from_str::<Images>(&data) else { return Ok(None) };
            let Some(binding) = &images.binding else { return Ok(None) };
            if images.version != VERSION || !["avif", "jpg"].contains(&images.extension.as_str())
                || !binding.storage_stamp.starts_with(&format!("{}:", record.id)) {
                return Ok(None);
            }
            for bound in [384, 1600] {
                paths.push(self.path(&binding.storage_stamp, &images.extension, bound, &images.render_version));
            }
        }
        Ok(Some(paths))
    }

    fn clean_removed_previews(
        &self,
        cache: &Path,
        catalog: &Catalog,
        usage: &mut Usage,
        full: bool,
    ) -> Result<()> {
        ensure!(std::fs::symlink_metadata(&self.directory)?.is_dir(), "Invalid preview directory");
        let targeted = if full { None } else { self.removed_image_paths(catalog)? };
        let mut paths = if let Some(paths) = targeted {
            paths
        } else {
            let retained = self.referenced_images(catalog)?;
            let mut paths = Vec::new();
            for folder in ["thumbnails", "large"] {
                files(&self.directory.join(folder), &mut paths)?;
            }
            paths.retain(|path| !retained.contains(path));
            paths
        };
        // Shared outputs have no photo index. Private job directories and renderers may still be in use.
        paths.extend(working_files(cache)?.into_iter().filter(|path| {
            !path.file_name().is_some_and(|name| name.to_string_lossy().starts_with("renderer-"))
        }));
        for path in &paths {
            self.check_cache_path(path)?;
        }
        for path in paths {
            self.remove(usage, &path)?;
        }
        self.early.lock().unwrap().clear();
        self.last_develop.lock().unwrap().take();
        *self.protected.lock().unwrap() = None;
        Ok(())
    }

    // Keep complete imports, including images from an older renderer, until viewed.
    fn import_complete(&self, pair: &StoredPair) -> bool {
        let (Some(record), Some(images)) = (&pair.photo.record, &pair.images) else { return false };
        record.error.is_none()
            && record.stamp == pair.photo.stamp
            && !images.rejected_large_avif
            && images.version == VERSION
            && ["avif", "jpg"].contains(&images.extension.as_str())
            && [(384, images.thumbnail_bytes), (1600, images.large_bytes)]
                .into_iter()
                .all(|(bound, bytes)| {
                    let path = self.path(
                        images.disk_stamp(&record.stamp), &images.extension, bound, &images.render_version,
                    );
                    bytes > 0 && std::fs::symlink_metadata(path)
                        .is_ok_and(|metadata| metadata.is_file() && metadata.len() == bytes)
                })
    }

    fn retains_thumbnail_only(&self, catalog: &Catalog, pair: &StoredPair) -> Result<bool> {
        let (Some(record), Some(images)) = (&pair.photo.record, &pair.images) else { return Ok(false) };
        // A published thumbnail with no completed large image is an interrupted import.
        if images.large_bytes == 0 || record.stamp != pair.photo.stamp
            || self.checked_preview(catalog, pair, 384, None, false)?.is_none()
        {
            return Ok(false);
        }
        Ok(!self
            .path(
                images.disk_stamp(&record.stamp),
                &images.extension,
                1600,
                &images.render_version,
            )
            .exists())
    }

    pub fn backup(&self, db: &Path, destination: &Path) -> Result<()> {
        let _workspace = self.workspace.write().unwrap();
        let _writer = self.usage.lock().unwrap();
        ensure!(
            !directory(destination).exists(),
            "コピー先のプレビュー保存先はすでに存在します。"
        );
        Catalog::open_existing(db)?.backup(destination)?;
        if let Err(error) = copy(db, destination) {
            let _ = std::fs::remove_file(destination);
            return Err(error);
        }
        Ok(())
    }

    pub fn generate(
        &self,
        state: &AppState,
        id: i64,
        cancelled: &(dyn Fn() -> bool + Sync),
        evict: bool,
    ) -> Result<bool> {
        state.with_catalog(|catalog| {
            let pair = StoredPair::require(catalog, id)?;
            self.generate_inner(state, catalog, pair, cancelled, evict, true, PreviewPriority::Background)
        })
    }

    pub fn generate_explicit(&self, state: &AppState, id: i64) -> Result<bool> {
        state.with_catalog(|catalog| {
            let pair = StoredPair::require(catalog, id)?;
            self.generate_inner(state, catalog, pair, &|| false, true, false, PreviewPriority::Interactive(None))
        })
    }

    pub fn refresh_viewed(
        &self,
        state: &AppState,
        id: i64,
        cancelled: &(dyn Fn() -> bool + Sync),
    ) -> Result<bool> {
        if cancelled() { return Ok(false); }
        state.with_catalog(|catalog| {
            let changed = catalog.refresh_preview_source(id)?;
            let Some(pair) = StoredPair::read(catalog, id)? else { return Ok(false) };
            if !changed && !pair.outdated_development() {
                return Ok(false);
            }
            self.generate_inner(state, catalog, pair, cancelled, true, true, PreviewPriority::Background)
        })
    }

    pub fn generate_visible(&self, state: &AppState, catalog: &Catalog, id: i64, large: bool, view_version: Option<usize>) -> Result<bool> {
        self.generate_inner(
            state,
            catalog,
            StoredPair::require(catalog, id)?,
            &|| false,
            true,
            true,
            if large { PreviewPriority::Interactive(view_version) } else { PreviewPriority::Background },
        )
    }

    pub fn subscribe(&self, id: i64, bound: u32) -> Arc<tokio::sync::Notify> {
        let mut waiters = self.waiters.lock().unwrap();
        waiters.retain(|_, waiter| waiter.strong_count() > 0);
        let entry = waiters.entry((id, bound)).or_default();
        if let Some(waiter) = entry.upgrade() { return waiter; }
        let waiter = Arc::new(tokio::sync::Notify::new());
        *entry = Arc::downgrade(&waiter);
        waiter
    }

    fn waiting(&self, id: i64, bound: u32) -> Option<Arc<tokio::sync::Notify>> {
        self.waiters.lock().unwrap().get(&(id, bound)).and_then(Weak::upgrade)
    }

    pub fn has_early_image(&self, id: i64) -> bool {
        self.early.lock().unwrap().contains_key(&id)
    }

    pub fn early_preview(
        &self,
        catalog: &Catalog,
        id: i64,
        large: bool,
        camera: Option<&tokio::sync::Semaphore>,
    ) -> Result<Option<serde_json::Value>> {
        if large {
            let stamp = catalog.preview_stamp(id)?;
            return Ok(self
                .early
                .lock()
                .unwrap()
                .get(&id)
                .filter(|(version, _)| *version == stamp)
                .map(|(_, value)| value.clone()));
        }
        let Some(pair) = StoredPair::read(catalog, id)? else { return Ok(None) };
        if let Some(preview) = self.checked_preview(catalog, &pair, 384, None, false)? {
            return Ok(Some(serde_json::to_value(preview)?));
        }
        if let Some(thumbs) = camera
            && pair.photo.raw && pair.photo.revision.is_none()
            && let Ok(_permit) = thumbs.try_acquire()
            && !self.updates.rendering()
            && let Ok(source) = catalog.source_path(id)
            && let Some(identity) = file_id(&source)
        {
            let mut command = std::process::Command::new(crate::media::worker_executable()?);
            command.arg("--camera-thumbnail").arg(&source);
            // Release the slot if the embedded JPEG is slow or damaged.
            let start = std::time::Instant::now();
            if let Ok(image) = crate::media::run_worker(command, None, &|| start.elapsed() > std::time::Duration::from_millis(750))
                && file_id(&source).as_ref() == Some(&identity)
                && catalog.preview_snapshot(id)?.is_some_and(|current| {
                    current.revision.is_none() && current.stamp == pair.photo.stamp
                })
            {
                return Ok(Some(image));
            }
        }
        Ok(None)
    }

    #[allow(clippy::too_many_arguments)]
    fn generate_inner(
        &self,
        state: &AppState,
        catalog: &Catalog,
        pair: StoredPair,
        cancelled: &(dyn Fn() -> bool + Sync),
        evict: bool,
        defer_edits: bool,
        priority: PreviewPriority,
    ) -> Result<bool> {
        let id = pair.photo.id;
        #[cfg(test)]
        { self.counts.lock().unwrap().entry(id).or_default().requests += 1; }
        // Explicit library edits need their result now; Develop autosaves remain deferred.
        let held = |pair: &StoredPair| defer_edits && pair.photo.update
            .is_some_and(|(_, ready)| !ready || self.updates.active.load(Ordering::SeqCst) == id);
        if held(&pair) {
            return Ok(false);
        }
        let deferred = defer_edits && pair.photo.update.is_some();
        let generation = self.updates.generation.load(Ordering::SeqCst);
        let cancelled = &|| {
            cancelled()
                || (deferred
                    && self.updates.generation.load(Ordering::SeqCst) != generation)
        };
        let stamp_changed = pair.stamp_changed();
        let outdated = stamp_changed || pair.outdated_development();
        let large = if stamp_changed { None } else { self.checked_preview(catalog, &pair, 1600, None, false)? };
        // Offline repairs may keep an older renderer, never a different edit or original.
        let mut source_error = None;
        if outdated && let Err(error) = catalog.source_path(id) {
            if stamp_changed || (large.is_none() && !self.browser_rejects(&pair, 1600)) {
                return Ok(false);
            }
            source_error = Some(error);
        }
        if (!outdated || source_error.is_some()) && large.is_some()
            && self.checked_preview(catalog, &pair, 384, None, false)?.is_some()
        {
            if let Some(record) = pair.photo.record.filter(|record| record.error.is_some()) {
                catalog.clear_verified_preview_error(id, &record)?;
            }
            return Ok(false);
        }
        // Prefer the current original over another lossy encode. Only fall back to AVIF offline.
        if large.is_none() && source_error.is_none() && let Err(error) = catalog.refresh_preview_source(id) {
            if outdated || !self.browser_rejects(&pair, 1600) { return Err(error); }
            source_error = Some(error);
        }
        drop(pair);
        let wait = openroom_develop::timing::start("queue");
        let (rank, view_version) = match priority {
            PreviewPriority::Import => (0, None),
            PreviewPriority::Background => (1, None),
            PreviewPriority::Interactive(version) => (2, version),
        };
        // Once admitted the job may also be supplying an import or thumbnail consumer.
        let obsolete = || cancelled() || view_version.is_some_and(|v| state.preview_version.load(Ordering::SeqCst) != v);
        let job = self.queue.enter(id, rank, &obsolete, &|| self.updates.rendering())?;
        drop(wait);
        let wait = openroom_develop::timing::start("workspace-lock");
        let _workspace = self.workspace.read().unwrap();
        drop(wait);
        let mut usage = self.usage.lock().unwrap();
        // Recheck after another import, repair, or edit-save job released the writer.
        let pair = StoredPair::require(catalog, id)?;
        if held(&pair) {
            return Ok(false);
        }
        let convert_avif = source_error.is_some() && self.browser_rejects(&pair, 1600);
        let stored = if pair.stamp_changed() || (source_error.is_none() && pair.outdated_development()) {
            None
        } else if convert_avif {
            self.stored_preview(catalog, &pair, 1600, None, false)?
        } else {
            self.checked_preview(catalog, &pair, 1600, None, false)?
        };
        if stored.is_some() && !convert_avif && self.checked_preview(catalog, &pair, 384, None, false)?.is_some() {
            return Ok(false);
        }
        if stored.is_none() && let Some(error) = source_error {
            return Err(error);
        }
        let PreviewSnapshot { raw, stamp, revision, record: old, .. } = pair.photo;
        let previous = pair.images;
        ensure!(!cancelled(), "プレビュー生成を中止しました。");
        // Concurrent import workers own their directories; only tidy shared render outputs
        // before the first job starts. Working bytes never consume the stored-preview budget.
        if usage.reservations.is_empty()
            && let Ok(displayed) = self.shared_outputs.try_lock()
        {
            let keep = displayed.as_ref().map(|paths| paths.each_ref().map(PathBuf::as_path));
            reclaim_work_space(&state.cache, keep.as_ref().map_or(&[], |paths| paths.as_slice()))?;
        }
        let _publication = self.reserve(state, &mut usage, id, stored.as_ref(), evict)?;
        drop(usage);
        let _reservation = Reservation { store: self, id };
        let temporary = tempfile::Builder::new().prefix("import-").tempdir_in(&state.cache)?;
        let mut written = Vec::new();
        let mut invalid_source = false;
        let result = (|| -> Result<()> {
            // A cached image can have the expected length and still fail to decode.
            let (stored, stored_pixels) = match stored {
                Some(preview) => match read_stored_pixels(&state.renderer, &preview, temporary.path(), cancelled) {
                    Ok(pixels) => Some((preview, pixels)),
                    Err(_) if !cancelled() && catalog.source_path(id).is_ok() => None,
                    Err(error) => return Err(error),
                },
                None => None,
            }.unzip();
            let cached = previous.as_ref().filter(|_| stored.is_some());
            let mut camera_fallback = cached.is_some_and(|images| images.camera_fallback);
            let mut raw_developed = cached.map_or(raw, |images| images.raw_developed);
            let render_version = if let Some(images) = cached {
                images.render_version.clone()
            } else if raw {
                format!("{}-raw-library-v1", openroom_develop::RAW_RENDER_VERSION)
            } else {
                openroom_develop::RENDER_VERSION.into()
            };
            let jpeg_fallback = previous.as_ref().is_some_and(|images| images.jpeg_fallback);
            let avif = !jpeg_fallback && !convert_avif
                && stored
                    .as_ref()
                    .map_or(self.avif.load(Ordering::SeqCst), |preview| {
                        Path::new(&preview.path)
                            .extension()
                            .is_some_and(|extension| extension == "avif")
                    });
            let extension = if avif { "avif" } else { "jpg" };
            let reuse_large = stored.as_ref().is_some_and(|preview| {
                Path::new(&preview.path)
                    .extension()
                    .is_some_and(|value| value == extension)
            });
            let request = if stored.is_none() {
                Some(state.original(catalog, id)?)
            } else {
                None
            };
            let binding = match &request {
                Some(request) => Binding::new(&request.source, id, &stamp),
                None => previous.as_ref().and_then(|images| images.binding.clone()),
            };
            #[cfg(test)]
            if request.is_some() { self.counts.lock().unwrap().entry(id).or_default().renders += 1; }
            let json = if stored.is_none() && revision.is_some() {
                catalog.develop_recipe(id)?.0
            } else { None };
            let mut render_source = || -> Result<_> {
                state.renderer.library_pixels(
                    &request.as_ref().unwrap().source,
                    temporary.path(),
                    cancelled,
                ).inspect_err(|_| {
                    invalid_source = !cancelled() && crate::media::confirmed_bad_input(&request.as_ref().unwrap().source);
                })
            };
            let mut camera_profile = None;
            let (pixels, info) = if let Some(pixels) = stored_pixels {
                camera_profile = previous.as_ref().and_then(|images| images.camera_profile.clone());
                (pixels, stored.as_ref().unwrap().clone())
            } else if json.is_some() || raw {
                let settings = json
                    .as_deref()
                    .map(serde_json::from_str)
                    .transpose()?
                    .unwrap_or_default();
                let develop = crate::develop::request_for_source(
                    state, id, &settings, 1600, request.as_ref().unwrap().clone(),
                )?;
                match crate::develop::library_pixels(state, &develop, &settings, cancelled) {
                    Ok((pixels, info, profile)) => {
                        camera_profile = profile;
                        (pixels, info)
                    }
                    Err(error)
                        if raw
                            && json.is_none()
                            && error.to_string().contains(openroom_media::develop_input::UNSUPPORTED_RAW) =>
                    {
                        // Use the embedded image only for unsupported cameras with no edits.
                        camera_fallback = true;
                        raw_developed = false;
                        render_source()?
                    }
                    Err(error) => {
                        invalid_source = !cancelled() && crate::media::confirmed_bad_input(&request.as_ref().unwrap().source);
                        return Err(error);
                    }
                }
            } else {
                render_source()?
            };
            let pixels = image::DynamicImage::ImageRgb8(pixels);
            // Preserve single ownership until both files commit, but let the next decoder overlap encoding.
            job.pixels_ready();
            let small = pixels.thumbnail(384, 384).into_rgb8();
            let palette = dominant_colors(&small);
            let pixels = pixels.into_rgb8();
            if let Some(request) = &request {
                let after = state.original(catalog, id)?;
                ensure!(
                    request.image == after.image && binding.as_ref().is_none_or(|b| b.matches(&request.source)),
                    "生成中に原本が変更されました。再走査してください。"
                );
            }
            if let Some(waiter) = self.waiting(id, 1600) && !cancelled() {
                use base64::Engine;
                let mut png = Vec::new();
                openroom_media::encode_rgb_preview(&mut png, &pixels)?;
                let mut value = serde_json::to_value(&info)?;
                value["inline_image"] = format!(
                    "data:image/png;base64,{}",
                    base64::engine::general_purpose::STANDARD.encode(png)
                )
                .into();
                self.early
                    .lock()
                    .unwrap()
                    .insert(id, (stamp.clone(), value));
                waiter.notify_waiters();
            }
            let mut images = Images {
                camera_profile,
                binding: binding.clone(),
                version: VERSION.into(),
                render_version: render_version.clone(),
                raw_developed,
                camera_fallback,
                jpeg_fallback,
                rejected_large_avif: false,
                extension: extension.into(),
                width: info.width,
                height: info.height,
                large: [pixels.width() as usize, pixels.height() as usize],
                thumbnail: [small.width() as usize, small.height() as usize],
                large_bytes: if reuse_large {
                    std::fs::metadata(&stored.as_ref().unwrap().path)?.len()
                } else {
                    0
                },
                thumbnail_bytes: 0,
            };
            for (bound, pixels) in [(384, &small), (1600, &pixels)] {
                if bound == 1600 && reuse_large {
                    continue;
                }
                ensure!(!cancelled(), "プレビュー生成を中止しました。");
                let compress = openroom_develop::timing::start(if bound == 384 {
                    "compress-384"
                } else {
                    "compress-1600"
                });
                let bytes = openroom_media::preview::encode(pixels, bound == 384, avif)?;
                drop(compress);
                #[cfg(test)]
                { self.counts.lock().unwrap().entry(id).or_default().encodes += 1; }
                if let Some(binding) = &mut images.binding {
                    let crc = crc32fast::hash(&bytes);
                    if bound == 384 { binding.thumbnail_crc = crc; } else { binding.large_crc = crc; }
                }
                ensure!(
                    bytes.len() < 16 * 1024 * 1024,
                    "プレビューが保存予約量を超えています。"
                );
                let _publish = openroom_develop::timing::start("publish");
                let file = temporary.path().join(format!("{bound}.{extension}"));
                std::fs::write(&file, bytes)?;
                let mut usage = self.usage.lock().unwrap();
                let target = self.path(images.disk_stamp(&stamp), extension, bound, &render_version);
                self.check_cache_path(&target)?;
                std::fs::create_dir_all(target.parent().unwrap())?;
                // A large-image repair can replace a still-valid thumbnail at the same path.
                let backup = if target.try_exists()? {
                    ensure!(std::fs::symlink_metadata(&target)?.is_file(), "Invalid preview file");
                    let backup = temporary.path().join(format!("previous-{bound}"));
                    if std::fs::hard_link(&target, &backup).is_err() {
                        std::fs::copy(&target, &backup)?;
                    }
                    Some(backup)
                } else {
                    None
                };
                std::fs::rename(&file, &target)?;
                written.push((target.clone(), backup));
                let size = usage.record(&target)?;
                if bound == 384 {
                    images.thumbnail_bytes = size;
                } else {
                    images.large_bytes = size;
                }
                // Preserve the old file references until a replacement pair commits.
                if old.is_none() && bound == 384 {
                    let _catalog = openroom_develop::timing::start("catalog-update");
                    ensure!(
                        !cancelled()
                            && catalog.save_library_preview_with_colors(
                                id,
                                &stamp,
                                Some(&serde_json::to_string(&images)?),
                                None,
                                Some(&palette)
                            )?,
                        "生成中に写真の編集設定が変更されました。"
                    );
                    if let Some(waiter) = self.waiting(id, 384) { waiter.notify_waiters(); }
                }
            }
            ensure!(!cancelled(), "プレビュー生成を中止しました。");
            if let Some(request) = request {
                let after = state.original(catalog, id)?;
                ensure!(
                    request.image == after.image && binding.as_ref().is_none_or(|b| b.matches(&request.source)),
                    "生成中に原本が変更されました。再走査してください。"
                );
            }
            let _catalog = openroom_develop::timing::start("catalog-update");
            ensure!(
                !cancelled()
                    && catalog.save_library_preview_with_colors(
                        id,
                        &stamp,
                        Some(&serde_json::to_string(&images)?),
                        None,
                        Some(&palette)
                    )?,
                "生成中に写真の編集設定が変更されました。"
            );
            let mut usage = self.usage.lock().unwrap();
            if let (Some(old), Some(images)) = (old.as_ref(), previous.as_ref())
                && ["avif", "jpg"].contains(&images.extension.as_str())
                && (images.disk_stamp(&old.stamp) != binding.as_ref().map_or(stamp.as_str(), |b| b.storage_stamp.as_str())
                    || images.extension != extension
                    || images.render_version != render_version)
            {
                for bound in [384, 1600] {
                    if let Err(error) = self.remove(
                        &mut usage,
                        &self.path(images.disk_stamp(&old.stamp), &images.extension, bound, &images.render_version),
                    ) {
                        // The catalog already points at the new pair. Retry during reclamation.
                        eprintln!("Could not remove superseded preview: {error:#}");
                    }
                }
            }
            Ok(())
        })();
        if let Err(error) = &result {
            let mut usage = self.usage.lock().unwrap();
            if old.as_ref().is_none_or(|record| record.stamp == stamp && (record.data.is_none() || !cancelled())) {
                let retained = old.as_ref().and_then(|record| record.data.as_deref());
                let message = if invalid_source && !cancelled() {
                    format!("{}\n{error}", failure_decoder(state))
                } else {
                    error.to_string()
                };
                let _ = catalog.save_library_preview(id, &stamp, retained, Some(&message));
            }
            for (path, backup) in written {
                if let Some(backup) = backup {
                    std::fs::rename(backup, &path)?;
                    usage.record(&path)?;
                } else {
                    self.remove(&mut usage, &path)?;
                }
            }
        }
        result.map(|_| true)
    }
}

#[cfg(test)]
pub fn prepare(
    state: &AppState,
    root: Option<i64>,
    progress: impl Fn(&Progress),
) -> Result<Progress> {
    prepare_batch(state, root, false, None, progress)
}

fn read_stored_pixels(
    renderer: &crate::media::Renderer, stored: &Preview, work_dir: &Path, cancelled: &dyn Fn() -> bool,
) -> Result<image::RgbImage> {
    let path = Path::new(&stored.path);
    if path.extension().is_some_and(|ext| ext == "jpg") {
        // Our JPEG is already oriented and encoded in sRGB.
        use image::ImageDecoder;
        let decoder = image::codecs::jpeg::JpegDecoder::new(std::io::BufReader::new(
            std::fs::File::open(path)?,
        ))?;
        ensure!(
            decoder.dimensions() == (stored.render_width as u32, stored.render_height as u32),
            "Invalid stored JPEG dimensions"
        );
        Ok(image::DynamicImage::from_decoder(decoder)?.into_rgb8())
    } else {
        let intermediate = work_dir.join("stored.tif");
        renderer.render(path, &intermediate, 1600, cancelled)?;
        openroom_media::preview::read_srgb(&intermediate)
    }
}

fn failure_decoder(state: &AppState) -> String {
    format!("invalid-image/v2/{}/{}/{}", env!("CARGO_PKG_VERSION"), state.renderer.cache_key(), openroom_develop::RENDER_VERSION)
}

pub fn prepare_pending(
    state: &AppState,
    progress: impl Fn(&Progress),
) -> Result<Progress> {
    let catalog = Catalog::open_existing(&state.db)?;
    let ids = catalog.pending_library_preview_items(None, VERSION, &failure_decoder(state))?;
    prepare_batch(state, None, false, Some(ids), progress)
}

pub fn prepare_import(
    state: &AppState,
    root: Option<i64>,
    progress: impl Fn(&Progress),
) -> Result<Progress> {
    prepare_batch(state, root, true, None, progress)
}

pub(super) fn prepare_batch(
    state: &AppState,
    root: Option<i64>,
    skip_imported: bool,
    pending_ids: Option<Vec<i64>>,
    progress: impl Fn(&Progress),
) -> Result<Progress> {
    let catalog = Catalog::open_existing(&state.db)?;
    let total = match &pending_ids {
        Some(ids) => ids.len(),
        None => catalog.count(&crate::Query {
            root_id: root,
            ..Default::default()
        })? as usize,
    };
    let mut pending_ids = pending_ids.map(Vec::into_iter);
    let mut report = Progress {
        total,
        ..Default::default()
    };
    if total > 0 {
        progress(&report);
    }
    let mut last_progress = std::time::Instant::now();
    let mut publish = |report: &Progress, force: bool| {
        if force || last_progress.elapsed() >= std::time::Duration::from_millis(100) {
            progress(report);
            last_progress = std::time::Instant::now();
        }
    };
    let mut after = 0;
    while !report.cancelled && !report.paused {
        let ids = match &mut pending_ids {
            Some(ids) => ids.by_ref().take(200).collect(),
            None => catalog.preview_items(root, after)?,
        };
        if ids.is_empty() {
            break;
        }
        after = *ids.last().unwrap();
        let pending = Mutex::new(ids.into_iter());
        let stopped = AtomicBool::new(false);
        std::thread::scope(|scope| -> Result<()> {
            let (send, receive) = std::sync::mpsc::channel();
            for _ in 0..state.library.queue.capacity() {
                let send = send.clone();
                let pending = &pending;
                let stopped = &stopped;
                scope.spawn(move || {
                    crate::develop_worker::begin_batch();
                    let cancelled =
                        || state.cancel.load(Ordering::SeqCst) || stopped.load(Ordering::SeqCst);
                    let catalog = match Catalog::open_existing(&state.db) {
                        Ok(catalog) => catalog,
                        Err(error) => {
                            let _ = send.send((0, Err(error)));
                            return;
                        }
                    };
                    while !cancelled() {
                        let Some(id) = pending.lock().unwrap().next() else {
                            break;
                        };
                        let result = (|| -> Result<Option<bool>> {
                            let pair = StoredPair::require(&catalog, id)?;
                            if skip_imported && state.library.import_complete(&pair) {
                                return Ok(Some(false));
                            }
                            if state.library.retains_thumbnail_only(&catalog, &pair)? {
                                return Ok(None);
                            }
                            state
                                .library
                                .generate_inner(state, &catalog, pair, &cancelled, false, true, PreviewPriority::Import)
                                .map(Some)
                                .map_err(|error| {
                                    if let Ok(source) = catalog.source_path(id)
                                        && let Some(name) = source.file_name()
                                    {
                                        return error.context(name.to_string_lossy().into_owned());
                                    }
                                    error
                                })
                        })();
                        if send.send((id, result)).is_err() {
                            break;
                        }
                    }
                });
            }
            drop(send);
            for (id, result) in receive {
                if id == 0 {
                    stopped.store(true, Ordering::SeqCst);
                    return result.map(|_| ());
                }
                match result {
                    Ok(None) => report.retained += 1,
                    Ok(Some(generated)) => {
                        report.ready += 1;
                        if generated {
                            report.last_ready_id = Some(id);
                        }
                        report.generated += usize::from(generated);
                    }
                    Err(error) if !stopped.load(Ordering::SeqCst) => {
                        report.cancelled = state.cancel.load(Ordering::SeqCst);
                        report.paused = error.is::<StorageFull>()
                            || error.downcast_ref::<std::io::Error>().is_some_and(|error| {
                                error.kind() == std::io::ErrorKind::StorageFull
                            });
                        if !report.cancelled && !report.paused {
                            report.failed += 1;
                        }
                        report.error = Some(format!("{error:#}"));
                        if report.cancelled || report.paused {
                            stopped.store(true, Ordering::SeqCst);
                        }
                    }
                    Err(_) => {}
                }
                publish(&report, report.cancelled || report.paused);
            }
            Ok(())
        })?;
        report.cancelled |= state.cancel.load(Ordering::SeqCst);
    }
    publish(&report, true);
    Ok(report)
}

pub fn copy(db: &Path, destination: &Path) -> Result<()> {
    let source = directory(db);
    if !source.exists() {
        return Ok(());
    }
    let target = directory(destination);
    ensure!(
        !target.exists(),
        "コピー先のプレビュー保存先はすでに存在します。"
    );
    let staging = tempfile::Builder::new()
        .prefix(".openroom-preview-copy-")
        .tempdir_in(destination.parent().unwrap())?;
    let mut paths = Vec::new();
    for folder in ["large", "thumbnails"] {
        files(&source.join(folder), &mut paths)?;
    }
    for path in paths {
        let out = staging.path().join(path.strip_prefix(&source)?);
        std::fs::create_dir_all(out.parent().unwrap())?;
        std::fs::copy(path, out)?;
    }
    std::fs::rename(staging.path(), target)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::media::Renderer;
    use std::sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize},
    };

    #[test]
    fn startup_generates_only_missing_and_edited_photos_then_has_no_work() {
        let (dir, state, root) = fixture();
        let first = prepare_pending(&state, |_| {}).unwrap();
        assert_eq!((first.total, first.generated, first.failed), (2, 2, 0));
        let second = prepare_pending(&state, |_| {}).unwrap();
        assert_eq!((second.total, second.ready, second.generated), (0, 0, 0));
        let mut catalog = Catalog::open(&state.db).unwrap();
        let id = catalog.preview_items(None, 0).unwrap()[0];
        let good = catalog.library_preview(id).unwrap().unwrap();
        catalog.save_library_preview(id, &good.stamp, good.data.as_deref(), Some("interrupted repair")).unwrap();
        let verified = prepare_pending(&state, |_| {}).unwrap();
        assert_eq!((verified.total, verified.generated, verified.failed), (1, 0, 0));
        assert_eq!(prepare_pending(&state, |_| {}).unwrap().total, 0);
        let settings = openroom_develop::Settings { exposure: 1., ..Default::default() };
        catalog.save_develop_recipe(id, &settings.catalog_recipe().unwrap(), 0).unwrap();
        assert_eq!(prepare_pending(&state, |_| {}).unwrap().total, 0);
        catalog.release_preview_updates(0).unwrap();
        let changed = prepare_pending(&state, |_| {}).unwrap();
        assert_eq!((changed.total, changed.generated, changed.failed), (1, 1, 0));
        assert_eq!(prepare_pending(&state, |_| {}).unwrap().total, 0);

        // No per-photo filesystem validation: completed previews remain trusted at startup,
        // even when originals are offline and an image will need repair when viewed.
        let preview = state.library.lookup(&catalog, id, 1600).unwrap().unwrap();
        std::fs::remove_file(&preview.path).unwrap();
        std::fs::rename(&root, dir.path().join("offline")).unwrap();
        assert_eq!(prepare_pending(&state, |_| {}).unwrap().total, 0);
        std::fs::rename(dir.path().join("offline"), &root).unwrap();
        assert!(state.library.generate_explicit(&state, id).unwrap());
        assert!(Path::new(&preview.path).is_file(), "viewing repairs missing images on demand");
    }

    #[test]
    fn cleanup_keeps_owned_directories_and_rejects_symlinks() {
        let dir = tempfile::tempdir().unwrap();
        let owned = tempfile::Builder::new().prefix("develop-prefetch-").tempdir_in(dir.path()).unwrap();
        let base = owned.path().join("base.tif");
        std::fs::write(&base, b"active prefetch").unwrap();
        reclaim_work_space(dir.path(), &[]).unwrap();
        assert_eq!(std::fs::read(&base).unwrap(), b"active prefetch");
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&base, dir.path().join("link.png")).unwrap();
            assert!(reclaim_work_space(dir.path(), &[]).is_err());
            assert!(clear_work_space(dir.path()).is_err());
            assert_eq!(std::fs::read(&base).unwrap(), b"active prefetch");
        }
    }

    #[test]
    fn queued_import_respects_an_autosave_before_admission() {
        let (_dir, state, _) = fixture();
        let mut catalog = Catalog::open(&state.db).unwrap();
        let id = catalog.preview_items(None, 0).unwrap()[0];
        let queued = StoredPair::require(&catalog, id).unwrap();
        catalog.save_develop_recipe(id, r#"{"version":1,"exposure":1}"#, 0).unwrap();
        assert_eq!(catalog.preview_update(id).unwrap(), Some((1, false)));
        let generated = state.library.generate_inner(
            &state, &catalog, queued, &|| false, false, true, PreviewPriority::Import,
        ).unwrap();
        assert!(!generated);
        assert_eq!(state.library.counts.lock().unwrap()[&id].renders, 0);
        assert!(catalog.library_preview(id).unwrap().is_none());
        catalog.release_preview_updates(0).unwrap();
        assert!(state.library.generate(&state, id, &|| false, true).unwrap());
    }

    #[test]
    fn abandoned_loupe_request_skips_generation_but_an_independent_reader_can_generate() {
        let (_dir, state, _) = fixture();
        let catalog = Catalog::open(&state.db).unwrap();
        let id = catalog.preview_items(None, 0).unwrap()[0];
        tauri::async_runtime::block_on(async {
            let permit = state.previews.acquire().await.unwrap();
            let waiting = crate::preview_inner(&state, id, true, Some(1600), Some(0));
            tokio::pin!(waiting);
            tokio::select! {
                _ = &mut waiting => panic!("the decoder slot is occupied"),
                _ = tokio::time::sleep(std::time::Duration::from_millis(20)) => {}
            }
            state.preview_version.fetch_add(1, Ordering::SeqCst);
            drop(permit);
            assert!(waiting.await.is_err());
            assert!(catalog.library_preview(id).unwrap().is_none());
            crate::preview_inner(&state, id, true, Some(1600), None).await.unwrap();
        });
    }

    #[test]
    fn startup_retries_heic_previously_marked_as_an_invalid_jpeg() {
        let (_dir, state, root) = fixture();
        let mut catalog = Catalog::open(&state.db).unwrap();
        prepare_pending(&state, |_| {}).unwrap();
        let path = root.join("作品.jpeg");
        std::fs::write(&path, include_bytes!("../../crates/media-core/tests/fixtures/gradient.heic")).unwrap();
        catalog.scan(&AtomicBool::new(false), |_| {}).unwrap();
        let id = catalog.page(&openroom_catalog::Query {text: "作品.jpeg".into(), ..Default::default()}, 1, None)
            .unwrap().items[0].id;
        let old_error = format!("invalid-image/{}/{}/{}\nIllegal start bytes:0",
            env!("CARGO_PKG_VERSION"), state.renderer.cache_key(), openroom_develop::RENDER_VERSION);
        catalog.save_library_preview(id, &catalog.preview_stamp(id).unwrap(), None, Some(&old_error)).unwrap();
        let report = prepare_pending(&state, |_| {}).unwrap();
        assert_eq!((report.total, report.generated, report.failed), (1, 1, 0));
        assert!(state.library.lookup(&catalog, id, 384).unwrap().is_some());
        assert!(state.library.lookup(&catalog, id, 1600).unwrap().is_some());
        assert_eq!(prepare_pending(&state, |_| {}).unwrap().total, 0);
    }

    #[test]
    fn missing_thumbnail_recovers_from_undecodable_large_jpeg() {
        let (_dir, state, _root) = fixture();
        state.library.set_avif_supported(false);
        let catalog = Catalog::open(&state.db).unwrap();
        let id = catalog.preview_items(None, 0).unwrap()[0];
        state.library.generate_explicit(&state, id).unwrap();
        let large = state.library.lookup(&catalog, id, 1600).unwrap().unwrap();
        let original = std::fs::read(&large.path).unwrap();
        let small = state.library.lookup(&catalog, id, 384).unwrap().unwrap();
        std::fs::write(&large.path, vec![0; original.len()]).unwrap();
        state.library.invalidate(&catalog, id, 384).unwrap();
        assert!(state.library.generate_explicit(&state, id).unwrap());
        assert!(image::open(large.path).unwrap().to_rgb8()
            == image::load_from_memory(&original).unwrap().to_rgb8());
        assert!(image::open(small.path).is_ok());
        assert!(!state.library.generate_explicit(&state, id).unwrap());
    }

    #[test]
    fn unchanged_corrupt_jpeg_is_skipped_only_by_automatic_startup() {
        let (_dir, state, root) = fixture();
        let mut catalog = Catalog::open(&state.db).unwrap();
        let path = root.join("broken.jpg");
        std::fs::write(&path, b"damaged jpg").unwrap();
        catalog.scan(&AtomicBool::new(false), |_| {}).unwrap();
        let id = catalog.page(&openroom_catalog::Query {text: "broken.jpg".into(), ..Default::default()}, 1, None).unwrap().items[0].id;
        assert_eq!(prepare_pending(&state, |_| {}).unwrap().failed, 1);
        assert_eq!(prepare_pending(&state, |_| {}).unwrap().total, 0);
        assert!(catalog.pending_library_preview_items(None, VERSION, "different decoder").unwrap().contains(&id));
        assert!(state.library.generate_explicit(&state, id).is_err());
        std::fs::copy(root.join("portrait.jpg"), path).unwrap();
        catalog.scan(&AtomicBool::new(false), |_| {}).unwrap();
        let repaired = prepare_pending(&state, |_| {}).unwrap();
        assert_eq!((repaired.total, repaired.generated, repaired.failed), (1, 1, 0));
    }

    pub(super) fn fixture() -> (tempfile::TempDir, AppState, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("originals");
        std::fs::create_dir(&root).unwrap();
        for (name, width, height) in [("landscape.png", 1800, 1200), ("portrait.jpg", 1200, 1800)] {
            image::RgbImage::from_fn(width, height, |x, y| {
                image::Rgb([(x % 256) as u8, (y % 256) as u8, 100])
            })
            .save(root.join(name))
            .unwrap();
        }
        let db = dir.path().join("catalog.openroom");
        let mut catalog = Catalog::open(&db).unwrap();
        catalog.add_root(&root).unwrap();
        catalog.scan(&AtomicBool::new(false), |_| {}).unwrap();
        let library = Arc::new(Store::new(&db).unwrap());
        let cache = library.directory.join("working");
        std::fs::create_dir(&cache).unwrap();
        let state = AppState {
            renderer: Renderer::new(&cache).unwrap(),
            db,
            cache,
            library,
            scanning: Arc::new(AtomicBool::new(false)),
            cancel: Arc::new(AtomicBool::new(false)),
            thumbs: Arc::new(tokio::sync::Semaphore::new(3)),
            previews: Arc::new(tokio::sync::Semaphore::new(1)),
            preview_version: Arc::new(AtomicUsize::new(0)),
            catalogs: Default::default(),
            metadata_jobs: Arc::new(tokio::sync::Semaphore::new(1)),
            metadata_version: Arc::new(AtomicUsize::new(0)),
        };
        (dir, state, root)
    }

    #[test]
    fn library_frames_follow_the_profile_and_source_that_produced_them() {
        let (_dir, state, _root) = fixture();
        let catalog = Catalog::open(&state.db).unwrap();
        let id = catalog.preview_items(None, 0).unwrap()[0];
        let source = catalog.source_path(id).unwrap();
        assert!(state.library.generate_explicit(&state, id).unwrap());
        let record = catalog.library_preview(id).unwrap().unwrap();
        let mut metadata: serde_json::Value = serde_json::from_str(record.data.as_deref().unwrap()).unwrap();
        let display = |revision| state.library.lookup_recipe(&catalog, id, 1600, Some(revision), false).unwrap();
        assert!(display(0).is_some());
        assert!(display(1).is_none());
        metadata["render_version"] = format!("{}-raw-library-v1", openroom_develop::RAW_RENDER_VERSION).into();
        metadata["raw_developed"] = true.into();
        let store = |value: &serde_json::Value| {
            assert!(catalog.save_library_preview(id, &record.stamp, Some(&value.to_string()), None).unwrap());
        };
        store(&metadata);
        // An old, persisted saturation value cannot identify the profile that produced it.
        metadata["camera_saturation"] = 1.8.into();
        metadata["camera_profile"] = serde_json::json!({"camera":"Test", "signature":"superseded"});
        let images: Images = serde_json::from_value(metadata.clone()).unwrap();
        assert!(images.outdated(true));
        std::fs::write(&source, b"replacement").unwrap();
        assert!(display(0).is_none());
    }

    #[test]
    fn crop_replaces_colors_with_those_of_the_visible_area() {
        let (_dir, state, root) = fixture();
        let mut catalog = Catalog::open(&state.db).unwrap();
        let path = root.join("two-colors.png");
        let red = [185, 40, 50];
        let blue = [35, 70, 190];
        image::RgbImage::from_fn(320, 200, |x, _| {
            image::Rgb(if x < 160 { red } else { blue })
        })
        .save(&path)
        .unwrap();
        catalog.scan(&AtomicBool::new(false), |_| {}).unwrap();
        let id = catalog
            .page(
                &openroom_catalog::Query {
                    text: "two-colors".into(),
                    ..Default::default()
                },
                1,
                None,
            )
            .unwrap()
            .items[0]
            .id;
        let matches = |c: &Catalog, rgb| {
            c.count(&openroom_catalog::Query {
                ids: vec![id],
                photo_color: Some(rgb),
                ..Default::default()
            })
            .unwrap()
        };
        assert!(state.library.generate_explicit(&state, id).unwrap());
        assert_eq!((matches(&catalog, red), matches(&catalog, blue)), (1, 1));
        let settings = openroom_develop::Settings {
            crop: [0.02, 0.02, 0.40, 0.95],
            ..Default::default()
        };
        catalog
            .save_develop_recipe(id, &settings.catalog_recipe().unwrap(), 0)
            .unwrap();
        assert!(state.library.generate_explicit(&state, id).unwrap());
        assert_eq!((matches(&catalog, red), matches(&catalog, blue)), (1, 0));
    }

    #[test]
    fn existing_thumbnails_supply_colors_with_originals_offline() {
        let (_dir, state, root) = fixture();
        let catalog = Catalog::open(&state.db).unwrap();
        let ids = catalog.preview_items(None, 0).unwrap();
        let color = [200, 25, 45];
        let pixels = image::RgbImage::from_pixel(100, 64, image::Rgb(color));
        for (&id, extension) in ids.iter().zip(["jpg", "avif"]) {
            if extension == "avif" && !openroom_media::preview::avif_available() {
                continue;
            }
            let stamp = catalog.preview_stamp(id).unwrap();
            let bytes =
                openroom_media::preview::encode(&pixels, true, extension == "avif")
                    .unwrap();
            let file = state.library.path(&stamp, extension, 384, "");
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(file, &bytes).unwrap();
            let data=serde_json::json!({"version":VERSION,"extension":extension,"width":100,"height":64,"large":[100,64],"thumbnail":[100,64],"large_bytes":0,"thumbnail_bytes":bytes.len()}).to_string();
            catalog
                .save_library_preview(id, &stamp, Some(&data), None)
                .unwrap();
        }
        std::fs::rename(&root, root.with_extension("offline")).unwrap();
        let expected = catalog.unindexed_colors(0).unwrap().len();
        assert!(expected >= 1);
        let batch = state.library.index_colors(&catalog, 0).unwrap();
        assert_eq!((batch.updated, batch.failed), (expected, 0));
        assert_eq!(state.library.index_colors(&catalog, 0).unwrap().updated, 0);
        assert_eq!(
            catalog
                .count(&openroom_catalog::Query {
                    photo_color: Some(color),
                    ..Default::default()
                })
                .unwrap(),
            expected as i64
        );
    }

    #[test]
    fn photo_removal_only_touches_owned_previews_and_folder_removal_picks_up_orphans() {
        let (_dir, state, root) = fixture();
        prepare_import(&state, None, |_| {}).unwrap();
        let mut catalog = Catalog::open(&state.db).unwrap();
        let ids = catalog.preview_items(None, 0).unwrap();
        catalog.save_develop_recipe(ids[0], "{\"version\":1,\"exposure\":1}", 0).unwrap();
        let retained: Vec<_> = [384, 1600].into_iter().map(|bound| {
            let preview = state.library.lookup(&catalog, ids[1], bound).unwrap().unwrap();
            let bytes = std::fs::read(&preview.path).unwrap();
            (PathBuf::from(preview.path), bytes)
        }).collect();
        let working = state.cache.join("old-development.png");
        std::fs::write(&working, b"disposable").unwrap();
        let trial = tempfile::Builder::new().prefix("ai-denoise-").tempdir_in(&state.cache).unwrap();
        let candidate = trial.path().join("candidate.tif");
        std::fs::write(&candidate, b"trial for another photo").unwrap();
        let orphan = state.library.directory.join("large/obsolete.jpg");
        std::fs::write(&orphan, b"old preview").unwrap();
        let originals: Vec<_> = std::fs::read_dir(&root).unwrap().map(|entry| {
            let path = entry.unwrap().path();
            (path.file_name().unwrap().to_owned(), std::fs::read(path).unwrap())
        }).collect();
        let offline = root.with_file_name("offline");
        std::fs::rename(&root, &offline).unwrap();
        assert_eq!(state.library.remove_catalog_items(&state, &openroom_catalog::removal::Removal::Photos { ids: vec![ids[0]] }).unwrap(), 1);
        assert!(catalog.detail(ids[0]).is_err());
        assert!(orphan.exists() && !working.exists());
        let mut paths = Vec::new();
        for folder in ["thumbnails", "large"] {
            files(&state.library.directory.join(folder), &mut paths).unwrap();
        }
        assert_eq!(paths.len(), 3);
        assert_eq!(std::fs::read(candidate).unwrap(), b"trial for another photo");
        state.renderer.render(&offline.join("portrait.jpg"), &offline.with_extension("png"), 384, &|| false).unwrap();
        for (path, bytes) in retained {
            assert_eq!(std::fs::read(path).unwrap(), bytes);
        }
        for (name, bytes) in originals {
            assert_eq!(std::fs::read(offline.join(name)).unwrap(), bytes);
        }
        let root_id = catalog.roots().unwrap()[0].id;
        state.library.remove_catalog_items(&state, &openroom_catalog::removal::Removal::Folder { root_id, path: String::new() }).unwrap();
        paths.clear();
        for folder in ["thumbnails", "large"] {
            files(&state.library.directory.join(folder), &mut paths).unwrap();
        }
        assert!(paths.is_empty());
        assert_eq!(state.library.usage.lock().unwrap().bytes, 0);
    }

    #[test]
    fn deleting_one_owner_preserves_a_shared_pair_until_the_last_reference_is_removed() {
        use openroom_catalog::removal::Removal;
        let (_dir, state, _) = fixture();
        let catalog = Catalog::open(&state.db).unwrap();
        let ids = catalog.preview_items(None, 0).unwrap();
        state.library.generate_explicit(&state, ids[0]).unwrap();
        let record = catalog.library_preview(ids[0]).unwrap().unwrap();
        catalog.save_library_preview(ids[1], &catalog.preview_stamp(ids[1]).unwrap(), record.data.as_deref(), None).unwrap();
        let paths = [384, 1600].map(|bound| state.library.lookup(&catalog, ids[0], bound).unwrap().unwrap().path);
        state.library.remove_catalog_items(&state, &Removal::Photos { ids: vec![ids[0]] }).unwrap();
        assert!(paths.iter().all(|p| Path::new(p).is_file()));
        state.library.remove_catalog_items(&state, &Removal::Photos { ids: vec![ids[1]] }).unwrap();
        assert!(paths.iter().all(|p| !Path::new(p).exists()));
    }

    #[cfg(unix)]
    #[test]
    fn redirected_preview_shard_preserves_both_images_and_allows_a_clean_retry() {
        use openroom_catalog::removal::Removal;
        let (dir, state, _) = fixture();
        let catalog = Catalog::open(&state.db).unwrap();
        let id = catalog.preview_items(None, 0).unwrap()[0];
        state.library.generate_explicit(&state, id).unwrap();
        let paths = [384, 1600].map(|bound| PathBuf::from(state.library.lookup(&catalog, id, bound).unwrap().unwrap().path));
        let shard = paths[1].parent().unwrap();
        let moved = dir.path().join("moved-shard");
        std::fs::rename(shard, &moved).unwrap();
        std::os::unix::fs::symlink(&moved, shard).unwrap();
        let mut usage = Usage::default();
        assert!(usage.inventory(&state.library.directory).is_err());
        assert!(!usage.inventoried && usage.files.is_empty());
        let selection = Removal::Photos { ids: vec![id] };
        assert!(state.library.remove_catalog_items(&state, &selection).is_err());
        assert!(paths.iter().all(|path| path.is_file()));
        assert!(catalog.library_preview(id).unwrap().is_some());
        std::fs::remove_file(shard).unwrap();
        std::fs::rename(moved, shard).unwrap();
        usage.inventory(&state.library.directory).unwrap();
        assert!(paths.iter().all(|path| usage.files.contains_key(path)));
        assert_eq!(state.library.remove_catalog_items(&state, &selection).unwrap(), 1);
        assert!(paths.iter().all(|path| !path.exists()));
    }

    #[test]
    fn disk_removal_cleans_only_recycled_photos_even_with_a_partial_failure() {
        use openroom_catalog::removal::Removal;
        let (dir, state, _root) = fixture();
        prepare_import(&state, None, |_| {}).unwrap();
        let mut catalog = Catalog::open(&state.db).unwrap();
        let ids = catalog.preview_items(None, 0).unwrap();
        let paths: Vec<_> = ids
            .iter()
            .map(|&id| {
                [384, 1600].map(|bound| {
                    state
                        .library
                        .lookup(&catalog, id, bound)
                        .unwrap()
                        .unwrap()
                        .path
                })
            })
            .collect();
        let originals: Vec<_> = ids
            .iter()
            .map(|&id| catalog.source_path(id).unwrap())
            .collect();
        for &id in &ids {
            catalog
                .save_develop_recipe(id, r#"{"version":1,"exposure":1}"#, 0)
                .unwrap();
        }
        let plan = catalog
            .plan_trash(&Removal::Folder {
                root_id: catalog.roots().unwrap()[0].id,
                path: String::new(),
            })
            .unwrap();
        let report = state
            .library
            .trash_photos(&state, &plan, |path| {
                if path == originals[1] {
                    anyhow::bail!("Recycle bin unavailable");
                }
                Ok(std::fs::rename(path, dir.path().join("recycled-photo"))?)
            })
            .unwrap();
        assert_eq!((report.removed, report.failed), (1, 1));
        assert!(report.errors[0].contains("Recycle bin unavailable"));
        assert!(!originals[0].exists() && originals[1].is_file());
        assert!(
            catalog.detail(ids[0]).is_err() && catalog.library_preview(ids[0]).unwrap().is_none()
        );
        assert_eq!(catalog.develop_recipe(ids[1]).unwrap().1, 1);
        assert!(paths[0].iter().all(|p| !Path::new(p).exists()));
        assert!(paths[1].iter().all(|p| Path::new(p).is_file()));
        assert!(catalog.library_preview(ids[1]).unwrap().is_some());
        assert_eq!(catalog.roots().unwrap().len(), 1);
        let stale = state
            .library
            .trash_photos(&state, &plan, |_| panic!("stale plan recycled an original"))
            .unwrap();
        assert_eq!(stale.removed, 0);
    }

    #[test]
    fn disk_removal_retries_an_interrupted_preview_cleanup_on_reopen() {
        use openroom_catalog::removal::Removal;
        let (dir, state, _) = fixture();
        prepare_import(&state, None, |_| {}).unwrap();
        let catalog = Catalog::open(&state.db).unwrap();
        let id = catalog.preview_items(None, 0).unwrap()[0];
        let preview = PathBuf::from(
            state
                .library
                .lookup(&catalog, id, 384)
                .unwrap()
                .unwrap()
                .path,
        );
        let plan = catalog
            .plan_trash(&Removal::Photos { ids: vec![id] })
            .unwrap();
        assert_eq!(
            catalog
                .trash_photos(&plan, |p| Ok(std::fs::rename(
                    p,
                    dir.path().join("recycled")
                )?))
                .unwrap()
                .removed,
            1
        );
        assert!(
            catalog
                .finish_trash_cleanup(|_| anyhow::bail!("injected failure"))
                .is_err()
        );
        assert!(preview.exists());
        let db = state.db.clone();
        drop(state);
        Store::new(&db).unwrap();
        assert!(!preview.exists());
        catalog
            .finish_trash_cleanup(|_| panic!("cleanup repeated after success"))
            .unwrap();
    }

    #[test]
    fn opening_another_catalog_session_preserves_live_work_until_the_next_cold_start() {
        let (_dir, state, _) = fixture();
        let db = state.db.clone();
        let active = state.cache.join("develop-prefetch-running");
        std::fs::create_dir(&active).unwrap();
        let base = active.join("base.tif");
        std::fs::write(&base, b"active decode").unwrap();
        let other = Store::new(&db).unwrap();
        assert_eq!(std::fs::read(&base).unwrap(), b"active decode");
        drop(state);
        let third = Store::new(&db).unwrap();
        assert!(base.is_file());
        drop((other, third));
        Store::new(&db).unwrap();
        assert!(!active.exists());
    }

    #[cfg(unix)]
    #[test]
    fn removal_rejects_cache_symlinks_without_losing_catalog_edits_or_originals() {
        let (_dir, state, root) = fixture();
        let mut catalog = Catalog::open(&state.db).unwrap();
        let id = catalog.preview_items(None, 0).unwrap()[0];
        catalog.save_develop_recipe(id, "{\"version\":1,\"exposure\":1}", 0).unwrap();
        let original = root.join("landscape.png");
        let bytes = std::fs::read(&original).unwrap();
        std::os::unix::fs::symlink(&original, state.cache.join("unsafe.png")).unwrap();
        assert!(state.library.remove_catalog_items(&state, &openroom_catalog::removal::Removal::Photos { ids: vec![id] }).is_err());
        assert_eq!(catalog.develop_recipe(id).unwrap().1, 1);
        assert_eq!(std::fs::read(original).unwrap(), bytes);
    }

    #[test]
    #[ignore = "requires an unsupported AE_PREVIEW_PHOTO and packaged AE_TEST_EXECUTABLE"]
    fn unsupported_raw_keeps_camera_preview_without_hiding_edits() {
        let (_dir, state, root) = fixture();
        let original = PathBuf::from(std::env::var_os("AE_PREVIEW_PHOTO").unwrap());
        let source = root.join(original.file_name().unwrap());
        std::fs::copy(&original, &source).unwrap();
        let mut catalog = Catalog::open(&state.db).unwrap();
        catalog.scan(&AtomicBool::new(false), |_| {}).unwrap();
        let id = catalog
            .preview_items(None, 0)
            .unwrap()
            .into_iter()
            .find(|id| catalog.is_raw_photo(*id).unwrap())
            .unwrap();
        assert!(state.library.generate_explicit(&state, id).unwrap());
        let record = catalog.library_preview(id).unwrap().unwrap();
        let images: Images = serde_json::from_str(record.data.as_ref().unwrap()).unwrap();
        assert!(!images.raw_developed);
        assert!(images.camera_fallback);
        assert!(record.error.is_none());
        assert!(state.library.lookup(&catalog, id, 1600).unwrap().is_some());
        assert!(state.library.lookup(&catalog, id, 384).unwrap().is_some());
        assert!(!state.library.generate_explicit(&state, id).unwrap());
        assert_eq!(catalog.develop_recipe(id).unwrap(), (None, 0));
        assert!(catalog.develop_history(id, None).unwrap().is_empty());

        let settings = openroom_develop::Settings {
            exposure: 1.,
            ..Default::default()
        };
        catalog
            .save_develop_recipe(id, &settings.catalog_recipe().unwrap(), 0)
            .unwrap();
        let error = state.library.generate_explicit(&state, id).unwrap_err();
        assert!(error.to_string().contains(openroom_media::develop_input::UNSUPPORTED_RAW));
        assert_eq!(catalog.library_preview(id).unwrap().unwrap().stamp, record.stamp);
        assert_ne!(catalog.preview_stamp(id).unwrap(), record.stamp);
    }

    #[test]
    #[ignore = "requires AE_PREVIEW_PHOTO and the packaged AE_TEST_EXECUTABLE; uses a disposable catalog"]
    fn raw_library_matches_develop_and_migrates_camera_previews() {
        let (dir, state, root) = fixture();
        let original = PathBuf::from(std::env::var_os("AE_PREVIEW_PHOTO").unwrap());
        let source = root.join(original.file_name().unwrap());
        std::fs::copy(&original, &source).unwrap();
        let original_bytes = std::fs::read(&source).unwrap();
        let mut catalog = Catalog::open(&state.db).unwrap();
        catalog.scan(&AtomicBool::new(false), |_| {}).unwrap();
        let id = catalog
            .preview_items(None, 0)
            .unwrap()
            .into_iter()
            .find(|id| catalog.is_raw_photo(*id).unwrap())
            .unwrap();
        let settings = openroom_develop::Settings::default();
        let request = crate::develop::catalog_request(&state, &catalog, id, &settings, 1600).unwrap();
        let (reference, _, _) =
            crate::develop::library_pixels(&state, &request, &settings, &|| false).unwrap();
        let started = std::time::Instant::now();
        assert!(state.library.generate_explicit(&state, id).unwrap());
        let generated_ms = started.elapsed().as_secs_f64() * 1000.;
        let preview = state.library.lookup(&catalog, id, 1600).unwrap().unwrap();
        let decoded = dir.path().join("decoded.tif");
        state
            .renderer
            .render(Path::new(&preview.path), &decoded, 1600, &|| false)
            .unwrap();
        let actual = openroom_media::preview::read_srgb(&decoded).unwrap();
        assert_eq!(actual.dimensions(), reference.dimensions());
        let mean_error = actual
            .as_raw()
            .iter()
            .zip(reference.as_raw())
            .map(|(a, b)| a.abs_diff(*b) as f64)
            .sum::<f64>()
            / actual.as_raw().len() as f64;
        // Compare decoded codec output: ICC profiles include their creation timestamp.
        let expected_bytes = openroom_media::preview::encode(
            &reference,
            false,
            preview.path.ends_with(".avif"),
        )
        .unwrap();
        let expected = dir.path().join(if preview.path.ends_with(".avif") {
            "expected.avif"
        } else {
            "expected.jpg"
        });
        std::fs::write(&expected, expected_bytes).unwrap();
        let expected_decoded = dir.path().join("expected.tif");
        state
            .renderer
            .render(&expected, &expected_decoded, 1600, &|| false)
            .unwrap();
        let expected_pixels =
            openroom_media::preview::read_srgb(&expected_decoded).unwrap();
        assert!(
            actual == expected_pixels,
            "Library pixels differ from encoded development output"
        );
        assert_eq!(catalog.develop_recipe(id).unwrap(), (None, 0));
        assert!(catalog.develop_history(id, None).unwrap().is_empty());
        let started = std::time::Instant::now();
        assert!(!state.library.generate_explicit(&state, id).unwrap());
        let reused_ms = started.elapsed().as_secs_f64() * 1000.;

        prepare_pending(&state, |_| {}).unwrap();
        for raw_developed in [false, true] {
            let record = catalog.library_preview(id).unwrap().unwrap();
            let mut images: Images = serde_json::from_str(record.data.as_ref().unwrap()).unwrap();
            let current_version = images.render_version.clone();
            images.raw_developed = raw_developed;
            images.render_version = openroom_develop::RENDER_VERSION.into();
            for bound in [384, 1600] {
                let legacy = state.library.path(
                    images.disk_stamp(&record.stamp),
                    &images.extension,
                    bound,
                    &images.render_version,
                );
                std::fs::create_dir_all(legacy.parent().unwrap()).unwrap();
                std::fs::rename(
                    state
                        .library
                        .path(images.disk_stamp(&record.stamp), &images.extension, bound, &current_version),
                    legacy,
                )
                .unwrap();
            }
            catalog
                .save_library_preview(
                    id,
                    &record.stamp,
                    Some(&serde_json::to_string(&images).unwrap()),
                    None,
                )
                .unwrap();
            assert_eq!(state.library.lookup(&catalog, id, 1600).unwrap().is_some(), raw_developed);
            assert_eq!(state.library.early_preview(&catalog, id, false, None).unwrap().is_some(), raw_developed);
            assert!(state.library.lookup_recipe(&catalog, id, 1600, Some(0), false).unwrap().is_none());
            assert_eq!(state.library.lookup_recipe(&catalog, id, 1600, Some(0), true).unwrap().is_some(), raw_developed);
            let offline = dir.path().join("offline");
            std::fs::rename(&root, &offline).unwrap();
            assert!(state.library.lookup(&catalog, id, 1600).unwrap().is_some());
            assert!(!state.library.generate_explicit(&state, id).unwrap());
            std::fs::rename(&offline, &root).unwrap();
            if raw_developed {
                assert_eq!(prepare_pending(&state, |_| {}).unwrap().total, 0);
            }
            assert!(state.library.refresh_viewed(&state, id, &|| false).unwrap());
            assert!(!state.library.refresh_viewed(&state, id, &|| false).unwrap());
            assert!(!StoredPair::require(&catalog, id).unwrap().outdated_development());
        }
        assert_eq!(catalog.develop_recipe(id).unwrap(), (None, 0));
        assert_eq!(std::fs::read(source).unwrap(), original_bytes);
        println!(
            "raw_color_parity {}",
            serde_json::json!({"mean_error_255":mean_error,"generated_ms":generated_ms,"reused_ms":reused_ms})
        );
    }

    #[test]
    fn library_refresh_only_serves_waiters_for_the_requested_photo_and_size() {
        let (_dir, state, _) = fixture();
        let catalog = Catalog::open(&state.db).unwrap();
        let id = catalog.preview_items(None, 0).unwrap()[0];
        tauri::async_runtime::block_on(async {
            let thumbnail = state.library.subscribe(id, 384);
            let other_photo = state.library.subscribe(id + 1, 1600);
            let thumb_ready = thumbnail.notified();
            let other_ready = other_photo.notified();
            tokio::pin!(thumb_ready, other_ready);
            thumb_ready.as_mut().enable();
            other_ready.as_mut().enable();
            let pair = StoredPair::require(&catalog, id).unwrap();
            state.library.generate_inner(&state, &catalog, pair, &|| {
                assert!(!state.library.has_early_image(id), "no viewer requested an inline PNG");
                false
            }, true, false, PreviewPriority::Interactive(None)).unwrap();
            assert!(thumb_ready.as_mut().enable());
            assert!(!other_ready.as_mut().enable());
            assert!(state.library.lookup(&catalog, id, 1600).unwrap().is_some());
        });
    }

    #[test]
    fn early_image_is_lossless_and_partial_cache_is_removed_on_cancel() {
        use base64::Engine;
        let (_dir, state, _) = fixture();
        let catalog = Catalog::open(&state.db).unwrap();
        let id = catalog.preview_items(None, 0).unwrap()[0];
        let source = catalog.source_path(id).unwrap();
        let intermediate = state.cache.join("reference.tif");
        state
            .renderer
            .render(&source, &intermediate, 1600, &|| false)
            .unwrap();
        let reference = openroom_media::preview::read_srgb(&intermediate).unwrap();
        let _viewer = state.library.subscribe(id, 1600);
        let early = Mutex::new(None);
        // Cancel at the first saved thumbnail, independent of encoder speed and thread scheduling.
        let result = state.library.generate_inner(
            &state,
            &catalog,
            StoredPair::require(&catalog, id).unwrap(),
            &|| {
                let catalog = Catalog::open(&state.db).unwrap();
                if !state.cancel.load(Ordering::SeqCst)
                    && state
                        .library
                        .lookup_stored(&catalog, id, 384)
                        .unwrap()
                        .is_some()
                {
                    *early.lock().unwrap() =
                        state.library.early_preview(&catalog, id, true, None).unwrap();
                    assert!(
                        state
                            .library
                            .lookup_stored(&catalog, id, 1600)
                            .unwrap()
                            .is_none()
                    );
                    state.cancel.store(true, Ordering::SeqCst);
                }
                state.cancel.load(Ordering::SeqCst)
            },
            false,
            true,
            PreviewPriority::Interactive(None),
        );
        assert!(result.is_err());
        let early = early
            .into_inner()
            .unwrap()
            .expect("lossless early preview before cancellation");
        let png = base64::engine::general_purpose::STANDARD
            .decode(
                early["inline_image"]
                    .as_str()
                    .unwrap()
                    .strip_prefix("data:image/png;base64,")
                    .unwrap(),
            )
            .unwrap();
        assert_eq!(
            image::load_from_memory(&png).unwrap().into_rgb8(),
            reference
        );
        assert!(
            state
                .library
                .early_preview(&catalog, id, true, None)
                .unwrap()
                .is_none()
        );
        assert!(
            state
                .library
                .lookup_stored(&catalog, id, 384)
                .unwrap()
                .is_none()
        );
        assert!(state.library.usage.lock().unwrap().reservations.is_empty());
        state.cancel.store(false, Ordering::SeqCst);
        assert!(state.library.generate_explicit(&state, id).unwrap());
        let preview = state
            .library
            .lookup_stored(&catalog, id, 1600)
            .unwrap()
            .unwrap();
        std::fs::remove_file(preview.path).unwrap();
        let record = catalog.library_preview(id).unwrap().unwrap();
        let mut images: Images = serde_json::from_str(record.data.as_ref().unwrap()).unwrap();
        images.large_bytes = 0;
        catalog
            .save_library_preview(
                id,
                &record.stamp,
                Some(&serde_json::to_string(&images).unwrap()),
                None,
            )
            .unwrap();
        assert!(!state.library.retains_thumbnail_only(&catalog, &StoredPair::require(&catalog, id).unwrap()).unwrap());
        assert_eq!(
            prepare(&state, None, |_| {}).unwrap().generated,
            2,
            "resume imports interrupted after the thumbnail commit"
        );
    }

    #[test]
    fn leaving_develop_refreshes_a_disabled_mask_on_the_same_photo() {
        let (dir, state, root) = fixture();
        let mut catalog = Catalog::open(&state.db).unwrap();
        let id = catalog.preview_items(None, 0).unwrap()[0];
        state.library.set_avif_supported(false);
        state.library.updates.active.store(id, Ordering::SeqCst);
        let mut settings = openroom_develop::Settings {
            exposure: 0.1,
            ..Default::default()
        };
        let preview_pixels = |catalog: &Catalog| {
            let preview = state.library.lookup(catalog, id, 1600).unwrap().unwrap();
            image::open(preview.path).unwrap().into_rgb8()
        };
        catalog.save_develop_recipe(id, &settings.catalog_recipe().unwrap(), 0).unwrap();
        assert!(state.library.generate_explicit(&state, id).unwrap());
        let unmasked = preview_pixels(&catalog);
        settings.masks.push(serde_json::from_value(serde_json::json!({
            "name":"Mask", "enabled":true, "invert":false, "amount":1.,
            "adjustments":{"exposure":-2.},
            "shapes":[{"kind":"linear", "operation":"add", "start":[0.,0.],
                "end":[0.,0.5], "radius":0.1, "feather":0.5, "opacity":1.,
                "points":[], "color":[0.,0.,0.], "range":[0.,1.]}]
        })).unwrap());
        catalog.save_develop_recipe(id, &settings.catalog_recipe().unwrap(), 1).unwrap();
        assert!(state.library.generate_explicit(&state, id).unwrap());
        let masked = preview_pixels(&catalog);
        assert!(unmasked != masked);
        settings.masks[0].enabled = false;
        catalog.save_develop_recipe(id, &settings.catalog_recipe().unwrap(), 2).unwrap();
        assert!(!state.library.generate(&state, id, &|| false, false).unwrap());
        assert!(preview_pixels(&catalog) == masked, "autosaves retain the old library preview while editing");
        assert!(state.library.generate_explicit(&state, id).unwrap());
        assert!(preview_pixels(&catalog) == unmasked, "leaving Develop must show the disabled mask result");
        assert_eq!(catalog.library_preview(id).unwrap().unwrap().stamp, catalog.preview_stamp(id).unwrap());
        std::fs::rename(root, dir.path().join("offline")).unwrap();
        assert!(!state.library.generate_explicit(&state, id).unwrap(), "unchanged previews must work offline without another render");
    }

    fn set_preview_render_version(state: &AppState, catalog: &Catalog, id: i64, version: &str) {
        let record = catalog.library_preview(id).unwrap().unwrap();
        let mut images: Images = serde_json::from_str(record.data.as_ref().unwrap()).unwrap();
        for bound in [384, 1600] {
            let path = |version| state.library.path(images.disk_stamp(&record.stamp), &images.extension, bound, version);
            let target = path(version);
            std::fs::create_dir_all(target.parent().unwrap()).unwrap();
            std::fs::rename(path(&images.render_version), target).unwrap();
        }
        images.render_version = version.into();
        assert!(catalog.save_library_preview(id, &record.stamp, Some(&serde_json::to_string(&images).unwrap()), None).unwrap());
    }

    #[test]
    fn offline_edited_avif_keeps_its_renderer_until_the_source_returns() {
        let (dir, state, root) = fixture();
        let mut catalog = Catalog::open(&state.db).unwrap();
        let id = catalog.preview_items(None, 0).unwrap()[0];
        catalog.save_develop_recipe(id, r#"{"version":1,"exposure":1}"#, 0).unwrap();
        catalog.release_preview_updates(0).unwrap();
        assert!(state.library.generate_explicit(&state, id).unwrap());
        let offline = dir.path().join("offline");
        for version in ["develop-fast-v1", "develop-rtengine-5.13-19241791-v14", ""] {
            set_preview_render_version(&state, &catalog, id, version);
            let avif = state.library.lookup(&catalog, id, 1600).unwrap().unwrap();
            assert!(avif.path.ends_with(".avif"));
            let renders = state.library.counts.lock().unwrap()[&id].renders;
            std::fs::rename(&root, &offline).unwrap();
            if version.is_empty() {
                state.library.invalidate(&catalog, id, 384).unwrap();
            } else {
                state.library.set_avif_supported(false);
            }
            let queued = StoredPair::require(&catalog, id).unwrap();
            assert!(state.library.generate_visible(&state, &catalog, id, false, None).unwrap(), "{version}");
            assert!(!state.library.generate_inner(
                &state, &catalog, queued, &|| false, true, true, PreviewPriority::Interactive(None),
            ).unwrap(), "a queued viewer should reuse the converted pair");
            for bound in [384, 1600] {
                let preview = state.library.lookup(&catalog, id, bound).unwrap().unwrap();
                assert!(preview.path.ends_with(".jpg"));
                assert!(image::open(preview.path).is_ok());
            }
            assert_eq!(state.library.counts.lock().unwrap()[&id].renders, renders);
            let pair = StoredPair::require(&catalog, id).unwrap();
            assert_eq!(pair.images.unwrap().render_version, version);
            assert_eq!(pair.photo.record.unwrap().stamp, pair.photo.stamp);
            std::fs::rename(&offline, &root).unwrap();
            state.library.set_avif_supported(true);
            assert!(state.library.lookup_recipe(&catalog, id, 1600, Some(1), false).unwrap().is_none());
            assert!(state.library.refresh_viewed(&state, id, &|| false).unwrap());
            assert!(state.library.lookup_recipe(&catalog, id, 1600, Some(1), false).unwrap().is_some());
            assert_eq!(state.library.counts.lock().unwrap()[&id].renders, renders + 1);
        }
    }

    #[test]
    fn offline_edited_avif_rechecks_the_source_and_edit_after_queueing() {
        let (dir, state, root) = fixture();
        let mut catalog = Catalog::open(&state.db).unwrap();
        let ids = catalog.preview_items(None, 0).unwrap();
        for &id in &ids {
            catalog.save_develop_recipe(id, r#"{"version":1,"exposure":1}"#, 0).unwrap();
            assert!(state.library.generate_explicit(&state, id).unwrap());
            set_preview_render_version(&state, &catalog, id, "develop-fast-v1");
        }
        catalog.release_preview_updates(0).unwrap();
        let queued: Vec<_> = ids.iter().map(|&id| StoredPair::require(&catalog, id).unwrap()).collect();
        catalog.save_develop_recipe(ids[0], r#"{"version":1,"exposure":2}"#, 1).unwrap();
        catalog.release_preview_updates(0).unwrap();
        image::RgbImage::new(90, 60).save(catalog.source_path(ids[1]).unwrap()).unwrap();
        assert!(catalog.refresh_preview_source(ids[1]).unwrap());
        std::fs::rename(root, dir.path().join("offline")).unwrap();
        state.library.set_avif_supported(false);
        for pair in queued {
            let id = pair.photo.id;
            let stamp = pair.photo.stamp.clone();
            assert_ne!(stamp, catalog.preview_stamp(id).unwrap());
            assert!(!state.library.generate_visible(&state, &catalog, id, true, None).unwrap());
            let result = state.library.generate_inner(
                &state, &catalog, pair, &|| false, true, true, PreviewPriority::Background,
            );
            assert!(!matches!(result, Ok(true)));
            assert_eq!(catalog.library_preview(id).unwrap().unwrap().stamp, stamp);
            assert_eq!(state.library.counts.lock().unwrap()[&id].encodes, 2);
        }
    }

    #[test]
    fn unedited_rasters_refresh_only_when_viewed_with_the_original_online() {
        let (dir, state, root) = fixture();
        let mut catalog = Catalog::open(&state.db).unwrap();
        for name in ["short.tif", "long.TIFF"] {
            image::RgbImage::new(90, 60).save(root.join(name)).unwrap();
        }
        catalog.scan(&state.cancel, |_| {}).unwrap();
        state.library.set_avif_supported(false);
        assert_eq!(prepare_pending(&state, |_| {}).unwrap().generated, 4);
        let ids = catalog.preview_items(None, 0).unwrap();
        for &id in &ids {
            set_preview_render_version(&state, &catalog, id, "develop-fast-v1");
        }
        assert_eq!(prepare_pending(&state, |_| {}).unwrap().total, 0);
        let offline = dir.path().join("offline");
        std::fs::rename(&root, &offline).unwrap();
        for &id in &ids {
            assert!(!state.library.generate_explicit(&state, id).unwrap());
            assert!(state.library.lookup(&catalog, id, 1600).unwrap().is_some());
            state.library.invalidate(&catalog, id, 384).unwrap();
            assert!(state.library.generate_explicit(&state, id).unwrap());
            assert!(state.library.lookup(&catalog, id, 384).unwrap().is_some());
        }
        std::fs::rename(&offline, &root).unwrap();
        for id in ids {
            let name = catalog.detail(id).unwrap().item.name;
            assert!(state.library.refresh_viewed(&state, id, &|| false).unwrap(), "{name}");
            assert!(!state.library.refresh_viewed(&state, id, &|| false).unwrap());
        }
    }

    #[test]
    #[cfg(any(unix, windows))]
    fn working_cache_detects_in_place_rewrite_with_restored_timestamp() -> Result<()> {
        let (_dir, state, _root) = fixture();
        let catalog = Catalog::open(&state.db)?;
        let id = catalog.preview_items(None, 0)?[0];
        let request = state.original(&catalog, id)?;
        let source = &request.source;
        let before = source.metadata()?;
        std::fs::write(source, vec![0; before.len() as usize])?;
        std::fs::File::options().write(true).open(source)?.set_modified(before.modified()?)?;
        assert_ne!(state.original(&catalog, id)?.image, request.image);
        Ok(())
    }

    #[test]
    fn old_development_preview_is_retained_offline_and_refreshed_when_source_returns() {
        let (dir, state, root) = fixture();
        let mut catalog = Catalog::open(&state.db).unwrap();
        let id = catalog.preview_items(None, 0).unwrap()[0];
        let source = catalog.source_path(id).unwrap();
        let settings = openroom_develop::Settings {
            exposure: 1.,
            ..Default::default()
        };
        catalog
            .save_develop_recipe(id, &settings.catalog_recipe().unwrap(), 0)
            .unwrap();
        catalog.release_preview_updates(id + 1).unwrap();
        let request = crate::prepare_render(&catalog, &state.cache, &state.renderer, id, 4096)
        .unwrap();
        let base = openroom_develop::prepare(&source, 1600).unwrap();
        let base_path = request.image.with_extension(format!(
            "{}-1600.tif",
            openroom_develop::RENDER_VERSION
        ));
        openroom_develop::write_base(&base_path, &base).unwrap();
        std::fs::write(
            base_path.with_extension("json"),
            serde_json::to_vec(&base.info).unwrap(),
        )
        .unwrap();
        state
            .library
            .generate(&state, id, &|| false, false)
            .unwrap();
        set_preview_render_version(&state, &catalog, id, "");
        let preview = state.library.lookup(&catalog, id, 1600).unwrap().unwrap();
        let bytes = std::fs::read(&preview.path).unwrap();
        assert!(!catalog.pending_library_preview_items(None, VERSION, openroom_develop::RENDER_VERSION).unwrap().contains(&id));
        assert!(state.library.lookup_recipe(&catalog, id, 1600, Some(1), false).unwrap().is_none());
        let navigation = |revision| state.library.lookup_recipe(&catalog, id, 1600, Some(revision), true);
        assert_eq!(navigation(1).unwrap().unwrap().path, preview.path);
        assert!(navigation(0).unwrap().is_none());
        let offline = dir.path().join("offline");
        std::fs::rename(&root, &offline).unwrap();
        assert!(!matches!(navigation(1), Ok(Some(_))));
        assert!(
            !state
                .library
                .generate(&state, id, &|| false, false)
                .unwrap()
        );
        assert_eq!(bytes, std::fs::read(&preview.path).unwrap());
        std::fs::rename(&offline, &root).unwrap();
        let calls = AtomicUsize::new(0);
        assert!(
            state
                .library
                .generate(
                    &state,
                    id,
                    &|| calls.fetch_add(1, Ordering::SeqCst) > 0,
                    false
                )
                .is_err()
        );
        assert!(state.library.lookup(&catalog, id, 1600).unwrap().is_some());
        assert_eq!(bytes, std::fs::read(&preview.path).unwrap());
        assert!(state.library.refresh_viewed(&state, id, &|| false).unwrap());
        assert!(!state.library.refresh_viewed(&state, id, &|| false).unwrap());
        assert!(!Path::new(&preview.path).exists());
        assert!(!StoredPair::require(&catalog, id).unwrap().outdated_development());
        assert_eq!(catalog.develop_recipe(id).unwrap().1, 1);
    }

    #[test]
    fn rapid_development_keeps_only_two_outputs_and_their_metadata() {
        let (_dir, state, _) = fixture();
        for index in 0..80 {
            state.library.with_work_space(&state, || {
                let path = state.cache.join(format!("develop-{index:03}.png"));
                let file = std::fs::File::create(&path)?;
                file.set_len(20_000_000)?;
                file.set_modified(SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(index))?;
                std::fs::write(path.with_extension("json"), b"metadata")?;
                Ok(())
            }).unwrap();
            let outputs = working_files(&state.cache).unwrap().into_iter()
                .filter(|path| path.extension().is_some_and(|ext| ext == "png")).count();
            assert_eq!(outputs, (index + 1).min(2) as usize);
            assert!(state.cache.join(format!("develop-{index:03}.png")).exists());
            if index > 0 {
                assert!(state.cache.join(format!("develop-{:03}.png", index - 1)).exists());
            }
        }
        assert!(!state.cache.join("develop-000.png").exists());
        assert!(!state.cache.join("develop-000.json").exists());
        assert!(state.cache.join("develop-079.json").exists());
    }

    #[test]
    fn large_development_outputs_ignore_stored_preview_budget() {
        let (_dir, state, _) = fixture();
        // A full stored-preview budget must not prevent editing an already imported photo.
        {
            let mut usage = state.library.usage.lock().unwrap();
            usage.inventory(&state.library.directory).unwrap();
            usage.bytes = IMAGE_LIMIT;
        }
        let base = state.cache.join("photo.develop-v6-0.tif");
        let output = state.cache.join("develop-new.png");
        state.library.with_work_space(&state, || {
            std::fs::File::create(&base)?.set_len(1_100_000_000)?;
            std::fs::File::create(&output)?.set_len(200_000_000)?;
            Ok(())
        }).unwrap();
        assert!(working_bytes(&state.cache).unwrap() > 1_000_000_000);
        assert!(base.exists() && output.exists());
        let mut usage = state.library.usage.lock().unwrap();
        assert!(state.library.reserve(&state, &mut usage, 1, None, false).is_err(),
            "stored previews must still respect their own budget");
    }

    #[test]
    fn private_develop_job_can_overlap_import_without_exposing_its_files() {
        let (_directory, state, _) = fixture();
        let (started, ready) = std::sync::mpsc::channel();
        let (release, finish) = std::sync::mpsc::channel();
        let (done, result) = std::sync::mpsc::channel();
        std::thread::scope(|scope| {
            let store = &state.library;
            let cache = &state.cache;
            scope.spawn(move || {
                store
                    .with_private_workspace(|| {
                        let job = tempfile::tempdir_in(cache)?;
                        let data = job.path().join("preview.png");
                        std::fs::write(&data, b"private")?;
                        started.send(())?;
                        finish.recv()?;
                        assert_eq!(std::fs::read(data)?, b"private");
                        Ok(())
                    })
                    .unwrap()
            });
            ready.recv().unwrap();
            assert!(
                store.workspace.try_write().is_err(),
                "backup must wait for live jobs"
            );
            let state = &state;
            scope.spawn(move || {
                done.send(store.generate(state, 1, &|| false, true))
                    .unwrap()
            });
            let generated = result.recv_timeout(std::time::Duration::from_secs(15));
            let backup = state.db.with_file_name("snapshot.openroom");
            let destination = backup.clone();
            let (saved, snapshot) = std::sync::mpsc::channel();
            scope.spawn(move || saved.send(store.backup(&state.db, &destination)).unwrap());
            let blocked = snapshot.recv_timeout(std::time::Duration::from_millis(50)).is_err();
            release.send(()).unwrap();
            assert!(generated.unwrap().unwrap());
            assert!(blocked, "backup must wait for the private render");
            snapshot.recv_timeout(std::time::Duration::from_secs(15)).unwrap().unwrap();
            let original = Catalog::open(&state.db).unwrap().library_preview(1).unwrap().unwrap();
            let copy = Catalog::open(&backup).unwrap().library_preview(1).unwrap().unwrap();
            assert_eq!(copy.data, original.data);
            assert!(!directory(&backup).join("working").exists());
        });
    }

    #[test]
    fn failed_work_removes_partial_outputs_but_preserves_owned_prefetch_files() {
        let (_dir, state, _) = fixture();
        let existing = state.cache.join("damaged.develop-v6-0.tif");
        std::fs::write(&existing, b"old").unwrap();
        std::fs::OpenOptions::new().write(true).open(&existing).unwrap().set_modified(SystemTime::UNIX_EPOCH).unwrap();
        let owned = tempfile::Builder::new().prefix("develop-prefetch-").tempdir_in(&state.cache).unwrap();
        let prefetched = owned.path().join("base.tif");
        std::fs::write(&prefetched, b"prefetch").unwrap();
        let created = state.cache.join("develop-new.png");
        let result = state.library.with_work_space::<()>(&state, || {
            std::fs::write(&existing, b"bad")?; // Same length still counts as a changed file.
            std::fs::write(&created, b"cancelled")?;
            anyhow::bail!("cancelled")
        });
        assert!(result.is_err());
        assert!(!existing.exists() && !created.exists());
        assert_eq!(std::fs::read(prefetched).unwrap(), b"prefetch");
    }

    #[test]
    fn viewing_a_stored_develop_preview_refreshes_its_eviction_age() {
        let (_dir, state, _) = fixture();
        let catalog = Catalog::open(&state.db).unwrap();
        let id = catalog.preview_items(None, 0).unwrap()[0];
        assert!(state.library.generate(&state, id, &|| false, false).unwrap());
        let preview = state.library.lookup_stored(&catalog, id, 1600).unwrap().unwrap();
        let file = std::fs::File::options().write(true).open(&preview.path).unwrap();
        file.set_modified(SystemTime::now() - std::time::Duration::from_secs(120)).unwrap();
        drop(file);
        let modified = || std::fs::metadata(&preview.path).unwrap().modified().unwrap();
        let old = modified();
        assert!(state.library.lookup_stored(&catalog, id, 1600).unwrap().is_some());
        assert_eq!(modified(), old);
        assert!(state.library.lookup_recipe(&catalog, id, 1600, Some(0), false).unwrap().is_some());
        assert!(modified() > old);
    }

    #[test]
    fn publishing_an_older_staged_frame_keeps_its_image_and_metadata() {
        let (_dir, state, _) = fixture();
        for ext in ["png", "tif"] {
            for name in ["recent-a", "recent-b"] {
                std::fs::write(state.cache.join(format!("{name}.{ext}")), b"recent").unwrap();
            }
        }
        let image = state.cache.join("develop-current.png");
        let base = state.cache.join("base-current.tif");
        let staged_at = SystemTime::now() - std::time::Duration::from_secs(60);
        state.library.publish_work(&state, Some([&image, &base]), || {
            for path in [&image, &base] {
                let file = std::fs::File::create(path)?;
                file.set_modified(staged_at)?;
                std::fs::write(path.with_extension("json"), b"current")?;
            }
            Ok(())
        }).unwrap();
        let paths = working_files(&state.cache).unwrap();
        for path in [&image, &base] {
            assert!(path.is_file() && path.with_extension("json").is_file());
            assert_eq!(paths.iter().filter(|p| p.extension() == path.extension()).count(), 2);
        }

        let next = state.cache.join("develop-next.png");
        state.library.publish_work(&state, Some([&next, &base]), || {
            std::fs::write(&next, b"next")?;
            std::fs::write(next.with_extension("json"), b"next metadata")?;
            Ok(())
        }).unwrap();
        assert!(image.is_file() && image.with_extension("json").is_file(),
            "the previous frame must remain available while the new one loads");
        assert!(next.is_file() && base.is_file());

        // Return to the older cached frame, then start a different edit.
        state.library.read_displayed_work([&image, &base], || std::fs::read(&image).ok()).unwrap();
        let third = state.cache.join("develop-third.png");
        state.library.publish_work(&state, Some([&third, &base]), || {
            std::fs::write(&third, b"third")?;
            Ok(())
        }).unwrap();
        assert!(image.is_file() && third.is_file() && !next.exists());
        assert!(image.with_extension("json").is_file() && !next.with_extension("json").exists());
    }

    #[test]
    fn cleanup_keeps_two_recent_decoded_bases_and_removes_orphan_metadata() {
        let (_dir, state, _) = fixture();
        for index in 0..4 {
            let base = state.cache.join(format!("photo-{index}.develop-v6-0.tif"));
            let file = std::fs::File::create(&base).unwrap();
            file.set_len(800_000_000).unwrap();
            file.set_modified(SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(index)).unwrap();
            std::fs::write(base.with_extension("json"), b"base metadata").unwrap();
        }
        let displayed = state.cache.join("develop-current.png");
        std::fs::write(&displayed, b"current image").unwrap();
        let protected = state.cache.join("renderer-test");
        std::fs::write(&protected, b"renderer").unwrap();
        state.library.with_work_space(&state, || Ok(())).unwrap();
        assert!(!state.cache.join("photo-0.develop-v6-0.tif").exists());
        assert!(!state.cache.join("photo-0.develop-v6-0.json").exists());
        assert!(state.cache.join("photo-3.develop-v6-0.tif").exists());
        assert!(state.cache.join("photo-2.develop-v6-0.tif").exists());
        assert_eq!(std::fs::read(displayed).unwrap(), b"current image");
        assert_eq!(std::fs::read(protected).unwrap(), b"renderer");
    }

    #[test]
    fn library_generation_with_another_reservation_ignores_working_bytes() {
        let (_dir, state, _) = fixture();
        let catalog = Catalog::open(&state.db).unwrap();
        let id = catalog.preview_items(None, 0).unwrap()[0];
        let source = catalog.source_path(id).unwrap();
        let original = std::fs::read(&source).unwrap();
        let owned = tempfile::Builder::new().prefix("import-").tempdir_in(&state.cache).unwrap();
        let active = owned.path().join("source.tif");
        // Include enough working bytes to exceed even TOTAL_LIMIT, without filling the disk.
        std::fs::File::create(&active).unwrap().set_len(TOTAL_LIMIT + 1).unwrap();
        state.library.usage.lock().unwrap().reservations.insert(id + 1, None);
        assert!(state.library.generate(&state, id, &|| false, false).unwrap());
        assert_eq!(state.library.usage.lock().unwrap().reservations.len(), 1);
        assert!(active.exists(), "another decoder's inputs must remain untouched");
        assert!(state.library.lookup(&catalog, id, 1600).unwrap().is_some());
        assert!(state.library.lookup(&catalog, id, 384).unwrap().is_some());
        assert_eq!(std::fs::read(source).unwrap(), original);
        assert_eq!(catalog.develop_recipe(id).unwrap().1, 0);
    }

    #[test]
    fn legacy_square_thumbnails_are_repaired_offline_without_reencoding_large_previews() {
        let (dir, state, root) = fixture();
        let catalog = Catalog::open(&state.db).unwrap();
        prepare(&state, None, |_| {}).unwrap();
        let ids = catalog.preview_items(None, 0).unwrap();
        let mut large_images = Vec::new();
        for id in &ids {
            let large = state.library.lookup(&catalog, *id, 1600).unwrap().unwrap();
            large_images.push((large.path.clone(), std::fs::read(&large.path).unwrap()));
            let record = catalog.library_preview(*id).unwrap().unwrap();
            let mut images: Images = serde_json::from_str(record.data.as_ref().unwrap()).unwrap();
            let square = image::RgbImage::from_pixel(384, 384, image::Rgb([20, 40, 60]));
            let bytes =
                openroom_media::preview::encode(&square, true, images.extension == "avif")
                    .unwrap();
            std::fs::write(
                state.library.path(
                    images.disk_stamp(&record.stamp),
                    &images.extension,
                    384,
                    &images.render_version,
                ),
                &bytes,
            )
            .unwrap();
            images.thumbnail = [384, 384];
            images.thumbnail_bytes = bytes.len() as u64;
            catalog
                .save_library_preview(
                    *id,
                    &record.stamp,
                    Some(&serde_json::to_string(&images).unwrap()),
                    None,
                )
                .unwrap();
            assert!(state.library.lookup(&catalog, *id, 384).unwrap().is_none());
        }
        std::fs::rename(&root, dir.path().join("offline-originals")).unwrap();
        let cancelled = AtomicUsize::new(0);
        assert!(
            state
                .library
                .generate(
                    &state,
                    ids[0],
                    &|| cancelled.fetch_add(1, Ordering::SeqCst) > 0,
                    false
                )
                .is_err()
        );
        assert!(
            state
                .library
                .lookup(&catalog, ids[0], 1600)
                .unwrap()
                .is_some(),
            "interrupted repair must retain the existing large preview"
        );
        let repaired = prepare(&state, None, |_| {}).unwrap();
        assert_eq!(
            (repaired.ready, repaired.generated, repaired.failed),
            (2, 2, 0)
        );
        for (id, (path, bytes)) in ids.iter().zip(large_images) {
            assert_eq!(
                std::fs::read(path).unwrap(),
                bytes,
                "large preview must not be reencoded"
            );
            let small = state.library.lookup(&catalog, *id, 384).unwrap().unwrap();
            assert!(matches!(
                (small.render_width, small.render_height),
                (384, 256) | (256, 384)
            ));
        }
    }

    #[test]
    fn square_and_four_three_photos_keep_their_aspect_ratios() {
        let (_dir, state, root) = fixture();
        let cases = [
            ("square.png", 600, 600, (384, 384)),
            ("four-three.png", 800, 600, (384, 288)),
            ("three-four.png", 600, 800, (288, 384)),
        ];
        for (name, width, height, _) in cases {
            image::RgbImage::from_pixel(width, height, image::Rgb([30, 50, 70]))
                .save(root.join(name))
                .unwrap();
        }
        let mut catalog = Catalog::open(&state.db).unwrap();
        catalog.scan(&AtomicBool::new(false), |_| {}).unwrap();
        prepare(&state, None, |_| {}).unwrap();
        let photos = catalog
            .page(&crate::Query::default(), 10, None)
            .unwrap()
            .items;
        for (name, _, _, expected) in cases {
            let id = photos.iter().find(|item| item.name == name).unwrap().id;
            let small = state.library.lookup(&catalog, id, 384).unwrap().unwrap();
            assert_eq!(
                (small.render_width, small.render_height),
                expected,
                "{name}"
            );
            assert!(
                !state
                    .library
                    .generate(&state, id, &|| false, false)
                    .unwrap(),
                "valid thumbnails must not regenerate"
            );
        }
    }

    #[test]
    fn import_generates_both_sizes_without_selection_and_reopens_offline() {
        let (dir, state, root) = fixture();
        let catalog = Catalog::open(&state.db).unwrap();
        let first = prepare(&state, None, |_| {}).unwrap();
        assert_eq!(
            (first.total, first.ready, first.generated, first.failed),
            (2, 2, 2, 0)
        );
        let ids = catalog.preview_items(None, 0).unwrap();
        let mut before = Vec::new();
        for id in &ids {
            for bound in [384, 1600] {
                let preview = state.library.lookup(&catalog, *id, bound).unwrap().unwrap();
                assert!(preview.path.ends_with(".avif"));
                assert_eq!(
                    preview.render_width.max(preview.render_height),
                    bound as usize
                );
                if bound == 384 {
                    assert!(matches!(
                        (preview.render_width, preview.render_height),
                        (384, 256) | (256, 384)
                    ));
                    let decoded = dir.path().join(format!("decoded-{id}.png"));
                    let info =
                        openroom_media::render(Path::new(&preview.path), &decoded, 384)
                            .unwrap();
                    assert_eq!(
                        (info.width, info.height),
                        (preview.render_width, preview.render_height)
                    );
                }
                before.push(std::fs::read(preview.path).unwrap());
            }
        }
        let cached_files: Vec<_> = ids.iter().flat_map(|id| [384, 1600].map(|bound| {
            let path = state.library.lookup(&catalog, *id, bound).unwrap().unwrap().path;
            let modified = std::fs::metadata(&path).unwrap().modified().unwrap();
            (path, modified)
        })).collect();
        let last_progress = std::cell::Cell::new((0, 0));
        let second = prepare(&state, None, |report| {
            last_progress.set((report.ready, report.generated));
        }).unwrap();
        assert_eq!((second.ready, second.generated), (2, 0));
        assert_eq!(last_progress.get(), (2, 0), "completion must always reach the UI");
        for (path, modified) in cached_files {
            assert_eq!(std::fs::metadata(path).unwrap().modified().unwrap(), modified,
                "background cache checks must not mark every photo as recently viewed");
        }
        std::fs::rename(&root, dir.path().join("offline-originals")).unwrap();
        let reopened = Store::new(&state.db).unwrap();
        let mut index = 0;
        for id in ids {
            for bound in [384, 1600] {
                let preview = reopened.lookup(&catalog, id, bound).unwrap().unwrap();
                assert_eq!(before[index], std::fs::read(preview.path).unwrap());
                index += 1;
            }
        }
        let backup = dir.path().join("backup.openroom");
        catalog.backup(&backup).unwrap();
        copy(&state.db, &backup).unwrap();
        let copied = Store::new(&backup).unwrap();
        assert!(
            copied
                .lookup(&Catalog::open(backup).unwrap(), 1, 1600)
                .unwrap()
                .is_some()
        );
    }

    #[test]
    fn catalog_inside_photo_root_does_not_import_its_generated_previews() {
        let (dir, state, _) = fixture();
        let mut catalog = Catalog::open(&state.db).unwrap();
        let old_root = catalog.roots().unwrap()[0].id;
        catalog.remove_catalog_items(
            &openroom_catalog::removal::Removal::Folder { root_id: old_root, path: String::new() },
            |_| Ok(()),
        ).unwrap();
        let root = catalog.add_root(dir.path()).unwrap();
        catalog.scan_root(root.id, &state.cancel, |_| {}).unwrap();
        let first = prepare_import(&state, Some(root.id), |_| {}).unwrap();
        assert_eq!((first.generated, first.failed), (2, 0));
        for _ in 0..2 {
            let scan = catalog.scan_root(root.id, &state.cancel, |_| {}).unwrap();
            assert!(scan.errors.is_empty());
            assert_eq!((scan.indexed, scan.unchanged), (0, 2));
            let next = prepare_import(&state, Some(root.id), |_| {}).unwrap();
            assert_eq!((next.generated, next.failed), (0, 0));
        }
    }

    #[test]
    fn repeated_import_preserves_catalog_and_cache_then_only_adds_new_photos() {
        let (dir, state, root) = fixture();
        let mut catalog = Catalog::open(&state.db).unwrap();
        let root_id = catalog.roots().unwrap()[0].id;
        assert_eq!(
            prepare_import(&state, Some(root_id), |_| {})
                .unwrap()
                .generated,
            2
        );
        let ids = catalog.preview_items(None, 0).unwrap();
        catalog
            .save_develop_recipe(ids[0], r#"{"version":1,"exposure":0.5}"#, 0)
            .unwrap();
        state.library.generate_explicit(&state, ids[0]).unwrap();
        catalog
            .annotate(
                &[ids[0]],
                &openroom_catalog::Annotation {
                    tags: vec!["keep".into()],
                    rating: 5,
                    memo: "keep this edit".into(),
                },
            )
            .unwrap();
        // A completed older render must not be rebuilt just because its folder is re-imported.
        set_preview_render_version(&state, &catalog, ids[0], "previous-render");
        let snapshot = || {
            let mut paths = Vec::new();
            files(&state.library.directory, &mut paths).unwrap();
            paths.sort();
            paths
                .into_iter()
                .map(|path| {
                    let modified = std::fs::metadata(&path).unwrap().modified().unwrap();
                    let bytes = std::fs::read(&path).unwrap();
                    (path, modified, bytes)
                })
                .collect::<Vec<_>>()
        };
        let cached = snapshot();
        let before = dir.path().join("before.openroom");
        catalog.backup(&before).unwrap();
        let database_size = database_bytes(&state.db).unwrap();
        for _ in 0..3 {
            assert_eq!(catalog.add_root(&root).unwrap().id, root_id);
            let scan = catalog.scan_root(root_id, &state.cancel, |_| {}).unwrap();
            assert_eq!((scan.indexed, scan.unchanged), (0, 2));
            let previews = prepare_import(&state, Some(root_id), |_| {}).unwrap();
            assert_eq!(
                (previews.generated, previews.failed, previews.last_ready_id),
                (0, 0, None)
            );
            assert_eq!(
                snapshot(),
                cached,
                "re-import must not write or duplicate cache files"
            );
            assert_eq!(database_bytes(&state.db).unwrap(), database_size);
        }
        let after = dir.path().join("after.openroom");
        catalog.backup(&after).unwrap();
        assert_eq!(
            std::fs::read(before).unwrap(),
            std::fs::read(after).unwrap(),
            "catalog rows, metadata and edit history must stay unchanged"
        );
        image::RgbImage::new(48, 32)
            .save(root.join("new.png"))
            .unwrap();
        let scan = catalog.scan_root(root_id, &state.cancel, |_| {}).unwrap();
        assert_eq!((scan.indexed, scan.unchanged), (1, 2));
        let previews = prepare_import(&state, Some(root_id), |_| {}).unwrap();
        assert_eq!((previews.generated, previews.failed), (1, 0));
        assert_eq!(catalog.preview_items(None, 0).unwrap().len(), 3);
        for (path, modified, bytes) in cached {
            assert_eq!(std::fs::read(&path).unwrap(), bytes);
            assert_eq!(
                std::fs::metadata(path).unwrap().modified().unwrap(),
                modified
            );
        }
        image::RgbImage::new(72, 48)
            .save(root.join("new.png"))
            .unwrap();
        let scan = catalog.scan_root(root_id, &state.cancel, |_| {}).unwrap();
        assert_eq!((scan.indexed, scan.unchanged), (1, 2));
        assert_eq!(
            prepare_import(&state, Some(root_id), |_| {})
                .unwrap()
                .generated,
            1
        );
        assert_eq!(catalog.preview_items(None, 0).unwrap().len(), 3);

        // Importing the parent changes catalog paths, not the originals or their cache.
        let cached = snapshot();
        let parent = catalog.add_root(dir.path()).unwrap();
        let scan = catalog.scan_root(parent.id, &state.cancel, |_| {}).unwrap();
        assert_eq!((scan.indexed, scan.unchanged, scan.missing), (0, 3, 0));
        let previews = prepare_import(&state, Some(parent.id), |_| {}).unwrap();
        assert_eq!((previews.generated, previews.failed), (0, 0));
        assert_eq!(snapshot(), cached);
    }

    #[test]
    fn import_records_failures_resumes_and_repairs_truncated_previews() {
        let (_dir, state, root) = fixture();
        std::fs::write(root.join("broken.jpg"), b"invalid photo").unwrap();
        let mut catalog = Catalog::open(&state.db).unwrap();
        catalog.scan(&state.cancel, |_| {}).unwrap();
        state.cancel.store(true, Ordering::SeqCst);
        let cancelled = prepare_import(&state, None, |_| {}).unwrap();
        assert!(cancelled.cancelled && cancelled.ready == 0);
        state.cancel.store(false, Ordering::SeqCst);
        let report = prepare_import(&state, None, |_| {}).unwrap();
        assert_eq!((report.ready, report.failed), (2, 1));
        assert!(report.error.as_deref().unwrap().contains("broken.jpg"));
        let ids = catalog.preview_items(None, 0).unwrap();
        assert!(ids.iter().any(|id| {
            catalog
                .library_preview(*id)
                .unwrap()
                .is_some_and(|r| r.error.is_some())
        }));
        let id = ids
            .into_iter()
            .find(|id| state.library.lookup(&catalog, *id, 1600).unwrap().is_some())
            .unwrap();
        let preview = state.library.lookup(&catalog, id, 1600).unwrap().unwrap();
        std::fs::write(&preview.path, b"truncated").unwrap();
        assert!(state.library.lookup(&catalog, id, 1600).unwrap().is_none());
        assert!(state.library.generate(&state, id, &|| false, true).unwrap());
        assert!(std::fs::metadata(preview.path).unwrap().len() > 9);
    }

    #[test]
    fn quota_counts_sidecars_and_uses_logical_preview_lengths() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("catalog.db");
        std::fs::write(&db, b"db").unwrap();
        let mut usage = Usage::default();
        assert_eq!(usage.record(&db).unwrap(), 2);
        assert_eq!(database_bytes(&db).unwrap(), usage.bytes);
        for suffix in ["wal", "shm"] {
            let sidecar = db.with_file_name(format!("catalog.db-{suffix}"));
            std::fs::write(&sidecar, b"test").unwrap();
            assert_eq!(usage.record(&sidecar).unwrap(), 4);
            assert_eq!(database_bytes(&db).unwrap(), usage.bytes);
        }
        #[cfg(unix)]
        {
            let wal = db.with_file_name("catalog.db-wal");
            std::fs::remove_file(&wal).unwrap();
            std::os::unix::fs::symlink(dir.path().join("missing"), wal).unwrap();
            assert!(database_bytes(&db).is_err());
        }
    }

    #[test]
    fn storage_budget_pauses_bulk_import_and_only_evicts_large_previews() {
        let (_dir, mut state, _) = fixture();
        let large = state.library.directory.join("large/old.avif");
        let small = state.library.directory.join("thumbnails/keep.avif");
        std::fs::create_dir_all(large.parent().unwrap()).unwrap();
        std::fs::create_dir_all(small.parent().unwrap()).unwrap();
        let file = std::fs::File::create(&large).unwrap();
        file.set_len(IMAGE_LIMIT).unwrap(); // Sparse file exercises the quota without allocating gigabytes.
        file.set_modified(SystemTime::now() - std::time::Duration::from_secs(120))
            .unwrap();
        std::fs::write(&small, b"keep thumbnail").unwrap();
        state.library = Arc::new(Store::new(&state.db).unwrap());
        assert!(!state.library.usage.lock().unwrap().inventoried);
        let report = prepare(&state, None, |_| {}).unwrap();
        assert!(state.library.usage.lock().unwrap().inventoried);
        assert!(report.paused && report.generated == 0);
        assert!(large.exists() && small.exists());
        let id = Catalog::open(&state.db)
            .unwrap()
            .preview_items(None, 0)
            .unwrap()[0];
        *state.library.protected.lock().unwrap() = Some(large.clone());
        assert!(
            state.library.generate(&state, id, &|| false, true).is_err(),
            "the currently displayed preview must not be evicted"
        );
        assert!(large.exists());
        *state.library.protected.lock().unwrap() = None;
        assert!(state.library.generate(&state, id, &|| false, true).unwrap());
        assert!(!large.exists() && small.exists());
        assert!(state.db.exists());
    }

    #[test]
    fn storage_pressure_recovers_unreferenced_thumbnail_without_evicting_a_photo() {
        let (_dir, mut state, _) = fixture();
        let catalog = Catalog::open(&state.db).unwrap();
        let ids = catalog.preview_items(None, 0).unwrap();
        state.library.generate_explicit(&state, ids[0]).unwrap();
        let kept = [384, 1600].map(|bound| state.library.lookup(&catalog, ids[0], bound).unwrap().unwrap().path);
        let orphan = state.library.path("interrupted publication", "jpg", 384, "obsolete");
        std::fs::create_dir_all(orphan.parent().unwrap()).unwrap();
        let file = std::fs::File::create(&orphan).unwrap();
        file.set_len(IMAGE_LIMIT).unwrap();
        file.set_modified(SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(120)).unwrap();
        drop(file);
        state.library = Arc::new(Store::new(&state.db).unwrap());
        let other_publisher = std::fs::File::open(state.library.directory.join(".publication.lock")).unwrap();
        other_publisher.lock_shared().unwrap();
        assert!(state.library.generate(&state, ids[1], &|| false, false).is_err());
        assert!(orphan.exists());
        drop(other_publisher);
        assert!(state.library.generate(&state, ids[1], &|| false, false).unwrap());
        assert!(!orphan.exists());
        assert!(kept.iter().all(|path| Path::new(path).is_file()));
        assert!(state.library.usage.lock().unwrap().bytes < IMAGE_LIMIT);
    }

    #[test]
    fn offline_thumbnail_repair_does_not_evict_its_only_source() {
        let (dir, state, root) = fixture();
        let catalog = Catalog::open(&state.db).unwrap();
        let id = catalog.preview_items(None, 0).unwrap()[0];
        state.library.set_avif_supported(false);
        state.library.generate_explicit(&state, id).unwrap();
        let large = state.library.lookup_stored(&catalog, id, 1600).unwrap().unwrap();
        let original = std::fs::read(&large.path).unwrap();
        state.library.invalidate(&catalog, id, 384).unwrap();
        std::fs::rename(root, dir.path().join("offline")).unwrap();
        let old = SystemTime::now() - std::time::Duration::from_secs(120);
        std::fs::File::options().write(true).open(&large.path).unwrap().set_modified(old).unwrap();
        let pinned = state.library.directory.join("large/repairing.jpg");
        let other = state.library.directory.join("large/other.jpg");
        {
            let mut usage = state.library.usage.lock().unwrap();
            for (path, age) in [(&pinned, 1), (&other, 2)] {
                let file = std::fs::File::create(path).unwrap();
                file.set_len(8).unwrap();
                file.set_modified(old + std::time::Duration::from_secs(age)).unwrap();
                usage.record(path).unwrap();
            }
            usage.reservations.insert(id + 1, Some(pinned.clone()));
            usage.bytes = IMAGE_LIMIT - 2 * IMPORT_RESERVE + 1;
        }
        let result = state.library.generate_explicit(&state, id);
        assert!(Path::new(&large.path).is_file(), "evicted repair source: {result:?}");
        assert!(result.unwrap());
        assert_eq!(std::fs::read(&large.path).unwrap(), original);
        assert!(pinned.exists());
        assert!(!other.exists());
        assert!(state.library.lookup_stored(&catalog, id, 384).unwrap().is_some());
    }

    #[test]
    fn cancelled_large_repair_keeps_published_thumbnail_and_its_quota() {
        let (_dir, state, _) = fixture();
        let catalog = Catalog::open(&state.db).unwrap();
        let id = catalog.preview_items(None, 0).unwrap()[0];
        state.library.set_avif_supported(false);
        state.library.generate_explicit(&state, id).unwrap();
        let thumb = state.library.lookup(&catalog, id, 384).unwrap().unwrap().path;
        let bytes = std::fs::read(&thumb).unwrap();
        state.library.invalidate(&catalog, id, 1600).unwrap();
        let usage = state.library.usage.lock().unwrap().bytes;
        let before = state.library.counts.lock().unwrap()[&id].encodes;
        let cancel = || state.library.counts.lock().unwrap()[&id].encodes > before;
        assert!(state.library.generate(&state, id, &cancel, true).is_err());
        assert_eq!(std::fs::read(&thumb).unwrap(), bytes);
        assert_eq!(state.library.usage.lock().unwrap().bytes, usage);
        assert!(catalog.library_preview(id).unwrap().unwrap().error.is_none());
        assert!(state.library.generate_explicit(&state, id).unwrap());
    }

    #[test]
    fn cleanup_failure_after_commit_preserves_the_new_pair() {
        let (_dir, state, _) = fixture();
        let mut catalog = Catalog::open(&state.db).unwrap();
        let id = catalog.preview_items(None, 0).unwrap()[0];
        state.library.set_avif_supported(false);
        state.library.generate_explicit(&state, id).unwrap();
        let obsolete = state.library.lookup(&catalog, id, 1600).unwrap().unwrap().path;
        std::fs::remove_file(&obsolete).unwrap();
        std::fs::create_dir(&obsolete).unwrap(); // remove_file will fail after the next commit.
        catalog.save_develop_recipe(id, r#"{"version":1,"exposure":1}"#, 0).unwrap();
        assert!(state.library.generate_explicit(&state, id).unwrap());
        for bound in [384, 1600] {
            assert!(state.library.lookup(&catalog, id, bound).unwrap().is_some());
        }
        assert!(catalog.library_preview(id).unwrap().unwrap().error.is_none());
    }

    #[test]
    fn browser_rejected_large_avif_prefers_the_current_original() {
        let (_dir, state, _) = fixture();
        let catalog = Catalog::open(&state.db).unwrap();
        let id = catalog.preview_items(None, 0).unwrap()[0];
        state.library.generate_explicit(&state, id).unwrap();
        state.library.invalidate(&catalog, id, 1600).unwrap();
        image::RgbImage::new(90, 60).save(catalog.source_path(id).unwrap()).unwrap();
        assert!(state.library.generate_visible(&state, &catalog, id, true, None).unwrap());
        let preview = state.library.lookup(&catalog, id, 1600).unwrap().unwrap();
        assert!(preview.path.ends_with(".jpg"));
        assert_eq!((preview.width, preview.height), (90, 60));
    }

    #[test]
    fn browser_rejected_large_avif_can_be_repaired_offline() {
        let (dir, state, root) = fixture();
        let catalog = Catalog::open(&state.db).unwrap();
        let id = catalog.preview_items(None, 0).unwrap()[0];
        state.library.generate_explicit(&state, id).unwrap();
        let large = state.library.lookup(&catalog, id, 1600).unwrap().unwrap();
        assert!(large.path.ends_with(".avif"));
        std::fs::rename(root, dir.path().join("offline")).unwrap();
        state.library.invalidate(&catalog, id, 1600).unwrap();
        assert!(state.library.lookup(&catalog, id, 1600).unwrap().is_none());
        assert!(state.library.generate_visible(&state, &catalog, id, true, None).unwrap());
        for bound in [384, 1600] {
            let preview = state.library.lookup(&catalog, id, bound).unwrap().unwrap();
            assert!(preview.path.ends_with(".jpg"));
            assert!(image::open(preview.path).is_ok());
        }
        assert!(!Path::new(&large.path).exists());
        assert_eq!(state.library.counts.lock().unwrap()[&id].renders, 1);
    }

    #[test]
    fn browser_without_avif_support_can_reopen_an_offline_library() {
        let (dir, mut state, root) = fixture();
        let catalog = Catalog::open(&state.db).unwrap();
        let id = catalog.preview_items(None, 0).unwrap()[0];
        state.library.generate_explicit(&state, id).unwrap();
        std::fs::rename(root, dir.path().join("offline")).unwrap();
        state.library = Arc::new(Store::new(&state.db).unwrap());
        state.library.set_avif_supported(false);
        assert!(state.library.lookup(&catalog, id, 1600).unwrap().is_none());
        assert!(state.library.generate_visible(&state, &catalog, id, false, None).unwrap());
        for bound in [384, 1600] {
            assert!(state.library.lookup(&catalog, id, bound).unwrap().unwrap().path.ends_with(".jpg"));
        }
        assert_eq!(state.library.counts.lock().unwrap()[&id].renders, 0);
    }

    #[test]
    fn browser_decode_failure_repairs_avif_as_jpeg_from_stored_large_image_offline() {
        let (dir, state, root) = fixture();
        let catalog = Catalog::open(&state.db).unwrap();
        let ids = catalog.preview_items(None, 0).unwrap();
        prepare(&state, None, |_| {}).unwrap();
        let large = state
            .library
            .lookup(&catalog, ids[0], 1600)
            .unwrap()
            .unwrap();
        let original_bytes = std::fs::read(&large.path).unwrap();
        std::fs::rename(root, dir.path().join("offline")).unwrap();

        state.library.invalidate(&catalog, ids[0], 384).unwrap();
        let checks = AtomicUsize::new(0);
        assert!(
            state
                .library
                .generate(
                    &state,
                    ids[0],
                    &|| checks.fetch_add(1, Ordering::SeqCst) > 1,
                    true
                )
                .is_err()
        );
        assert_eq!(std::fs::read(&large.path).unwrap(), original_bytes);
        assert!(
            state
                .library
                .lookup(&catalog, ids[0], 1600)
                .unwrap()
                .is_some()
        );

        state
            .library
            .generate(&state, ids[0], &|| false, true)
            .unwrap();
        for bound in [384, 1600] {
            let repaired = state
                .library
                .lookup(&catalog, ids[0], bound)
                .unwrap()
                .unwrap();
            assert!(
                repaired.path.ends_with(".jpg"),
                "browser-rejected AVIF must fall back to JPEG"
            );
            assert_eq!(
                image::open(&repaired.path).unwrap().width(),
                repaired.render_width as u32
            );
        }
        assert!(!Path::new(&large.path).exists());
        assert!(
            state
                .library
                .lookup(&catalog, ids[1], 384)
                .unwrap()
                .unwrap()
                .path
                .ends_with(".avif")
        );
        let reopened = Store::new(&state.db).unwrap();
        assert!(
            reopened
                .lookup(&catalog, ids[0], 384)
                .unwrap()
                .unwrap()
                .path
                .ends_with(".jpg")
        );
        assert!(!reopened.generate(&state, ids[0], &|| false, true).unwrap());
    }

    #[test]
    fn jpeg_fallback_replaces_avif_and_corrupt_images_can_be_invalidated() {
        let (_dir, state, _) = fixture();
        let catalog = Catalog::open(&state.db).unwrap();
        let id = catalog.preview_items(None, 0).unwrap()[0];
        state
            .library
            .generate(&state, id, &|| false, false)
            .unwrap();
        let avif = state.library.lookup(&catalog, id, 1600).unwrap().unwrap();
        state.library.set_avif_supported(false);
        assert!(state.library.lookup(&catalog, id, 1600).unwrap().is_none());
        state
            .library
            .generate(&state, id, &|| false, false)
            .unwrap();
        let jpeg = state.library.lookup(&catalog, id, 1600).unwrap().unwrap();
        assert!(jpeg.path.ends_with(".jpg") && !Path::new(&avif.path).exists());
        assert_eq!(
            image::open(&jpeg.path).unwrap().width(),
            jpeg.render_width as u32
        );
        state.library.invalidate(&catalog, id, 1600).unwrap();
        assert!(!Path::new(&jpeg.path).exists());
        assert!(state.library.lookup(&catalog, id, 384).unwrap().is_some());
        let resumed = prepare(&state, None, |_| {}).unwrap();
        assert_eq!(
            resumed.retained, 1,
            "bulk preparation must not recreate evicted large images"
        );
        assert!(state.library.lookup(&catalog, id, 1600).unwrap().is_none());
        state.library.generate(&state, id, &|| false, true).unwrap();
        assert!(state.library.lookup(&catalog, id, 1600).unwrap().is_some());
    }
    #[test]
    fn library_intermediates_match_png_pixels() {
        let (dir, state, root) = fixture();
        let mut sources: Vec<_> = std::fs::read_dir(root).unwrap()
            .map(|file| file.unwrap().path()).collect();
        if let Some(samples) = std::env::var_os("AE_PREVIEW_SAMPLES") {
            sources.extend(std::fs::read_dir(samples).unwrap().map(|file| file.unwrap().path()));
        }
        for (index, source) in sources.iter().enumerate() {
            let png = dir.path().join(format!("{index}.png"));
            let tiff = dir.path().join(format!("{index}.tif"));
            let before = state.renderer.render(source, &png, 1600, &|| false).unwrap();
            let after = state.renderer.render(source, &tiff, 1600, &|| false).unwrap();
            assert_eq!((before.width, before.height, before.render_width, before.render_height),
                (after.width, after.height, after.render_width, after.render_height));
            let before = openroom_media::preview::read_srgb(&png).unwrap();
            let after = openroom_media::preview::read_srgb(&tiff).unwrap();
            assert!(before == after, "intermediate pixels differ: {}", source.display());
        }
        println!("PNG/TIFF intermediates: {} images have identical sRGB pixels", sources.len());
    }

    #[test]
    #[ignore = "release benchmark with optional AE_PREVIEW_SAMPLES folder"]
    fn import_preview_benchmark() {
        for round in 0..3 {
            let (_dir, state, root) = fixture();
            if let Some(samples) = std::env::var_os("AE_PREVIEW_SAMPLES") {
                for file in std::fs::read_dir(samples).unwrap() {
                    let file = file.unwrap();
                    std::fs::copy(file.path(), root.join(file.file_name())).unwrap();
                }
            }
            let mut catalog = Catalog::open(&state.db).unwrap();
            catalog.scan(&AtomicBool::new(false), |_| {}).unwrap();
            let start = std::time::Instant::now();
            let first = prepare(&state, None, |_| {}).unwrap();
            let generation_ms = start.elapsed().as_secs_f64() * 1000.;
            assert_eq!(first.failed, 0);
            assert_eq!(first.generated, first.total);
            let mut files = Vec::new();
            for id in catalog.preview_items(None, 0).unwrap() {
                for bound in [1600, 384] {
                    let preview = state.library.lookup(&catalog, id, bound).unwrap().unwrap();
                    let bytes = std::fs::read(&preview.path).unwrap();
                    files.push((preview.path, bytes));
                }
            }
            // A resumed import must work without access to any originals.
            std::fs::rename(&root, root.with_extension("offline")).unwrap();
            let mut cached_ms = Vec::new();
            for _ in 0..31 {
                let start = std::time::Instant::now();
                let cached = prepare(&state, None, |_| {}).unwrap();
                cached_ms.push(start.elapsed().as_secs_f64() * 1000.);
                assert_eq!((cached.ready, cached.generated, cached.failed), (first.total, 0, 0));
            }
            for (path, bytes) in files {
                assert_eq!(std::fs::read(path).unwrap(), bytes);
            }
            cached_ms.sort_by(f64::total_cmp);
            println!("preview_benchmark {}", serde_json::json!({
                "round":round,"photos":first.total,"generation_ms":generation_ms,
                "cached_median_ms":cached_ms[15],"cached_p95_ms":cached_ms[29]
            }));
        }
    }

}

#[cfg(test)]
#[path = "library_previews_benchmark.rs"]
mod pipeline_benchmark;
