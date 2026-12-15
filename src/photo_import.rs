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

impl Catalog {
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
        let mut paths = self
            .conn
            .prepare("SELECT path FROM items WHERE root_id=? AND id<=?")?;
        for relative in paths.query_map(params![root.id, last_id], |row| row.get::<_, String>(0))? {
            if cancel.load(Ordering::Relaxed) {
                report.cancelled = true;
                break;
            }
            let path = base.join(relative?);
            report.visited += 1;
            match path.canonicalize() {
                Ok(actual) if actual == path && actual.is_file() => {
                    match file_record(root, &path, extension(&path)) {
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
        let mut selected = Vec::<PathBuf>::new();
        for path in paths {
            let path = path.canonicalize()?;
            ensure!(path.is_dir(), "root must be a directory");
            ensure!(
                !path.ancestors().any(excluded_directory),
                "アプリ、写真ライブラリ、カタログのプレビュー保存先は登録できません。"
            );
            path.to_str().context("non-UTF8 root path")?;
            if selected.iter().any(|parent| path.starts_with(parent)) {
                continue;
            }
            selected.retain(|child| !child.starts_with(&path));
            selected.push(path);
        }

        let tx = Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)?;
        let mut result = Vec::new();
        let mut photo_only = self.photo_only_roots()?;
        'selection: for path in selected {
            let text = path.to_str().context("non-UTF8 root path")?;
            let mut existing_id = None;
            let mut children = Vec::new();
            for root in self.roots()? {
                let old = Path::new(&root.path);
                if old == path {
                    existing_id = Some(root.id);
                    continue;
                }
                if !photo_only.contains(&root.id)
                    && let Ok(folder) = path.strip_prefix(old)
                {
                    result.push(FolderImport {
                        root,
                        folder: folder.to_owned(),
                    });
                    continue 'selection;
                }
                if let Ok(relative) = old.strip_prefix(&path) {
                    children.push((root.id, relative.to_owned()));
                }
            }
            let id = if let Some(id) = existing_id {
                id
            } else {
                tx.execute("INSERT INTO roots(path) VALUES(?)", [text])?;
                tx.last_insert_rowid()
            };
            let promoted = photo_only.remove(&id);
            if promoted || !children.is_empty() {
                tx.execute("UPDATE state SET generation=generation+1", [])?;
            }
            if promoted {
                tx.execute("DELETE FROM photo_only_roots WHERE root_id=?", [id])?;
            }
            for (child, relative) in children {
                photo_only.remove(&child);
                let prefix = format!("{}{}", relative.display(), std::path::MAIN_SEPARATOR);
                // The original and its bound cache file stay in place. Only the split
                // between root and relative path changes, never the recorded revision.
                tx.execute(
                    "UPDATE library_previews AS p SET stamp=json_set(p.stamp,'$[0]',?1,'$[1]',?2||i.path)
                     FROM items i JOIN roots r ON r.id=i.root_id
                     WHERE i.root_id=?3 AND p.item_id=i.id AND CASE
                       WHEN json_valid(p.stamp) AND json_valid(p.data) THEN
                         json_extract(p.stamp,'$[0]')=r.path AND json_extract(p.stamp,'$[1]')=i.path
                         AND json_type(p.data,'$.binding.storage_stamp')='text' END",
                    params![text, prefix, child],
                )?;
                tx.execute(
                    "UPDATE items SET root_id=?,path=?||path WHERE root_id=?",
                    params![id, prefix, child],
                )?;
                tx.execute("DELETE FROM roots WHERE id=?", [child])?;
            }
            result.push(FolderImport {
                root: Root {
                    id,
                    path: text.into(),
                },
                folder: PathBuf::new(),
            });
        }
        tx.commit()?;
        Ok(result)
    }

    /// Index just the chosen originals. An explicitly registered folder keeps its recursive scope.
    pub fn import_photos(&self, paths: &[PathBuf]) -> Result<PhotoImport> {
        let tx = Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)?;
        let mut roots: HashMap<PathBuf, Root> = self
            .roots()?
            .into_iter()
            .map(|r| (PathBuf::from(&r.path), r))
            .collect();
        let mut photo_only = self.photo_only_roots()?;
        let mut selected = BTreeMap::new();
        let mut result = PhotoImport::default();
        let mut moved = HashSet::new();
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
            let mut owner = None;
            for dir in parent.ancestors() {
                if let Some(root) = roots.get(dir)
                    && (dir == parent || !photo_only.contains(&root.id))
                {
                    owner = Some(root.clone());
                    break;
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
                roots.insert(parent.to_owned(), root.clone());
                root
            };
            let f = file_record(&root, &path, ext)?;
            let (id, updated) = index_photo(&tx, &root, &f, &mut moved)?;
            result.ids.push(id);
            result.report.visited += 1;
            if updated {
                result.report.indexed += 1;
            } else {
                result.report.unchanged += 1;
            }
            selected.insert(root.id, root);
        }
        if result.report.indexed > 0 {
            tx.execute("UPDATE state SET generation=generation+1", [])?;
        }
        tx.commit()?;
        result.roots = selected.into_values().collect();
        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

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
        fs::remove_file(&jpeg)?;
        assert_eq!(cat.scan(&cancel, |_| {})?.missing, 1);
        assert!(cat.detail(id)?.item.missing);
        fs::write(&jpeg, b"back")?;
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
