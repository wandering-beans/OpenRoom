//! Catalog-backed presets, named snapshots, and all-or-nothing batch edits.
use crate::{Catalog, HistoryEdit, SourceFile, now};
use anyhow::{Result, ensure};
use rusqlite::{Transaction, TransactionBehavior, params, types::ValueRef};
use serde::{Deserialize, Serialize};
use std::{
    io::{Read, Seek, SeekFrom, Write},
};

type ExportItem = (i64, Result<(SourceFile, Option<String>)>);

struct RecipeSpool {
    data: tempfile::SpooledTempFile,
    previous: Vec<u8>,
    offset: u64,
}

impl RecipeSpool {
    fn new(memory_limit: usize) -> Self {
        Self { data: tempfile::spooled_tempfile(memory_limit), previous: Vec::new(), offset: 0 }
    }

    fn capture(&mut self, tx: &rusqlite::Connection, id: i64) -> Result<Option<StoredRecipe>> {
        let mut query = tx.prepare_cached("SELECT recipe,revision FROM develop_edits WHERE item_id=?")?;
        let mut rows = query.query([id])?;
        let Some(row) = rows.next()? else {
            return Ok(None);
        };
        let _: i64 = row.get(1)?;
        let value = row.get_ref(0)?;
        let bytes = value.as_bytes()?;
        // Synced photos often share the same large mask.
        if bytes != self.previous {
            let start = self.data.stream_position()?;
            self.data.write_all(bytes)?;
            self.offset = start;
            self.previous.clear();
            self.previous.extend_from_slice(bytes);
        }
        Ok(Some(StoredRecipe {
            offset: self.offset,
            len: bytes.len(),
            compressed: matches!(value, ValueRef::Blob(_)),
        }))
    }
}

struct StoredRecipe {
    offset: u64,
    len: usize,
    compressed: bool,
}

impl StoredRecipe {
    fn decode(self, data: &mut tempfile::SpooledTempFile) -> Result<String> {
        data.seek(SeekFrom::Start(self.offset))?;
        let mut bytes = vec![0; self.len];
        data.read_exact(&mut bytes)?;
        if self.compressed {
            Ok(decode_recipe(ValueRef::Blob(&bytes))?)
        } else {
            Ok(String::from_utf8(bytes)?)
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
pub struct SavedRecipe {
    pub id: i64,
    pub name: String,
    pub recipe: String,
    pub created: i64,
}
/// Own a dedicated reader from submission until the recipes have been copied.
/// Closing it releases the WAL snapshot on success, cancellation, or error.
pub struct ExportPlan(Catalog);

impl ExportPlan {
    pub fn open(path: impl AsRef<std::path::Path>) -> Result<Self> {
        let catalog = Catalog::open_existing(path)?;
        // BEGIN is deferred. The first read freezes edits before the app unlocks the UI.
        catalog.conn.execute_batch("BEGIN; SELECT generation FROM state;")?;
        Ok(Self(catalog))
    }

    pub fn snapshots(
        self, ids: &[i64], raw: bool, cancelled: &dyn Fn() -> bool,
    ) -> Result<impl ExactSizeIterator<Item = ExportItem>> {
        let mut recipes = RecipeSpool::new(8 * 1024 * 1024);
        let mut jobs = Vec::with_capacity(ids.len());
        for &id in ids {
            if cancelled() {
                break;
            }
            let job = self.0.original(id).and_then(|original| {
                let recipe = if raw { None } else { recipes.capture(&self.0.conn, id)? };
                Ok((original, recipe))
            });
            jobs.push((id, job));
        }
        self.0.conn.execute_batch("COMMIT")?;
        // Release the WAL snapshot before any NAS access. Freeze file versions
        // before the first export, but decode just one recipe at a time.
        let jobs: Vec<_> = jobs.into_iter()
            .take_while(|_| !cancelled())
            .map(|(id, job)| (id, job.and_then(|(original, recipe)| Ok((original.for_export()?, recipe)))))
            .collect();
        Ok(jobs.into_iter().map(move |(id, job)| {
            let result = job.and_then(|(source, recipe)| {
                Ok((source, recipe.map(|entry| entry.decode(&mut recipes.data)).transpose()?))
            });
            (id, result)
        }))
    }
}

impl Catalog {
    pub fn saved_recipes(&self, item_id: Option<i64>) -> Result<Vec<SavedRecipe>> {
        Ok(self
            .conn
            .prepare(
                "SELECT id,name,recipe,created FROM saved_recipes WHERE item_id IS ? ORDER BY name,id",
            )?
            .query_map([item_id], |r| {
                Ok(SavedRecipe {
                    created: r.get(3)?,
                    id: r.get(0)?,
                    name: r.get(1)?,
                    recipe: decode_recipe(r.get_ref(2)?)?,
                })
            })?
            .collect::<rusqlite::Result<_>>()?)
    }
    pub fn store_recipe(&self, item_id: Option<i64>, name: &str, recipe: &str) -> Result<i64> {
        ensure!(
            !name.trim().is_empty() && name.len() <= 256 && recipe.len() <= 2_097_152,
            "Invalid saved recipe"
        );
        let value: serde_json::Value = serde_json::from_str(recipe)?;
        ensure!(value.is_object(), "Invalid recipe");
        self.conn.execute(
            "INSERT INTO saved_recipes(item_id,name,recipe,created) VALUES(?,?,?,?)",
            params![item_id, name.trim(), encode_recipe(recipe)?, now()],
        )?;
        Ok(self.conn.last_insert_rowid())
    }
    pub fn rename_saved_recipe(&self, id: i64, name: &str) -> Result<()> {
        ensure!(!name.trim().is_empty() && name.len() <= 256, "Invalid name");
        ensure!(
            self.conn.execute(
                "UPDATE saved_recipes SET name=? WHERE id=?",
                params![name.trim(), id]
            )? == 1,
            "Saved recipe not found"
        );
        Ok(())
    }
    pub fn delete_saved_recipe(&self, id: i64) -> Result<()> {
        ensure!(
            self.conn
                .execute("DELETE FROM saved_recipes WHERE id=?", [id])?
                == 1,
            "Saved recipe not found"
        );
        Ok(())
    }
    pub fn rename_history(&self, item_id: i64, id: i64, label: &str) -> Result<()> {
        ensure!(
            !label.trim().is_empty() && label.len() <= 256,
            "Invalid history name"
        );
        ensure!(
            self.conn.execute(
                "UPDATE develop_history SET label=? WHERE id=? AND item_id=?",
                params![label.trim(), id, item_id]
            )? == 1,
            "History not found"
        );
        Ok(())
    }
    /// Commit validated recipes together; stale revisions roll back the entire batch.
    pub fn save_develop_batch(&mut self, edits: &[(i64, HistoryEdit, i64)]) -> Result<()> {
        ensure!(
            !edits.is_empty() && edits.len() <= 500,
            "Invalid edit batch"
        );
        let mut tx = Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)?;
        let mut seen = std::collections::HashSet::new();
        for (id, edit, revision) in edits {
            ensure!(seen.insert(*id), "Duplicate photo");
            self.require_photo(*id)?;
            Self::store_develop_steps(
                tx.savepoint()?,
                *id,
                std::slice::from_ref(edit),
                *revision,
                false,
            )?;
        }
        tx.commit()?;
        Ok(())
    }
    pub fn apply_develop_batch_with_reader(
        &mut self, ids: &[i64], patch: &serde_json::Value, label: &str,
        is_adjusted: impl Fn(&str) -> bool, read: impl Fn(&str) -> Result<serde_json::Value>,
    ) -> Result<Vec<i64>> {
        ensure!(
            !ids.is_empty() && ids.len() <= 10000,
            "Select 1–10000 photos"
        );
        ensure!(
            patch.is_object() && patch.to_string().len() <= 2_097_152,
            "Invalid patch"
        );
        let mut tx = Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)?;
        let mut seen = std::collections::HashSet::new();
        let mut adjusted = Vec::new();
        for id in ids {
            ensure!(seen.insert(*id), "Duplicate photo");
            let (recipe, revision) = self.develop_recipe(*id)?;
            let mut value = read(recipe.as_deref().unwrap_or("{\"version\":1}"))?;
            ensure!(value.is_object(), "Invalid development recipe");
            for (key, entry) in patch.as_object().unwrap() {
                value[key] = entry.clone();
            }
            let recipe = value.to_string();
            if is_adjusted(&recipe) {
                adjusted.push(*id);
            }
            let edit = HistoryEdit {
                recipe,
                label: label.into(),
            };
            Self::store_develop_steps(tx.savepoint()?, *id, &[edit], revision, false)?;
        }
        tx.commit()?;
        Ok(adjusted)
    }
}

pub(crate) fn encode_recipe(recipe: &str) -> Result<rusqlite::types::Value> {
    if recipe.len() < 4096 {
        return Ok(rusqlite::types::Value::Text(recipe.into()));
    }
    let mut encoder = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::fast());
    encoder.write_all(recipe.as_bytes())?;
    Ok(rusqlite::types::Value::Blob(encoder.finish()?))
}
pub(crate) fn decode_recipe(value: rusqlite::types::ValueRef<'_>) -> rusqlite::Result<String> {
    let result = (|| -> Result<String> {
        match value {
            rusqlite::types::ValueRef::Text(bytes) => Ok(std::str::from_utf8(bytes)?.into()),
            rusqlite::types::ValueRef::Blob(bytes) => {
                let mut output = Vec::new();
                flate2::read::ZlibDecoder::new(bytes)
                    .take(2_097_153)
                    .read_to_end(&mut output)?;
                ensure!(output.len() <= 2_097_152, "Recipe exceeds 2 MiB");
                Ok(String::from_utf8(output)?)
            }
            _ => anyhow::bail!("Invalid stored recipe"),
        }
    })();
    result.map_err(|error| {
        rusqlite::Error::FromSqlConversionFailure(
            0,
            value.data_type(),
            Box::new(std::io::Error::other(error.to_string())),
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Query;
    use std::sync::atomic::AtomicBool;

    #[test]
    fn export_spool_shares_synced_masks_and_decodes_legacy_text_after_spilling() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let paths = ["a.jpg", "b.jpg", "c.jpg"].map(|name| dir.path().join(name));
        for path in &paths {
            std::fs::write(path, b"original")?;
        }
        let catalog = Catalog::open(dir.path().join("catalog.db"))?;
        let ids = catalog.import_photos(&paths)?.ids;
        let recipe = serde_json::json!({"version":1,"points":vec![[0.25,0.5];4096]}).to_string();
        let rusqlite::types::Value::Blob(blob) = encode_recipe(&recipe)? else { unreachable!() };
        for id in &ids[..2] {
            catalog.conn.execute("INSERT INTO develop_edits VALUES(?,?,1,0)", params![id, blob])?;
        }
        catalog.conn.execute("INSERT INTO develop_edits VALUES(?,?,1,0)", params![ids[2], recipe])?;
        let tx = catalog.conn.unchecked_transaction()?;
        let mut spool = RecipeSpool::new(blob.len());
        let first = spool.capture(&tx, ids[0])?.unwrap();
        let second = spool.capture(&tx, ids[1])?.unwrap();
        assert_eq!(spool.data.stream_position()?, blob.len() as u64);
        assert!(!spool.data.is_rolled());
        let legacy = spool.capture(&tx, ids[2])?.unwrap();
        assert!(spool.data.is_rolled());
        for entry in [first, legacy, second] {
            assert_eq!(entry.decode(&mut spool.data)?, recipe);
        }
        Ok(())
    }

    #[test]
    fn export_snapshots_freeze_one_revision_and_isolate_corrupt_rows() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let paths = ["a.jpg", "b.jpg", "c.jpg", "d.jpg"].map(|name| dir.path().join(name));
        for path in &paths {
            std::fs::write(path, b"original")?;
        }
        let db = dir.path().join("catalog.db");
        let mut catalog = Catalog::open(&db)?;
        let ids = catalog.import_photos(&paths)?.ids;
        catalog.conn.execute("INSERT INTO develop_edits VALUES(?,x'0102',1,0)", [ids[1]])?;
        catalog.conn.execute("INSERT INTO develop_edits VALUES(?,CAST(x'FF' AS TEXT),1,0)", [ids[2]])?;
        let before = r#"{"version":1,"exposure":1}"#;
        catalog.save_develop_recipe(ids[3], before, 0)?;
        for (_, job) in ExportPlan::open(&db)?.snapshots(&ids, true, &|| false)? {
            assert!(job?.1.is_none());
        }
        let plan = ExportPlan::open(&db)?;
        catalog.conn.execute("DELETE FROM develop_edits", [])?;
        let mut jobs = plan.snapshots(&ids, false, &|| false)?;
        // The reader is gone before accessing a potentially slow source drive.
        let busy: i64 = catalog.conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |r|r.get(0))?;
        assert_eq!(busy, 0);
        assert_eq!(catalog.develop_recipe(ids[3])?, (None, 0));
        drop(catalog);
        let (_, first) = jobs.next().unwrap();
        assert_eq!(first?.1, None);
        assert!(jobs.next().unwrap().1.is_err());
        assert!(jobs.next().unwrap().1.is_err());
        let (_, last) = jobs.next().unwrap();
        assert_eq!(last?.1.as_deref(), Some(before));
        Ok(())
    }

    #[test]
    fn large_recipes_are_compressed_and_bounded_on_read() {
        let recipe =
            serde_json::json!({"version":1,"masks":[{"points":vec![[0.25,0.5];4096]}]}).to_string();
        let encoded = encode_recipe(&recipe).unwrap();
        let rusqlite::types::Value::Blob(bytes) = encoded else {
            panic!("Large recipes should be compressed")
        };
        assert!(bytes.len() < recipe.len() / 10);
        assert_eq!(
            decode_recipe(rusqlite::types::ValueRef::Blob(&bytes)).unwrap(),
            recipe
        );
        assert!(decode_recipe(rusqlite::types::ValueRef::Blob(b"broken stream")).is_err());
        let huge = encode_recipe(&"x".repeat(2_097_153)).unwrap();
        let rusqlite::types::Value::Blob(bytes) = huge else {
            unreachable!()
        };
        assert!(decode_recipe(rusqlite::types::ValueRef::Blob(&bytes)).is_err());
    }
    #[test]
    fn pages_keep_photos_with_damaged_recipes_and_only_mark_returned_rows() {
        let dir = tempfile::tempdir().unwrap();
        let photos = dir.path().join("photos");
        std::fs::create_dir(&photos).unwrap();
        for name in ["a.jpg", "b.jpg", "c.jpg", "d.jpg"] {
            std::fs::write(photos.join(name), b"fixture").unwrap();
        }
        let mut catalog = Catalog::open(dir.path().join("catalog.db")).unwrap();
        catalog.add_root(&photos).unwrap();
        catalog.scan(&AtomicBool::new(false), |_| {}).unwrap();
        let q = Query::default();
        let all = catalog.page(&q, 4, None).unwrap().items;
        let edited = "some saved edits".repeat(512);
        for (index, value) in [
            encode_recipe("neutral").unwrap(),
            encode_recipe(&edited).unwrap(),
            rusqlite::types::Value::Blob(b"broken stream".to_vec()),
        ]
        .into_iter()
        .enumerate()
        {
            catalog
                .conn
                .execute(
                    "INSERT INTO develop_edits(item_id,recipe,revision,updated) VALUES(?,?,1,0)",
                    params![all[index].id, value],
                )
                .unwrap();
        }
        let adjusted = |recipe: &str| recipe == edited;
        let (first, ids) = catalog
            .page_with_adjustments(&q, 2, None, adjusted)
            .unwrap();
        assert_eq!(first.items, all[..2]);
        assert_eq!(ids, [all[1].id]);
        let (last, ids) = catalog
            .page_with_adjustments(&q, 2, first.next.as_ref(), adjusted)
            .unwrap();
        assert_eq!(last.items, all[2..]);
        assert!(last.next.is_none());
        assert_eq!(ids, [all[2].id]);
    }
    #[test]
    fn sync_rejects_a_damaged_recipe_and_rolls_back_earlier_photos() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let paths = ["a.jpg", "b.jpg"].map(|name| dir.path().join(name));
        for path in &paths {
            std::fs::write(path, b"original")?;
        }
        let mut catalog = Catalog::open(dir.path().join("catalog.db"))?;
        let ids = catalog.import_photos(&paths)?.ids;
        catalog
            .conn
            .execute("INSERT INTO develop_edits VALUES(?,'[]',1,0)", [ids[1]])?;
        let result = catalog.apply_develop_batch_with_reader(
            &ids,
            &serde_json::json!({"exposure":1}),
            "Sync",
            |_| false,
            |recipe| Ok(serde_json::from_str(recipe)?),
        );
        assert!(result.is_err());
        assert!(catalog.conn.is_autocommit());
        assert_eq!(catalog.develop_recipe(ids[0])?, (None, 0));
        assert!(catalog.develop_history(ids[0], None)?.is_empty());
        assert_eq!(catalog.preview_update(ids[0])?, None);
        assert_eq!(catalog.develop_recipe(ids[1])?, (Some("[]".into()), 1));
        Ok(())
    }
    #[test]
    fn failed_batch_commit_releases_the_writer_and_discards_edits() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let photo = dir.path().join("a.jpg");
        std::fs::write(&photo, b"original")?;
        let mut catalog = Catalog::open(dir.path().join("catalog.db"))?;
        let id = catalog.import_photos(&[photo])?.ids[0];
        // Fail COMMIT after the individual photo savepoint has succeeded.
        catalog.conn.execute_batch(
            "CREATE TEMP TRIGGER fail_batch AFTER INSERT ON develop_preview_updates BEGIN
               INSERT INTO saved_recipes(item_id,name,recipe,created) VALUES(-1,'test','{}',0);
             END;
             PRAGMA defer_foreign_keys=ON;",
        )?;
        let edit = HistoryEdit {
            recipe: r#"{"version":1}"#.into(),
            label: "Edit".into(),
        };
        let batch = [(id, edit, 0)];
        assert!(catalog.save_develop_batch(&batch).is_err());
        assert!(catalog.conn.is_autocommit());
        assert_eq!(catalog.develop_recipe(id)?, (None, 0));
        assert!(catalog.develop_history(id, None)?.is_empty());
        assert_eq!(catalog.preview_update(id)?, None);
        catalog.conn.execute_batch("DROP TRIGGER fail_batch")?;
        catalog.save_develop_batch(&batch)?;
        assert_eq!(catalog.develop_recipe(id)?.1, 1);
        Ok(())
    }
    #[test]
    fn batch_is_atomic_and_named_recipes_survive_backup() {
        let dir = tempfile::tempdir().unwrap();
        let photos = dir.path().join("photos");
        std::fs::create_dir(&photos).unwrap();
        for name in ["a.jpg", "b.jpg"] {
            std::fs::write(photos.join(name), b"untouched").unwrap();
        }
        let db = dir.path().join("catalog.db");
        let mut catalog = Catalog::open(&db).unwrap();
        catalog.add_root(&photos).unwrap();
        catalog.scan(&AtomicBool::new(false), |_| {}).unwrap();
        let ids: Vec<_> = catalog
            .page(&Query::default(), 10, None)
            .unwrap()
            .items
            .into_iter()
            .map(|item| item.id)
            .collect();
        catalog
            .save_develop_recipe(ids[0], r#"{"version":1,"contrast":20}"#, 0)
            .unwrap();
        let patch = serde_json::json!({"exposure":1.25});
        let read = |recipe: &str| Ok(serde_json::from_str(recipe)?);
        assert!(
            catalog
                .apply_develop_batch_with_reader(&[ids[0], i64::MAX], &patch, "同期", |_| false, read)
                .is_err()
        );
        assert_eq!(catalog.develop_recipe(ids[0]).unwrap().1, 1);
        assert_eq!(catalog.develop_history(ids[0], None).unwrap().len(), 2);
        catalog.apply_develop_batch_with_reader(&ids, &patch, "同期", |_| false, read).unwrap();
        // Only the first photo keeps another adjustment when exposure is reset.
        let adjusted = catalog.apply_develop_batch_with_reader(
            &ids, &serde_json::json!({"exposure":0}), "同期",
            |recipe| serde_json::from_str::<serde_json::Value>(recipe).unwrap()["contrast"] == 20,
            read,
        ).unwrap();
        assert_eq!(adjusted, [ids[0]]);
        let saved: serde_json::Value =
            serde_json::from_str(&catalog.develop_recipe(ids[0]).unwrap().0.unwrap()).unwrap();
        assert_eq!(saved["contrast"], 20);
        assert_eq!(saved["exposure"], 0);
        catalog
            .store_recipe(None, "部分プリセット", &patch.to_string())
            .unwrap();
        catalog
            .store_recipe(Some(ids[0]), "完成", &saved.to_string())
            .unwrap();
        let backup = dir.path().join("backup.db");
        catalog.backup(&backup).unwrap();
        let restored = Catalog::open(backup).unwrap();
        assert_eq!(restored.saved_recipes(None).unwrap().len(), 1);
        assert_eq!(
            restored.saved_recipes(Some(ids[0])).unwrap()[0].name,
            "完成"
        );
        assert_eq!(std::fs::read(photos.join("a.jpg")).unwrap(), b"untouched");
    }
}
