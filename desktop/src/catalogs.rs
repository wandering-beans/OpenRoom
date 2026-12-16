//! Catalog selection is applied on restart so in-flight work cannot cross catalogs.
use crate::{AppState, Catalog, CloseGuard, Reply, library_previews, work};
use anyhow::{Context, Result, ensure};
use std::{
    path::{Path, PathBuf},
    sync::{Mutex, atomic::Ordering},
};
use tauri::State;
use tauri_plugin_dialog::DialogExt;

#[derive(Default)]
pub(crate) struct Connections {
    idle: Mutex<Vec<(String, Catalog)>>,
    // The temporary color ranking is private to one SQLite connection.
    pub(super) color: Mutex<Option<Catalog>>,
}

impl Connections {
    // Hold the mutex only to take or return an idle connection. Each query still
    // reads current paths and revisions, even when a different connection saved them.
    fn run<T>(&self, db: &Path, job: impl FnOnce(&mut Catalog) -> Result<T>) -> Result<T> {
        let Some(identity) = library_previews::file_id(db) else {
            return job(&mut Catalog::open(db)?);
        };
        let cached = self.idle.lock().unwrap().pop();
        let mut catalog = match cached {
            Some((key, catalog)) if key == identity => catalog,
            _ => Catalog::open(db)?,
        };
        let result = job(&mut catalog);
        if result.is_ok() {
            let mut idle = self.idle.lock().unwrap();
            if idle.len() < 4 {
                idle.push((identity, catalog));
            }
        }
        result
    }
}

impl AppState {
    pub(crate) fn with_catalog<T>(&self, job: impl FnOnce(&mut Catalog) -> Result<T>) -> Result<T> {
        self.catalogs.run(&self.db, job)
    }

    pub(crate) async fn catalog_work<T: Send + 'static>(
        &self, job: impl FnOnce(&mut Catalog) -> Result<T> + Send + 'static,
    ) -> Reply<T> {
        let db = self.db.clone();
        let connections = self.catalogs.clone();
        work(move || connections.run(&db, job)).await
    }
}

pub struct CatalogSelection {
    pub data: PathBuf,
    pub temporary: Option<tempfile::TempDir>,
}

pub fn startup_catalog(data: &Path) -> Result<Option<PathBuf>> {
    let preference = data.join("selected-catalog.json");
    if !preference.exists() {
        let default = data.join("catalog.db");
        return Ok(default.is_file().then_some(default));
    }
    let path: PathBuf = serde_json::from_slice(&std::fs::read(preference)?)?;
    ensure!(
        path.is_file(),
        "選択したカタログが見つかりません：{}",
        path.display()
    );
    Ok(Some(path))
}

pub fn workspace_catalog(data: &Path, on_error: impl FnOnce(anyhow::Error)) -> Result<(PathBuf, Option<tempfile::TempDir>)> {
    match startup_catalog(data).and_then(|path| {
        if let Some(db) = &path { Catalog::open(db)?; }
        Ok(path)
    }) {
        Ok(Some(path)) => return Ok((path, None)),
        Ok(None) => {}
        Err(error) => on_error(error),
    }
    let temporary = tempfile::tempdir()?;
    let path = temporary.path().join("setup.db");
    Catalog::open(&path)?;
    Ok((path, Some(temporary)))
}

#[tauri::command]
pub fn catalog_needs_creation(selection: State<'_, CatalogSelection>) -> bool {
    selection.temporary.is_some()
}

fn remember_catalog(data: &Path, path: &Path) -> Result<()> {
    use std::io::Write;
    let mut file = tempfile::NamedTempFile::new_in(data)?;
    file.write_all(&serde_json::to_vec(path)?)?;
    file.as_file().sync_all()?;
    file.persist(data.join("selected-catalog.json"))?;
    Ok(())
}

fn prepare_catalog(path: &Path, create: bool) -> Result<PathBuf> {
    if create {
        ensure!(
            path.file_stem()
                .and_then(|name| name.to_str())
                .is_some_and(|name| !name.trim().is_empty() && name != ".openroom"),
            "カタログ名を入力してください。"
        );
        ensure!(
            path.extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("openroom")),
            "拡張子は.openroomにしてください。"
        );
        ensure!(
            !path.exists(),
            "保存先はすでに存在します。別の名前を指定してください。"
        );
        let directory = tempfile::tempdir()?;
        Catalog::open(directory.path().join("empty.db"))?.backup(path)?;
    } else {
        ensure!(path.is_file(), "カタログが見つかりません。");
        Catalog::open(path)?
            .check()
            .context("カタログの整合性を確認できません")?;
    }
    Ok(std::fs::canonicalize(path)?)
}

#[tauri::command]
pub async fn choose_catalog(
    app: tauri::AppHandle,
    window: tauri::Window,
    state: State<'_, AppState>,
    selection: State<'_, CatalogSelection>,
    create: bool,
    pick_only: Option<bool>,
) -> Reply<Option<String>> {
    if state.scanning.load(Ordering::SeqCst) || state.library.batch.try_lock().is_err() {
        return Err("読み込みが終わってから切り替えてください。".into());
    }
    let data = selection.data.clone();
    work(move || {
        let dialog = app.dialog().file().set_parent(&window).add_filter(
            crate::preferences::text(&app, "OpenRoomカタログ", "OpenRoom Catalog"),
            if create {
                &["openroom"][..]
            } else {
                &["openroom", "db"][..]
            },
        );
        let chosen = if create {
            dialog
                .set_title(crate::preferences::text(
                    &app,
                    "カタログ名と保存先を指定",
                    "Choose a Catalog Name and Location",
                ))
                .set_file_name("MyCatalog")
                .blocking_save_file()
        } else {
            dialog.blocking_pick_file()
        };
        let Some(chosen) = chosen else {
            return Ok(None);
        };
        let path = chosen.into_path().map_err(|e| anyhow::anyhow!(e.to_string()))?;
        if pick_only == Some(true) {
            return Ok(Some(path.to_string_lossy().into_owned()));
        }
        let path = select_catalog(&data, &path, create)?;
        Ok(Some(path.to_string_lossy().into_owned()))
    })
    .await
}

fn select_catalog(data: &Path, path: &Path, create: bool) -> Result<PathBuf> {
    let path = prepare_catalog(path, create)?;
    remember_catalog(data, &path)?;
    Ok(path)
}

#[tauri::command]
pub async fn select_picked_catalog(
    state: State<'_, AppState>, selection: State<'_, CatalogSelection>, mcp: State<'_, crate::mcp::McpState>,
    path: PathBuf, create: bool,
) -> Reply<PathBuf> {
    if state.scanning.load(Ordering::SeqCst) || state.library.batch.try_lock().is_err() || mcp.has_running_jobs() {
        return Err("処理が終わってからカタログを切り替えてください。".into());
    }
    let data = selection.data.clone();
    work(move || select_catalog(&data, &path, create)).await
}

#[tauri::command]
pub async fn restart_catalog(
    app: tauri::AppHandle,
    guard: State<'_, CloseGuard>,
    selection: State<'_, CatalogSelection>,
) -> Reply<()> {
    crate::mcp::with_server_stopped(&app, async { restart(&app, &guard, &selection) }).await
}

fn restart(app: &tauri::AppHandle, guard: &CloseGuard, selection: &CatalogSelection) -> Reply<()> {
    #[cfg(target_os = "macos")]
    {
        let executable = std::env::current_exe().map_err(|e| e.to_string())?;
        if let Some(bundle) = executable
            .ancestors()
            .nth(3)
            .filter(|p| p.extension().is_some_and(|e| e == "app"))
        {
            // Relaunch the bundle through LaunchServices; a bare child executable can lose its window.
            let status = std::process::Command::new("/usr/bin/open")
                .arg("-n")
                .arg(bundle)
                .arg("--env")
                .arg(format!("AE_DATA_DIR={}", selection.data.display()))
                .status()
                .map_err(|e| e.to_string())?;
            if !status.success() {
                return Err("アプリを再起動できませんでした。".into());
            }
            guard.0.store(false, Ordering::SeqCst);
            app.exit(0);
            return Ok(());
        }
    }
    #[cfg(target_os = "linux")]
    {
        // Tauri's restart exits even when spawning the new AppImage fails. Keep
        // the current window open so the user can retry without reinstalling.
        let env = tauri::Env::default();
        if let Some(image) = env.appimage {
            std::process::Command::new(image)
                .args(env.args_os.iter().skip(1))
                .spawn()
                .map_err(|error| error.to_string())?;
            guard.0.store(false, Ordering::SeqCst);
            app.exit(0);
            return Ok(());
        }
    }
    #[cfg(not(target_os = "macos"))]
    let _ = selection;
    guard.0.store(false, Ordering::SeqCst);
    app.restart();
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicBool;
    use super::*;
    #[test]
    fn idle_connections_are_bounded_and_see_external_writes() -> Result<()> {
        fn nested(pool: &Connections, db: &Path, depth: usize) -> Result<()> {
            pool.run(db, |catalog| {
                assert!(catalog.roots()?.is_empty());
                if depth > 0 { nested(pool, db, depth - 1)?; }
                Ok(())
            })
        }
        let dir = tempfile::tempdir()?;
        let db = dir.path().join("catalog.db");
        let mut writer = Catalog::open(&db)?;
        let pool = Connections::default();
        nested(&pool, &db, 7)?;
        let supported = library_previews::file_id(&db).is_some();
        assert_eq!(pool.idle.lock().unwrap().len(), if supported { 4 } else { 0 });
        let photos = dir.path().join("photos");
        std::fs::create_dir(&photos)?;
        std::fs::write(photos.join("test.nef"), b"raw")?;
        writer.add_root(&photos)?;
        writer.scan(&AtomicBool::new(false), |_| {})?;
        let id = writer.preview_items(None, 0)?[0];
        let first = pool.run(&db, |catalog| catalog.preview_snapshot(id))?.unwrap();
        assert!(first.raw && first.revision.is_none() && first.record.is_none());
        writer.save_library_preview(id, &first.stamp, Some("{}"), None)?;
        writer.save_develop_recipe(id, r#"{"version":1,"exposure":1}"#, 0)?;
        let next = pool.run(&db, |catalog| catalog.preview_snapshot(id))?.unwrap();
        assert_eq!(next.revision, Some(1));
        assert_eq!(next.update, Some((1, false)));
        assert_eq!(next.record.unwrap().stamp, first.stamp);
        assert_ne!(next.stamp, first.stamp);
        assert_eq!(next.stamp, writer.preview_stamp(id)?);
        let other = dir.path().join("other.db");
        Catalog::open(&other)?;
        assert!(pool.run(&other, |catalog| catalog.preview_snapshot(id))?.is_none());
        Ok(())
    }

    #[test]
    fn selection_survives_restart_and_rejects_foreign_or_existing_files() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(startup_catalog(dir.path()).unwrap(), None);
        let default = dir.path().join("catalog.db");
        assert!(!default.exists());
        std::fs::write(&default, b"unreadable catalog").unwrap();
        let mut reported = false;
        let (setup, temporary) = workspace_catalog(dir.path(), |_| reported = true).unwrap();
        assert!(reported && temporary.is_some() && setup.is_file());
        assert_eq!(std::fs::read(&default).unwrap(), b"unreadable catalog");
        std::fs::remove_file(&default).unwrap();
        Catalog::open(dir.path().join("catalog.db")).unwrap();
        assert_eq!(
            startup_catalog(dir.path()).unwrap(),
            Some(dir.path().join("catalog.db"))
        );
        let folder = dir.path().join("撮影記録").join("２０２６年 春");
        std::fs::create_dir_all(&folder).unwrap();
        let target = folder.join("作品集.openroom");
        let canonical = prepare_catalog(&target, true).unwrap();
        remember_catalog(dir.path(), &canonical).unwrap();
        assert_eq!(
            startup_catalog(dir.path()).unwrap(),
            Some(canonical.clone())
        );
        assert!(prepare_catalog(&target, true).is_err());
        assert_eq!(prepare_catalog(&target, false).unwrap(), canonical);
        let foreign = dir.path().join("wrong.db");
        std::fs::write(&foreign, b"not a catalog").unwrap();
        assert!(prepare_catalog(&foreign, false).is_err());
        assert_eq!(startup_catalog(dir.path()).unwrap(), Some(canonical));
        std::fs::remove_file(target).unwrap();
        assert!(startup_catalog(dir.path()).is_err());
        assert!(prepare_catalog(&dir.path().join(" .openroom"), true).is_err());
        assert!(prepare_catalog(&dir.path().join(".openroom"), true).is_err());
    }
}
