mod derived;
mod photo_import;
pub use photo_import::{FolderImport, PhotoImport};
pub mod library;
pub mod photo_colors;
pub mod previews;
pub mod removal;
pub mod relink;
mod scan_moves;
mod schema;
mod workflow;
use anyhow::{Context, Result, ensure};
use rusqlite::{
    Connection, Transaction, TransactionBehavior, params, params_from_iter, types::Value,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashSet},
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};
use unicode_normalization::UnicodeNormalization;
use walkdir::WalkDir;
pub use workflow::{ExportPlan, SavedRecipe};

#[derive(Debug)]
pub struct DevelopRevisionConflict;

impl std::fmt::Display for DevelopRevisionConflict {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("現像設定が別のウィンドウで更新されました。再読み込みしてください。")
    }
}

impl std::error::Error for DevelopRevisionConflict {}

pub fn normalize(s: &str) -> String {
    s.nfkc().flat_map(char::to_lowercase).collect()
}
fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
        .min(i64::MAX as u128) as i64
}
pub use openroom_photo_files::{FileStamp, FileVersion, RAW_EXTENSIONS, SUPPORTED_EXTENSIONS, supported, unix_nanos};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Root {
    pub id: i64,
    pub path: String,
}
#[derive(Debug, Serialize, Deserialize)]
pub struct Folder {
    pub root_id: i64,
    pub path: String,
    pub count: i64,
}
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Item {
    pub id: i64,
    pub root_id: i64,
    pub path: String,
    pub name: String,
    pub extension: String,
    pub size: i64,
    pub modified: i64,
    pub added: i64,
    pub missing: bool,
    pub rating: i64,
    pub flag: i8,
    pub label: String,
}
#[derive(Debug, Serialize, Deserialize)]
pub struct Detail {
    pub item: Item,
    pub tags: Vec<String>,
    pub memo: String,
}
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct Query {
    pub ids: Vec<i64>,
    pub text: String,
    pub extensions: Vec<String>,
    pub rating: Option<u8>,
    pub rating_mode: String,
    pub flags: Vec<i8>,
    pub labels: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub photo_color: Option<[u8; 3]>,
    pub metadata: std::collections::BTreeMap<String, Vec<String>>,
    pub root_id: Option<i64>,
    pub folder: Option<String>,
    pub tags: Vec<String>,
    pub added_from: Option<i64>,
    pub added_to: Option<i64>,
    pub include_missing: bool,
    pub sort: Sort,
    pub descending: bool,
}
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Sort {
    #[default]
    Name,
    Added,
    Modified,
    Size,
}
impl Sort {
    fn column(self) -> &'static str {
        match self {
            Self::Name => "name_norm",
            Self::Added => "added",
            Self::Modified => "modified",
            Self::Size => "size",
        }
    }
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Cursor {
    generation: i64,
    query: Query,
    key: serde_json::Value,
    id: i64,
}
#[derive(Debug, Serialize, Deserialize)]
pub struct Page {
    pub items: Vec<Item>,
    pub next: Option<Cursor>,
    pub generation: i64,
}
#[derive(Debug, Default, Serialize, Deserialize)]
pub struct ScanReport {
    pub visited: usize,
    pub indexed: usize,
    pub unchanged: usize,
    pub missing: usize,
    pub errors: Vec<String>,
    pub cancelled: bool,
    /// Only scoped imports need explicit preview IDs instead of a whole-root batch.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ids: Option<Vec<i64>>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Annotation {
    pub tags: Vec<String>,
    pub rating: u8,
    pub memo: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AnnotationPatch {
    pub tags: Option<Vec<String>>,
    pub rating: Option<u8>,
    pub memo: Option<String>,
}

/// A catalog location and its expected identity. Looking up this record never accesses the photo.
pub struct Original {
    root: String,
    path: String,
    stamp: FileStamp,
}

/// A specific revision of the file at a verified catalog location. This
/// includes change time, which is not part of a persistent catalog identity.
#[derive(Debug, PartialEq)]
pub struct SourceFile {
    pub path: PathBuf,
    pub version: FileVersion,
}

impl Original {
    fn resolve(&self) -> Result<SourceFile> {
        let root = &self.root;
        let relative = &self.path;
        let base = std::fs::canonicalize(root).with_context(|| {
            format!("写真の保存先にアクセスできません。ドライブ・共有フォルダの接続を確認してください：{root}")
        })?;
        ensure!(scan_moves::direct_path(Path::new(root), &base), "登録フォルダーの参照先が変わりました。");
        let requested = base.join(relative);
        let path = std::fs::canonicalize(&requested).with_context(|| {
            format!(
                "元の写真にアクセスできません。保存場所とアクセス権を確認してください：{relative}"
            )
        })?;
        ensure!(
            path.starts_with(base) && scan_moves::direct_path(&requested, &path),
            "登録フォルダーの外やリンク先にはアクセスできません。"
        );
        let version = FileVersion::read(&path).with_context(|| path.display().to_string())?;
        Ok(SourceFile { path, version })
    }

    pub fn for_export(self) -> Result<SourceFile> {
        let source = self.resolve()?;
        ensure!(source.version.stamp(&source.path)? == self.stamp,
            "原本が変更されました。フォルダーを再読み込みしてください。{}", self.path);
        Ok(source)
    }
}

pub struct Catalog {
    conn: Connection,
}
pub struct DevelopSnapshot<T> {
    pub settings: T,
    pub revision: i64,
    pub raw: bool,
    pub undo: Vec<T>,
}

#[derive(Debug, Serialize)]
pub struct HistoryEntry {
    pub id: i64,
    pub label: String,
    pub created: i64,
}
pub struct HistoryEdit {
    pub recipe: String,
    pub label: String,
}
const CATALOG_APPLICATION_ID: i64 = 0x4f524f4d; // OROM

fn is_catalog_preview_dir(path: &Path) -> bool {
    if !path
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("previews"))
    {
        return false;
    }
    // The desktop app appends ".previews" to the complete catalog filename.
    let owner = path.with_extension("");
    owner.is_file()
        && Connection::open_with_flags(owner, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
            .and_then(|conn| {
                conn.query_row("PRAGMA application_id", [], |row| row.get::<_, i64>(0))
            })
            .is_ok_and(|id| id == CATALOG_APPLICATION_ID)
}

fn excluded_directory(path: &Path) -> bool {
    path.extension().and_then(|ext| ext.to_str()).is_some_and(|ext|
        ["app", "bundle", "framework", "photoslibrary"].iter().any(|kind| ext.eq_ignore_ascii_case(kind)))
        || is_catalog_preview_dir(path)
}

fn is_original_entry(entry: &walkdir::DirEntry) -> bool {
    if entry.depth() == 0 {
        return !entry.path().ancestors().any(excluded_directory);
    }
    !entry.file_name().to_string_lossy().starts_with('.')
        && (!entry.file_type().is_dir() || !excluded_directory(entry.path()))
}

impl Catalog {
    pub fn roots(&self) -> Result<Vec<Root>> {
        Ok(self
            .conn
            .prepare("SELECT id,path FROM roots ORDER BY id")?
            .query_map([], |r| {
                Ok(Root {
                    id: r.get(0)?,
                    path: r.get(1)?,
                })
            })?
            .collect::<rusqlite::Result<_>>()?)
    }
    pub fn develop_recipe(&self, id: i64) -> Result<(Option<String>, i64)> {
        let mut query = self.conn.prepare_cached(
            "SELECT d.recipe,coalesce(d.revision,0) FROM items i LEFT JOIN develop_edits d ON d.item_id=i.id WHERE i.id=?",
        )?;
        Ok(query.query_row([id], |row| {
            let recipe = match row.get_ref(0)? {
                rusqlite::types::ValueRef::Null => None,
                value => Some(workflow::decode_recipe(value)?),
            };
            Ok((recipe, row.get(1)?))
        })?)
    }
    /// A concurrent save must not mix the current recipe with another revision's undo stack.
    pub fn develop_snapshot<T>(
        &self, id: i64, mut parse: impl FnMut(&str) -> Result<T>,
    ) -> Result<DevelopSnapshot<T>> {
        let tx = self.conn.unchecked_transaction()?;
        let (recipe, revision) = self.develop_recipe(id)?;
        let raw = self.is_raw_photo(id)?;
        let settings = parse(recipe.as_deref().unwrap_or("{}"))?;
        let mut undo = Vec::new();
        if recipe.is_some() {
            // The newest history entry is the current recipe.
            let mut query = tx.prepare_cached(
                "SELECT recipe FROM develop_history WHERE item_id=? ORDER BY id DESC LIMIT 10 OFFSET 1",
            )?;
            let mut rows = query.query([id])?;
            while let Some(row) = rows.next()? {
                undo.push(parse(&workflow::decode_recipe(row.get_ref(0)?)?)?);
            }
            undo.reverse();
        }
        tx.commit()?;
        Ok(DevelopSnapshot { settings, revision, raw, undo })
    }

    pub fn save_develop_recipe(
        &mut self,
        id: i64,
        recipe: &str,
        expected_revision: i64,
    ) -> Result<i64> {
        self.save_develop_steps(
            id,
            &[HistoryEdit {
                recipe: recipe.into(),
                label: "現像設定".into(),
            }],
            expected_revision,
        )
    }
    pub fn develop_history(&self, id: i64, before: Option<i64>) -> Result<Vec<HistoryEntry>> {
        Ok(self.conn.prepare("SELECT id,label,created FROM develop_history WHERE item_id=? AND id<? ORDER BY id DESC LIMIT 11")?
            .query_map(params![id,before.unwrap_or(i64::MAX)], |row| Ok(HistoryEntry { id: row.get(0)?, label: row.get(1)?, created: row.get(2)? }))?
            .collect::<rusqlite::Result<_>>()?)
    }
    pub fn history_recipe(&self, id: i64, history_id: i64) -> Result<String> {
        Ok(self.conn.query_row(
            "SELECT recipe FROM develop_history WHERE item_id=? AND id=?",
            params![id, history_id],
            |row| workflow::decode_recipe(row.get_ref(0)?),
        )?)
    }
    pub fn save_develop_steps(
        &mut self,
        id: i64,
        steps: &[HistoryEdit],
        expected_revision: i64,
    ) -> Result<i64> {
        self.write_develop_steps(id, steps, expected_revision, false)
    }
    /// Replace the bounded undo chain and current state in the same revision commit.
    pub fn save_develop_undo(
        &mut self,
        id: i64,
        states: &[HistoryEdit],
        expected_revision: i64,
    ) -> Result<i64> {
        ensure!(
            !states.is_empty() && states.len() <= 11,
            "Invalid undo history"
        );
        self.write_develop_steps(id, states, expected_revision, true)
    }
    fn write_develop_steps(&mut self, id: i64, steps: &[HistoryEdit], expected_revision: i64, replace: bool) -> Result<i64> {
        // Check outside the savepoint so its first statement can acquire the writer lock.
        self.require_photo(id)?;
        Self::store_develop_steps(self.conn.savepoint()?, id, steps, expected_revision, replace)
    }
    fn store_develop_steps(
        transaction: rusqlite::Savepoint<'_>,
        id: i64,
        steps: &[HistoryEdit],
        expected_revision: i64,
        replace: bool,
    ) -> Result<i64> {
        ensure!(
            !steps.is_empty() && steps.len() <= 100,
            "Invalid history batch"
        );
        for step in steps {
            ensure!(
                step.recipe.len() <= 2_097_152 && step.label.len() <= 256,
                "History entry is too large"
            );
            let value: serde_json::Value = serde_json::from_str(&step.recipe)?;
            ensure!(
                value.is_object() && value["version"] == 1,
                "Invalid development recipe"
            );
        }
        let recipe = workflow::encode_recipe(&steps.last().unwrap().recipe)?;
        ensure!(
            (0..i64::MAX).contains(&expected_revision),
            "Invalid recipe revision"
        );
        // Ordinary callers retain the pre-edit state; UI callers supply their complete undo chain.
        if !replace {
            transaction.execute("INSERT INTO develop_history(item_id,recipe,label,created) SELECT ?,coalesce((SELECT recipe FROM develop_edits WHERE item_id=?),'{\"version\":1}'),'編集開始時の設定',? WHERE NOT EXISTS(SELECT 1 FROM develop_history WHERE item_id=?)",params![id,id,now(),id])?;
        }
        if expected_revision == 0 {
            ensure!(
                transaction.execute(
                    "INSERT OR IGNORE INTO develop_edits VALUES(?,?,1,?)",
                    params![id, recipe, now()]
                )? == 1,
                DevelopRevisionConflict
            );
        } else {
            ensure!(transaction.execute("UPDATE develop_edits SET recipe=?,revision=revision+1,updated=? WHERE item_id=? AND revision=?", params![recipe, now(), id, expected_revision])? == 1,
                DevelopRevisionConflict);
        }
        // Read history after the revision write has acquired the writer lock.
        let existing = if replace {
            transaction
                .prepare("SELECT id,recipe FROM develop_history WHERE item_id=? ORDER BY id")?
                .query_map([id], |row| {
                    Ok((
                        row.get::<_, i64>(0)?,
                        workflow::decode_recipe(row.get_ref(1)?)?,
                    ))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?
        } else {
            Vec::new()
        };
        let mut retained = Vec::with_capacity(steps.len());
        for (index, step) in steps.iter().enumerate() {
            if let Some((history_id, _)) = existing.iter().find(|(history_id, recipe)| {
                *history_id > retained.last().copied().unwrap_or(0) && *recipe == step.recipe
            }) {
                retained.push(*history_id);
                continue;
            }
            // The final step and develop_edits store identical bytes, including compressed masks.
            let encoded;
            let value = if index + 1 == steps.len() {
                &recipe
            } else {
                encoded = workflow::encode_recipe(&step.recipe)?;
                &encoded
            };
            transaction.prepare_cached(
                "INSERT INTO develop_history(item_id,recipe,label,created) VALUES(?,?,?,?)",
            )?.execute(params![id, value, step.label, now()])?;
            retained.push(transaction.last_insert_rowid());
        }
        for (history_id, _) in existing {
            if !retained.contains(&history_id) {
                transaction.execute(
                    "DELETE FROM develop_history WHERE item_id=? AND id=?",
                    params![id, history_id],
                )?;
            }
        }
        if !replace {
            transaction.execute("DELETE FROM develop_history WHERE item_id=? AND id NOT IN (SELECT id FROM develop_history WHERE item_id=? ORDER BY id DESC LIMIT 11)", params![id,id])?;
        }
        transaction.execute("INSERT INTO develop_preview_updates(item_id,revision,ready) VALUES(?,?,0) ON CONFLICT(item_id) DO UPDATE SET revision=excluded.revision,ready=0", params![id,expected_revision+1])?;
        transaction.commit()?;
        Ok(expected_revision + 1)
    }
    pub fn scan(
        &mut self,
        cancel: &AtomicBool,
        progress: impl FnMut(&ScanReport),
    ) -> Result<ScanReport> {
        self.scan_roots(self.roots()?, Path::new(""), cancel, progress)
    }
    pub fn scan_root(
        &mut self,
        root_id: i64,
        cancel: &AtomicBool,
        progress: impl FnMut(&ScanReport),
    ) -> Result<ScanReport> {
        self.scan_folder(root_id, Path::new(""), cancel, progress)
    }
    pub fn scan_folder(
        &mut self,
        root_id: i64,
        folder: &Path,
        cancel: &AtomicBool,
        progress: impl FnMut(&ScanReport),
    ) -> Result<ScanReport> {
        let root = self
            .roots()?
            .into_iter()
            .find(|root| root.id == root_id)
            .ok_or_else(|| anyhow::anyhow!("root not found"))?;
        ensure!(
            folder.components().all(|p| matches!(p, std::path::Component::Normal(_))),
            "Invalid catalog folder"
        );
        let folder: PathBuf = folder.components().collect();
        self.scan_roots(vec![root], &folder, cancel, progress)
    }
    fn scan_roots(
        &mut self,
        roots: Vec<Root>,
        folder: &Path,
        cancel: &AtomicBool,
        mut progress: impl FnMut(&ScanReport),
    ) -> Result<ScanReport> {
        let mut report = ScanReport::default();
        let scoped = !folder.as_os_str().is_empty();
        let mut changes = scan_moves::Changes::default();
        for root in &roots {
            if cancel.load(Ordering::Relaxed) {
                report.cancelled = true;
                break;
            }
            let mut args = Vec::new();
            let scope = root_scope(root.id, folder, &mut args)?;
            // The walk happens outside the write transaction, including on network volumes.
            let (last_id, generation): (i64, i64) = self.conn.query_row(
                "SELECT (SELECT coalesce(max(id),0) FROM items),generation FROM state",
                [], |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            let errors_before = report.errors.len();
            let selected_only: bool = self.conn.query_row("SELECT EXISTS(SELECT 1 FROM photo_only_roots WHERE root_id=?)", [root.id], |r| r.get(0))?;
            let mut directory = PathBuf::from(&root.path);
            if scoped {
                directory.push(folder);
                ensure!(
                    !selected_only && directory.is_dir() && directory.canonicalize()? == directory
                        && !directory.ancestors().any(excluded_directory),
                    "フォルダーを開けません：{}", directory.display()
                );
            }
            let location = match scan_moves::directory(&directory) {
                Ok(location) => location,
                Err(error) => {
                    report.errors.push(format!("{}: {error}", directory.display()));
                    continue;
                }
            };
            let files = if selected_only {
                self.selected_files(root, last_id, cancel, &mut report, &mut progress)?
            } else {
                let mut files = Vec::new();
                for entry in WalkDir::new(&directory)
                    .follow_links(false)
                    .follow_root_links(false)
                    .into_iter()
                    .filter_entry(is_original_entry)
                {
                    if cancel.load(Ordering::Relaxed) {
                        report.cancelled = true;
                        break;
                    }
                    let entry = match entry {
                        Ok(e) => e,
                        Err(e) => {
                            report.errors.push(e.to_string());
                            continue;
                        }
                    };
                    if !entry.file_type().is_file() {
                        continue;
                    }
                    report.visited += 1;
                    let p = entry.path();
                    let extension = photo_import::extension(p);
                    if !supported(&extension) {
                        continue;
                    }
                    match file_record(root, p, extension) {
                        Ok(f) => files.push(f),
                        Err(e) => report.errors.push(format!("{}: {e}", p.display())),
                    }
                    if report.visited.is_multiple_of(1000) {
                        progress(&report)
                    }
                }
                files
            };
            if report.cancelled {
                break;
            }
            let complete = report.errors.len() == errors_before;
            let tx = self
                .conn
                .transaction_with_behavior(TransactionBehavior::Immediate)?;
            // A folder import can merge or promote these roots while the filesystem is being read.
            if !same_scan_scope(&tx, root, selected_only)? {
                continue;
            }
            changes.concurrent = tx.query_row("SELECT generation!=? FROM state", [generation], |r| r.get(0))?;
            tx.execute_batch(
                "CREATE TEMP TABLE IF NOT EXISTS seen(id INTEGER PRIMARY KEY); DELETE FROM seen;",
            )?;
            let committed_counts = (report.indexed, report.unchanged);
            for (position, f) in files.into_iter().enumerate() {
                if cancel.load(Ordering::Relaxed) {
                    report.cancelled = true;
                    break;
                }
                let Some(id) = changes.index(&tx, root, &f, selected_only, &mut report)? else {
                    continue;
                };
                tx.prepare_cached("INSERT OR IGNORE INTO seen VALUES(?)")?
                    .execute([id])?;
                if (position + 1).is_multiple_of(1000) {
                    progress(&report);
                }
            }
            if cancel.load(Ordering::Relaxed) {
                report.cancelled = true;
            }
            if report.cancelled {
                (report.indexed, report.unchanged) = committed_counts;
                tx.rollback()?;
                break;
            }
            ensure!(scan_moves::directory(&directory).is_ok_and(|current| location == current),
                "走査中にフォルダーが移動または変更されました。再読み込みしてください。");
            let mut changed = report.indexed > committed_counts.0 || changes.missing.len() != report.missing;
            if complete {
                args.push(last_id.into());
                let unseen = format!("{scope} AND id<=? AND missing=0 AND missing!=2 AND id NOT IN(SELECT id FROM seen)");
                if changes.concurrent {
                    // A concurrent rename keeps the same ID. Protect the new location
                    // if the walker had already passed that directory.
                    let mut check = tx.prepare(&format!("SELECT id,path FROM items WHERE {unseen}"))?;
                    let mut rows = check.query(params_from_iter(&args))?;
                    while let Some(row) = rows.next()? {
                        if Path::new(&root.path).join(row.get_ref(1)?.as_str()?).try_exists().unwrap_or(true) {
                            tx.prepare_cached("INSERT OR IGNORE INTO seen VALUES(?)")?.execute([row.get::<_, i64>(0)?])?;
                        }
                    }
                }
                let mut mark = tx.prepare(&format!("UPDATE items SET missing=1 WHERE {unseen} RETURNING id"))?;
                for id in mark.query_map(params_from_iter(args), |row| row.get(0))? {
                    changes.missing.insert(id?);
                    changed = true;
                }
            }
            report.missing = changes.missing.len();
            if changed {
                tx.execute("UPDATE state SET generation=generation+1", [])?;
            }
            tx.commit()?;
            progress(&report);
            if scoped {
                report.ids = Some(self.conn.prepare("SELECT id FROM seen ORDER BY id")?
                    .query_map([], |row| row.get(0))?.collect::<rusqlite::Result<_>>()?);
            }
        }
        Ok(report)
    }
    pub fn annotate(&mut self, ids: &[i64], annotation: &Annotation) -> Result<()> {
        self.patch_annotations(
            ids,
            &AnnotationPatch {
                tags: Some(annotation.tags.clone()),
                rating: Some(annotation.rating),
                memo: Some(annotation.memo.clone()),
            },
        )
    }
    /// Omitted fields retain their per-photo values, in the same atomic transaction.
    pub fn patch_annotations(&mut self, ids: &[i64], patch: &AnnotationPatch) -> Result<()> {
        ensure!(ids.len() <= 500, "annotation exceeds size limit");
        ensure!(
            patch.rating.is_none_or(|rating| rating <= 5),
            "rating must be 0..5"
        );
        if let Some(tags) = &patch.tags {
            ensure!(
                tags.len() <= 100
                    && tags
                        .iter()
                        .all(|tag| tag.len() <= 256 && !tag.contains('\0')),
                "Invalid tags"
            );
        }
        if let Some(memo) = &patch.memo {
            ensure!(
                memo.len() <= 1024 * 1024 && !memo.contains('\0'),
                "Invalid memo"
            );
        }
        let tags = patch.tags.as_ref().map(|tags| {
            let mut seen = HashSet::new();
            tags.iter()
                .map(|tag| tag.trim())
                .filter(|tag| !tag.is_empty())
                .filter(|tag| seen.insert(normalize(tag)))
                .map(str::to_owned)
                .collect::<Vec<_>>()
        });
        let tags_json = tags.as_ref().map(serde_json::to_string).transpose()?;
        let norm_tags = tags
            .as_ref()
            .map(|tags| tags.iter().map(|tag| normalize(tag)).collect::<Vec<_>>());
        let search_tags = norm_tags.as_ref().map(|tags| tags.join("\n"));
        let search_memo = patch.memo.as_ref().map(|memo| normalize(memo));
        let tx = self.conn.transaction()?;
        for id in ids {
            ensure!(tx.prepare_cached(
                "UPDATE items SET tags=coalesce(?,tags),tags_norm=coalesce(?,tags_norm),rating=coalesce(?,rating),memo=coalesce(?,memo),memo_norm=coalesce(?,memo_norm) WHERE id=?"
            )?.execute(
                params![tags_json, search_tags, patch.rating, patch.memo, search_memo, id]
            )? == 1, "item not found: {id}");
            if let Some(tags) = &norm_tags {
                tx.prepare_cached("DELETE FROM item_tags WHERE item_id=?")?.execute([id])?;
                for tag in tags {
                    tx.prepare_cached("INSERT INTO item_tags VALUES(?,?)")?.execute(params![id, tag])?;
                }
            }
        }
        if !ids.is_empty() {
            tx.execute("UPDATE state SET generation=generation+1", [])?;
        }
        tx.commit()?;
        Ok(())
    }
    /// Resolve only the location columns; large notes/tags must never delay image requests.
    pub fn source_path(&self, id: i64) -> Result<PathBuf> {
        Ok(self.source_file(id)?.path)
    }

    pub fn source_file(&self, id: i64) -> Result<SourceFile> {
        Ok(self.current_source(id, false)?.0)
    }

    fn unedited(&self, id: i64) -> Result<bool> {
        Ok(self.conn.prepare_cached(
            "SELECT 1 FROM items WHERE id=?1 AND rating=0 AND flag=0 AND label=''
             AND memo='' AND tags='[]'
             AND NOT EXISTS(SELECT 1 FROM develop_edits WHERE item_id=?1)
             AND NOT EXISTS(SELECT 1 FROM develop_history WHERE item_id=?1)
             AND NOT EXISTS(SELECT 1 FROM saved_recipes WHERE item_id=?1)",
        )?.exists([id])?)
    }

    fn source_with_stamp(&self, id: i64) -> Result<(PathBuf, FileStamp)> {
        let (source, stamp, _) = self.current_source(id, false)?;
        Ok((source.path, stamp))
    }

    pub fn original(&self, id: i64) -> Result<Original> {
        let (original, missing, extension) = self.conn.prepare_cached(
            "SELECT r.path,i.path,i.missing,i.extension,i.size,i.modified,i.identity
             FROM items i JOIN roots r ON r.id=i.root_id WHERE i.id=?",
        )?.query_row([id], |row| {
            Ok((Original { root: row.get(0)?, path: row.get(1)?,
                stamp: (row.get(4)?, row.get(5)?, row.get(6)?) },
                row.get::<_, bool>(2)?, row.get::<_, String>(3)?))
        })?;
        ensure!(supported(&extension), "写真ライブラリの対応形式ではありません。");
        ensure!(!missing, "ファイルが見つかりません。再走査してください。");
        Ok(original)
    }
    pub fn require_photo(&self, id: i64) -> Result<()> {
        let mut query = self.conn.prepare_cached("SELECT 1 FROM items WHERE id=?")?;
        ensure!(query.exists([id])?, "Photo is not in this catalog");
        Ok(())
    }

    pub fn detail(&self, id: i64) -> Result<Detail> {
        Ok(self.conn.query_row(
            &format!("SELECT {COLUMNS},tags,memo FROM items WHERE id=?"),
            [id],
            |r| {
                Ok(Detail {
                    item: read_item(r)?,
                    tags: serde_json::from_str(&r.get::<_, String>(12)?).map_err(|e| {
                        rusqlite::Error::FromSqlConversionFailure(
                            12,
                            rusqlite::types::Type::Text,
                            Box::new(e),
                        )
                    })?,
                    memo: r.get(13)?,
                })
            },
        )?)
    }
    fn query_generation(&self, q: &Query) -> Result<i64> {
        let mut sql = String::from("SELECT generation");
        if q.photo_color.is_some() {
            sql.push_str(" + (SELECT generation FROM color_index_state WHERE id=1)");
        }
        if q.metadata.values().any(|values| !values.is_empty()) {
            sql.push_str(" + (SELECT generation FROM metadata_index_state WHERE id=1)");
        }
        sql.push_str(" FROM state WHERE id=1");
        Ok(self.conn.prepare_cached(&sql)?.query_row([], |r| r.get(0))?)
    }
    pub fn count(&self, q: &Query) -> Result<i64> {
        // A one-off selection check must not displace the paginated color search.
        if let Some(rgb) = q.photo_color && q.ids.is_empty() {
            let tx = self.conn.unchecked_transaction()?;
            photo_colors::rank(&tx, q, rgb, self.query_generation(q)?)?;
            let count = tx.query_row("SELECT count(*) FROM temp.color_rank", [], |r| r.get(0))?;
            tx.commit()?;
            return Ok(count);
        }
        let (sql, args) = filter(q)?;
        Ok(self.conn.prepare_cached(&format!("SELECT count(*) FROM items WHERE {sql}"))?
            .query_row(params_from_iter(args), |r| r.get(0))?)
    }
    /// Build folder counts from the catalog without touching mounted drives.
    pub fn folders(&self) -> Result<Vec<Folder>> {
        let (sql, args) = filter(&Query::default())?;
        let mut statement = self
            .conn
            .prepare(&format!("SELECT root_id,path FROM items WHERE {sql}"))?;
        let rows = statement.query_map(params_from_iter(args), |row| {
            Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
        })?;
        let mut counts = BTreeMap::new();
        for row in rows {
            let (root_id, path) = row?;
            let mut directory = Path::new(&path).parent();
            while let Some(parent) = directory {
                *counts
                    .entry((root_id, parent.to_string_lossy().into_owned()))
                    .or_insert(0) += 1;
                directory = parent.parent();
            }
        }
        Ok(counts
            .into_iter()
            .map(|((root_id, path), count)| Folder {
                root_id,
                path,
                count,
            })
            .collect())
    }
    pub fn page(&self, q: &Query, limit: usize, cursor: Option<&Cursor>) -> Result<Page> {
        Ok(self.read_page(q, limit, cursor, None)?.0)
    }

    pub fn page_with_adjustments(
        &self,
        q: &Query,
        limit: usize,
        cursor: Option<&Cursor>,
        adjusted: impl Fn(&str) -> bool,
    ) -> Result<(Page, Vec<i64>)> {
        self.read_page(q, limit, cursor, Some(&adjusted))
    }

    fn read_page(
        &self,
        q: &Query,
        limit: usize,
        cursor: Option<&Cursor>,
        adjusted: Option<&dyn Fn(&str) -> bool>,
    ) -> Result<(Page, Vec<i64>)> {
        ensure!((1..=500).contains(&limit), "page size must be 1..500");
        let tx = self.conn.unchecked_transaction()?;
        let generation = self.query_generation(q)?;
        if let Some(c) = cursor {
            ensure!(c.generation == generation && c.query == *q, "stale or incompatible cursor; restart pagination");
        }
        let (source, col, tie, mut sql, mut args) = if let Some(rgb) = q.photo_color {
            photo_colors::rank(&tx, q, rgb, generation)?;
            ("temp.color_rank ranked CROSS JOIN items ON items.id=ranked.photo_id", "ranked.score", "ranked.photo_id", "1".into(), Vec::new())
        } else {
            let (condition, args) = filter(q)?;
            ("items", q.sort.column(), "id", condition, args)
        };
        let descending = q.photo_color.is_none() && q.descending;
        let direction = if descending { "DESC" } else { "ASC" };
        if let Some(c) = cursor {
            let key = match q.sort {
                _ if q.photo_color.is_some() => {
                    Value::Integer(c.key.as_i64().context("invalid color cursor")?)
                }
                Sort::Name => Value::Text(
                    c.key
                        .as_str()
                        .ok_or_else(|| anyhow::anyhow!("invalid cursor key"))?
                        .to_owned(),
                ),
                Sort::Modified if let Some(key) = c.key.as_str() => {
                    Value::Integer(key.parse().context("invalid cursor key")?)
                }
                _ => Value::Integer(
                    c.key
                        .as_i64()
                        .ok_or_else(|| anyhow::anyhow!("invalid cursor key"))?,
                ),
            };
            sql.push_str(&format!(
                " AND ({col},{tie}) {} (?,?)",
                if descending { "<" } else { ">" }
            ));
            args.push(key);
            args.push(Value::Integer(c.id));
        }
        args.push(Value::Integer((limit + 1) as i64));
        let recipe = if adjusted.is_some() {
            ", (SELECT recipe FROM develop_edits WHERE item_id=items.id) AS saved_recipe"
        } else {
            ""
        };
        let statement = format!(
            "SELECT {COLUMNS}, {col} AS sort_key{recipe} FROM {source} WHERE {sql} ORDER BY sort_key {direction},{tie} {direction} LIMIT ?"
        );
        let mut next = None;
        let mut items = Vec::with_capacity(limit);
        let mut adjusted_ids = Vec::new();
        {
            let mut stmt = tx.prepare_cached(&statement)?;
            let mut rows = stmt.query(params_from_iter(args))?;
            while let Some(row) = rows.next()? {
                let item = read_item(row)?;
                let id = item.id;
                if let Some(adjusted) = adjusted {
                    let value = row.get_ref("saved_recipe")?;
                    // A damaged recipe still counts as a saved edit.
                    if value != rusqlite::types::ValueRef::Null
                        && workflow::decode_recipe(value).map_or(true, |recipe| adjusted(&recipe))
                    {
                        adjusted_ids.push(id);
                    }
                }
                items.push(item);
                if items.len() == limit {
                    // Seek from the exact stored key, even if filename normalization has changed.
                    let key = match (q.photo_color, q.sort) {
                        (None, Sort::Name) => row.get::<_, String>("sort_key")?.into(),
                        // Nanoseconds must survive a JavaScript JSON round trip.
                        (None, Sort::Modified) => row.get::<_, i64>("sort_key")?.to_string().into(),
                        _ => row.get::<_, i64>("sort_key")?.into(),
                    };
                    if rows.next()?.is_some() {
                        next = Some(Cursor {
                            generation,
                            query: q.clone(),
                            key,
                            id,
                        });
                    }
                    break;
                }
            }
        }
        tx.commit()?;
        Ok((
            Page {
                items,
                next,
                generation,
            },
            adjusted_ids,
        ))
    }
    pub fn check(&self) -> Result<()> {
        let result: String = self
            .conn
            .query_row("PRAGMA integrity_check", [], |r| r.get(0))?;
        ensure!(result == "ok", "database integrity: {result}");
        self.conn.execute(
            "INSERT INTO search(search,rank) VALUES('integrity-check',1)",
            [],
        )?;
        Ok(())
    }
}
const COLUMNS: &str =
    "id,root_id,path,name,extension,size,modified,added,missing,rating,flag,label";
fn read_item(r: &rusqlite::Row<'_>) -> rusqlite::Result<Item> {
    Ok(Item {
        id: r.get(0)?,
        root_id: r.get(1)?,
        path: r.get(2)?,
        name: r.get(3)?,
        extension: r.get(4)?,
        size: r.get(5)?,
        modified: r.get(6)?,
        added: r.get(7)?,
        missing: r.get(8)?,
        rating: r.get(9)?,
        flag: r.get(10)?,
        label: r.get(11)?,
    })
}
fn root_scope(root_id: i64, folder: &Path, args: &mut Vec<Value>) -> Result<&'static str> {
    args.push(root_id.into());
    if folder.as_os_str().is_empty() {
        return Ok("root_id=?");
    }
    // The next ASCII character after the separator bounds the prefix in the (root_id,path) index.
    let folder = folder.to_str().context("non-UTF8 folder")?;
    let separator = std::path::MAIN_SEPARATOR;
    let end = char::from(separator as u8 + 1);
    args.push(format!("{folder}{separator}").into());
    args.push(format!("{folder}{end}").into());
    Ok("root_id=? AND path>=? AND path<?")
}

fn filter(q: &Query) -> Result<(String, Vec<Value>)> {
    ensure!(
        !q.text.contains('\0') && q.tags.iter().all(|t| !t.contains('\0')),
        "NUL characters are not supported"
    );
    ensure!(q.rating.is_none_or(|r| r <= 5), "rating must be 0..5");
    let mut conditions = vec![if q.include_missing {
        "1=1".to_owned()
    } else {
        "missing=0".to_owned()
    }];
    let mut args = Vec::new();
    ensure!(
        q.ids.len() <= 10000 && q.ids.iter().all(|id| *id > 0),
        "Invalid photo IDs"
    );
    if !q.ids.is_empty() {
        // Keep the 10,000-photo selection within SQLite's bound-parameter budget.
        conditions.push("id IN (SELECT value FROM json_each(?))".into());
        args.push(Value::Text(serde_json::to_string(&q.ids)?));
    }
    let text = normalize(&q.text);
    let terms = text.split_whitespace();
    let long: Vec<String> = terms
        .clone()
        .filter(|t| t.chars().nth(2).is_some())
        .map(|t| format!("\"{}\"", t.replace('"', "\"\"")))
        .collect();
    if !long.is_empty() {
        conditions.push("id IN (SELECT rowid FROM search WHERE search MATCH ?)".into());
        args.push(Value::Text(long.join(" AND ")));
    }
    for term in terms {
        args.push(Value::Text(term.into()));
        let n = args.len();
        conditions.push(format!("(instr(name_norm,?{n}) OR instr(tags_norm,?{n}) OR instr(memo_norm,?{n}))"));
    }
    if !q.extensions.is_empty() {
        ensure!(q.extensions.len() <= 32, "too many extensions");
        conditions.push(format!(
            "extension IN ({})",
            vec!["?"; q.extensions.len()].join(",")
        ));
        args.extend(
            q.extensions
                .iter()
                .map(|s| Value::Text(s.trim_start_matches('.').to_lowercase())),
        );
    }
    ensure!(
        ["", "eq", "gte", "lte"].contains(&q.rating_mode.as_str()),
        "Invalid rating mode"
    );
    if let Some(rating) = q.rating {
        let op = match q.rating_mode.as_str() {
            "gte" => ">=",
            "lte" => "<=",
            _ => "=",
        };
        conditions.push(format!("rating{op}?"));
        args.push(Value::Integer(rating.into()));
    }
    ensure!(
        q.flags.len() <= 3 && q.flags.iter().all(|v| (-1..=1).contains(v)),
        "Invalid flags"
    );
    if !q.flags.is_empty() {
        conditions.push(format!("flag IN ({})", vec!["?"; q.flags.len()].join(",")));
        args.extend(q.flags.iter().map(|v| Value::Integer((*v).into())));
    }
    ensure!(q.labels.len() <= 6, "Too many labels");
    if !q.labels.is_empty() {
        conditions.push(format!(
            "label IN ({})",
            vec!["?"; q.labels.len()].join(",")
        ));
        args.extend(q.labels.iter().cloned().map(Value::Text));
    }
    for (field, values) in &q.metadata {
        ensure!(
            ["date", "camera", "lens", "iso", "aperture", "focal"].contains(&field.as_str())
                && values.len() <= 64,
            "Invalid metadata filter"
        );
        if values.is_empty() {
            continue;
        }
        let mut clauses = Vec::new();
        for value in values {
            if field == "date" && !value.is_empty() {
                clauses.push("substr(date,1,length(?))=?".to_string());
                args.push(Value::Text(value.clone()));
            } else {
                clauses.push(format!("{field}=?"));
            }
            args.push(Value::Text(value.clone()));
        }
        // Facets include unindexed or stale photos in the empty ("unknown") bucket.
        let unknown = i32::from(values.iter().any(String::is_empty));
        conditions.push(format!(
            "coalesce((SELECT ({}) FROM photo_metadata m WHERE m.item_id=items.id AND m.source_size=items.size AND m.source_modified=items.modified AND (m.source_identity IS NULL OR m.source_identity=items.identity)),{unknown})",
            clauses.join(" OR ")
        ));
    }
    ensure!(
        q.folder.is_none() || q.root_id.is_some(),
        "folder filtering requires a root"
    );
    if let Some(root_id) = q.root_id {
        let folder = q.folder.as_deref().unwrap_or_default();
        ensure!(
            !folder.contains('\0')
                && Path::new(folder)
                    .components()
                    .all(|part| matches!(part, std::path::Component::Normal(_))),
            "folder must be a relative directory without parent components"
        );
        let folder: PathBuf = Path::new(folder).components().collect();
        if !q.include_missing && !folder.as_os_str().is_empty() {
            // Match the partial location index so a subfolder doesn't scan the whole root.
            conditions.push("missing!=2".into());
        }
        conditions.push(root_scope(root_id, &folder, &mut args)?.into());
    }
    for (op, value) in [(">=", q.added_from), ("<=", q.added_to)] {
        if let Some(v) = value {
            conditions.push(format!("added{op}?"));
            args.push(Value::Integer(v));
        }
    }
    for tag in &q.tags {
        conditions.push("id IN (SELECT item_id FROM item_tags WHERE tag=?)".into());
        args.push(Value::Text(normalize(tag.trim())));
    }
    // Only repository constants go into this clause. User extensions are bound above.
    // Check it after narrower filters so legacy assets stay hidden without binding
    // the entire format list on every page.
    static PHOTOS: std::sync::LazyLock<String> = std::sync::LazyLock::new(|| {
        format!("extension IN ('{}')", SUPPORTED_EXTENSIONS.join("','"))
    });
    conditions.push(PHOTOS.clone());
    if let Some(rgb) = q.photo_color {
        conditions.push(format!("{} IS NOT NULL", photo_colors::score_sql(rgb)));
    }
    ensure!(args.len() < 900, "too many query parameters");
    Ok((conditions.join(" AND "), args))
}
#[derive(Clone)]
struct FileRecord {
    path: String,
    name: String,
    extension: String,
    size: i64,
    modified: i64,
    identity: String,
}
fn same_scan_scope(tx: &Transaction<'_>, root: &Root, selected_only: bool) -> Result<bool> {
    Ok(tx.prepare_cached(
        "SELECT EXISTS(SELECT 1 FROM roots WHERE id=?1 AND path=?2 AND
         EXISTS(SELECT 1 FROM photo_only_roots WHERE root_id=?1)=?3)",
    )?.query_row(params![root.id, root.path, selected_only], |row| row.get(0))?)
}

fn insert_file(tx: &Transaction<'_>, root_id: i64, f: &FileRecord) -> Result<i64> {
    tx.prepare_cached("INSERT INTO items(root_id,path,name,name_norm,extension,size,modified,added,identity) VALUES(?,?,?,?,?,?,?,?,?)")?
        .execute(params![root_id,f.path,f.name,normalize(&f.name),f.extension,f.size,f.modified,now(),f.identity])?;
    Ok(tx.last_insert_rowid())
}
fn file_record(root: &Root, p: &Path, extension: String) -> Result<FileRecord> {
    let (size, modified, identity) = file_stamp(p)?;
    let path = p
        .strip_prefix(&root.path)?
        .to_str()
        .ok_or_else(|| anyhow::anyhow!("non-UTF8 filename"))?
        .to_owned();
    let name = p.file_name().and_then(|s| s.to_str()).unwrap().to_owned();
    Ok(FileRecord { path, name, extension, size, modified, identity })
}

fn file_stamp(path: &Path) -> Result<FileStamp> {
    Ok(FileVersion::read(path)?.stamp(path)?)
}

#[cfg(test)]
mod development_tests {
    use super::*;
    #[test]
    fn cursors_follow_stored_sort_keys_and_ties_in_both_directions() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let catalog = Catalog::open(dir.path().join("catalog.db"))?;
        let root = catalog.add_root(dir.path())?;
        // A catalog created with older normalization rules can have different stored keys.
        for (name, key) in [("a.jpg", "z"), ("b.jpg", "b"), ("c.jpg", "a")] {
            catalog.conn.execute(
                "INSERT INTO items(root_id,path,name,name_norm,extension,size,modified,added,identity)
                 VALUES(?1,?2,?2,?3,'jpg',1,1700000000000000001,1,?2)",
                params![root.id, name, key],
            )?;
        }
        for sort in [Sort::Name, Sort::Added, Sort::Modified, Sort::Size] {
            for descending in [false, true] {
                let query = Query { sort, descending, ..Default::default() };
                let mut cursor = None;
                for item in catalog.page(&query, 3, None)?.items {
                    let page = catalog.page(&query, 1, cursor.as_ref())?;
                    assert_eq!(page.items, [item]);
                    cursor = page.next;
                    if sort == Sort::Modified && let Some(next) = &cursor {
                        assert_eq!(next.key, "1700000000000000001");
                    }
                }
                assert!(cursor.is_none());
            }
        }
        Ok(())
    }

    #[test]
    fn unavailable_photo_location_explains_how_to_reconnect() {
        let directory = tempfile::tempdir().unwrap();
        let photos = directory.path().join("photos");
        std::fs::create_dir(&photos).unwrap();
        let photo = photos.join("sample.jpg");
        std::fs::write(&photo, b"photo").unwrap();
        let mut catalog = Catalog::open(directory.path().join("catalog.db")).unwrap();
        let root = catalog.add_root(&photos).unwrap();
        catalog.scan(&AtomicBool::new(false), |_| {}).unwrap();
        let id = catalog.page(&Query::default(), 1, None).unwrap().items[0].id;
        std::fs::remove_file(&photo).unwrap();
        assert!(
            catalog
                .source_path(id)
                .unwrap_err()
                .to_string()
                .contains("元の写真にアクセスできません")
        );
        std::fs::remove_dir(&photos).unwrap();
        let message = catalog.source_path(id).unwrap_err().to_string();
        assert!(message.contains("ドライブ・共有フォルダの接続を確認"));
        assert!(message.contains(&root.path));
        std::fs::create_dir(&photos).unwrap();
        std::fs::write(&photo, b"photo").unwrap();
        assert_eq!(
            catalog.source_path(id).unwrap(),
            std::fs::canonicalize(photo).unwrap()
        );
    }
    #[test]
    fn foreign_catalogs_are_rejected_without_modification() {
        let directory = tempfile::tempdir().unwrap();
        for (name, sql) in [
            (
                "lightroom.lrcat",
                "CREATE TABLE Adobe_images(id_local INTEGER PRIMARY KEY);",
            ),
            (
                "other.db",
                "PRAGMA application_id=42; CREATE TABLE photos(id INTEGER);",
            ),
            (
                "unrelated.db",
                "PRAGMA user_version=3; CREATE TABLE photos(id INTEGER);",
            ),
        ] {
            let path = directory.path().join(name);
            Connection::open(&path).unwrap().execute_batch(sql).unwrap();
            let before = std::fs::read(&path).unwrap();
            assert!(Catalog::open(&path).is_err());
            assert_eq!(std::fs::read(&path).unwrap(), before);
            assert!(!directory.path().join(format!("{name}-wal")).exists());
        }
    }

    #[test]
    fn catalog_copy_contains_committed_edits_without_originals_or_wal() {
        let directory = tempfile::tempdir().unwrap();
        let photos = directory.path().join("photos");
        std::fs::create_dir(&photos).unwrap();
        let original = photos.join("a.jpg");
        std::fs::write(&original, b"unchanged photo").unwrap();
        let database = directory.path().join("catalog.db");
        let mut catalog = Catalog::open(&database).unwrap();
        catalog.add_root(&photos).unwrap();
        catalog.scan(&AtomicBool::new(false), |_| {}).unwrap();
        let id = catalog.page(&Query::default(), 1, None).unwrap().items[0].id;
        let recipe = r#"{"version":1,"exposure":1.25}"#;
        catalog.save_develop_recipe(id, recipe, 0).unwrap();
        catalog
            .annotate(
                &[id],
                &Annotation {
                    rating: 4,
                    tags: vec!["作品".into()],
                    memo: "メモ".into(),
                },
            )
            .unwrap();
        assert!(directory.path().join("catalog.db-wal").exists());
        let backup = directory.path().join("copy.openroom");
        catalog.backup(&backup).unwrap();
        assert!(!directory.path().join("copy.openroom-wal").exists());
        assert!(!directory.path().join("copy.openroom-shm").exists());
        let saved_bytes = std::fs::read(&backup).unwrap();
        assert!(catalog.backup(&backup).is_err());
        assert!(catalog.backup(&original).is_err());
        assert_eq!(std::fs::read(&backup).unwrap(), saved_bytes);
        assert_eq!(std::fs::read(&original).unwrap(), b"unchanged photo");

        // Copy just the catalog file; no sibling WAL or cache is needed for restoration.
        let restored_directory = tempfile::tempdir().unwrap();
        let restored_path = restored_directory.path().join("restored.openroom");
        std::fs::copy(&backup, &restored_path).unwrap();
        let restored = Catalog::open(&restored_path).unwrap();
        assert_eq!(
            restored.develop_recipe(id).unwrap(),
            (Some(recipe.into()), 1)
        );
        assert_eq!(restored.detail(id).unwrap().tags, vec!["作品"]);
        assert_eq!(restored.detail(id).unwrap().item.rating, 4);
        assert_eq!(restored.detail(id).unwrap().memo, "メモ");
        restored.check().unwrap();
        assert!(restored.develop_recipe(id + 100).is_err());
        drop(restored);
        assert_eq!(
            std::fs::read_dir(restored_directory.path())
                .unwrap()
                .count(),
            1
        );

        drop(catalog);
        let legacy = Connection::open(&database).unwrap();
        legacy
            .execute_batch(
                "DROP TABLE develop_history; DROP TABLE saved_recipes; DROP TRIGGER invalidate_legacy_metadata; DROP TABLE photo_metadata; DROP INDEX items_flag_rating; DROP INDEX items_label; ALTER TABLE items DROP COLUMN flag; ALTER TABLE items DROP COLUMN label; PRAGMA application_id=0; PRAGMA user_version=3;",
            )
            .unwrap();
        drop(legacy);
        let migrated = Catalog::open(&database).unwrap();
        for suffix in ["before-previews.openroom", "before-history-limit.openroom"] {
            let backup = directory.path().join(format!("catalog.db.{suffix}"));
            let original = Connection::open_with_flags(backup, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
            assert_eq!(original.query_row("PRAGMA user_version", [], |row| row.get::<_, i64>(0)).unwrap(), 3);
        }
        let migrated_history = migrated.develop_history(id, None).unwrap();
        assert_eq!(migrated_history.len(), 1);
        assert_eq!(migrated_history[0].label, "移行時の設定");
        assert_eq!(
            migrated.history_recipe(id, migrated_history[0].id).unwrap(),
            recipe
        );
        assert_eq!(
            migrated.develop_recipe(id).unwrap(),
            (Some(recipe.into()), 1)
        );
        assert_eq!(
            migrated
                .conn
                .query_row("PRAGMA application_id", [], |r| r.get::<_, i64>(0))
                .unwrap(),
            CATALOG_APPLICATION_ID
        );
        assert_eq!(
            migrated
                .conn
                .query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0))
                .unwrap(),
            12
        );
    }

    #[test]
    fn editor_reads_one_revision_even_if_another_connection_saves_during_load() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("catalog.db");
        let raw = dir.path().join("test.nef");
        std::fs::write(&raw, b"raw")?;
        let mut writer = Catalog::open(&path)?;
        writer.import_photos(&[raw])?;
        let id = writer.preview_items(None, 0)?[0];
        let reader = Catalog::open(&path)?;
        let empty = reader.develop_snapshot(id, |recipe| Ok(recipe.to_owned()))?;
        assert!(empty.raw && empty.revision == 0 && empty.undo.is_empty());
        let before = r#"{"version":1,"exposure":1}"#;
        let after = r#"{"version":1,"exposure":2}"#;
        writer.save_develop_recipe(id, before, 0)?;
        let snapshot = reader.develop_snapshot(id, |recipe| {
            if recipe == before {
                writer.save_develop_recipe(id, after, 1)?;
            }
            Ok(recipe.to_owned())
        })?;
        assert_eq!(snapshot.settings, before);
        assert_eq!(snapshot.revision, 1);
        assert_eq!(snapshot.undo, [r#"{"version":1}"#]);
        let next = reader.develop_snapshot(id, |recipe| Ok(recipe.to_owned()))?;
        assert_eq!(next.settings, after);
        assert_eq!(next.revision, 2);
        assert_eq!(next.undo, [r#"{"version":1}"#, before]);
        Ok(())
    }

    #[test]
    fn history_migration_backs_up_and_keeps_ten_undo_states() {
        let dir = tempfile::tempdir().unwrap();
        let photos = dir.path().join("photos");
        std::fs::create_dir(&photos).unwrap();
        std::fs::write(photos.join("a.jpg"), b"original").unwrap();
        let path = dir.path().join("catalog.db");
        let mut catalog = Catalog::open(&path).unwrap();
        catalog.add_root(&photos).unwrap();
        catalog.scan(&AtomicBool::new(false), |_| {}).unwrap();
        let id = catalog.page(&Query::default(), 1, None).unwrap().items[0].id;
        catalog
            .save_develop_recipe(id, r#"{"version":1,"exposure":2}"#, 0)
            .unwrap();
        catalog
            .conn
            .execute("DELETE FROM develop_history", [])
            .unwrap();
        for index in 0..=20 {
            catalog.conn.execute("INSERT INTO develop_history(item_id,recipe,label,created) VALUES(?,?,'test',0)", params![id, format!(r#"{{"version":1,"exposure":{}}}"#, index as f32 / 10.)]).unwrap();
        }
        catalog
            .conn
            .execute_batch("DROP TABLE develop_preview_updates; PRAGMA user_version=8;")
            .unwrap();
        drop(catalog);
        let mut catalog = Catalog::open(&path).unwrap();
        let backup =
            Connection::open(dir.path().join("catalog.db.before-history-limit.openroom")).unwrap();
        assert_eq!(
            backup
                .query_row("SELECT count(*) FROM develop_history", [], |r| r
                    .get::<_, i64>(0))
                .unwrap(),
            21
        );
        let history = catalog.develop_history(id, None).unwrap();
        assert_eq!(history.len(), 11);
        let chain: Vec<_> = history
            .iter()
            .rev()
            .map(|row| HistoryEdit {
                recipe: catalog.history_recipe(id, row.id).unwrap(),
                label: row.label.clone(),
            })
            .collect();
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&chain[0].recipe).unwrap()["exposure"],
            1.
        );
        let snapshot = catalog.develop_snapshot(id, |json| Ok(json.to_owned())).unwrap();
        assert_eq!(snapshot.undo, chain[..10].iter().map(|step| step.recipe.as_str()).collect::<Vec<_>>());
        // Undo removes the current state instead of appending a new "undo" operation.
        catalog.save_develop_undo(id, &chain[..10], 1).unwrap();
        assert_eq!(catalog.develop_history(id, None).unwrap().len(), 10);
        assert_eq!(
            catalog.develop_history(id, None).unwrap()[0].id,
            history[1].id
        );
        assert!(catalog.save_develop_undo(id, &chain[..1], 1).is_err());
        assert_eq!(catalog.develop_history(id, None).unwrap().len(), 10);
        drop(catalog);
        let reopened = Catalog::open(&path).unwrap();
        assert_eq!(
            reopened.develop_recipe(id).unwrap().0.unwrap(),
            chain[9].recipe
        );
        assert_eq!(std::fs::read(photos.join("a.jpg")).unwrap(), b"original");
    }

    #[test]
    fn history_is_atomic_persistent_bounded_and_included_in_backup() {
        let directory = tempfile::tempdir().unwrap();
        let photos = directory.path().join("photos");
        std::fs::create_dir(&photos).unwrap();
        std::fs::write(photos.join("a.jpg"), b"original").unwrap();
        let database = directory.path().join("catalog.db");
        let mut catalog = Catalog::open(&database).unwrap();
        catalog.add_root(&photos).unwrap();
        catalog.scan(&AtomicBool::new(false), |_| {}).unwrap();
        let id = catalog.page(&Query::default(), 1, None).unwrap().items[0].id;
        let steps: Vec<_> = (1..=3)
            .map(|value| HistoryEdit {
                recipe: format!(r#"{{"version":1,"exposure":{value}}}"#),
                label: "露光量".into(),
            })
            .collect();
        assert_eq!(catalog.save_develop_steps(id, &steps, 0).unwrap(), 1);
        assert_eq!(catalog.develop_history(id, None).unwrap().len(), 4);
        assert!(catalog.save_develop_steps(id, &steps, 0).is_err());
        assert_eq!(
            catalog.develop_history(id, None).unwrap().len(),
            4,
            "failed writes must not append history"
        );
        let initial = catalog
            .develop_history(id, None)
            .unwrap()
            .last()
            .unwrap()
            .id;
        let recipe = catalog.history_recipe(id, initial).unwrap();
        assert_eq!(recipe, r#"{"version":1}"#);
        assert!(catalog.history_recipe(id + 1, initial).is_err());
        catalog.save_develop_recipe(id, &recipe, 1).unwrap();
        for revision in 2..207 {
            catalog
                .save_develop_recipe(id, &steps[0].recipe, revision)
                .unwrap();
        }
        let mut ids = Vec::new();
        loop {
            let page = catalog.develop_history(id, ids.last().copied()).unwrap();
            if page.is_empty() {
                break;
            }
            ids.extend(page.into_iter().map(|row| row.id));
        }
        assert_eq!(ids.len(), 11);
        assert!(ids.windows(2).all(|pair| pair[0] > pair[1]));
        let copy = directory.path().join("copy.openroom");
        catalog.backup(&copy).unwrap();
        drop(catalog);
        let reopened = Catalog::open(copy).unwrap();
        assert!(reopened.history_recipe(id, initial).is_err());
        assert_eq!(reopened.develop_history(id, None).unwrap().len(), 11);
        reopened.check().unwrap();
    }

    #[test]
    fn recipes_survive_reopen_and_reject_stale_writers() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().join("photos");
        std::fs::create_dir(&root).unwrap();
        std::fs::write(root.join("a.jpg"), b"unchanged original").unwrap();
        let db = directory.path().join("catalog.db");
        let mut catalog = Catalog::open(&db).unwrap();
        catalog.add_root(&root).unwrap();
        catalog.scan(&AtomicBool::new(false), |_| {}).unwrap();
        let id = catalog.page(&Query::default(), 1, None).unwrap().items[0].id;
        assert_eq!(catalog.develop_recipe(id).unwrap(), (None, 0));
        let recipe = r#"{"version":1,"exposure":1.5}"#;
        assert_eq!(catalog.save_develop_recipe(id, recipe, 0).unwrap(), 1);
        assert!(catalog.save_develop_recipe(id, recipe, 0).is_err());
        assert_eq!(catalog.save_develop_recipe(id, recipe, 1).unwrap(), 2);
        assert!(catalog.save_develop_recipe(id, recipe, 1).is_err());
        drop(catalog);
        let catalog = Catalog::open(&db).unwrap();
        assert_eq!(
            catalog.develop_recipe(id).unwrap(),
            (Some(recipe.into()), 2)
        );
        assert_eq!(
            std::fs::read(root.join("a.jpg")).unwrap(),
            b"unchanged original"
        );
    }
}
