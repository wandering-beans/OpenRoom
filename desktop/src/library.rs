use crate::{AppState, Catalog, Query, Reply, media, work};
use openroom_catalog::library::Facet;
use serde::Serialize;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use tauri::State;
use tauri_plugin_dialog::DialogExt;

#[derive(Serialize)]
pub struct LibraryPage {
    #[serde(flatten)]
    page: openroom_catalog::Page,
    adjusted_ids: Vec<i64>,
}

pub(crate) fn adjusted_recipe() -> impl Fn(&str) -> bool {
    let defaults = openroom_develop::Settings::default();
    move |recipe| serde_json::from_str::<openroom_develop::Settings>(recipe)
        .map_or(true, |settings| settings != defaults)
}

pub fn photo_page(
    catalog: &Catalog,
    query: &Query,
    cursor: Option<&openroom_catalog::Cursor>,
) -> anyhow::Result<LibraryPage> {
    let (page, adjusted_ids) = catalog.page_with_adjustments(query, 200, cursor, adjusted_recipe())?;
    Ok(LibraryPage { page, adjusted_ids })
}

#[derive(Default)]
pub struct IndexState {
    busy: Arc<AtomicBool>,
    cancelled: Arc<AtomicBool>,
}
struct IndexGuard(Arc<AtomicBool>);
impl Drop for IndexGuard {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

#[tauri::command]
pub async fn remove_from_catalog(
    state: State<'_, AppState>,
    develop: State<'_, crate::develop::DevelopState>,
    selection: openroom_catalog::removal::Removal,
    generation: Option<i64>,
) -> Reply<usize> {
    remove_with_guards(&state, &develop, move |s| {
        s.library.remove_catalog_items_at_generation(s, &selection, generation)
    })
    .await
}

#[tauri::command]
pub async fn plan_disk_removal(
    state: State<'_, AppState>,
    selection: openroom_catalog::removal::Removal,
) -> Reply<openroom_catalog::removal::TrashPlan> {
    state.catalog_work(move |catalog| catalog.plan_trash(&selection)).await
}

#[tauri::command]
pub async fn trash_photos(
    state: State<'_, AppState>,
    exports: State<'_, crate::batch_export::ExportState>,
    mcp: State<'_, crate::mcp::McpState>,
    develop: State<'_, crate::develop::DevelopState>,
    plan: openroom_catalog::removal::TrashPlan,
) -> Reply<openroom_catalog::removal::TrashReport> {
    if exports.is_busy() || mcp.has_running_jobs() {
        return Err("書き出し・AIの処理が終わってから削除してください。".into());
    }
    remove_with_guards(&state, &develop, move |s| {
        s.library.trash_photos(s, &plan, crate::trash::recycle)
    })
    .await
}

async fn remove_with_guards<T: Send + 'static>(
    state: &AppState,
    develop: &crate::develop::DevelopState,
    remove: impl FnOnce(&AppState) -> anyhow::Result<T> + Send + 'static,
) -> Reply<T> {
    let _batch = state.library.batch.clone().try_lock_owned().map_err(|_| "プレビュー生成が終わってから操作してください。")?;
    if state.scanning.swap(true, Ordering::SeqCst) {
        return Err("読み込みを中止するか、完了してからカタログから削除してください。".into());
    }
    let _scan = IndexGuard(state.scanning.clone());
    let _foreground = state.library.updates.foreground();
    state.preview_version.fetch_add(1, Ordering::SeqCst);
    state.metadata_version.fetch_add(1, Ordering::SeqCst);
    develop.discard_previews().await;
    let _metadata = state
        .metadata_jobs
        .acquire()
        .await
        .map_err(|error| error.to_string())?;
    let copied = state.clone();
    work(move || remove(&copied)).await
}

#[tauri::command]
pub async fn relink_folder(
    app: tauri::AppHandle,
    window: tauri::Window,
    state: State<'_, AppState>,
    selection: openroom_catalog::relink::FolderSelection,
) -> Reply<Option<openroom_catalog::relink::RelinkReport>> {
    let _batch = state.library.batch.clone().try_lock_owned().map_err(|_| "プレビュー生成が終わってから操作してください。")?;
    if state.scanning.swap(true, Ordering::SeqCst) {
        return Err("フォルダを読み込み中です。".into());
    }
    let _guard = IndexGuard(state.scanning.clone());
    let cancel = state.cancel.clone();
    cancel.store(false, Ordering::SeqCst);
    let db = state.db.clone();
    let library = state.library.clone();
    let cache = state.cache.clone();
    work(move || {
        let Some(chosen) = app.dialog().file().set_parent(&window).blocking_pick_folder() else {
            return Ok(None);
        };
        let directory = chosen.into_path().map_err(|error| anyhow::anyhow!(error.to_string()))?;
        let mut catalog = Catalog::open_existing(db)?;
        let mut report = library.relink_folder(&mut catalog, &selection, &directory, || {
            cancel.load(Ordering::Relaxed)
        })?;
        let count = report.restored_paths().len();
        if count > 0 && !cancel.load(Ordering::Relaxed) {
            use crate::preferences::text;
            use tauri_plugin_dialog::{MessageDialogButtons, MessageDialogKind};
            let paths = report.restored_paths().take(6)
                .map(|p| p.display().to_string()).collect::<Vec<_>>().join("\n");
            let more = if count > 6 { "\n…" } else { "" };
            let message = text(&app,
                "同じ場所に、サイズと更新日時が一致する写真が{n}枚あります。元の写真を復元した場合は、以前の編集や評価を引き継げます。未編集の重複登録はカタログから外します。原本は変更しません。",
                "{n} files at their original locations match the previous size and modification time. If you restored these photos, reconnect them to their edits and ratings. This removes unedited duplicate catalog entries and leaves the files untouched.",
            ).replace("{n}", &count.to_string());
            let confirmed = app.dialog().message(format!("{message}\n\n{paths}{more}"))
                .parent(&window)
                .kind(MessageDialogKind::Warning)
                .buttons(MessageDialogButtons::OkCancelCustom(
                    text(&app, "復元した写真に再接続", "Reconnect restored photos").into(),
                    text(&app, "保留", "Skip").into(),
                ))
                .blocking_show();
            if confirmed && !cancel.load(Ordering::Relaxed) {
                library.restore(&mut catalog, &mut report, &cache)?;
            }
        }
        Ok(Some(report))
    })
    .await
}

#[derive(Default, Serialize)]
pub struct IndexProgress {
    pub processed: usize,
    failed: usize,
    pub remaining: bool,
    after: i64,
}
#[tauri::command]
pub async fn set_photo_attributes(
    state: State<'_, AppState>,
    ids: Vec<i64>,
    rating: Option<u8>,
    flag: Option<i8>,
    label: Option<String>,
) -> Reply<()> {
    state.catalog_work(move |catalog| catalog.set_attributes(&ids, rating, flag, label.as_deref())).await
}
#[tauri::command]
pub async fn metadata_facets(
    state: State<'_, AppState>,
    query: Query,
    field: String,
) -> Reply<Vec<Facet>> {
    state.catalog_work(move |catalog| catalog.metadata_facets(&query, &field)).await
}
#[tauri::command]
pub fn cancel_metadata_index(index: State<'_, IndexState>) {
    index.cancelled.store(true, Ordering::SeqCst);
}
#[tauri::command]
pub async fn index_metadata_batch(
    state: State<'_, AppState>,
    index: State<'_, IndexState>,
    query: Query,
    after: Option<i64>,
) -> Reply<IndexProgress> {
    if index.busy.swap(true, Ordering::SeqCst) {
        return Err("メタデータを読み込み中です".into());
    }
    let guard = IndexGuard(index.busy.clone());
    index.cancelled.store(false, Ordering::SeqCst);
    let cancelled = index.cancelled.clone();
    state.catalog_work(move |catalog| {
        let _guard = guard;
        let mut index = IndexProgress { after: after.unwrap_or(0), ..Default::default() };
        index.read_batch(catalog, &query, &|| cancelled.load(Ordering::SeqCst), |_, _| {})?;
        Ok(index)
    }).await
}

impl IndexProgress {
    pub fn read_batch(
        &mut self, catalog: &Catalog, query: &Query, cancelled: &dyn Fn() -> bool,
        mut report: impl FnMut(usize, Option<String>),
    ) -> anyhow::Result<()> {
        self.remaining = false;
        if cancelled() { return Ok(()); }
        let mut batch = catalog.metadata_candidates_after(query, media::METADATA_BATCH + 1, self.after)?;
        let more = batch.len() > media::METADATA_BATCH;
        batch.truncate(media::METADATA_BATCH);
        let sources: Vec<_> = batch.iter().map(|item| catalog.metadata_source(item.id)).collect();
        if cancelled() { return Ok(()); }
        // A missing file has no decoder row, but still advances the cursor and reports an error.
        let paths: Vec<_> = sources.iter().flatten().map(|(path, _)| path.as_path()).collect();
        let mut rows = media::metadata_batch(&paths, cancelled).into_iter();
        for (candidate, source) in batch.into_iter().zip(sources) {
            if cancelled() { return Ok(()); }
            let result = source.and_then(|(path, item)| {
                let fields = rows.next().expect("one result per metadata path")?;
                catalog.store_photo_metadata(&path, &item, &fields)
            });
            let error = result.err().map(|error| format!("{}: {error:#}", candidate.id));
            if let Some(message) = &error {
                catalog.index_metadata(&candidate, &Default::default(), Some(message))?;
                self.failed += 1;
            }
            self.after = candidate.id;
            self.processed += 1;
            report(self.processed, error);
        }
        // A concurrent import can extend the last page while the worker reads it.
        self.remaining = !cancelled()
            && (more || !catalog.metadata_candidates_after(query, 1, self.after)?.is_empty());
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use openroom_develop::Settings;

    #[test]
    fn metadata_batches_resume_after_errors_and_stop_without_skipping_a_photo() {
        let directory = tempfile::tempdir().unwrap();
        let photos = directory.path().join("photos");
        std::fs::create_dir(&photos).unwrap();
        for n in 0..=media::METADATA_BATCH {
            image::RgbImage::new(4, 4).save(photos.join(format!("写真 {n}.png"))).unwrap();
        }
        let mut catalog = Catalog::open(directory.path().join("catalog.db")).unwrap();
        catalog.add_root(photos).unwrap();
        let cancel = AtomicBool::new(false);
        catalog.scan(&cancel, |_| {}).unwrap();
        let query = Query::default();
        let pending = catalog.metadata_candidates(&query, 32).unwrap();
        assert_eq!(pending.len(), 17);
        let missing = pending[3].id;
        std::fs::remove_file(catalog.source_path(missing).unwrap()).unwrap();
        let cancelled = || cancel.load(Ordering::SeqCst);
        let mut index = IndexProgress::default();
        index.read_batch(&catalog, &query, &cancelled, |n, error| {
            assert_eq!(error.is_some(), n == 4);
        }).unwrap();
        assert_eq!((index.processed, index.failed, index.remaining, index.after), (16, 1, true, pending[15].id));
        cancel.store(true, Ordering::SeqCst);
        index.read_batch(&catalog, &query, &cancelled, |_, _| panic!("unexpected read")).unwrap();
        assert_eq!((index.processed, index.remaining, index.after), (16, false, pending[15].id));
        cancel.store(false, Ordering::SeqCst);
        let other = Catalog::open_existing(directory.path().join("catalog.db")).unwrap();
        index.read_batch(&catalog, &query, &cancelled, |_, _| {
            let late = directory.path().join("photos/late.png");
            image::RgbImage::new(4, 4).save(&late).unwrap();
            other.import_photos(&[late]).unwrap();
        }).unwrap();
        assert_eq!((index.processed, index.failed, index.remaining), (17, 1, true));
        index.read_batch(&catalog, &query, &cancelled, |_, _| {}).unwrap();
        assert_eq!((index.processed, index.failed, index.remaining), (18, 1, false));
        let retry = catalog.metadata_candidates(&query, 32).unwrap();
        assert_eq!(retry.len(), 1);
        assert_eq!(retry[0].id, missing);
    }

    #[test]
    fn adjustment_badges_follow_saved_settings_and_survive_reopen() {
        let directory = tempfile::tempdir().unwrap();
        let photos = directory.path().join("photos");
        std::fs::create_dir(&photos).unwrap();
        for name in ["a.jpg", "b.jpg"] {
            std::fs::write(photos.join(name), b"catalog-only fixture").unwrap();
        }
        let db = directory.path().join("catalog.db");
        let mut catalog = Catalog::open(&db).unwrap();
        catalog.add_root(&photos).unwrap();
        catalog.scan(&AtomicBool::new(false), |_| {}).unwrap();
        let initial = photo_page(&catalog, &Query::default(), None).unwrap();
        assert!(initial.adjusted_ids.is_empty());
        let ids: Vec<_> = initial.page.items.iter().map(|item| item.id).collect();
        let defaults = Settings::default();
        // Older catalogs stored complete settings, including neutral values.
        catalog
            .save_develop_recipe(ids[0], &serde_json::to_string(&defaults).unwrap(), 0)
            .unwrap();
        let rotated = Settings {
            quarter_turns: 1,
            ..defaults.clone()
        };
        catalog
            .save_develop_recipe(ids[1], &rotated.catalog_recipe().unwrap(), 0)
            .unwrap();
        drop(catalog);
        let mut catalog = Catalog::open(&db).unwrap();
        let page = photo_page(&catalog, &Query::default(), None).unwrap();
        assert_eq!(page.adjusted_ids, vec![ids[1]]);
        let json = serde_json::to_value(&page).unwrap();
        assert!(json["items"].is_array());
        assert_eq!(json["adjusted_ids"], serde_json::json!([ids[1]]));
        catalog
            .save_develop_recipe(ids[1], &defaults.catalog_recipe().unwrap(), 1)
            .unwrap();
        let reset = photo_page(&catalog, &Query::default(), None).unwrap();
        assert!(reset.adjusted_ids.is_empty());
        assert_eq!(reset.page.items, initial.page.items);
        catalog.check().unwrap();
    }
}
