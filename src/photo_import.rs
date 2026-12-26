use super::*;
use std::collections::HashMap;

pub(super) fn extension(path: &Path) -> String {
    path.extension()
        .and_then(|v| v.to_str())
        .unwrap_or("")
        .to_ascii_lowercase()
}

#[derive(Debug, Default, Serialize)]
pub struct PhotoImport {
    pub roots: Vec<Root>,
    pub ids: Vec<i64>,
    pub report: ScanReport,
}

#[derive(Debug, Serialize)]
pub struct FolderImport {
    #[serde(flatten)]
    pub root: Root,
    pub folder: PathBuf,
}

// Only a lookup hint. The volume decides whether two spellings name the same directory.
fn root_key(path: &Path) -> PathBuf {
    let text = path.to_string_lossy();
    if text.is_ascii() {
        text.to_ascii_uppercase().into()
    } else {
        normalize(&text).to_uppercase().into()
    }
}

fn rebase_root(tx: &Transaction<'_>, id: i64, target: &Root, prefix: &str) -> Result<()> {
    // Keep the original cache binding and recorded revision when only the path changes.
    tx.execute(
        "UPDATE library_previews AS p SET stamp=json_set(p.stamp,'$[0]',?1,'$[1]',?2||i.path)
         FROM items i JOIN roots r ON r.id=i.root_id
         WHERE i.root_id=?3 AND p.item_id=i.id AND CASE
           WHEN json_valid(p.stamp) AND json_valid(p.data) THEN
             json_extract(p.stamp,'$[0]')=r.path AND json_extract(p.stamp,'$[1]')=i.path
             AND json_type(p.data,'$.binding.storage_stamp')='text' END",
        params![target.path, prefix, id],
    )?;
    if id == target.id {
        tx.execute(
            "UPDATE roots SET path=? WHERE id=?",
            params![target.path, id],
        )?;
    } else {
        if prefix.is_empty() {
            // An older catalog may have an occupant at both spellings. Retain both edits.
            tx.execute(
                "UPDATE items SET missing=2 WHERE root_id=? AND missing!=2 AND path IN
                 (SELECT path FROM items WHERE root_id=? AND missing!=2)",
                params![id, target.id],
            )?;
        }
        tx.execute(
            "UPDATE items SET root_id=?,path=?||path WHERE root_id=?",
            params![target.id, prefix, id],
        )?;
        tx.execute("DELETE FROM roots WHERE id=?", [id])?;
    }
    Ok(())
}

fn resolve_spellings(
    tx: &Transaction<'_>,
    roots: &mut Vec<Root>,
    photo_only: &mut HashSet<i64>,
    selected: &Path,
) -> Result<()> {
    for index in (0..roots.len()).rev() {
        let old = Path::new(&roots[index].path);
        if selected.starts_with(old) || old.starts_with(selected) {
            continue;
        }
        let Ok(actual) = old.canonicalize() else {
            continue;
        };
        if !(selected.starts_with(&actual) || actual.starts_with(selected))
            || !scan_moves::direct_path(old, &actual)
        {
            continue;
        }
        let id = roots[index].id;
        if let Some(target) = roots.iter().find(|r| Path::new(&r.path) == actual) {
            if !photo_only.contains(&id) && photo_only.remove(&target.id) {
                tx.execute("DELETE FROM photo_only_roots WHERE root_id=?", [target.id])?;
            }
            rebase_root(tx, id, target, "")?;
            roots.remove(index);
        } else {
            roots[index].path = actual.to_str().context("non-UTF8 root path")?.into();
            rebase_root(tx, id, &roots[index], "")?;
        }
        tx.execute("UPDATE state SET generation=generation+1", [])?;
    }
    Ok(())
}

impl Catalog {
    fn import_roots(&self) -> Result<BTreeMap<PathBuf, Vec<Root>>> {
        let mut roots = BTreeMap::<_, Vec<_>>::new();
        for root in self.roots()? {
            roots
                .entry(root_key(Path::new(&root.path)))
                .or_default()
                .push(root);
        }
        Ok(roots)
    }

    pub(super) fn photo_only_roots(&self) -> Result<HashSet<i64>> {
        Ok(self
            .conn
            .prepare("SELECT root_id FROM photo_only_roots")?
            .query_map([], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?)
    }

    pub(super) fn selected_files(
        &self,
        root: &Root,
        last_id: i64,
        cancel: &AtomicBool,
        report: &mut ScanReport,
        progress: &mut impl FnMut(&ScanReport),
    ) -> Result<Vec<FileRecord>> {
        let mut files = Vec::new();
        let base = Path::new(&root.path);
        if !base.is_dir() {
            report
                .errors
                .push(format!("フォルダーを開けません：{}", root.path));
            return Ok(files);
        }
        let actual_base = base.canonicalize()?;
        ensure!(
            scan_moves::direct_path(base, &actual_base),
            "登録フォルダーの参照先が変わりました。"
        );
        let mut paths = self
            .conn
            .prepare("SELECT DISTINCT path FROM items WHERE root_id=? AND id<=?")?;
        for relative in paths.query_map(params![root.id, last_id], |row| row.get::<_, String>(0))? {
            if cancel.load(Ordering::Relaxed) {
                report.cancelled = true;
                break;
            }
            let path = base.join(relative?);
            report.visited += 1;
            match path
                .canonicalize()
                .and_then(|actual| Ok((actual, path.symlink_metadata()?)))
            {
                Ok((actual, meta))
                    if actual.parent() == Some(actual_base.as_path()) && meta.is_file() =>
                {
                    // Keep the registered root spelling, but use the directory's actual filename.
                    let entry = base.join(actual.strip_prefix(&actual_base)?);
                    match file_record(root, &entry, extension(&entry)) {
                        Ok(file) => files.push(file),
                        Err(error) => report.errors.push(format!("{}: {error}", path.display())),
                    }
                }
                Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
                    report.errors.push(format!("{}: {error}", path.display()))
                }
                _ => (),
            }
            if report.visited.is_multiple_of(1000) {
                progress(report);
            }
        }
        Ok(files)
    }

    pub fn add_root(&self, path: impl AsRef<Path>) -> Result<Root> {
        Ok(self.add_roots(&[path.as_ref().to_owned()])?.remove(0))
    }

    pub fn add_roots(&self, paths: &[PathBuf]) -> Result<Vec<Root>> {
        let mut seen = HashSet::new();
        Ok(self
            .import_folders(paths)?
            .into_iter()
            .map(|selection| selection.root)
            .filter(|root| seen.insert(root.id))
            .collect())
    }

    /// Keep each selected subtree separate from the recursive root that owns it.
    pub fn import_folders(&self, paths: &[PathBuf]) -> Result<Vec<FolderImport>> {
        let mut selected = Vec::with_capacity(paths.len());
        let mut seen = HashSet::with_capacity(paths.len());
        for path in paths {
            let path = path.canonicalize()?;
            ensure!(path.is_dir(), "root must be a directory");
            ensure!(
                !path.ancestors().any(excluded_directory),
                "アプリ、写真ライブラリ、カタログのプレビュー保存先は登録できません。"
            );
            path.to_str().context("non-UTF8 root path")?;
            if seen.insert(path.clone()) {
                selected.push(path);
            }
        }
        // A parent covers all its descendants, even if it was selected last.
        selected.retain(|path| !path.ancestors().skip(1).any(|p| seen.contains(p)));

        let tx = Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)?;
        let mut result = Vec::new();
        // Selected subtrees are disjoint, so merging one cannot change another's owner.
        let mut roots = self.import_roots()?;
        let mut photo_only = self.photo_only_roots()?;
        'selection: for path in selected {
            let text = path.to_str().context("non-UTF8 root path")?;
            let mut existing_id = None;
            let mut children = Vec::new();
            let key = root_key(&path);
            // A recursive ancestor owns this selection. Siblings cannot affect it.
            for ancestor in key.ancestors().skip(1) {
                let Some(group) = roots.get_mut(ancestor) else { continue };
                resolve_spellings(&tx, group, &mut photo_only, &path)?;
                for root in group {
                    if !photo_only.contains(&root.id)
                        && let Ok(folder) = path.strip_prefix(&root.path)
                    {
                        result.push(FolderImport { root: root.clone(), folder: folder.to_owned() });
                        continue 'selection;
                    }
                }
            }
            // Path ordering groups an exact match with all its descendants.
            for (candidate, group) in roots.range_mut(key.clone()..) {
                if !candidate.starts_with(&key) {
                    break;
                }
                resolve_spellings(&tx, group, &mut photo_only, &path)?;
                for root in group {
                    let old = Path::new(&root.path);
                    if old == path {
                        existing_id = Some(root.id);
                    } else if let Ok(relative) = old.strip_prefix(&path) {
                        children.push((root.id, relative.to_owned()));
                    }
                }
            }
            let id = if let Some(id) = existing_id {
                id
            } else {
                tx.execute("INSERT INTO roots(path) VALUES(?)", [text])?;
                tx.last_insert_rowid()
            };
            let promoted = photo_only.contains(&id);
            if promoted || !children.is_empty() {
                tx.execute("UPDATE state SET generation=generation+1", [])?;
            }
            if promoted {
                tx.execute("DELETE FROM photo_only_roots WHERE root_id=?", [id])?;
            }
            let root = Root {
                id,
                path: text.into(),
            };
            for (child, relative) in children {
                let prefix = format!("{}{}", relative.display(), std::path::MAIN_SEPARATOR);
                rebase_root(&tx, child, &root, &prefix)?;
            }
            result.push(FolderImport {
                root,
                folder: PathBuf::new(),
            });
        }
        tx.commit()?;
        Ok(result)
    }

    /// Index just the chosen originals. An explicitly registered folder keeps its recursive scope.
    pub fn import_photos(&self, paths: &[PathBuf]) -> Result<PhotoImport> {
        let tx = Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)?;
        let mut roots = self.import_roots()?;
        let mut photo_only = self.photo_only_roots()?;
        let mut selected = HashMap::<PathBuf, Root>::new();
        let mut result = PhotoImport::default();
        let mut changes = scan_moves::Changes::default();
        for path in paths {
            let path = path.canonicalize()?;
            let ext = extension(&path);
            ensure!(
                path.is_file() && supported(&ext),
                "対応していない写真形式です：{}",
                path.display()
            );
            let parent = path.parent().context("写真の保存場所を確認できません。")?;
            ensure!(
                !parent.ancestors().any(excluded_directory),
                "アプリ、写真ライブラリ、カタログのプレビュー保存先は登録できません。"
            );
            // Resolve the owning root once for a batch of photos in the same directory.
            if !selected.contains_key(parent) {
                let mut owner = None;
                for dir in parent.ancestors() {
                    if let Some(group) = roots.get_mut(&root_key(dir)) {
                        resolve_spellings(&tx, group, &mut photo_only, dir)?;
                        if let Some(root) = group.iter().find(|r| dir == Path::new(&r.path))
                            && (dir == parent || !photo_only.contains(&root.id))
                        {
                            owner = Some(root.clone());
                            break;
                        }
                    }
                }
                let root = if let Some(root) = owner {
                    root
                } else {
                    let text = parent.to_str().context("non-UTF8 root path")?;
                    tx.execute("INSERT INTO roots(path) VALUES(?)", [text])?;
                    let id = tx.last_insert_rowid();
                    tx.execute("INSERT INTO photo_only_roots VALUES(?)", [id])?;
                    photo_only.insert(id);
                    let root = Root {
                        id,
                        path: text.into(),
                    };
                    roots
                        .entry(root_key(parent))
                        .or_default()
                        .push(root.clone());
                    root
                };
                selected.insert(parent.to_owned(), root);
            }
            let root = &selected[parent];
            let f = file_record(root, &path, ext)?;
            let id = changes
                .index(&tx, root, &f, false, &mut result.report)?
                .context("Selected original changed during import")?;
            result.ids.push(id);
            result.report.visited += 1;
        }
        result.report.missing = changes.missing.len();
        if result.report.indexed > 0 {
            tx.execute("UPDATE state SET generation=generation+1", [])?;
        }
        tx.commit()?;
        result.roots = selected.into_values().collect();
        result.roots.sort_unstable_by_key(|root| root.id);
        result.roots.dedup_by_key(|root| root.id);
        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn readding_a_renamed_root_keeps_one_owner_and_bound_previews() -> Result<()> {
        for (old_name, new_name, photo_only, add_folder) in [
            ("Photos", "PHOTOS", false, true),
            ("Photos", "PHOTOS", true, false),
            ("Σ", "ς", true, true),
            ("Σ", "ς", false, false),
        ] {
            let dir = tempfile::tempdir()?;
            let old = dir.path().join(old_name);
            let new = dir.path().join(new_name);
            let relative = if !photo_only && !add_folder {
                "trip/one.jpg"
            } else {
                "one.jpg"
            };
            fs::create_dir_all(old.join(relative).parent().unwrap())?;
            fs::write(old.join(relative), b"one")?;
            let mut cat = Catalog::open(dir.path().join("catalog.db"))?;
            if !photo_only {
                cat.add_root(&old)?;
            }
            let imported = cat.import_photos(&[old.join(relative)])?;
            let root_id = imported.roots[0].id;
            let id = imported.ids[0];
            let data = r#"{"binding":{"storage_stamp":"original-key"}}"#;
            cat.save_library_preview(id, &cat.preview_stamp(id)?, Some(data), None)?;
            fs::rename(&old, &new)?;
            if !old.try_exists()? {
                fs::create_dir(&old)?;
                assert_ne!(cat.add_root(&new)?.id, root_id);
                continue;
            }
            if add_folder {
                assert_eq!(cat.add_root(&new)?.id, root_id);
            } else {
                let again = cat.import_photos(&[new.join(relative)])?;
                assert_eq!(again.roots[0].id, root_id);
                assert_eq!(again.ids, [id]);
                assert_eq!(again.report.unchanged, 1);
            }
            let roots = cat.roots()?;
            assert_eq!(roots.len(), 1);
            assert_eq!(Path::new(&roots[0].path), new.canonicalize()?);
            assert_eq!(
                cat.photo_only_roots()?.contains(&root_id),
                photo_only && !add_folder
            );
            assert_eq!(
                cat.library_preview(id)?.unwrap().stamp,
                cat.preview_stamp(id)?
            );
            for _ in 0..2 {
                let report = cat.scan(&AtomicBool::new(false), |_| {})?;
                assert_eq!(
                    (report.visited, report.indexed, report.unchanged),
                    (1, 0, 1)
                );
            }
        }
        Ok(())
    }

    #[test]
    fn reimporting_an_existing_duplicate_keeps_recursive_scope_and_both_selections() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let old = dir.path().join("Photos");
        let new = dir.path().join("PHOTOS");
        fs::create_dir(&old)?;
        fs::write(old.join("one.jpg"), b"one")?;
        fs::write(old.join("two.jpg"), b"two")?;
        let mut cat = Catalog::open(dir.path().join("catalog.db"))?;
        cat.add_root(&old)?;
        let ids = cat
            .import_photos(&[old.join("one.jpg"), old.join("two.jpg")])?
            .ids;
        fs::rename(&old, &new)?;
        if !old.try_exists()? {
            return Ok(());
        }
        // A previous import registered the new spelling as a separate photo-only root.
        cat.conn.execute(
            "INSERT INTO roots(path) VALUES(?)",
            [new.canonicalize()?.to_str().unwrap()],
        )?;
        let duplicate = cat.conn.last_insert_rowid();
        cat.conn
            .execute("INSERT INTO photo_only_roots VALUES(?)", [duplicate])?;
        cat.conn.execute(
            "UPDATE items SET root_id=? WHERE id=?",
            params![duplicate, ids[1]],
        )?;
        cat.conn.execute(
            "INSERT INTO items(root_id,path,name,name_norm,extension,size,modified,added,identity,rating)
             SELECT root_id,'two.jpg','two.jpg','two.jpg','jpg',0,0,0,'old:1',5 FROM items WHERE id=?",
            [ids[0]],
        )?;
        let displaced = cat.conn.last_insert_rowid();
        assert_eq!(
            cat.import_photos(&[new.join("one.jpg"), new.join("two.jpg")])?
                .ids,
            ids
        );
        assert_eq!(cat.roots()?.len(), 1);
        assert!(cat.photo_only_roots()?.is_empty());
        let retained = cat.detail(displaced)?.item;
        assert!(retained.missing);
        assert_eq!(retained.rating, 5);
        fs::write(new.join("three.jpg"), b"three")?;
        let scan = cat.scan(&AtomicBool::new(false), |_| {})?;
        assert_eq!((scan.indexed, scan.unchanged, scan.missing), (1, 2, 0));
        cat.check()
    }

    #[cfg(unix)]
    #[test]
    fn a_redirected_root_is_never_a_spelling_change() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let old = dir.path().join("Photos");
        let other = dir.path().join("Ｐhotos");
        assert_eq!(root_key(&old), root_key(&other));
        fs::create_dir(&old)?;
        let cat = Catalog::open(dir.path().join("catalog.db"))?;
        let root = cat.add_root(&old)?;
        fs::remove_dir(&old)?;
        fs::create_dir(&other)?;
        if old.try_exists()? {
            return Ok(());
        }
        std::os::unix::fs::symlink(&other, &old)?;
        fs::write(other.join("one.jpg"), b"one")?;
        let imported = cat.import_photos(&[other.join("one.jpg")])?;
        assert_ne!(imported.roots[0].id, root.id);
        assert_eq!(cat.add_root(&other)?.id, imported.roots[0].id);
        assert_eq!(cat.roots()?[0].path, root.path);
        Ok(())
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn displaced_selection_recovers_only_when_the_original_returns() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let selected = dir.path().join("photo.jpg");
        let saved = dir.path().join("saved.jpg");
        let moved = dir.path().join("moved.jpg");
        let mut cat = Catalog::open(dir.path().join("catalog.db"))?;
        fs::write(&selected, b"original")?;
        let id = cat.import_photos(std::slice::from_ref(&selected))?.ids[0];
        cat.set_attributes(&[id], Some(4), None, None)?;
        fs::rename(&selected, &saved)?;
        let cancel = AtomicBool::new(false);
        assert_eq!(cat.scan(&cancel, |_| {})?.missing, 1);
        fs::write(&selected, b"replacement")?;
        let replacement = cat.import_photos(std::slice::from_ref(&selected))?.ids[0];
        assert_ne!(id, replacement);
        assert_eq!(cat.detail(replacement)?.item.rating, 0);
        assert!(cat.detail(id)?.item.missing);
        let report = cat.scan(&cancel, |_| {})?;
        assert_eq!((report.visited, report.unchanged), (1, 1));
        fs::rename(&selected, &moved)?;
        assert_eq!(cat.import_photos(&[moved])?.ids, [replacement]);
        fs::write(&selected, b"unselected")?;
        assert_eq!(cat.scan(&cancel, |_| {})?.indexed, 0);
        assert!(cat.detail(id)?.item.missing);
        assert_eq!(cat.count(&Query::default())?, 1);
        fs::remove_file(&selected)?;
        fs::rename(&saved, &selected)?;
        let report = cat.scan(&cancel, |_| {})?;
        assert_eq!(
            (report.visited, report.indexed, report.unchanged),
            (2, 1, 1)
        );
        assert_eq!(cat.source_path(id)?, selected.canonicalize()?);
        assert_eq!(cat.detail(id)?.item.rating, 4);
        assert_eq!(cat.count(&Query::default())?, 2);
        Ok(())
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn selected_photo_rescan_follows_case_only_rename() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let old = dir.path().join("photo.jpg");
        let renamed = dir.path().join("PHOTO.JPG");
        let link = dir.path().join("linked.jpg");
        fs::write(&old, b"original")?;
        fs::hard_link(&old, &link)?;
        let mut cat = Catalog::open(dir.path().join("catalog.db"))?;
        let id = cat.import_photos(std::slice::from_ref(&old))?.ids[0];
        cat.set_attributes(&[id], Some(4), None, None)?;
        cat.save_develop_recipe(id, r#"{"version":1,"exposure":1}"#, 0)?;
        fs::rename(&old, &renamed)?;
        let cancel = AtomicBool::new(false);
        let resolves_old_name = old.try_exists()?;
        if resolves_old_name {
            let scan = cat.scan(&cancel, |_| {})?;
            assert_eq!((scan.visited, scan.indexed, scan.missing), (1, 1, 0));
        } else {
            // On a case-sensitive volume the new name requires an explicit selection.
            assert_eq!(cat.import_photos(std::slice::from_ref(&renamed))?.ids, [id]);
        }
        let photo = cat.detail(id)?.item;
        assert_eq!(photo.name, "PHOTO.JPG");
        assert_eq!(photo.rating, 4);
        assert_eq!(cat.develop_recipe(id)?.1, 1);
        assert_eq!(cat.source_path(id)?, renamed.canonicalize()?);
        assert_eq!(cat.scan(&cancel, |_| {})?.unchanged, 1);
        assert_eq!(cat.count(&Query::default())?, 1);
        let link_id = cat.import_photos(&[link])?.ids[0];
        assert_ne!(link_id, id);
        if resolves_old_name {
            fs::rename(&renamed, &old)?;
            let scan = cat.scan(&cancel, |_| {})?;
            assert_eq!((scan.indexed, scan.unchanged, scan.missing), (1, 1, 0));
            assert_eq!(cat.detail(id)?.item.name, "photo.jpg");
            assert_eq!(cat.detail(link_id)?.item.rating, 0);
        }
        Ok(())
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn moving_selected_original_into_folder_does_not_select_replacement() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let from = temp.path().join("from");
        let to = temp.path().join("to");
        fs::create_dir(&from)?;
        fs::create_dir(&to)?;
        let selected = from.join("one.jpg");
        let moved = to.join("one.jpg");
        fs::write(&selected, b"selected")?;
        let mut cat = Catalog::open(temp.path().join("catalog.db"))?;
        let id = cat.import_photos(std::slice::from_ref(&selected))?.ids[0];
        cat.add_root(&to)?;
        fs::rename(&selected, &moved)?;
        fs::write(&selected, b"unselected")?;
        assert!(cat.refresh_preview_source(id).is_err());
        assert!(cat.metadata_source(id).is_err());
        assert!(cat.source_path(id).is_err());
        let scan = cat.scan(&AtomicBool::new(false), |_| {})?;
        assert_eq!(cat.source_path(id)?, moved.canonicalize()?);
        assert_eq!(cat.count(&Query::default())?, 1);
        assert_eq!((scan.indexed, scan.missing), (1, 0));
        Ok(())
    }

    #[test]
    fn parent_selected_last_keeps_order_and_does_not_absorb_similar_names() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let [child, sibling, other, parent] = ["P/nested", "P-a", "P2", "P"].map(|name| dir.path().join(name));
        for folder in [&child, &sibling, &other] {
            fs::create_dir_all(folder)?;
        }
        let cat = Catalog::open(dir.path().join("catalog.db"))?;
        cat.add_roots(&[child.clone(), sibling.clone(), other.clone()])?;
        let roots = cat.add_roots(&[child, other.clone(), parent.clone(), other, sibling.clone()])?;
        assert_eq!(roots.len(), 3);
        assert_eq!(roots[1].path, parent.canonicalize()?.to_str().unwrap());
        assert_eq!(roots[2].path, sibling.canonicalize()?.to_str().unwrap());
        assert_eq!(cat.roots()?.len(), 3);
        Ok(())
    }

    #[test]
    fn disjoint_folder_imports_merge_and_promote_independent_photo_roots() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let first = dir.path().join("first");
        let nested = first.join("nested");
        let second = dir.path().join("second");
        fs::create_dir_all(&nested)?;
        fs::create_dir(&second)?;
        let a = nested.join("photo.jpg");
        let b = second.join("photo.jpg");
        fs::write(&a, b"first")?;
        fs::write(&b, b"second")?;
        let cat = Catalog::open(dir.path().join("catalog.db"))?;
        let imported = cat.import_photos(&[a.clone(), b.clone(), a.clone()])?;
        assert_eq!((imported.report.indexed, imported.report.unchanged), (2, 1));
        let roots = cat.add_roots(&[nested, first, second.clone(), second])?;
        assert_eq!(roots.len(), 2);
        assert!(cat.photo_only_roots()?.is_empty());
        for (i, path) in [a, b].iter().enumerate() {
            let id = imported.ids[i];
            assert_eq!(cat.detail(id)?.item.root_id, roots[i].id);
            assert_eq!(cat.source_path(id)?, path.canonicalize()?);
        }
        assert_eq!(cat.count(&Query::default())?, 2);
        cat.check()?;
        Ok(())
    }

    #[test]
    fn nested_import_only_scans_and_previews_selected_subtrees() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let parent = temp.path().join("写真");
        let child = parent.join("秋葉原");
        let sibling = parent.join("秋葉原2");
        fs::create_dir_all(child.join("選定"))?;
        fs::create_dir_all(&sibling)?;
        fs::write(child.join("old.NEF"), b"old")?;
        fs::write(sibling.join("keep.NEF"), b"keep")?;
        let mut cat = Catalog::open(temp.path().join("catalog.db"))?;
        let root = cat.add_root(&parent)?;
        let cancel = AtomicBool::new(false);
        cat.scan(&cancel, |_| {})?;
        fs::remove_file(child.join("old.NEF"))?;
        fs::write(child.join("選定/DSC_0391.NEF"), b"new")?;
        fs::write(sibling.join("unselected.NEF"), b"unselected")?;

        let targets = cat.import_folders(&[child.join("選定"), child.clone(), child.clone()])?;
        assert_eq!(targets.len(), 1);
        assert_eq!(targets[0].root.id, root.id);
        assert_eq!(targets[0].folder, Path::new("秋葉原"));
        let report = cat.scan_folder(root.id, &targets[0].folder, &cancel, |_| {})?;
        assert_eq!((report.visited, report.indexed, report.missing), (1, 1, 1));
        let ids = report.ids.unwrap();
        assert_eq!(ids.len(), 1);
        assert_eq!(
            cat.source_path(ids[0])?,
            child.join("選定/DSC_0391.NEF").canonicalize()?
        );
        assert_eq!(cat.count(&Query::default())?, 2);
        let siblings = cat.import_folders(&[child.clone(), sibling])?;
        assert_eq!(siblings.len(), 2);
        assert!(
            siblings
                .iter()
                .all(|selection| selection.root.id == root.id)
        );
        assert_eq!(cat.roots()?.len(), 1);
        assert!(
            cat.scan_folder(root.id, Path::new(".."), &cancel, |_| {})
                .is_err()
        );
        assert!(cat.scan_folder(root.id, &parent, &cancel, |_| {}).is_err());
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(temp.path(), parent.join("outside"))?;
            assert!(
                cat.scan_folder(root.id, Path::new("outside"), &cancel, |_| {})
                    .is_err()
            );
        }
        Ok(())
    }

    #[test]
    fn importing_parent_retains_edits_and_bound_previews_without_duplicates() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let parent = temp.path().join("写真");
        let child = parent.join("旅/秋葉原");
        fs::create_dir_all(&child)?;
        let photo = child.join("DSC_0391.NEF");
        fs::write(&photo, b"original")?;
        let mut cat = Catalog::open(temp.path().join("catalog.db"))?;
        let old = cat.add_root(&child)?;
        let cancel = AtomicBool::new(false);
        cat.scan(&cancel, |_| {})?;
        let id = cat.preview_items(Some(old.id), 0)?[0];
        cat.annotate(
            &[id],
            &Annotation {
                rating: 4,
                tags: vec!["夜景".into()],
                memo: "駅前".into(),
            },
        )?;
        cat.save_develop_recipe(id, r#"{"version":1,"exposure":1}"#, 0)?;
        let history = cat.develop_history(id, None)?[0].id;
        let data = r#"{"binding":{"storage_stamp":"original-key"}}"#;
        cat.save_library_preview(id, &cat.preview_stamp(id)?, Some(data), None)?;
        fs::write(parent.join("new.jpg"), b"new")?;

        let root = cat.add_root(&parent)?;
        let report = cat.scan_root(root.id, &cancel, |_| {})?;
        assert_eq!(
            (report.indexed, report.unchanged, report.missing),
            (1, 1, 0)
        );
        assert_eq!(cat.count(&Query::default())?, 2);
        let detail = cat.detail(id)?;
        assert_eq!((detail.item.root_id, detail.item.rating), (root.id, 4));
        assert_eq!(detail.tags, ["夜景"]);
        assert_eq!(detail.memo, "駅前");
        assert_eq!(cat.develop_history(id, None)?[0].id, history);
        assert_eq!(cat.develop_recipe(id)?.1, 1);
        assert_eq!(cat.source_path(id)?, photo.canonicalize()?);
        let cached = cat.library_preview(id)?.unwrap();
        assert_eq!(cached.stamp, cat.preview_stamp(id)?);
        assert_eq!(cached.data.as_deref(), Some(data));
        assert_eq!(cat.import_photos(&[photo])?.ids, [id]);
        cat.check()?;
        Ok(())
    }

    #[test]
    fn reopening_and_rescanning_only_checks_selected_originals() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let parent = temp.path().join("photos");
        let child = parent.join("trip");
        fs::create_dir_all(&child)?;
        let raw = parent.join("A.RAF");
        let jpeg = child.join("B.jpg");
        for path in [
            &raw,
            &jpeg,
            &child.join("other.jpg"),
            &parent.join("other.png"),
        ] {
            fs::write(path, b"original")?;
        }
        let db = temp.path().join("catalog.db");
        let cat = Catalog::open(&db)?;
        let result = cat.import_photos(&[jpeg.clone(), raw.clone()])?;
        let id = result.ids[0];
        assert_eq!((result.roots.len(), result.report.indexed), (2, 2));
        cat.conn
            .execute("UPDATE items SET rating=4 WHERE id=?", [id])?;
        assert_eq!(
            cat.import_photos(std::slice::from_ref(&jpeg))?
                .report
                .unchanged,
            1
        );
        drop(cat);

        let mut cat = Catalog::open(&db)?;
        let cancel = AtomicBool::new(false);
        fs::write(parent.join("new.dng"), b"new")?;
        let scan = cat.scan(&cancel, |_| {})?;
        assert_eq!((scan.visited, scan.unchanged, scan.indexed), (2, 2, 0));
        let offline = temp.path().join("offline.jpg");
        fs::rename(&jpeg, &offline)?;
        assert_eq!(cat.scan(&cancel, |_| {})?.missing, 1);
        assert!(cat.detail(id)?.item.missing);
        fs::rename(&offline, &jpeg)?;
        assert_eq!(cat.import_photos(std::slice::from_ref(&jpeg))?.ids, [id]);
        assert!(!cat.detail(id)?.item.missing);

        let root = cat.add_root(&parent)?;
        assert_eq!(cat.roots()?.len(), 1);
        assert_eq!(cat.scan_root(root.id, &cancel, |_| {})?.indexed, 3);
        let retained = cat.detail(id)?.item;
        assert_eq!((retained.root_id, retained.rating), (root.id, 4));
        assert_eq!(cat.source_path(id)?, jpeg.canonicalize()?);
        assert_eq!(cat.count(&Query::default())?, 5);
        let extra = child.join("extra.jpg");
        fs::write(&extra, b"extra")?;
        assert_eq!(cat.import_photos(&[extra])?.roots[0].id, root.id);
        assert!(cat.photo_only_roots()?.is_empty());
        Ok(())
    }

    #[test]
    fn invalid_selections_roll_back_and_relinked_photos_stay_selective() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let base = temp.path().canonicalize()?;
        let old = base.join("old");
        let new = base.join("new");
        fs::create_dir(&old)?;
        fs::create_dir(&new)?;
        let photo = old.join("one.jpg");
        let other = old.join("notes.txt");
        fs::write(&photo, b"one")?;
        fs::write(&other, b"notes")?;
        let mut cat = Catalog::open(base.join("catalog.db"))?;
        assert!(cat.import_photos(&[photo.clone(), other]).is_err());
        assert!(cat.roots()?.is_empty());
        let imported = cat.import_photos(std::slice::from_ref(&photo))?;
        fs::rename(&photo, new.join("one.jpg"))?;
        fs::write(new.join("two.jpg"), b"two")?;
        let relink = cat.relink_folder(imported.roots[0].id, Path::new(""), &new, || false)?;
        assert_eq!(relink.first_id, Some(imported.ids[0]));
        cat.scan(&AtomicBool::new(false), |_| {})?;
        assert_eq!(cat.count(&Query::default())?, 1);
        Ok(())
    }
}
