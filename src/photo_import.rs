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
        let tx = Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)?;
        let mut result = Vec::new();
        let mut photo_only = self.photo_only_roots()?;
        for path in paths {
            let path = path.canonicalize()?;
            ensure!(path.is_dir(), "root must be a directory");
            ensure!(
                !path.ancestors().any(excluded_directory),
                "アプリ、写真ライブラリ、カタログのプレビュー保存先は登録できません。"
            );
            let text = path.to_str().context("non-UTF8 root path")?;
            let mut existing_id = None;
            let mut children = Vec::new();
            for root in self.roots()? {
                let old = Path::new(&root.path);
                if old == path {
                    existing_id = Some(root.id);
                    continue;
                }
                if photo_only.contains(&root.id) {
                    if let Ok(relative) = old.strip_prefix(&path) {
                        children.push((root.id, relative.to_owned()));
                    }
                } else {
                    ensure!(
                        !path.starts_with(old) && !old.starts_with(&path),
                        "overlapping roots are not allowed"
                    );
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
                tx.execute(
                    "UPDATE items SET root_id=?,path=?||path WHERE root_id=?",
                    params![id, prefix, child],
                )?;
                tx.execute("DELETE FROM roots WHERE id=?", [child])?;
            }
            result.push(Root {
                id,
                path: text.into(),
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
