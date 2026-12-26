//! Sequential isolated workers bound peak memory; completed outputs survive cancellation.
use crate::{AppState, Reply, work};
use openroom_catalog::{ExportPlan, FileVersion, SourceFile};
use openroom_develop::{ExportOptions, Settings};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicU8, Ordering},
    },
};
use tauri::{Emitter, State};
use tauri_plugin_dialog::DialogExt;
const IDLE: u8 = 0;
const RUNNING: u8 = 1;
const CANCELLED: u8 = 2;

#[derive(Default)]
pub struct ExportState(Arc<AtomicU8>);
impl ExportState {
    pub(crate) fn is_busy(&self) -> bool {
        self.0.load(Ordering::SeqCst) != IDLE
    }
    fn begin(&self) -> Reply<BusyGuard> {
        self.0.compare_exchange(IDLE, RUNNING, Ordering::SeqCst, Ordering::SeqCst)
            .map_err(|_| "書き出し中です")?;
        Ok(BusyGuard(self.0.clone()))
    }
    fn cancel(&self) {
        let _ = self.0.compare_exchange(RUNNING, CANCELLED, Ordering::SeqCst, Ordering::SeqCst);
    }
}
struct BusyGuard(Arc<AtomicU8>);
impl BusyGuard {
    fn cancelled(&self) -> bool {
        self.0.load(Ordering::SeqCst) == CANCELLED
    }
}
impl Drop for BusyGuard {
    fn drop(&mut self) {
        self.0.store(IDLE, Ordering::SeqCst);
    }
}
#[derive(Clone, Serialize, Default)]
pub struct ExportReport {
    pub completed: usize,
    pub total: usize,
    pub cancelled: bool,
    pub errors: Vec<String>,
    pub folder: String,
}
impl ExportReport {
    fn record(&mut self, result: Result<()>, cancelled: bool) {
        self.cancelled = cancelled;
        match result {
            Ok(()) => self.completed += 1,
            Err(error) if !cancelled => self.errors.push(format!("{error:#}")),
            Err(_) => {}
        }
    }
}

#[tauri::command]
pub fn cancel_batch_export(state: State<'_, ExportState>) {
    state.cancel();
}
#[tauri::command]
pub async fn choose_export_folder(
    app: tauri::AppHandle,
    window: tauri::Window,
) -> Reply<Option<String>> {
    work(move || {
        app.dialog()
            .file()
            .set_parent(&window)
            .blocking_pick_folder()
            .map(|folder| {
                folder
                    .into_path()
                    .map(|path| path.to_string_lossy().into_owned())
                    .map_err(|error| anyhow::anyhow!(error.to_string()))
            })
            .transpose()
    })
    .await
}

fn output_stem(rule: &str, source: &Path, id: i64, sequence: usize) -> Result<String> {
    let template = rule
        .replace("{name}", "")
        .replace("{id}", "")
        .replace("{seq}", "");
    ensure!(
        !template.contains(['{', '}']),
        "命名規則には {{name}}、{{id}}、{{seq}} を使えます"
    );
    let name = source.file_stem().unwrap_or_default().to_string_lossy();
    let stem = rule
        .replace("{id}", &id.to_string())
        .replace("{seq}", &format!("{sequence:04}"))
        .replace("{name}", &name);
    ensure!(
        !stem.is_empty()
            && stem.len() <= 240
            && !stem.ends_with(['.', ' '])
            && !stem
                .chars()
                .any(|c| c.is_control() || "/\\:*?\"<>|".contains(c)),
        "ファイル名が不正です。区切り文字や使用できない記号を除いてください。"
    );
    Ok(stem)
}

struct ExportNames<'a> {
    folder: &'a Path,
    next: HashMap<String, usize>,
}

impl<'a> ExportNames<'a> {
    fn new(folder: &'a Path) -> Self {
        Self { folder, next: HashMap::new() }
    }

    fn destination(
        &mut self, path: &Path, rule: Option<&str>, id: i64, sequence: usize, extension: &str,
    ) -> Result<PathBuf> {
        if let Some(rule) = rule {
            let stem = output_stem(rule, path, id, sequence)?;
            Ok(self.available(&stem, extension))
        } else {
            let stem = path.file_stem().unwrap_or_default().to_string_lossy();
            Ok(self.folder.join(format!("{stem}-{id}-edited.{extension}")))
        }
    }

    fn available(&mut self, stem: &str, extension: &str) -> PathBuf {
        let name = format!("{stem}.{extension}");
        let suffix = self.next.entry(name.clone()).or_default();
        loop {
            let destination = if *suffix == 0 {
                self.folder.join(&name)
            } else {
                self.folder.join(format!("{stem}-{suffix}.{extension}"))
            };
            *suffix += 1;
            if destination.symlink_metadata().is_err() {
                return destination;
            }
        }
    }
}
pub fn extension(format: &str) -> Result<&'static str> {
    match format {
        "jpeg" => Ok("jpg"),
        "png" => Ok("png"),
        "tiff" => Ok("tif"),
        _ => anyhow::bail!("Unsupported export format"),
    }
}
/// The caller owns the staging path. Prefer an atomic exclusive rename on the
/// destination volume. tempfile also tries a hard link on older Unix systems.
pub fn publish(temporary: &Path, destination: &Path) -> Result<()> {
    let mut stage = tempfile::TempPath::try_from_path(temporary)?;
    stage.disable_cleanup(true);
    match stage.persist_noclobber(destination) {
        Ok(()) => Ok(()),
        Err(e) if e.error.kind() == std::io::ErrorKind::AlreadyExists => Err(e.error.into()),
        Err(_) => {
            // Some network shares support neither operation. Create exclusively
            // and never unlink by name: another writer could have replaced it.
            let mut input = std::fs::File::open(temporary)?;
            let mut output = std::fs::File::create_new(destination)?;
            std::io::copy(&mut input, &mut output)
                .and_then(|_| output.sync_all())
                .with_context(|| format!("ファイルの書き込みが完了しませんでした。保存先を確認してください。{}", destination.display()))
        }
    }
}

const SOURCE_CHANGED: &str = "書き出し中に原本が変更されました。";

#[cfg(test)]
fn capture(path: PathBuf) -> Result<SourceFile> {
    Ok(SourceFile { version: FileVersion::read(&path)?, path })
}

fn verify(snapshot: &SourceFile) -> Result<()> {
    let current = FileVersion::read(&snapshot.path).context(SOURCE_CHANGED)?;
    ensure!(current == snapshot.version, SOURCE_CHANGED);
    Ok(())
}

/// Copy original bytes to a separate file, including on volumes without hard links.
fn copy_raw(snapshot: &SourceFile, names: &mut ExportNames<'_>, cancelled: &dyn Fn() -> bool) -> Result<PathBuf> {
    use std::io::{Read, Write};
    let source = &snapshot.path;
    ensure!(openroom_media::is_raw(source), "RAWファイルではありません");
    let stem = source.file_stem().and_then(|s| s.to_str()).context("Invalid RAW filename")?;
    let ext = source.extension().and_then(|s| s.to_str()).context("Invalid RAW extension")?;
    verify(snapshot)?;
    let input = std::fs::File::open(source)?;
    let before = FileVersion::from_file(&input)?;
    ensure!(before == snapshot.version, SOURCE_CHANGED);
    let mut input = input.take(before.bytes);
    let mut staged = tempfile::NamedTempFile::new_in(names.folder)?;
    let mut buffer = vec![0; 256 * 1024];
    let mut copied = 0;
    loop {
        ensure!(!cancelled(), "書き出しを中止しました");
        let n = input.read(&mut buffer)?;
        if n == 0 {
            break;
        }
        staged.write_all(&buffer[..n])?;
        copied += n as u64;
    }
    staged.as_file().sync_all()?;
    let destination = names.available(stem, ext);
    ensure!(!cancelled(), "書き出しを中止しました");
    ensure!(copied == before.bytes, SOURCE_CHANGED);
    // An open handle still points to the old file after an atomic replacement.
    verify(snapshot)?;
    publish(staged.path(), &destination)?;
    Ok(destination)
}

#[cfg(test)]
pub fn export_to(
    source: &Path,
    settings: &Settings,
    format: &str,
    options: &ExportOptions,
    destination: &Path,
    cancelled: &(dyn Fn() -> bool + Sync),
) -> Result<()> {
    render_to(&capture(source.to_owned())?, settings, format, options, destination, cancelled)
}

/// Render into the destination directory and publish without replacing existing files.
pub(crate) fn render_to(
    snapshot: &SourceFile,
    settings: &Settings,
    format: &str,
    options: &ExportOptions,
    destination: &Path,
    cancelled: &(dyn Fn() -> bool + Sync),
) -> Result<()> {
    settings.validate()?;
    options.validate()?;
    extension(format)?;
    ensure!(
        destination.symlink_metadata().is_err(),
        "既存ファイルは上書きしません。別の名前を指定してください。"
    );
    ensure!(!cancelled(), "書き出しを中止しました");
    verify(snapshot)?;
    let source = &snapshot.path;
    let folder = destination
        .parent()
        .ok_or_else(|| anyhow::anyhow!("Invalid destination"))?;
    let temporary = tempfile::Builder::new()
        .prefix(".openroom-export-")
        .tempdir_in(folder)?;
    let output = temporary.path().join("image");
    let recipe = temporary.path().join("recipe.json");
    std::fs::write(&recipe, serde_json::to_vec(settings)?)?;
    #[cfg(not(test))]
    {
        let mut command = std::process::Command::new(std::env::current_exe()?);
        command
            .arg("--develop-export")
            .arg(source)
            .arg(&output)
            .arg(&recipe)
            .arg(format)
            .arg(serde_json::to_string(options)?);
        let _: serde_json::Value = crate::media::run_worker(command, Some(&output), cancelled)?;
    }
    #[cfg(test)]
    {
        openroom_develop::export_source_with_calibration(
            source, settings, &output, format, options, None,
        )?;
    }
    ensure!(!cancelled(), "書き出しを中止しました");
    verify(snapshot)?;
    publish(&output, destination)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BatchExportRequest {
    ids: Vec<i64>,
    format: String,
    options: ExportOptions,
    folder: PathBuf,
    naming: String,
}

/// GUI and MCP use the same source checks, recipe interpretation and publication rules.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ExportBatch {
    pub(crate) ids: Vec<i64>,
    destination: PathBuf,
    format: String,
    #[serde(default)]
    options: ExportOptions,
    naming: Option<String>,
}

impl ExportBatch {
    pub(crate) fn validate(&self) -> Result<()> {
        self.options.validate()?;
        ensure!(self.destination.is_absolute(), "destination must be an absolute directory");
        if self.format != "raw" {
            extension(&self.format)?;
        }
        if let Some(rule) = &self.naming {
            ensure!(self.format != "raw", "RAW copies retain the original filename");
            output_stem(rule, Path::new("photo.jpg"), 1, 1)?;
        }
        Ok(())
    }

    pub(crate) fn run(
        &self,
        plan: ExportPlan,
        cancelled: &(dyn Fn() -> bool + Sync),
        mut progress: impl FnMut(i64, Result<PathBuf>),
    ) -> Result<()> {
        let rendered = (self.format != "raw").then(|| extension(&self.format)).transpose()?;
        let jobs = plan.snapshots(&self.ids, rendered.is_none(), cancelled)?;
        if cancelled() {
            return Ok(());
        }
        ensure!(self.destination.is_dir(), "書き出し先のフォルダーを確認してください。");
        let mut names = ExportNames::new(&self.destination);
        for (index, (id, job)) in jobs.enumerate() {
            if cancelled() {
                break;
            }
            let result = job.and_then(|(source, recipe)| {
                let Some(extension) = rendered else {
                    return copy_raw(&source, &mut names, cancelled);
                };
                let settings = Settings::for_edit(recipe.as_deref().unwrap_or("{}"))?;
                let destination = names.destination(&source.path, self.naming.as_deref(), id, index + 1, extension)?;
                render_to(&source, &settings, &self.format, &self.options, &destination, cancelled)
                    .with_context(|| source.path.display().to_string())?;
                Ok(destination)
            });
            progress(id, result);
        }
        Ok(())
    }
}

#[tauri::command]
pub async fn export_develop_batch(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    exports: State<'_, ExportState>,
    request: BatchExportRequest,
) -> Reply<ExportReport> {
    let guard = exports.begin()?;
    let db = state.db.clone();
    work(move || {
        let cancelled = || guard.cancelled();
        let BatchExportRequest { ids, format, options, folder, naming } = request;
        ensure!(!ids.is_empty() && ids.len() <= 10000, "Select 1–10000 photos");
        let batch = ExportBatch {
            ids,
            destination: folder,
            naming: (format != "raw").then_some(naming),
            format,
            options,
        };
        batch.validate()?;
        let mut report = ExportReport {
            total: batch.ids.len(),
            folder: batch.destination.to_string_lossy().into_owned(),
            ..Default::default()
        };
        batch.run(ExportPlan::open(&db)?, &cancelled, |_, result| {
            report.record(result.map(|_| ()), cancelled());
            if !report.cancelled {
                let _ = app.emit("develop-export-progress", serde_json::json!({
                    "completed": report.completed, "total": report.total
                }));
            }
        })?;
        report.cancelled = cancelled();
        Ok(report)
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Catalog;

    #[test]
    fn cancelled_export_owns_the_slot_until_cleanup_finishes() {
        let state = ExportState::default();
        state.cancel();
        let current = state.begin().unwrap();
        assert!(!current.cancelled());
        state.cancel();
        assert!(state.is_busy());
        assert!(state.begin().is_err());
        assert!(current.cancelled());
        drop(current);
        assert!(!state.is_busy());
        assert!(!state.begin().unwrap().cancelled());
    }

    #[test]
    fn cancellation_counts_an_already_published_file() {
        let mut report = ExportReport::default();
        report.record(Ok(()), true);
        assert!(report.cancelled);
        assert_eq!(report.completed, 1);
        report.record(Err(anyhow::anyhow!("cancelled")), true);
        assert_eq!(report.completed, 1);
        assert!(report.errors.is_empty());
    }

    #[test]
    fn naming_expands_tokens_and_rejects_paths() {
        let source = Path::new("写真.jpg");
        assert_eq!(
            output_stem("{name}-{seq}-{id}", source, 42, 3).unwrap(),
            "写真-0003-42"
        );
        for rule in [
            "",
            "../{name}",
            "a\\{name}",
            "{unknown}",
            "..",
            "a:",
            "a\n",
            "a ",
        ] {
            assert!(output_stem(rule, source, 42, 3).is_err(), "{rule:?}");
        }
    }

    #[test]
    fn raw_copy_preserves_original_and_never_overwrites() {
        let source_dir = tempfile::tempdir().unwrap();
        let dest = tempfile::tempdir().unwrap();
        let raw = source_dir.path().join("photo.NEF");
        let data = match std::env::var_os("AE_TEST_EXPORT_RAW") {
            Some(fixture) => std::fs::read(fixture).unwrap(),
            None => (0..=255).cycle().take(600_000).collect::<Vec<u8>>(),
        };
        std::fs::write(&raw, &data).unwrap();
        std::fs::write(dest.path().join("photo.NEF"), b"existing").unwrap();
        let source = capture(raw.clone()).unwrap();
        let mut names = ExportNames::new(dest.path());
        copy_raw(&source, &mut names, &|| false).unwrap();
        assert_eq!(std::fs::read(dest.path().join("photo-1.NEF")).unwrap(), data);
        assert_eq!(std::fs::read(dest.path().join("photo.NEF")).unwrap(), b"existing");
        assert_eq!(std::fs::read(&raw).unwrap(), data);
        let started = std::cell::Cell::new(false);
        assert!(copy_raw(&source, &mut names, &|| started.replace(true)).is_err());
        let jpeg = source_dir.path().join("photo.jpg");
        std::fs::write(&jpeg, &data).unwrap();
        let jpeg = capture(jpeg).unwrap();
        assert!(copy_raw(&jpeg, &mut names, &|| false).is_err());
        assert_eq!(std::fs::read_dir(dest.path()).unwrap().count(), 2);
    }

    #[test]
    fn raw_batch_rejects_an_alias_replaced_after_the_first_copy() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let dest = tempfile::tempdir()?;
        let first = dir.path().join("first.dng");
        let second = dir.path().join("second.dng");
        std::fs::write(&first, b"original")?;
        std::fs::hard_link(&first, &second)?;
        let catalog = Catalog::open(dir.path().join("catalog.db"))?;
        let ids = catalog.import_photos(&[first.clone(), second.clone()])?.ids;
        let mut jobs = ExportPlan::open(dir.path().join("catalog.db"))?.snapshots(&ids, true, &|| false)?;
        let a = jobs.next().unwrap().1?.0;
        let mut names = ExportNames::new(dest.path());
        let published = copy_raw(&a, &mut names, &|| false)?;
        let replacement = dir.path().join("replacement.dng");
        std::fs::write(&replacement, b"replaced")?;
        std::fs::rename(replacement, &second)?;
        let (b, _) = jobs.next().unwrap().1?;
        let error = copy_raw(&b, &mut names, &|| false).unwrap_err();
        assert_eq!(error.to_string(), SOURCE_CHANGED);
        assert_eq!(std::fs::read(published)?, b"original");
        assert_eq!(std::fs::read(first)?, b"original");
        assert_eq!(std::fs::read(second)?, b"replaced");
        assert_eq!(std::fs::read_dir(dest.path())?.count(), 1);
        Ok(())
    }

    #[test]
    #[cfg(any(unix, windows))]
    fn queued_export_rejects_in_place_rewrite_with_restored_timestamp() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let dest = tempfile::tempdir()?;
        let paths = ["first.dng", "second.dng"].map(|name| dir.path().join(name));
        for path in &paths {
            std::fs::write(path, b"original")?;
        }
        let db = dir.path().join("catalog.db");
        let catalog = Catalog::open(&db)?;
        let ids = catalog.import_photos(&paths)?.ids;
        let batch = ExportBatch {
            ids,
            destination: dest.path().into(),
            format: "raw".into(),
            options: ExportOptions::default(),
            naming: None,
        };
        let mut completed = Vec::new();
        batch.run(ExportPlan::open(db)?, &|| false, |_, result| {
            if completed.is_empty() {
                let second = &paths[1];
                let time = second.metadata().unwrap().modified().unwrap();
                std::fs::write(second, b"modified").unwrap();
                std::fs::File::options().write(true).open(second).unwrap().set_modified(time).unwrap();
            }
            completed.push(result);
        })?;
        assert_eq!(completed.len(), 2);
        assert!(completed[0].is_ok());
        assert_eq!(completed[1].as_ref().unwrap_err().to_string(), SOURCE_CHANGED);
        assert!(!dest.path().join("second.dng").exists());
        Ok(())
    }

    #[test]
    fn raw_copy_rejects_replacement_even_with_the_same_size_and_timestamp() {
        let source_dir = tempfile::tempdir().unwrap();
        let dest = tempfile::tempdir().unwrap();
        let raw = source_dir.path().join("photo.NEF");
        let replacement = source_dir.path().join("replacement.NEF");
        std::fs::write(&raw, b"original").unwrap();
        std::fs::write(&replacement, b"replaced").unwrap();
        let modified = raw.metadata().unwrap().modified().unwrap();
        std::fs::File::options().write(true).open(&replacement).unwrap().set_modified(modified).unwrap();
        let source = capture(raw.clone()).unwrap();
        let result = copy_raw(&source, &mut ExportNames::new(dest.path()), &|| {
            if replacement.exists() {
                std::fs::rename(&replacement, &raw).unwrap();
            }
            false
        });
        assert!(result.is_err());
        assert_eq!(std::fs::read(&raw).unwrap(), b"replaced");
        assert_eq!(std::fs::read_dir(dest.path()).unwrap().count(), 0);
    }

    #[test]
    fn rendered_export_rechecks_source_before_publication() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("photo.png");
        let replacement = dir.path().join("replacement.png");
        let dest = tempfile::tempdir().unwrap();
        image::RgbImage::new(32, 24).save(&source).unwrap();
        std::fs::write(&replacement, b"replacement").unwrap();
        let started = std::sync::atomic::AtomicBool::new(false);
        let error = export_to(
            &source, &Settings::default(), "png", &ExportOptions::default(),
            &dest.path().join("edited.png"), &|| {
                if started.swap(true, Ordering::SeqCst) {
                    std::fs::rename(&replacement, &source).unwrap();
                }
                false
            },
        ).unwrap_err();
        assert_eq!(error.to_string(), SOURCE_CHANGED);
        assert_eq!(std::fs::read(source).unwrap(), b"replacement");
        assert_eq!(std::fs::read_dir(dest.path()).unwrap().count(), 0);
    }

    #[cfg(unix)]
    #[test]
    fn naming_skips_dangling_symlinks() {
        let folder = tempfile::tempdir().unwrap();
        let link = folder.path().join("photo.jpg");
        std::os::unix::fs::symlink("missing", &link).unwrap();
        assert_eq!(ExportNames::new(folder.path()).available("photo", "jpg"), folder.path().join("photo-1.jpg"));
        assert!(link.is_symlink());
    }

    #[test]
    fn naming_advances_each_stem_and_extension_independently_within_a_job() -> Result<()> {
        let folder = tempfile::tempdir()?;
        let mut names = ExportNames::new(folder.path());
        for name in ["photo.jpg", "photo-2.jpg"] {
            std::fs::write(folder.path().join(name), b"existing")?;
        }
        assert_eq!(names.available("photo", "jpg"), folder.path().join("photo-1.jpg"));
        assert_eq!(names.available("photo", "png"), folder.path().join("photo.png"));
        assert_eq!(names.available("other", "jpg"), folder.path().join("other.jpg"));
        for suffix in 3..=10_000 {
            assert_eq!(names.available("photo", "jpg"), folder.path().join(format!("photo-{suffix}.jpg")));
        }
        let mut fresh = ExportNames::new(folder.path());
        assert_eq!(fresh.available("photo", "jpg"), folder.path().join("photo-1.jpg"));
        Ok(())
    }

    #[test]
    fn naming_collision_preserves_existing_files() {
        let folder = tempfile::tempdir().unwrap();
        let original = folder.path().join("photo.jpg");
        std::fs::write(&original, b"original").unwrap();
        let next = ExportNames::new(folder.path()).available("photo", "jpg");
        assert_eq!(next, folder.path().join("photo-1.jpg"));
        // A second exporter can win the name between selection and publication.
        std::fs::write(&next, b"winner").unwrap();
        assert!(publish(&original, &next).is_err());
        assert_eq!(std::fs::read(next).unwrap(), b"winner");
        assert_eq!(std::fs::read(original).unwrap(), b"original");
    }
}
