//! Reconnect catalog entries in place. The search never imports or writes files.
use crate::{Catalog, FileRecord, Root, file_record};
use anyhow::{Context, Result, ensure};
use rusqlite::{OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use std::{
    collections::{HashMap, HashSet},
    path::{Component, Path, PathBuf},
};
use walkdir::WalkDir;

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum FolderSelection {
    Folder { root_id: i64, path: PathBuf },
    Parent { path: PathBuf, root_ids: Vec<i64> },
}

#[derive(Default, Serialize)]
pub struct RelinkReport {
    pub linked: usize,
    pub not_found: usize,
    pub conflicts: usize,
    pub unreadable: usize,
    pub first_id: Option<i64>,
    #[serde(skip)]
    restorations: Vec<Restoration>,
}

#[derive(PartialEq)]
struct Restoration {
    id: i64,
    source: crate::SourceFile,
    identity: String,
    replacement: Option<i64>,
}

impl RelinkReport {
    pub fn restored_paths(&self) -> impl ExactSizeIterator<Item = &Path> {
        self.restorations.iter().map(|item| item.source.path.as_path())
    }
}

struct Original<'a> {
    root: &'a Root,
    id: i64,
    path: String,
    identity: String,
    size: i64,
    modified: i64,
    missing: u8,
}

impl Original<'_> {
    fn matches(&self, file: &FileRecord) -> bool {
        self.size == file.size && self.modified == file.modified
    }

    fn same_file(&self, identity: &str) -> bool {
        self.identity == identity && crate::scan_moves::reliable(identity)
    }

    fn can_relink(&self, path: &Path, identity: &str) -> Result<bool> {
        let previous = Path::new(&self.root.path).join(&self.path);
        if previous == path {
            return Ok(self.missing != 2 || self.same_file(identity));
        }
        if self.missing != 2 {
            return Ok(!previous.try_exists()?);
        }
        let actual = match previous.canonicalize() {
            Ok(path) => path,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(true),
            Err(error) => return Err(error.into()),
        };
        if !crate::scan_moves::direct_path(&previous, &actual) {
            return Ok(false);
        }
        // Neither a restored original nor a hard link to its replacement is a move.
        let current = crate::file_stamp(&actual)?.2;
        Ok(
            crate::scan_moves::reliable(&current)
                && current != self.identity
                && current != identity,
        )
    }
}

impl Catalog {
    fn registered_folder_root(&self, root_id: i64, path: &Path) -> Result<Root> {
        ensure!(
            path.components().all(|p| matches!(p, Component::Normal(_))),
            "Invalid catalog folder"
        );
        self.roots()?
            .into_iter()
            .find(|r| r.id == root_id)
            .context("登録フォルダが見つかりません。")
    }

    pub fn folder_path(&self, selection: &FolderSelection) -> Result<PathBuf> {
        let folder = match selection {
            FolderSelection::Folder { root_id, path } => {
                let root = self.registered_folder_root(*root_id, path)?;
                let base = Path::new(&root.path).canonicalize()?;
                let folder = base.join(path).canonicalize()?;
                ensure!(
                    folder.starts_with(base),
                    "登録フォルダの外にはアクセスできません。"
                );
                folder
            }
            FolderSelection::Parent { path, root_ids } => {
                self.parent_roots(path, root_ids)?;
                path.clone()
            }
        };
        ensure!(folder.is_dir(), "Not a directory");
        Ok(folder)
    }

    pub fn relink_folder(
        &mut self,
        root_id: i64,
        folder: &Path,
        search: &Path,
        cancelled: impl Fn() -> bool,
    ) -> Result<RelinkReport> {
        self.relink_folder_with_previews(root_id, folder, search, cancelled, |_, _| None)
    }

    pub fn relink_folder_with_previews(
        &mut self,
        root_id: i64,
        folder: &Path,
        search: &Path,
        cancelled: impl Fn() -> bool,
        reuse_preview: impl Fn(&crate::previews::PreviewRecord, &Path) -> Option<String>,
    ) -> Result<RelinkReport> {
        self.relink_selection_with_previews(
            &FolderSelection::Folder {
                root_id,
                path: folder.into(),
            },
            search,
            cancelled,
            reuse_preview,
        )
    }

    pub fn relink_selection_with_previews(
        &mut self,
        selection: &FolderSelection,
        search: &Path,
        cancelled: impl Fn() -> bool,
        reuse_preview: impl Fn(&crate::previews::PreviewRecord, &Path) -> Option<String>,
    ) -> Result<RelinkReport> {
        let search = search.canonicalize()?;
        ensure!(search.is_dir(), "検索先のフォルダが見つかりません。");
        let search_root = Root {
            id: 0,
            path: search.to_str().context("non-UTF8 search path")?.into(),
        };
        let generation: i64 = self
            .conn
            .query_row("SELECT generation FROM state", [], |r| r.get(0))?;
        let (source_roots, folder) = match selection {
            FolderSelection::Folder { root_id, path } => (
                vec![self.registered_folder_root(*root_id, path)?],
                path.as_path(),
            ),
            FolderSelection::Parent { path, root_ids } => {
                (self.parent_roots(path, root_ids)?, Path::new(""))
            }
        };
        let mut wanted = HashMap::new();
        for root in &source_roots {
            self.collect_missing_originals(root, folder, &cancelled, &mut wanted)?;
        }
        let mut report = RelinkReport::default();
        if wanted.is_empty() {
            return Ok(report);
        }

        let candidates = find_candidates(&search_root, &wanted, &mut report, &cancelled)?;
        let tx = rusqlite::Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)?;
        ensure!(
            tx.query_row("SELECT generation FROM state", [], |r| r.get::<_, i64>(0))? == generation,
            "検索中にカタログが変更されました。もう一度検索してください。"
        );
        let mut roots = self.roots()?;
        let mut photo_only = self.photo_only_roots()?;
        let mut linked_roots = HashMap::new();
        // Relinking a copy must not free its old identity for another match in this batch.
        let mut replaced_identities = HashSet::new();
        // Add shallower destination roots first, so nested photos reuse the same root.
        let mut originals: Vec<_> = wanted.into_values().flatten().collect();
        originals.sort_by_key(|original| {
            let depth = candidates.get(&original.id).map(|candidate| {
                preferred_root(&candidate.path, &search, Path::new(&original.path))
                    .components()
                    .count()
            });
            (depth, original.id)
        });
        for original in originals {
            ensure!(!cancelled(), "原本の検索を中止しました。");
            let Some(candidate) = candidates.get(&original.id) else {
                if original.missing == 2 && report.unreadable == 0
                    && Path::new(&original.root.path).join(&original.path).starts_with(&search)
                    && let Some(item) = self.restoration(original.id)?
                {
                    report.restorations.push(item);
                }
                report.not_found += 1;
                continue;
            };
            let identity = candidate.identity.as_str();
            let changes_identity = original.identity != identity;
            // A metadata-only match needs a complete search and no known owner elsewhere.
            if candidate.conflict
                || (report.unreadable > 0 && !original.same_file(identity))
                || (changes_identity
                    && crate::scan_moves::reliable(identity)
                    && (replaced_identities.contains(identity)
                        || tx
                            .prepare_cached("SELECT 1 FROM items WHERE identity=?")?
                            .exists([identity])?))
            {
                report.conflicts += 1;
                continue;
            }
            let path = &candidate.path;
            let preferred = preferred_root(path, &search, Path::new(&original.path));
            let selected_file = photo_only.contains(&original.root.id);
            let Some(destination) =
                destination_root(path, preferred, &roots, &photo_only, selected_file)
            else {
                report.conflicts += 1;
                continue;
            };
            let old_stamp = self.preview_stamp(original.id)?;
            let direct = || path.canonicalize().ok().as_ref() == Some(path);
            let reusable = self
                .library_preview(original.id)?
                .filter(|r| r.stamp == old_stamp && r.error.is_none() && direct())
                .and_then(|record| reuse_preview(&record, path));
            // Recheck both locations after the walk and any preview I/O.
            if !direct() {
                report.not_found += 1;
                continue;
            }
            let file = file_record(&search_root, path, String::new())?;
            if !original.matches(&file) || file.identity != identity {
                report.not_found += 1;
                continue;
            }
            if !original.can_relink(path, &file.identity)? {
                report.conflicts += 1;
                continue;
            }
            let destination_id =
                if let Some(root) = roots.iter().find(|r| Path::new(&r.path) == destination) {
                    root.id
                } else {
                    let text = destination.to_str().context("non-UTF8 destination")?;
                    tx.execute("INSERT INTO roots(path) VALUES(?)", [text])?;
                    let id = tx.last_insert_rowid();
                    if selected_file {
                        tx.execute("INSERT INTO photo_only_roots VALUES(?)", [id])?;
                        photo_only.insert(id);
                    }
                    roots.push(Root {
                        id,
                        path: text.into(),
                    });
                    id
                };
            let relative = path
                .strip_prefix(destination)?
                .to_str()
                .context("non-UTF8 photo path")?;
            let changed = tx.execute(
                "UPDATE OR IGNORE items SET root_id=?,path=?,identity=?,missing=0
                WHERE id=? AND root_id=? AND path=? AND identity=? AND size=? AND modified=?",
                params![
                    destination_id,
                    relative,
                    file.identity,
                    original.id,
                    original.root.id,
                    original.path,
                    original.identity,
                    original.size,
                    original.modified
                ],
            )?;
            if changed == 0 {
                report.conflicts += 1;
                continue;
            }
            if changes_identity {
                replaced_identities.insert(original.identity);
            }
            let new_stamp = self.preview_stamp(original.id)?;
            if let Some(data) = reusable {
                tx.execute(
                    "UPDATE library_previews SET stamp=?, data=? WHERE item_id=? AND stamp=?",
                    params![new_stamp, data, original.id, old_stamp],
                )?;
            } else {
                // A different file can reappear at precisely the old path with the same size and time.
                tx.execute(
                    "UPDATE library_previews SET palette=NULL,data=json_set(data,'$.version','')
                    WHERE item_id=? AND stamp=? AND json_valid(data)",
                    params![original.id, new_stamp],
                )?;
            }
            report.linked += 1;
            report.first_id.get_or_insert(original.id);
            linked_roots.insert(original.root.id, &original.root.path);
        }
        for (root_id, path) in linked_roots {
            if !Path::new(path).try_exists()? {
                tx.execute("DELETE FROM roots WHERE id=?1 AND NOT EXISTS(SELECT 1 FROM items WHERE root_id=?1)", [root_id])?;
            }
        }
        if report.linked > 0 {
            tx.execute("UPDATE state SET generation=generation+1", [])?;
        }
        ensure!(!cancelled(), "原本の検索を中止しました。");
        tx.commit()?;
        Ok(report)
    }

    // A backup restored in place has a new file ID. A name, size and timestamp
    // are enough to offer it for confirmation, never to transfer edits silently.
    fn restoration(&self, id: i64) -> Result<Option<Restoration>> {
        let Some((root_id, original)) = self.conn.prepare_cached(
            "SELECT i.root_id,r.path,i.path,i.size,i.modified,i.identity
             FROM items i JOIN roots r ON i.root_id=r.id WHERE i.id=?1 AND i.missing=2
             AND NOT EXISTS(SELECT 1 FROM items j WHERE j.root_id=i.root_id AND j.path=i.path
                            AND j.id!=i.id AND j.missing!=0)",
        )?.query_row([id], |r| Ok((r.get::<_, i64>(0)?, crate::Original {
            root: r.get(1)?, path: r.get(2)?, stamp: (r.get(3)?, r.get(4)?, r.get(5)?),
        }))).optional()? else { return Ok(None) };
        if self.unedited(id)? { return Ok(None); }
        let Ok(source) = original.resolve() else { return Ok(None) };
        let (size, modified, identity) = source.version.stamp(&source.path)?;
        if size != original.stamp.0 || modified != original.stamp.1 || identity == original.stamp.2
            || !crate::scan_moves::reliable(&identity)
        {
            return Ok(None);
        }
        // Use the partial location index even for a folder full of restored copies.
        // The first query already ruled out another missing photo at this path.
        let occupant = self.conn.prepare_cached(
            "SELECT id,identity=?3 AND size=?4 AND modified=?5 FROM items
             WHERE root_id=?1 AND path=?2 AND missing!=2",
        )?.query_row(params![root_id, original.path, identity, size, modified],
            |r| Ok((r.get(0)?, r.get::<_, bool>(1)?))).optional()?;
        let replacement = match occupant {
            Some((id, true)) if self.unedited(id)? => Some(id),
            Some(_) => return Ok(None),
            None => None,
        };
        if self.conn.prepare_cached(
            "SELECT 1 FROM items WHERE identity=? AND id IS NOT ?",
        )?.exists(params![identity, replacement])? {
            return Ok(None);
        }
        Ok(Some(Restoration { id, source, identity, replacement }))
    }

    /// The confirmation dialog runs without a database lock. Recheck both
    /// catalog rows and the exact file version before retiring an empty duplicate.
    pub fn confirm_restorations(&mut self, report: &mut RelinkReport) -> Result<()> {
        let tx = rusqlite::Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)?;
        let mut restored = Vec::new();
        for item in &report.restorations {
            if self.restoration(item.id)?.as_ref() != Some(item) {
                continue;
            }
            if let Some(id) = item.replacement {
                crate::removal::remember_preview(&tx, id)?;
                tx.execute("DELETE FROM items WHERE id=?", [id])?;
            }
            tx.execute("UPDATE items SET missing=0,identity=? WHERE id=?", params![item.identity, item.id])?;
            restored.push(item.id);
        }
        if !restored.is_empty() {
            tx.execute("UPDATE state SET generation=generation+1", [])?;
        }
        tx.commit()?;
        report.not_found -= report.restorations.len();
        report.conflicts += report.restorations.len() - restored.len();
        report.linked += restored.len();
        report.first_id = report.first_id.or_else(|| restored.first().copied());
        report.restorations.clear();
        Ok(())
    }

    fn collect_missing_originals<'a>(
        &self,
        root: &'a Root,
        folder: &Path,
        cancelled: &impl Fn() -> bool,
        wanted: &mut HashMap<String, Vec<Original<'a>>>,
    ) -> Result<()> {
        let mut statement = self.conn.prepare(
            "SELECT id,path,name,identity,size,modified,missing FROM items WHERE root_id=?",
        )?;
        let rows = statement.query_map([root.id], |r| {
            Ok((
                r.get::<_, String>(2)?,
                Original {
                    root,
                    id: r.get(0)?,
                    path: r.get(1)?,
                    identity: r.get(3)?,
                    size: r.get(4)?,
                    modified: r.get(5)?,
                    missing: r.get(6)?,
                },
            ))
        })?;
        for row in rows {
            ensure!(!cancelled(), "原本の検索を中止しました。");
            let (name, original) = row?;
            if Path::new(&original.path).starts_with(folder)
                && (original.missing != 0
                    || !Path::new(&root.path).join(&original.path).try_exists()?)
            {
                wanted.entry(name).or_default().push(original);
            }
        }
        Ok(())
    }
}

struct Candidate {
    path: PathBuf,
    identity: String,
    conflict: bool,
}

fn find_candidates(
    search_root: &Root,
    wanted: &HashMap<String, Vec<Original<'_>>>,
    report: &mut RelinkReport,
    cancelled: &impl Fn() -> bool,
) -> Result<HashMap<i64, Candidate>> {
    let mut candidates = HashMap::<i64, Candidate>::new();
    let mut claims = Vec::new();
    for entry in WalkDir::new(&search_root.path)
        .follow_links(false)
        .into_iter()
        .filter_entry(crate::is_original_entry)
    {
        ensure!(!cancelled(), "原本の検索を中止しました。");
        let entry = match entry {
            Ok(entry) => entry,
            Err(error) if error.depth() == 0 => return Err(error.into()),
            Err(_) => {
                report.unreadable += 1;
                continue;
            }
        };
        if !entry.file_type().is_file() {
            continue;
        }
        let Some(originals) = entry.file_name().to_str().and_then(|name| wanted.get(name)) else {
            continue;
        };
        let path = entry.path();
        let Ok(record) = file_record(search_root, path, String::new()) else {
            report.unreadable += 1;
            continue;
        };
        // Reserve an exact identity for its owners, even if one is already back home.
        let exact = originals.iter().any(|o| o.same_file(&record.identity));
        claims.clear();
        for original in originals {
            let matches = if exact {
                original.identity == record.identity
            } else {
                original.matches(&record)
            };
            if matches
                && (original.missing == 0 || original.can_relink(path, &record.identity)?)
            {
                claims.push(original);
            }
        }
        // Prefer identity over metadata in either traversal order. Equal matches stay ambiguous.
        for original in &claims {
            let candidate = || Candidate {
                path: path.to_owned(),
                identity: record.identity.clone(),
                // A changed original rules out a copy with the old size and timestamp.
                conflict: claims.len() > 1 || !original.matches(&record),
            };
            candidates
                .entry(original.id)
                .and_modify(|current| {
                    if original.same_file(&current.identity) == exact {
                        current.conflict = true;
                    } else if exact {
                        *current = candidate();
                    }
                })
                .or_insert_with(candidate);
        }
    }

    Ok(candidates)
}

// Preserve as much of the old relative path as still exists under the chosen folder.
fn preferred_root<'a>(file: &'a Path, search: &Path, old_relative: &Path) -> &'a Path {
    let matching = file
        .strip_prefix(search)
        .unwrap()
        .components()
        .rev()
        .zip(old_relative.components().rev())
        .take_while(|(a, b)| a == b)
        .count();
    file.ancestors().nth(matching.max(1)).unwrap()
}

// Reuse a registered root. Otherwise keep the matching subtree, without registering
// an entire search disk or overlapping a sibling root already in the catalog.
fn destination_root<'a>(file: &'a Path, preferred: &Path, roots: &[Root], photo_only: &HashSet<i64>, selected_file: bool) -> Option<&'a Path> {
    let parent = file.parent()?;
    if let Some(existing) = parent
        .ancestors()
        .find(|p| roots.iter().any(|r| Path::new(&r.path) == *p && (*p == parent || !photo_only.contains(&r.id))))
    {
        return Some(existing);
    }
    if selected_file { return Some(parent); }
    parent
        .ancestors()
        .take_while(|p| p.starts_with(preferred))
        .take_while(|p| !roots.iter().any(|r| Path::new(&r.path).starts_with(p)))
        .last()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Query;
    use std::{fs, sync::atomic::AtomicBool};

    #[test]
    fn folder_path_resolves_catalog_rows_and_rejects_unrelated_paths() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let base = temp.path().canonicalize()?;
        let parent = base.join("写真");
        let root = parent.join("撮影 A");
        fs::create_dir_all(root.join("選定"))?;
        fs::create_dir(parent.join("B"))?;
        fs::write(root.join("one.jpg"), b"photo")?;
        let catalog = Catalog::open(base.join("catalog.db"))?;
        let roots = catalog.add_roots(&[root.clone(), parent.join("B")])?;
        let folder = |path: &str| {
            catalog.folder_path(&FolderSelection::Folder {
                root_id: roots[0].id,
                path: path.into(),
            })
        };
        let group = |path| {
            catalog.folder_path(&FolderSelection::Parent {
                path,
                root_ids: roots.iter().map(|r| r.id).collect(),
            })
        };
        assert_eq!(folder("")?, root);
        assert_eq!(folder("選定")?, root.join("選定"));
        assert_eq!(group(parent.clone())?, parent);
        assert!(group(base.clone()).is_err());
        assert!(folder("../B").is_err());
        assert!(folder("one.jpg").is_err());
        assert!(folder("missing").is_err());
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&base, root.join("outside"))?;
            assert!(folder("outside").is_err());
        }
        Ok(())
    }

    #[test]
    fn parent_search_matches_all_selected_roots_together() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let base = temp.path().canonicalize()?;
        let parent = base.join("albums");
        let a = parent.join("A");
        let b = parent.join("B");
        let other = base.join("other/albums/A");
        fs::create_dir_all(a.join("trip"))?;
        fs::create_dir_all(&b)?;
        fs::create_dir_all(&other)?;
        fs::write(a.join("trip/one.jpg"), b"first")?;
        fs::write(b.join("two.jpg"), b"second")?;
        fs::write(other.join("outside.jpg"), b"unrelated")?;
        fs::write(a.join("same.jpg"), b"shared")?;
        fs::hard_link(a.join("same.jpg"), b.join("same.jpg"))?;

        let mut catalog = Catalog::open(base.join("catalog.db"))?;
        let roots = catalog.add_roots(&[a, b, other.clone()])?;
        catalog.scan(&AtomicBool::new(false), |_| {})?;
        let originals = catalog.page(&Query::default(), 10, None)?.items;
        let moved = base.join("moved");
        fs::rename(&parent, &moved)?;
        fs::remove_file(moved.join("B/same.jpg"))?;
        fs::rename(other.join("outside.jpg"), moved.join("outside.jpg"))?;

        let selection = |root_ids| FolderSelection::Parent {
            path: parent.clone(),
            root_ids,
        };
        let stale = selection(vec![roots[0].id, roots[2].id]);
        assert!(
            catalog
                .relink_selection_with_previews(&stale, &moved, || false, |_, _| None)
                .is_err()
        );
        let group = selection(vec![roots[0].id, roots[1].id]);
        let report =
            catalog.relink_selection_with_previews(&group, &moved, || false, |_, _| None)?;
        assert_eq!(
            (report.linked, report.conflicts, report.not_found),
            (2, 2, 0)
        );
        for photo in originals {
            match photo.name.as_str() {
                "one.jpg" => {
                    assert_eq!(catalog.source_path(photo.id)?, moved.join("A/trip/one.jpg"))
                }
                "two.jpg" => assert_eq!(catalog.source_path(photo.id)?, moved.join("B/two.jpg")),
                _ => assert_eq!(catalog.detail(photo.id)?.item.root_id, photo.root_id),
            }
        }
        Ok(())
    }

    #[test]
    fn moved_photos_keep_their_edits_and_unrelated_files_are_not_imported() -> Result<()> {
        let temporary = tempfile::tempdir()?;
        let base = temporary.path().canonicalize()?;
        let old = base.join("old");
        fs::create_dir_all(old.join("set/nested"))?;
        for name in [
            "set/a.jpg",
            "set/nested/b.jpg",
            "set/twin.jpg",
            "set/gone.jpg",
            "set/wrong.jpg",
            "set/live.jpg",
            "outside.jpg",
        ] {
            fs::write(old.join(name), name)?;
        }
        let mut catalog = Catalog::open(base.join("catalog.db"))?;
        let root = catalog.add_root(&old)?;
        catalog.scan(&AtomicBool::new(false), |_| {})?;
        let before = catalog.page(&Query::default(), 100, None)?.items;
        let photo = before.iter().find(|i| i.name == "b.jpg").unwrap();
        catalog.set_attributes(&[photo.id], Some(5), Some(1), None)?;
        let recipe = r#"{"version":1,"exposure":1}"#;
        catalog.save_develop_recipe(photo.id, recipe, 0)?;
        let search = base.join("search");
        let new = search.join("renamed/photos");
        fs::create_dir_all(&new)?;
        for name in ["a.jpg", "nested/b.jpg", "twin.jpg"] {
            fs::rename(
                old.join("set").join(name),
                new.join(Path::new(name).file_name().unwrap()),
            )?;
        }
        fs::remove_file(old.join("set/gone.jpg"))?;
        fs::remove_file(old.join("set/wrong.jpg"))?;
        fs::write(new.join("wrong.jpg"), "different")?;
        fs::rename(old.join("outside.jpg"), new.join("outside.jpg"))?;
        fs::hard_link(new.join("twin.jpg"), search.join("twin.jpg"))?;
        fs::write(new.join("extra.jpg"), "unrelated")?;
        let result = catalog.relink_folder(root.id, Path::new("set"), &search, || false)?;
        assert_eq!(
            (result.linked, result.conflicts, result.not_found),
            (2, 1, 2)
        );
        assert_eq!(catalog.source_path(photo.id)?, new.join("b.jpg"));
        assert_eq!(catalog.detail(photo.id)?.item.rating, 5);
        assert_eq!(catalog.develop_recipe(photo.id)?.0.as_deref(), Some(recipe));
        assert_eq!(catalog.develop_history(photo.id, None)?.len(), 2);
        assert_eq!(catalog.count(&Query::default())?, before.len() as i64);
        assert_eq!(
            catalog
                .relink_folder(root.id, Path::new("set"), &search, || false)?
                .linked,
            0
        );
        Ok(())
    }

    #[test]
    fn copied_tree_reconnects_after_cancellation_and_survives_reopening() -> Result<()> {
        use crate::removal::Removal;
        let temp = tempfile::tempdir()?;
        let old = temp.path().join("old");
        let search = temp.path().join("disk");
        let moved = search.join("archive/renamed");
        let relative = Path::new("nested/photo.jpg");
        fs::create_dir_all(old.join("nested"))?;
        fs::create_dir_all(moved.join("nested"))?;
        fs::write(old.join(relative), b"original")?;
        let db = temp.path().join("catalog.db");
        let mut catalog = Catalog::open(&db)?;
        let root = catalog.add_root(&old)?;
        catalog.scan(&AtomicBool::new(false), |_| {})?;
        let id = catalog.page(&Query::default(), 1, None)?.items[0].id;
        let selection = Removal::Photos { ids: vec![id] };
        let old_plan = catalog.plan_trash(&selection)?;
        fs::copy(old.join(relative), moved.join(relative))?;
        fs::OpenOptions::new()
            .write(true)
            .open(moved.join(relative))?
            .set_modified(fs::metadata(old.join(relative))?.modified()?)?;
        fs::remove_dir_all(&old)?;
        assert!(
            catalog
                .relink_folder(root.id, Path::new(""), &search, || true)
                .is_err()
        );
        assert_eq!(catalog.roots()?.len(), 1);
        assert!(catalog.source_path(id).is_err());
        let result = catalog.relink_folder(root.id, Path::new(""), &search, || false)?;
        assert_eq!((result.linked, result.first_id), (1, Some(id)));
        drop(catalog);
        let catalog = Catalog::open(db)?;
        let roots = catalog.roots()?;
        assert_eq!(roots.len(), 1);
        assert_eq!(Path::new(&roots[0].path), moved.canonicalize()?);
        assert_eq!(
            catalog.source_path(id)?,
            moved.join(relative).canonicalize()?
        );
        let stale = catalog.trash_photos(&old_plan, |_| {
            panic!("deleted a relinked photo without confirming its new location")
        })?;
        assert_eq!(stale.removed, 0);
        let confirmed = catalog.plan_trash(&selection)?;
        let report = catalog.trash_photos(&confirmed, |path| {
            assert_eq!(path, moved.join(relative).canonicalize()?);
            Ok(fs::rename(path, temp.path().join("recycled"))?)
        })?;
        assert_eq!((report.removed, report.failed), (1, 0));
        Ok(())
    }

    #[cfg(any(unix, windows))]
    fn same_time(path: &Path) -> Result<()> {
        fs::File::options()
            .write(true)
            .open(path)?
            .set_modified(std::time::UNIX_EPOCH)?;
        Ok(())
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn restored_copy_requires_confirmation_and_keeps_the_original_history() -> Result<()> {
        for selected_only in [false, true] {
            let dir = tempfile::tempdir()?;
            let photos = dir.path().join("photos");
            fs::create_dir(&photos)?;
            let file = photos.join("photo.jpg");
            let saved = dir.path().join("backup.jpg");
            fs::write(&file, b"original")?;
            same_time(&file)?;
            let mut cat = Catalog::open(dir.path().join("catalog.db"))?;
            if !selected_only {
                cat.add_root(&photos)?;
            }
            let id = cat.import_photos(std::slice::from_ref(&file))?.ids[0];
            let root = cat.detail(id)?.item.root_id;
            cat.save_develop_recipe(id, r#"{"version":1,"exposure":1}"#, 0)?;
            fs::rename(&file, &saved)?;
            fs::copy(&saved, &file)?;
            same_time(&file)?;
            cat.scan(&AtomicBool::new(false), |_| {})?;
            let mut report = cat.relink_folder(root, Path::new(""), &photos, || false)?;
            assert_eq!(report.restored_paths().collect::<Vec<_>>(), [file.canonicalize()?]);
            assert_eq!(report.linked, 0);
            assert!(cat.detail(id)?.item.missing);
            assert_eq!(cat.count(&Query::default())?, i64::from(!selected_only));
            cat.confirm_restorations(&mut report)?;
            assert_eq!((report.linked, report.not_found, report.first_id), (1, 0, Some(id)));
            assert_eq!(cat.source_path(id)?, file.canonicalize()?);
            assert_eq!(cat.develop_recipe(id)?.1, 1);
            assert_eq!(cat.count(&Query { include_missing: true, ..Default::default() })?, 1);
            assert_eq!(cat.scan(&AtomicBool::new(false), |_| {})?.unchanged, 1);
            assert_eq!(fs::read(&file)?, b"original");
            cat.check()?;
        }
        Ok(())
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn restoration_does_not_remove_a_new_edit_or_accept_a_changed_photo() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let photos = dir.path().join("photos");
        fs::create_dir(&photos)?;
        let mut cat = Catalog::open(dir.path().join("catalog.db"))?;
        let root = cat.add_root(&photos)?;
        let files = ["a.jpg", "b.jpg"].map(|name| photos.join(name));
        for file in &files {
            fs::write(file, b"original")?;
            same_time(file)?;
        }
        let ids = cat.import_photos(&files)?.ids;
        for (&id, file) in ids.iter().zip(&files) {
            cat.save_develop_recipe(id, r#"{"version":1,"exposure":1}"#, 0)?;
            fs::rename(file, dir.path().join(format!("{id}.jpg")))?;
            fs::write(file, b"original")?;
            same_time(file)?;
        }
        cat.scan(&AtomicBool::new(false), |_| {})?;
        let mut report = cat.relink_folder(root.id, Path::new(""), &photos, || false)?;
        assert_eq!(report.restored_paths().len(), 2);
        let current = cat.import_photos(&files)?.ids;
        cat.save_develop_recipe(current[0], r#"{"version":1,"exposure":2}"#, 0)?;
        fs::rename(&files[1], dir.path().join("other.jpg"))?;
        fs::write(&files[1], b"replaced")?;
        same_time(&files[1])?;
        cat.confirm_restorations(&mut report)?;
        assert_eq!((report.linked, report.conflicts), (0, 2));
        for id in ids {
            assert!(cat.detail(id)?.item.missing);
            assert_eq!(cat.develop_recipe(id)?.1, 1);
        }
        assert_eq!(cat.develop_recipe(current[0])?.1, 1);
        assert_eq!(cat.count(&Query { include_missing: true, ..Default::default() })?, 4);
        assert_eq!(fs::read(&files[1])?, b"replaced");
        Ok(())
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn restored_displaced_photo_keeps_its_edits_even_if_it_returns_during_relink() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let photos = dir.path().join("photos");
        let search = dir.path().join("search");
        fs::create_dir(&photos)?;
        fs::create_dir(&search)?;
        let old = photos.join("photo.jpg");
        let saved = dir.path().join("saved.jpg");
        let candidate = search.join("photo.jpg");
        fs::write(&old, b"original")?;
        same_time(&old)?;
        let mut catalog = Catalog::open(dir.path().join("catalog.db"))?;
        let root = catalog.add_root(&photos)?;
        let id = catalog.import_photos(std::slice::from_ref(&old))?.ids[0];
        catalog.save_develop_recipe(id, r#"{"version":1,"exposure":1}"#, 0)?;
        let stamp = catalog.preview_stamp(id)?;
        catalog.save_library_preview(id, &stamp, Some("{}"), None)?;
        fs::rename(&old, &saved)?;
        fs::write(&old, b"occupant")?;
        same_time(&old)?;
        catalog.scan(&AtomicBool::new(false), |_| {})?;
        assert!(catalog.detail(id)?.item.missing);
        fs::write(&candidate, b"impostor")?;
        same_time(&candidate)?;

        let occupant = dir.path().join("occupant.jpg");
        #[cfg(unix)]
        {
            fs::rename(&old, &occupant)?;
            std::os::unix::fs::symlink(&occupant, &old)?;
            let report = catalog.relink_folder(root.id, Path::new(""), &search, || false)?;
            assert_eq!(report.linked, 0);
            fs::remove_file(&old)?;
            fs::rename(&occupant, &old)?;
        }
        let report = catalog.relink_folder_with_previews(
            root.id,
            Path::new(""),
            &search,
            || false,
            |_, _| {
                fs::rename(&old, &occupant).unwrap();
                fs::rename(&saved, &old).unwrap();
                None
            },
        )?;
        assert_eq!((report.linked, report.conflicts), (0, 1));
        assert_eq!(catalog.roots()?.len(), 1);
        let relink = |catalog: &mut Catalog, path: &Path| {
            catalog.relink_folder(root.id, Path::new(""), path, || false)
        };
        assert_eq!(relink(&mut catalog, &search)?.not_found, 1);
        fs::remove_file(&candidate)?;
        fs::hard_link(&old, &candidate)?;
        assert_eq!(relink(&mut catalog, &search)?.not_found, 1);
        assert_eq!(relink(&mut catalog, &photos)?.conflicts, 1);
        assert_eq!(catalog.preview_stamp(id)?, stamp);
        assert_eq!(catalog.develop_recipe(id)?.1, 1);

        // A copy remains a valid explicit target once the other photo occupies the old path.
        fs::rename(&old, &saved)?;
        fs::rename(&occupant, &old)?;
        fs::remove_file(&candidate)?;
        fs::hard_link(&old, &candidate)?;
        assert_eq!(relink(&mut catalog, &search)?.linked, 0);
        fs::remove_file(&candidate)?;
        fs::copy(&saved, &candidate)?;
        same_time(&candidate)?;
        assert_eq!(relink(&mut catalog, &search)?.first_id, Some(id));
        assert_eq!(catalog.source_path(id)?, candidate.canonicalize()?);
        assert_eq!(catalog.develop_recipe(id)?.1, 1);
        catalog.check()
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn metadata_match_cannot_claim_a_photo_outside_the_selection() -> Result<()> {
        for separate_roots in [false, true] {
            let dir = tempfile::tempdir()?;
            let photos = dir.path().join("photos");
            let search = dir.path().join("search");
            fs::create_dir_all(photos.join("a"))?;
            fs::create_dir_all(photos.join("b"))?;
            fs::create_dir(&search)?;
            let a = photos.join("a/photo.jpg");
            let b = photos.join("b/photo.jpg");
            let candidate = search.join("photo.jpg");
            fs::write(&a, b"first")?;
            fs::write(&b, b"other")?;
            same_time(&a)?;
            same_time(&b)?;

            let mut catalog = Catalog::open(dir.path().join("catalog.db"))?;
            let (root_id, folder) = if separate_roots {
                let roots = catalog.add_roots(&[photos.join("a"), photos.join("b")])?;
                (roots[0].id, Path::new(""))
            } else {
                (catalog.add_root(&photos)?.id, Path::new("a"))
            };
            let reference = photos.join("b/reference.jpg");
            fs::hard_link(&a, &reference)?;
            let ids = catalog
                .import_photos(&[a.clone(), b.clone(), reference])?
                .ids;
            catalog.save_develop_recipe(ids[0], r#"{"version":1,"exposure":1}"#, 0)?;
            let saved = dir.path().join("saved.jpg");
            fs::rename(&a, &saved)?;
            fs::write(&a, b"replacement")?;
            let cancel = AtomicBool::new(false);
            catalog.scan(&cancel, |_| {})?;
            assert!(catalog.detail(ids[0])?.item.missing);
            let stamp = catalog.preview_stamp(ids[0])?;

            let check_conflict = |catalog: &mut Catalog| -> Result<()> {
                let report = catalog.relink_folder(root_id, folder, &search, || false)?;
                assert_eq!(
                    (report.linked, report.conflicts, report.not_found),
                    (0, 1, 0)
                );
                assert!(catalog.source_path(ids[0]).is_err());
                assert_eq!(catalog.preview_stamp(ids[0])?, stamp);
                assert_eq!(catalog.develop_recipe(ids[0])?.1, 1);
                assert_eq!(catalog.develop_recipe(ids[1])?.1, 0);
                Ok(())
            };
            fs::hard_link(&b, &candidate)?;
            check_conflict(&mut catalog)?;
            fs::remove_file(&candidate)?;
            fs::rename(&b, &candidate)?;
            catalog.scan(&cancel, |_| {})?;
            check_conflict(&mut catalog)?;

            // The original can still reconnect even though its reference shares its identity.
            fs::rename(&candidate, &b)?;
            fs::rename(&saved, &candidate)?;
            let report = catalog.relink_folder(root_id, folder, &search, || false)?;
            assert_eq!(report.first_id, Some(ids[0]));
            assert_eq!(fs::read(catalog.source_path(ids[0])?)?, b"first");
            catalog.check()?;
        }
        Ok(())
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn relinking_a_copy_keeps_its_original_identity_reserved_for_the_batch() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let photos = dir.path().join("photos");
        let search = dir.path().join("search");
        fs::create_dir(&photos)?;
        fs::create_dir(&search)?;
        let first = photos.join("first.jpg");
        let other = photos.join("other.jpg");
        fs::write(&first, b"first")?;
        fs::write(&other, b"other")?;
        same_time(&first)?;
        same_time(&other)?;
        let mut catalog = Catalog::open(dir.path().join("catalog.db"))?;
        let imported = catalog.import_photos(&[first.clone(), other.clone()])?;
        fs::rename(&other, dir.path().join("saved.jpg"))?;
        fs::copy(&first, search.join("first.jpg"))?;
        same_time(&search.join("first.jpg"))?;
        fs::rename(&first, search.join("other.jpg"))?;

        let report =
            catalog.relink_folder(imported.roots[0].id, Path::new(""), &search, || false)?;
        assert_eq!((report.linked, report.conflicts), (1, 1));
        assert_eq!(report.first_id, Some(imported.ids[0]));
        assert!(catalog.source_path(imported.ids[1]).is_err());
        Ok(())
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn changed_original_blocks_a_metadata_match_in_either_order() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let photos = dir.path().join("photos");
        let search = dir.path().join("search");
        fs::create_dir(&photos)?;
        fs::create_dir_all(search.join("a"))?;
        fs::create_dir_all(search.join("b"))?;
        let old = photos.join("photo.jpg");
        let a = search.join("a/photo.jpg");
        let b = search.join("b/photo.jpg");
        fs::write(&old, b"original")?;
        same_time(&old)?;
        let mut catalog = Catalog::open(dir.path().join("catalog.db"))?;
        let imported = catalog.import_photos(std::slice::from_ref(&old))?;
        let id = imported.ids[0];
        catalog.save_develop_recipe(id, r#"{"version":1,"exposure":1}"#, 0)?;
        let stamp = catalog.preview_stamp(id)?;

        for (moved, decoy) in [(&a, &b), (&b, &a)] {
            fs::rename(&old, moved)?;
            if moved == &a {
                fs::File::options()
                    .write(true)
                    .open(moved)?
                    .set_modified(std::time::SystemTime::now())?;
            } else {
                fs::write(moved, b"longer original")?;
                same_time(moved)?;
            }
            fs::write(decoy, b"impostor")?;
            same_time(decoy)?;
            let report =
                catalog.relink_folder(imported.roots[0].id, Path::new(""), &search, || false)?;
            assert_eq!(
                (report.linked, report.conflicts, report.not_found),
                (0, 1, 0)
            );
            assert!(catalog.source_path(id).is_err());
            assert_eq!(catalog.preview_stamp(id)?, stamp);
            assert_eq!(catalog.develop_recipe(id)?.1, 1);
            fs::rename(moved, &old)?;
            fs::remove_file(decoy)?;
        }
        Ok(())
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn exact_identities_win_over_same_name_size_and_time() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let old = dir.path().join("old");
        let search = dir.path().join("search");
        let mut catalog = Catalog::open(dir.path().join("catalog.db"))?;
        let mut originals = Vec::new();
        for name in ["a", "b"] {
            fs::create_dir_all(old.join(name))?;
            let path = old.join(name).join("photo.jpg");
            fs::write(&path, name)?;
            same_time(&path)?;
            originals.push(path);
        }
        let root = catalog.add_root(&old)?;
        let ids = catalog.import_photos(&originals)?.ids;
        fs::rename(&old, &search)?;
        let decoy = search.join("photo.jpg");
        fs::write(&decoy, b"x")?;
        same_time(&decoy)?;
        fs::create_dir_all(old.join("a"))?;
        fs::write(old.join("a/photo.jpg"), b"occupant")?;
        catalog.scan(&AtomicBool::new(false), |_| {})?;
        let result = catalog.relink_folder(root.id, Path::new(""), &search, || false)?;
        assert_eq!((result.linked, result.conflicts), (2, 0));
        for (id, name) in ids.into_iter().zip(["a", "b"]) {
            assert_eq!(
                catalog.source_path(id)?,
                search.join(name).join("photo.jpg").canonicalize()?
            );
        }
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn redirected_candidate_is_rejected_even_when_its_identity_is_unchanged() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let old = dir.path().join("old");
        let search = dir.path().join("search");
        let elsewhere = dir.path().join("elsewhere");
        fs::create_dir(&old)?;
        let photo = old.join("photo.jpg");
        fs::write(&photo, b"original")?;
        let mut catalog = Catalog::open(dir.path().join("catalog.db"))?;
        let root = catalog.add_root(&old)?;
        let id = catalog.import_photos(&[photo])?.ids[0];
        let stamp = catalog.preview_stamp(id)?;
        catalog.save_library_preview(id, &stamp, Some("{}"), None)?;
        fs::rename(&old, &search)?;
        let report = catalog.relink_folder_with_previews(
            root.id,
            Path::new(""),
            &search,
            || false,
            |_, _| {
                fs::rename(&search, &elsewhere).unwrap();
                std::os::unix::fs::symlink(&elsewhere, &search).unwrap();
                None
            },
        )?;
        assert_eq!((report.linked, report.not_found), (0, 1));
        assert_eq!(catalog.preview_stamp(id)?, stamp);
        Ok(())
    }

    #[test]
    fn missing_entries_reuse_existing_root_and_never_replace_a_registered_photo() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let old = dir.path().join("old");
        let new = dir.path().join("registered");
        fs::create_dir(&old)?;
        fs::create_dir(&new)?;
        fs::write(old.join("occupied.jpg"), b"original")?;
        fs::write(old.join("recover.jpg"), b"another")?;
        fs::hard_link(old.join("occupied.jpg"), new.join("occupied.jpg"))?;
        let mut catalog = Catalog::open(dir.path().join("catalog.db"))?;
        let old_root = catalog.add_root(&old)?;
        let new_root = catalog.add_root(&new)?;
        catalog.scan(&AtomicBool::new(false), |_| {})?;
        fs::remove_file(old.join("occupied.jpg"))?;
        fs::rename(old.join("recover.jpg"), new.join("recover.jpg"))?;
        catalog.scan_root(old_root.id, &AtomicBool::new(false), |_| {})?;
        assert_eq!(catalog.count(&Query::default())?, 1);
        let report = catalog.relink_folder(old_root.id, Path::new(""), &new, || false)?;
        assert_eq!((report.linked, report.conflicts), (1, 1));
        assert_eq!(
            catalog.detail(report.first_id.unwrap())?.item.root_id,
            new_root.id
        );
        assert_eq!(catalog.count(&Query::default())?, 2);
        Ok(())
    }
}
