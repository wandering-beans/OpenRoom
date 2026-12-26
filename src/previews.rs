//! Persistent preview state uses catalog attributes without touching network originals.
use crate::{Catalog, now};
use anyhow::{Result, ensure};
use rusqlite::{OptionalExtension, Transaction, TransactionBehavior, params};

pub struct PreviewRecord {
    pub stamp: String,
    pub data: Option<String>,
    pub error: Option<String>,
}

/// One consistent view of an item, its edits and its stored preview pair.
pub struct PreviewSnapshot {
    pub id: i64,
    pub stamp: String,
    pub revision: Option<i64>,
    pub raw: bool,
    pub record: Option<PreviewRecord>,
    pub update: Option<(i64, bool)>,
}

fn stamp(row: &rusqlite::Row<'_>) -> Result<String> {
    Ok(serde_json::to_string(&(
        row.get_ref(0)?.as_str()?, row.get_ref(1)?.as_str()?,
        row.get::<_, i64>(2)?, row.get::<_, i64>(3)?,
        row.get_ref(4)?.as_str()?, row.get::<_, Option<i64>>(5)?.unwrap_or(0),
    ))?)
}

pub struct RemovedPreview {
    pub id: i64,
    pub data: Option<String>,
}

// Modern storage stamps start with their owning item ID. Index only records that
// can point into another item's namespace (or cannot be inspected at all).
pub(crate) const FOREIGN_PREVIEW_OWNER: &str = "data IS NOT NULL AND CASE WHEN json_valid(data)
    THEN CAST(coalesce(json_extract(data,'$.binding.storage_stamp'),stamp) AS INTEGER) NOT IN (0,item_id)
    ELSE 1 END";

impl Catalog {
    pub fn removed_preview_data(&self) -> Result<Option<Vec<RemovedPreview>>> {
        let full = self.conn.query_row(&format!("SELECT EXISTS(SELECT 1 FROM pending_trash_cleanup)
            OR EXISTS(SELECT 1 FROM library_previews WHERE {FOREIGN_PREVIEW_OWNER})"), [], |r| r.get::<_, bool>(0))?;
        if full {
            return Ok(None);
        }
        let mut query = self.conn.prepare("SELECT item_id,data FROM removed_previews")?;
        let records = query.query_map([], |r| Ok(RemovedPreview { id: r.get(0)?, data: r.get(1)? }))?;
        Ok(Some(records.collect::<rusqlite::Result<_>>()?))
    }

    /// Visit cache bindings without materializing all preview metadata at once.
    pub fn visit_stored_previews(&self, mut visit: impl FnMut(&str, &str) -> Result<()>) -> Result<()> {
        let mut query = self.conn.prepare("SELECT stamp,data FROM library_previews WHERE data IS NOT NULL")?;
        let mut rows = query.query([])?;
        while let Some(row) = rows.next()? {
            visit(row.get_ref(0)?.as_str()?, row.get_ref(1)?.as_str()?)?;
        }
        Ok(())
    }

    pub fn clear_verified_preview_error(&self, id: i64, record: &PreviewRecord) -> Result<()> {
        self.conn.execute(
            "UPDATE library_previews SET error=NULL WHERE item_id=? AND stamp=? AND data=? AND error=?",
            params![id, record.stamp, record.data, record.error],
        )?;
        Ok(())
    }

    pub fn preview_update(&self, id: i64) -> Result<Option<(i64, bool)>> {
        let mut query = self.conn.prepare_cached(
            "SELECT revision,ready FROM develop_preview_updates WHERE item_id=?",
        )?;
        Ok(query.query_row([id], |row| Ok((row.get(0)?, row.get(1)?))).optional()?)
    }
    pub fn release_preview_updates(&self, active_id: i64) -> Result<()> {
        self.conn.prepare_cached(
            "UPDATE develop_preview_updates SET ready=(item_id!=?1) WHERE ready!=(item_id!=?1)",
        )?.execute([active_id])?;
        Ok(())
    }

    // A rescan or relink makes a missing photo eligible again without losing its edit.
    fn pending_updates(&self) -> rusqlite::Result<rusqlite::CachedStatement<'_>> {
        self.conn.prepare_cached(
            "SELECT u.item_id,u.revision FROM develop_preview_updates u
             JOIN items i ON i.id=u.item_id
             WHERE u.ready=1 AND u.item_id>? AND i.missing=0 ORDER BY u.item_id LIMIT 32",
        )
    }

    pub fn has_pending_preview_updates(&self) -> Result<bool> {
        Ok(self.pending_updates()?.exists([0])?)
    }

    pub fn pending_preview_updates_after(&self, after: i64) -> Result<Vec<(i64, i64)>> {
        Ok(self.pending_updates()?
            .query_map([after], |row| Ok((row.get(0)?, row.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?)
    }

    pub fn complete_preview_update(&self, id: i64, revision: i64) -> Result<bool> {
        Ok(self.conn.execute(
            "DELETE FROM develop_preview_updates WHERE item_id=? AND revision=? AND ready=1",
            params![id, revision],
        )? != 0)
    }
    pub fn refresh_preview_source(&self, id: i64) -> Result<bool> {
        Ok(self.current_source(id, true)?.2)
    }

    pub(crate) fn current_source(&self, id: i64, refresh: bool) -> Result<(crate::SourceFile, crate::FileStamp, bool)> {
        let original = self.original(id)?;
        let source = original.resolve()?;
        let crate::Original { root, path, stamp: stored } = original;
        let current = source.version.stamp(&source.path)?;
        // Commit a new identity before a preview can prompt the first edit.
        if current == stored || (!refresh && current.2 == stored.2) {
            return Ok((source, current, false));
        }
        let tx = Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)?;
        // Do not bind edits to a different original before its new location is scanned.
        // A plain, unedited file may be atomically rewritten by another application.
        if stored.2 != current.2 && crate::scan_moves::reliable(&stored.2) && crate::scan_moves::reliable(&current.2) {
            let replaceable = self.unedited(id)? && tx.prepare_cached(
                "SELECT 1 FROM items WHERE id=?1
                 AND NOT EXISTS(SELECT 1 FROM photo_only_roots WHERE root_id=items.root_id)
                 AND NOT EXISTS(SELECT 1 FROM items WHERE identity=?2)",
            )?.exists(params![id, current.2])?;
            ensure!(replaceable, "原本が別の写真に置き換わりました。フォルダーを再読み込みしてください。");
        }
        // A scan or relink may have replaced the catalog entry while the disk was being read.
        let changed = tx.execute(
            "UPDATE items SET size=?,modified=?,identity=? WHERE id=? AND missing=0 AND path=?
             AND root_id=(SELECT id FROM roots WHERE path=?) AND size=? AND modified=? AND identity=?",
            params![current.0, current.1, current.2, id, path, root, stored.0, stored.1, stored.2],
        )? != 0;
        ensure!(changed, "読み込み中に原本の登録情報が変わりました。");
        tx.execute("UPDATE state SET generation=generation+1", [])?;
        tx.commit()?;
        Ok((source, current, true))
    }

    pub fn preview_stamp(&self, id: i64) -> Result<String> {
        let mut query = self.conn.prepare_cached(
            "SELECT r.path,i.path,i.size,i.modified,i.identity,d.revision
             FROM items i JOIN roots r ON r.id=i.root_id
             LEFT JOIN develop_edits d ON d.item_id=i.id WHERE i.id=?",
        )?;
        let mut rows = query.query([id])?;
        stamp(rows.next()?.ok_or(rusqlite::Error::QueryReturnedNoRows)?)
    }

    pub fn preview_snapshot(&self, id: i64) -> Result<Option<PreviewSnapshot>> {
        let mut query = self.conn.prepare_cached(
            "SELECT r.path,i.path,i.size,i.modified,i.identity,d.revision,i.extension,
                    p.stamp,p.data,p.error,u.revision,u.ready
             FROM items i JOIN roots r ON r.id=i.root_id
             LEFT JOIN develop_edits d ON d.item_id=i.id
             LEFT JOIN library_previews p ON p.item_id=i.id
             LEFT JOIN develop_preview_updates u ON u.item_id=i.id WHERE i.id=?",
        )?;
        let mut rows = query.query([id])?;
        let Some(row) = rows.next()? else { return Ok(None) };
        Ok(Some(PreviewSnapshot {
            id,
            stamp: stamp(row)?,
            revision: row.get(5)?,
            raw: crate::RAW_EXTENSIONS.contains(&row.get_ref(6)?.as_str()?),
            record: match row.get(7)? {
                Some(stamp) => Some(PreviewRecord { stamp, data: row.get(8)?, error: row.get(9)? }),
                None => None,
            },
            update: match row.get(10)? {
                Some(revision) => Some((revision, row.get(11)?)),
                None => None,
            },
        }))
    }

    pub fn is_raw_photo(&self, id: i64) -> Result<bool> {
        let mut query = self.conn.prepare_cached("SELECT extension FROM items WHERE id=?")?;
        let extension: String = query.query_row([id], |row| row.get(0))?;
        Ok(crate::RAW_EXTENSIONS.contains(&extension.as_str()))
    }

    pub fn library_preview(&self, id: i64) -> Result<Option<PreviewRecord>> {
        let mut query = self.conn.prepare_cached(
            "SELECT stamp,data,error FROM library_previews WHERE item_id=?",
        )?;
        Ok(query.query_row([id], |row| Ok(PreviewRecord {
            stamp: row.get(0)?, data: row.get(1)?, error: row.get(2)?,
        })).optional()?)
    }

    pub fn save_library_preview(
        &self,
        id: i64,
        stamp: &str,
        data: Option<&str>,
        error: Option<&str>,
    ) -> Result<bool> {
        self.save_library_preview_with_colors(id, stamp, data, error, None)
    }

    pub fn save_library_preview_with_colors(
        &self,
        id: i64,
        stamp: &str,
        data: Option<&str>,
        error: Option<&str>,
        palette: Option<&[u8]>,
    ) -> Result<bool> {
        // Reserve the writer before reading the revision; WAL read upgrades cannot wait.
        let tx = Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)?;
        if self.preview_stamp(id)? != stamp {
            return Ok(false);
        }
        tx.execute(
            "INSERT INTO library_previews(item_id,stamp,data,error,updated) VALUES(?,?,?,?,?) ON CONFLICT(item_id) DO UPDATE SET stamp=excluded.stamp,data=excluded.data,error=excluded.error,updated=excluded.updated",
            params![id,stamp,data,error,now()],
        )?;
        if let Some(colors) = palette {
            tx.execute(
                "UPDATE library_previews SET palette=?1 WHERE item_id=?2 AND palette IS NOT ?1",
                params![colors, id],
            )?;
        }
        tx.commit()?;
        Ok(true)
    }

    pub fn preview_items(&self, root_id: Option<i64>, after: i64) -> Result<Vec<i64>> {
        // Match the batch total and let SQLite seek by root and ID when a root is selected.
        let (condition, mut args) = crate::filter(&crate::Query {
            root_id,
            ..Default::default()
        })?;
        args.push(after.into());
        Ok(self.conn.prepare_cached(&format!(
            "SELECT id FROM items WHERE {condition} AND id>? ORDER BY id LIMIT 200"
        ))?
            .query_map(rusqlite::params_from_iter(args), |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?)
    }

    /// Select startup work from catalog records only, without opening originals or preview files.
    /// Completed previews are refreshed on demand when only the renderer changes.
    pub fn pending_library_preview_items(
        &self,
        root_id: Option<i64>,
        version: &str,
        failure_decoder: &str,
    ) -> Result<Vec<i64>> {
        let raw_extensions = serde_json::to_string(crate::RAW_EXTENSIONS)?;
        let supported = serde_json::to_string(crate::SUPPORTED_EXTENSIONS)?;
        Ok(self.conn.prepare(
            "WITH recorded AS (
                SELECT i.id,i.extension,i.path,i.size,i.modified,i.identity,r.path AS root_path,
                    COALESCE(d.revision,0) AS revision,
                    p.error,
                    CASE WHEN json_valid(p.stamp) THEN p.stamp END AS stamp,
                    CASE WHEN json_valid(p.data) THEN p.data END AS data
                FROM items i JOIN roots r ON r.id=i.root_id
                LEFT JOIN develop_edits d ON d.item_id=i.id
                LEFT JOIN library_previews p ON p.item_id=i.id
                WHERE i.missing=0 AND (?1 IS NULL OR i.root_id=?1)
                    AND i.extension IN (SELECT value FROM json_each(?5))
            )
            SELECT id FROM recorded WHERE
                json_extract(stamp,'$[0]') IS NOT root_path
                OR json_extract(stamp,'$[1]') IS NOT path
                OR json_extract(stamp,'$[2]') IS NOT size
                OR json_extract(stamp,'$[3]') IS NOT modified
                OR json_extract(stamp,'$[4]') IS NOT identity
                OR (json_extract(stamp,'$[5]') IS NOT revision AND NOT EXISTS (
                    SELECT 1 FROM develop_preview_updates u
                    WHERE u.item_id=recorded.id AND u.revision=recorded.revision AND u.ready=0
                ))
                OR (instr(error, ?4 || char(10)) IS NOT 1 AND (
                    error IS NOT NULL
                    OR json_extract(data,'$.version') IS NOT ?2
                    OR COALESCE(json_extract(data,'$.extension'),'') NOT IN ('avif','jpg')
                    OR COALESCE(json_extract(data,'$.large_bytes'),0)<=0
                    OR COALESCE(json_extract(data,'$.thumbnail_bytes'),0)<=0
                    OR (extension IN (SELECT value FROM json_each(?3))
                        AND COALESCE(json_extract(data,'$.raw_developed'),0)=0
                        AND COALESCE(json_extract(data,'$.camera_fallback'),0)=0)
                ))
            ORDER BY id"
        )?.query_map(params![root_id, version, raw_extensions, failure_decoder, supported], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicBool;

    #[cfg(any(unix, windows))]
    #[test]
    fn first_edit_after_preview_stays_with_the_replacement_on_rescan() -> Result<()> {
        use std::fs;

        let dir = tempfile::tempdir()?;
        let photo = dir.path().join("a.jpg");
        let moved = dir.path().join("b.jpg");
        fs::write(&photo, b"first")?;
        let mut catalog = Catalog::open(dir.path().join("catalog.db"))?;
        catalog.add_root(dir.path())?;
        let cancel = AtomicBool::new(false);
        catalog.scan(&cancel, |_| {})?;
        let id = catalog.preview_items(None, 0)?[0];

        fs::rename(&photo, &moved)?;
        fs::write(&photo, b"other")?;
        fs::File::options()
            .write(true)
            .open(&photo)?
            .set_modified(moved.metadata()?.modified()?)?;
        let preview = catalog.source_with_stamp(id)?;
        assert_eq!(fs::read(&preview.0)?, b"other");
        assert_eq!(catalog.original(id)?.stamp, preview.1);
        catalog.save_develop_recipe(id, r#"{"version":1,"exposure":1}"#, 0)?;
        catalog.scan(&cancel, |_| {})?;
        assert_eq!(catalog.source_with_stamp(id)?, preview);
        assert_eq!(catalog.develop_recipe(id)?.1, 1);
        let original = catalog.preview_items(None, 0)?[1];
        assert_eq!(catalog.source_path(original)?, moved.canonicalize()?);
        assert_eq!(catalog.develop_recipe(original)?.1, 0);

        fs::rename(&photo, dir.path().join("edited.jpg"))?;
        fs::write(&photo, b"third")?;
        assert!(catalog.source_with_stamp(id).is_err());
        assert_eq!(catalog.original(id)?.stamp, preview.1);
        Ok(())
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn read_only_lookup_requires_the_same_file_identity() -> Result<()> {
        use std::fs;

        let dir = tempfile::tempdir()?;
        let photo = dir.path().join("a.jpg");
        fs::write(&photo, b"first")?;
        let catalog = Catalog::open(dir.path().join("catalog.db"))?;
        catalog.add_root(dir.path())?;
        let id = catalog.import_photos(std::slice::from_ref(&photo))?.ids[0];
        let stored = catalog.preview_stamp(id)?;
        catalog.conn.execute_batch("PRAGMA query_only=ON")?;
        fs::write(&photo, b"changed in place")?;
        assert_eq!(catalog.source_with_stamp(id)?.1, crate::file_stamp(&photo)?);
        fs::rename(&photo, dir.path().join("b.jpg"))?;
        fs::write(&photo, b"replacement")?;
        assert!(catalog.source_with_stamp(id).is_err());
        assert_eq!(catalog.preview_stamp(id)?, stored);
        Ok(())
    }

    #[test]
    fn preview_validation_reads_only_source_attributes_and_skips_unchanged_writes() {
        let dir = tempfile::tempdir().unwrap();
        let photo = dir.path().join("image.jpg");
        std::fs::write(&photo, b"photo").unwrap();
        let db = dir.path().join("catalog.db");
        let mut catalog = Catalog::open(&db).unwrap();
        catalog.add_root(dir.path()).unwrap();
        catalog.scan(&AtomicBool::new(false), |_| {}).unwrap();
        let id = catalog.page(&crate::Query::default(), 1, None).unwrap().items[0].id;
        let before = catalog.preview_stamp(id).unwrap();
        let mut connection = rusqlite::Connection::open(&db).unwrap();
        let writer = connection.transaction_with_behavior(TransactionBehavior::Immediate).unwrap();
        catalog.conn.busy_timeout(std::time::Duration::from_millis(50)).unwrap();
        assert!(!catalog.refresh_preview_source(id).unwrap());
        writer.rollback().unwrap();
        catalog.conn.execute("UPDATE items SET tags='unreadable' WHERE id=?", [id]).unwrap();
        std::fs::write(&photo, b"updated photo").unwrap();
        assert!(catalog.refresh_preview_source(id).unwrap());
        assert_ne!(catalog.preview_stamp(id).unwrap(), before);
        assert!(!catalog.refresh_preview_source(id).unwrap());
    }

    #[test]
    fn startup_candidates_use_catalog_changes_without_opening_photos() {
        let dir = tempfile::tempdir().unwrap();
        let mut catalog = Catalog::open(dir.path().join("catalog.db")).unwrap();
        let root = catalog.add_root(dir.path()).unwrap();
        for index in 1..=8 {
            catalog.conn.execute("INSERT INTO items(id,root_id,path,name,name_norm,extension,size,modified,added,identity) VALUES(?,?,?,'photo','photo','jpg',1,1,1,'identity')",
                params![index, root.id, format!("not-on-disk-{index}.jpg")]).unwrap();
            let data = r#"{"version":"v1","extension":"jpg","large_bytes":20,"thumbnail_bytes":10,"render_version":"render1"}"#;
            catalog.save_library_preview(index, &catalog.preview_stamp(index).unwrap(), Some(data), None).unwrap();
        }
        let pending = |catalog: &Catalog| catalog.pending_library_preview_items(None, "v1", "render1").unwrap();
        assert!(pending(&catalog).is_empty(), "valid records must not require originals or cache files");
        catalog.conn.execute("DELETE FROM library_previews WHERE item_id=1", []).unwrap();
        catalog.conn.execute("UPDATE library_previews SET error='interrupted' WHERE item_id=2", []).unwrap();
        catalog.conn.execute("UPDATE items SET modified=2 WHERE id=3", []).unwrap();
        catalog.save_develop_recipe(4, r#"{"version":1,"exposure":1}"#, 0).unwrap();
        catalog.conn.execute("UPDATE library_previews SET data='broken JSON' WHERE item_id=5", []).unwrap();
        catalog.conn.execute("UPDATE library_previews SET stamp='broken JSON' WHERE item_id=6", []).unwrap();
        catalog.conn.execute("UPDATE library_previews SET data=json_set(data,'$.large_bytes',0) WHERE item_id=7", []).unwrap();
        catalog.conn.execute("UPDATE items SET rating=5,flag=1 WHERE id=8", []).unwrap();
        assert_eq!(pending(&catalog), vec![1,2,3,5,6,7], "editing retains its saved preview until selection changes");
        catalog.release_preview_updates(0).unwrap();
        assert_eq!(pending(&catalog), vec![1,2,3,4,5,6,7]);
        catalog.conn.execute("UPDATE items SET missing=1 WHERE id=1", []).unwrap();
        assert_eq!(pending(&catalog), vec![2,3,4,5,6,7]);
        assert!(catalog.pending_library_preview_items(Some(root.id + 1), "v1", "render1").unwrap().is_empty());
    }

    #[test]
    fn startup_defers_renderer_changes_but_still_recovers_incomplete_previews() {
        let dir = tempfile::tempdir().unwrap();
        let mut catalog = Catalog::open(dir.path().join("catalog.db")).unwrap();
        let root = catalog.add_root(dir.path()).unwrap();
        for (id, extension) in [(1, "nef"), (2, "jpg")] {
            catalog.conn.execute("INSERT INTO items(id,root_id,path,name,name_norm,extension,size,modified,added,identity) VALUES(?,?,?,'photo','photo',?,1,1,1,'identity')",params![id,root.id,format!("photo-{id}"),extension]).unwrap();
        }
        catalog.save_develop_recipe(2, r#"{"version":1,"exposure":1}"#, 0).unwrap();
        let pending = |catalog: &Catalog| catalog.pending_library_preview_items(None, "v1", "render1").unwrap();
        for (id, version) in [(1, "raw1"), (2, "render1")] {
            let data = serde_json::json!({"version":"v1","extension":"jpg","large_bytes":20,"thumbnail_bytes":10,"render_version":version,"raw_developed":true});
            catalog.save_library_preview(id, &catalog.preview_stamp(id).unwrap(), Some(&data.to_string()), None).unwrap();
        }
        assert!(pending(&catalog).is_empty());
        catalog.conn.execute("UPDATE library_previews SET data=json_set(data,'$.render_version','old')", []).unwrap();
        assert!(pending(&catalog).is_empty(), "a renderer update must not enqueue completed RAW or edited JPEG photos");
        catalog.conn.execute("UPDATE library_previews SET data=json_set(data,'$.raw_developed',0,'$.camera_fallback',1) WHERE item_id=1", []).unwrap();
        assert!(pending(&catalog).is_empty(), "supported camera fallbacks remain reusable");
        catalog.conn.execute("UPDATE library_previews SET data=json_set(data,'$.camera_fallback',0) WHERE item_id=1", []).unwrap();
        assert_eq!(pending(&catalog), vec![1]);
    }

    #[test]
    fn preview_save_waits_for_writer_and_rechecks_revision() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("catalog.db");
        let mut catalog = Catalog::open(&path).unwrap();
        let root = catalog.add_root(dir.path()).unwrap();
        catalog.conn.execute("INSERT INTO items(root_id,path,name,name_norm,extension,size,modified,added,identity) VALUES(?,'a.jpg','a.jpg','a.jpg','jpg',1,1,1,'a')", [root.id]).unwrap();
        let id = catalog.preview_items(None, 0).unwrap()[0];
        let stamp = catalog.preview_stamp(id).unwrap();
        let worker = Catalog::open(&path).unwrap();
        catalog.conn.execute_batch("BEGIN IMMEDIATE").unwrap();
        catalog
            .save_develop_recipe(id, r#"{"version":1,"exposure":1}"#, 0)
            .unwrap();
        let (started, start) = std::sync::mpsc::channel();
        let (sent, result) = std::sync::mpsc::channel();
        let thread = std::thread::spawn(move || {
            started.send(()).unwrap();
            sent.send(worker.save_library_preview(id, &stamp, Some("obsolete"), None))
                .unwrap();
        });
        start.recv().unwrap();
        let early = result.recv_timeout(std::time::Duration::from_millis(100));
        catalog.conn.execute_batch("COMMIT").unwrap();
        thread.join().unwrap();
        assert!(
            matches!(early, Err(std::sync::mpsc::RecvTimeoutError::Timeout)),
            "Save should wait for the writer, got {early:?}"
        );
        assert!(!result.recv().unwrap().unwrap());
        assert!(catalog.library_preview(id).unwrap().is_none());
    }

    #[test]
    fn undo_save_waits_for_preview_writer() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("catalog.db");
        let catalog = Catalog::open(&path).unwrap();
        let root = catalog.add_root(dir.path()).unwrap();
        catalog.conn.execute("INSERT INTO items(root_id,path,name,name_norm,extension,size,modified,added,identity) VALUES(?,'a.jpg','a.jpg','a.jpg','jpg',1,1,1,'a')", [root.id]).unwrap();
        let id = catalog.preview_items(None, 0).unwrap()[0];
        let mut worker = Catalog::open(&path).unwrap();
        catalog.conn.execute_batch("BEGIN IMMEDIATE").unwrap();
        catalog
            .conn
            .execute(
                "INSERT INTO library_previews(item_id,stamp,data,error,updated) VALUES(?,'stamp','{}',NULL,0)",
                [id],
            )
            .unwrap();
        let (started, start) = std::sync::mpsc::channel();
        let (sent, result) = std::sync::mpsc::channel();
        let thread = std::thread::spawn(move || {
            started.send(()).unwrap();
            sent.send(worker.save_develop_undo(
                id,
                &[crate::HistoryEdit {
                    recipe: r#"{"version":1,"exposure":1}"#.into(),
                    label: "edit".into(),
                }],
                0,
            ))
            .unwrap();
        });
        start.recv().unwrap();
        let early = result.recv_timeout(std::time::Duration::from_millis(100));
        catalog.conn.execute_batch("COMMIT").unwrap();
        thread.join().unwrap();
        assert!(
            matches!(early, Err(std::sync::mpsc::RecvTimeoutError::Timeout)),
            "Undo should wait for the writer, got {early:?}"
        );
        assert_eq!(result.recv().unwrap().unwrap(), 1);
        assert_eq!(catalog.develop_recipe(id).unwrap().1, 1);
        assert_eq!(catalog.develop_history(id, None).unwrap().len(), 1);
    }

    #[test]
    fn parallel_preview_saves_undo_and_scans_do_not_lock_each_other_out() {
        let dir = tempfile::tempdir().unwrap();
        let photos = dir.path().join("photos");
        std::fs::create_dir(&photos).unwrap();
        std::fs::write(photos.join("a.jpg"), b"untouched").unwrap();
        let path = dir.path().join("catalog.db");
        let mut catalog = Catalog::open(&path).unwrap();
        catalog.add_root(&photos).unwrap();
        catalog.scan(&AtomicBool::new(false), |_| {}).unwrap();
        let id = catalog.preview_items(None, 0).unwrap()[0];
        let start = std::sync::Barrier::new(4);
        std::thread::scope(|scope| {
            for role in 0..4 {
                let path = &path;
                let photos = &photos;
                let start = &start;
                scope.spawn(move || {
                    let mut catalog = Catalog::open(path).unwrap();
                    // Sustained writes can exceed the app's lock timeout on slow CI disks.
                    catalog
                        .conn
                        .busy_timeout(std::time::Duration::from_secs(60))
                        .unwrap();
                    start.wait();
                    for revision in 0..200 {
                        match role {
                            0 | 1 => {
                                let stamp = catalog.preview_stamp(id).unwrap();
                                catalog
                                    .save_library_preview(id, &stamp, Some("{}"), None)
                                    .unwrap();
                            }
                            2 => {
                                catalog
                                    .save_develop_undo(
                                        id,
                                        &[crate::HistoryEdit {
                                            recipe: format!(
                                                r#"{{"version":1,"exposure":{}}}"#,
                                                revision % 5
                                            ),
                                            label: "edit".into(),
                                        }],
                                        revision,
                                    )
                                    .unwrap();
                            }
                            _ => {
                                catalog.add_roots(std::slice::from_ref(photos)).unwrap();
                                assert_eq!(
                                    catalog
                                        .scan(&AtomicBool::new(false), |_| {})
                                        .unwrap()
                                        .unchanged,
                                    1
                                );
                            }
                        }
                    }
                });
            }
        });
        assert_eq!(catalog.develop_recipe(id).unwrap().1, 200);
        assert_eq!(catalog.develop_history(id, None).unwrap().len(), 1);
        assert_eq!(std::fs::read(photos.join("a.jpg")).unwrap(), b"untouched");
        assert_eq!(
            catalog
                .conn
                .query_row("PRAGMA quick_check", [], |row| row.get::<_, String>(0))
                .unwrap(),
            "ok"
        );
    }

    #[test]
    fn preview_state_survives_offline_sources_and_rejects_obsolete_edits() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("photos");
        std::fs::create_dir(&root).unwrap();
        std::fs::write(root.join("photo.jpg"), b"fixture").unwrap();
        let mut catalog = Catalog::open(dir.path().join("catalog.db")).unwrap();
        catalog.add_root(&root).unwrap();
        catalog.scan(&AtomicBool::new(false), |_| {}).unwrap();
        let id = catalog.preview_items(None, 0).unwrap()[0];
        let stamp = catalog.preview_stamp(id).unwrap();
        assert!(
            catalog
                .save_library_preview(id, &stamp, Some("{}"), None)
                .unwrap()
        );
        std::fs::rename(&root, dir.path().join("offline")).unwrap();
        assert_eq!(catalog.preview_stamp(id).unwrap(), stamp);
        assert_eq!(
            catalog
                .library_preview(id)
                .unwrap()
                .unwrap()
                .data
                .as_deref(),
            Some("{}")
        );
        catalog
            .save_develop_recipe(id, "{\"version\":1,\"exposure\":1}", 0)
            .unwrap();
        assert!(
            !catalog
                .save_library_preview(id, &stamp, Some("obsolete"), None)
                .unwrap()
        );
        assert_ne!(catalog.preview_stamp(id).unwrap(), stamp);
    }

    #[test]
    fn deferred_updates_are_coalesced_persistent_and_revision_checked() {
        let dir = tempfile::tempdir().unwrap();
        let photos = dir.path().join("photos");
        std::fs::create_dir(&photos).unwrap();
        std::fs::write(photos.join("a.jpg"), b"photo").unwrap();
        let path = dir.path().join("catalog.db");
        let mut catalog = Catalog::open(&path).unwrap();
        catalog.add_root(&photos).unwrap();
        catalog.scan(&AtomicBool::new(false), |_| {}).unwrap();
        let id = catalog.preview_items(None, 0).unwrap()[0];
        let settings = r#"{"version":1,"exposure":1}"#;
        catalog.save_develop_recipe(id, settings, 0).unwrap();
        catalog.save_develop_recipe(id, settings, 1).unwrap();
        assert!(!catalog.has_pending_preview_updates().unwrap());
        catalog.release_preview_updates(id).unwrap();
        assert!(!catalog.has_pending_preview_updates().unwrap());
        catalog.release_preview_updates(id + 1).unwrap();
        assert!(catalog.has_pending_preview_updates().unwrap());
        assert_eq!(catalog.pending_preview_updates_after(0).unwrap(), vec![(id, 2)]);
        std::fs::rename(photos.join("a.jpg"), dir.path().join("away.jpg")).unwrap();
        catalog.scan(&AtomicBool::new(false), |_| {}).unwrap();
        assert!(!catalog.has_pending_preview_updates().unwrap(), "skip missing originals until rescan");
        assert_eq!(catalog.preview_update(id).unwrap(), Some((2, true)));
        std::fs::rename(dir.path().join("away.jpg"), photos.join("a.jpg")).unwrap();
        catalog.scan(&AtomicBool::new(false), |_| {}).unwrap();
        assert_eq!(catalog.pending_preview_updates_after(0).unwrap(), vec![(id, 2)]);
        assert!(!catalog.complete_preview_update(id, 1).unwrap());
        assert_eq!(catalog.preview_update(id).unwrap(), Some((2, true)));
        catalog.save_develop_recipe(id, settings, 2).unwrap();
        assert!(!catalog.complete_preview_update(id, 2).unwrap());
        drop(catalog);
        let reopened = Catalog::open(path).unwrap();
        assert_eq!(reopened.preview_update(id).unwrap(), Some((3, false)));
        reopened.release_preview_updates(id + 1).unwrap();
        assert!(reopened.complete_preview_update(id, 3).unwrap());
        assert!(reopened.preview_update(id).unwrap().is_none());
    }

    #[test]
    fn preview_jobs_match_the_photo_count_across_roots_and_legacy_records() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let catalog = Catalog::open(dir.path().join("catalog.db"))?;
        catalog.conn.execute("INSERT INTO roots VALUES(1,'first'),(2,'second')", [])?;
        for (id, root, extension, missing) in [
            (1, 1, "jpg", false),
            (2, 2, "jpg", false),
            (3, 1, "pdf", false),
            (4, 1, "nef", true),
            (5, 1, "nef", false),
        ] {
            catalog.conn.execute(
                "INSERT INTO items(id,root_id,path,name,name_norm,extension,size,modified,added,identity,missing)
                 VALUES(?,?,?,'photo','photo',?,1,1,1,'identity',?)",
                params![id, root, id.to_string(), extension, missing],
            )?;
        }
        assert_eq!(catalog.count(&crate::Query::default())?, 3);
        assert_eq!(catalog.preview_items(None, 0)?, [1, 2, 5]);
        assert_eq!(catalog.preview_items(Some(1), 1)?, [5]);
        assert_eq!(catalog.pending_library_preview_items(None, "v1", "decoder")?, [1, 2, 5]);
        Ok(())
    }

    #[test]
    fn preview_jobs_page_through_one_hundred_thousand_catalog_entries() {
        let dir = tempfile::tempdir().unwrap();
        let mut catalog = Catalog::open(dir.path().join("catalog.db")).unwrap();
        let root = catalog.add_root(dir.path()).unwrap();
        let tx = catalog.conn.transaction().unwrap();
        {
            let mut statement = tx.prepare("INSERT INTO items(root_id,path,name,name_norm,extension,size,modified,added,identity) VALUES(?,?,?,?,'jpg',1,1,1,?)").unwrap();
            for id in 0..100_000 {
                let name = format!("photo-{id:06}.jpg");
                statement
                    .execute(params![root.id, name, name, name, id.to_string()])
                    .unwrap();
            }
        }
        tx.commit().unwrap();
        let mut after = 0;
        let mut count = 0;
        loop {
            let ids = catalog.preview_items(Some(root.id), after).unwrap();
            if ids.is_empty() {
                break;
            }
            assert!(ids.len() <= 200 && ids[0] > after);
            count += ids.len();
            after = *ids.last().unwrap();
        }
        assert_eq!(count, 100_000);
    }
}
