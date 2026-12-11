//! Sequential isolated workers bound peak memory; completed outputs survive cancellation.
use crate::{AppState, Catalog, Reply, work};
use advanced_explorer_develop::{ExportOptions, Settings};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::{
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};
use tauri::{Emitter, State};
use tauri_plugin_dialog::DialogExt;
pub struct ExportState {
    busy: Arc<AtomicBool>,
    cancel: Arc<AtomicBool>,
}
impl ExportState {
    pub(crate) fn is_busy(&self) -> bool {
        self.busy.load(Ordering::SeqCst)
    }
}
impl Default for ExportState {
    fn default() -> Self {
        Self {
            busy: Arc::new(AtomicBool::new(false)),
            cancel: Arc::new(AtomicBool::new(false)),
        }
    }
}
struct BusyGuard(Arc<AtomicBool>);
impl Drop for BusyGuard {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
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
    state.cancel.store(true, Ordering::SeqCst);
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

pub(crate) fn output_stem(rule: &str, source: &Path, id: i64, sequence: usize) -> Result<String> {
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

pub(crate) fn available_destination(folder: &Path, stem: &str, extension: &str) -> PathBuf {
    let mut destination = folder.join(format!("{stem}.{extension}"));
    let mut suffix = 1;
    while destination.exists() {
        destination = folder.join(format!("{stem}-{suffix}.{extension}"));
        suffix += 1;
    }
    destination
}
pub fn extension(format: &str) -> Result<&'static str> {
    match format {
        "jpeg" => Ok("jpg"),
        "png" => Ok("png"),
        "tiff" => Ok("tif"),
        _ => anyhow::bail!("Unsupported export format"),
    }
}
pub fn publish(temporary: &Path, destination: &Path) -> Result<()> {
    match std::fs::hard_link(temporary, destination) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => Err(error.into()),
        Err(_) => {
            // ExFAT and network shares may not support hard links. Still never truncate a file.
            let mut output = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(destination)?;
            let result = (|| -> Result<()> {
                let mut input = std::fs::File::open(temporary)?;
                std::io::copy(&mut input, &mut output)?;
                output.sync_all()?;
                Ok(())
            })();
            drop(output);
            if result.is_err() {
                let _ = std::fs::remove_file(destination);
            }
            result
        }
    }
}
/// Copy original bytes to a separate file, including on volumes without hard links.
pub(crate) fn copy_raw(source: &Path, folder: &Path, cancelled: &dyn Fn() -> bool) -> Result<PathBuf> {
    use std::io::{Read, Write};
    ensure!(advanced_explorer_media::is_raw(source), "RAWファイルではありません");
    let stem = source.file_stem().and_then(|s| s.to_str()).context("Invalid RAW filename")?;
    let ext = source.extension().and_then(|s| s.to_str()).context("Invalid RAW extension")?;
    let mut input = std::fs::File::open(source)?;
    let before = input.metadata()?;
    ensure!(before.is_file(), "原本を読み込めません");
    let mut staged = tempfile::NamedTempFile::new_in(folder)?;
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
    ensure!(
        copied == before.len() && before.modified()? == input.metadata()?.modified()?,
        "書き出し中に原本が変更されました。"
    );
    staged.as_file().sync_all()?;
    ensure!(!cancelled(), "書き出しを中止しました");
    let destination = available_destination(folder, stem, ext);
    publish(staged.path(), &destination)?;
    Ok(destination)
}

/// Render into the destination directory and publish without replacing existing files.
pub fn export_to(
    catalog_photo: (&Path, i64),
    source: &Path,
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
        !destination.exists(),
        "既存ファイルは上書きしません。別の名前を指定してください。"
    );
    ensure!(!cancelled(), "書き出しを中止しました");
    let folder = destination
        .parent()
        .ok_or_else(|| anyhow::anyhow!("Invalid destination"))?;
    let temporary = tempfile::Builder::new()
        .prefix(".openroom-export-")
        .tempdir_in(folder)?;
    let output = temporary.path().join("image");
    let recipe = temporary.path().join("recipe.json");
    std::fs::write(&recipe, serde_json::to_vec(settings)?)?;
    let calibration = advanced_explorer_media::is_raw(source).then(|| {
        crate::library_previews::CameraMatch::lookup(catalog_photo.0, catalog_photo.1, source)
    }).flatten().filter(|matched| matched.gain.is_some());
    let gain = calibration.as_ref().and_then(|matched| matched.gain);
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
        if let Some(gain) = gain { command.arg(gain.to_string()); }
        let _: serde_json::Value = crate::media::run_worker(command, Some(&output), cancelled)?;
    }
    #[cfg(test)]
    {
        advanced_explorer_develop::export_source_with_calibration(
            source, settings, &output, format, options, gain,
        )?;
    }
    ensure!(!cancelled(), "書き出しを中止しました");
    ensure!(calibration.is_none_or(|matched| matched.matches(source)), "書き出し中に原本が変更されました。");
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

#[tauri::command]
pub async fn export_develop_batch(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    exports: State<'_, ExportState>,
    request: BatchExportRequest,
) -> Reply<ExportReport> {
    if exports.busy.swap(true, Ordering::SeqCst) {
        return Err("書き出し中です".into());
    }
    let guard = BusyGuard(exports.busy.clone());
    exports.cancel.store(false, Ordering::SeqCst);
    let cancel = exports.cancel.clone();
    let db = state.db.clone();
    work(move || {
        let _guard = guard;
        let BatchExportRequest {
            ids,
            format,
            options,
            folder,
            naming,
        } = request;
        let rendered_extension = if format == "raw" {
            None
        } else {
            options.validate()?;
            output_stem(&naming, Path::new("photo.jpg"), 1, 1)?;
            Some(extension(&format)?)
        };
        ensure!(
            !ids.is_empty() && ids.len() <= 10000,
            "Select 1–10000 photos"
        );
        ensure!(
            folder.is_absolute() && folder.is_dir(),
            "書き出し先のフォルダを選択してください"
        );
        let catalog = Catalog::open(&db)?;
        // Freeze settings before starting; subsequent editing cannot change this export job.
        let jobs = ids
            .into_iter()
            .map(|id| -> Result<_> {
                let source = catalog.source_path(id)?;
                let render = if let Some(ext) = rendered_extension {
                    let (recipe, _) = catalog.develop_recipe(id)?;
                    let settings: Settings = serde_json::from_str(recipe.as_deref().unwrap_or("{}"))?;
                    settings.validate()?;
                    Some((ext, settings))
                } else {
                    None
                };
                Ok((id, source, render))
            })
            .collect::<Vec<_>>();
        let mut report = ExportReport {
            total: jobs.len(),
            folder: folder.to_string_lossy().into_owned(),
            ..Default::default()
        };
        for (index, job) in jobs.into_iter().enumerate() {
            if cancel.load(Ordering::SeqCst) {
                report.cancelled = true;
                break;
            }
            let result = (|| -> Result<()> {
                let (id, source, render) = job?;
                let cancelled = || cancel.load(Ordering::SeqCst);
                if let Some((extension, settings)) = render {
                    let stem = output_stem(&naming, &source, id, index + 1)?;
                    let destination = available_destination(&folder, &stem, extension);
                    export_to((&db, id), &source, &settings, &format, &options, &destination, &cancelled)
                } else {
                    copy_raw(&source, &folder, &cancelled).map(|_| ())
                }
                .with_context(|| source.display().to_string())
            })();
            report.record(result, cancel.load(Ordering::SeqCst));
            if report.cancelled {
                break;
            }
            let _ = app.emit("develop-export-progress", serde_json::json!({
                "completed": report.completed, "total": report.total
            }));
        }
        Ok(report)
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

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
        copy_raw(&raw, dest.path(), &|| false).unwrap();
        assert_eq!(std::fs::read(dest.path().join("photo-1.NEF")).unwrap(), data);
        assert_eq!(std::fs::read(dest.path().join("photo.NEF")).unwrap(), b"existing");
        assert_eq!(std::fs::read(&raw).unwrap(), data);
        let started = std::cell::Cell::new(false);
        assert!(copy_raw(&raw, dest.path(), &|| started.replace(true)).is_err());
        let jpeg = source_dir.path().join("photo.jpg");
        std::fs::write(&jpeg, &data).unwrap();
        assert!(copy_raw(&jpeg, dest.path(), &|| false).is_err());
        assert_eq!(std::fs::read_dir(dest.path()).unwrap().count(), 2);
    }

    #[test]
    fn naming_collision_preserves_existing_files() {
        let folder = tempfile::tempdir().unwrap();
        let original = folder.path().join("photo.jpg");
        std::fs::write(&original, b"original").unwrap();
        let next = available_destination(folder.path(), "photo", "jpg");
        assert_eq!(next, folder.path().join("photo-1.jpg"));
        assert_eq!(std::fs::read(original).unwrap(), b"original");
    }
}
