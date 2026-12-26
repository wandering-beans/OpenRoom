//! Catalog indices for Lightroom-style attribute and metadata filtering.
use crate::{Catalog, Query, filter};
use anyhow::{Result, ensure};
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params, params_from_iter};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, path::{Path, PathBuf}};

pub(crate) fn migrate(conn: &Connection) -> Result<()> {
    let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate)?;
    if !tx.query_row("SELECT EXISTS(SELECT 1 FROM pragma_table_info('photo_metadata') WHERE name='source_identity')", [], |r| r.get::<_, bool>(0))? {
        tx.execute_batch("ALTER TABLE photo_metadata ADD COLUMN source_identity TEXT")?;
    }
    tx.execute_batch("CREATE TABLE IF NOT EXISTS metadata_index_state(id INTEGER PRIMARY KEY CHECK(id=1), generation INTEGER NOT NULL);
        INSERT OR IGNORE INTO metadata_index_state VALUES(1,0);
        CREATE TRIGGER IF NOT EXISTS metadata_index_insert AFTER INSERT ON photo_metadata BEGIN
            UPDATE metadata_index_state SET generation=generation+1 WHERE id=1;
        END;
        CREATE TRIGGER IF NOT EXISTS metadata_index_update AFTER UPDATE ON photo_metadata
            WHEN (OLD.fields,OLD.error,OLD.source_size,OLD.source_modified,OLD.source_identity) IS NOT
                 (NEW.fields,NEW.error,NEW.source_size,NEW.source_modified,NEW.source_identity) BEGIN
            UPDATE metadata_index_state SET generation=generation+1 WHERE id=1;
        END;
        CREATE TRIGGER IF NOT EXISTS metadata_index_delete AFTER DELETE ON photo_metadata BEGIN
            UPDATE metadata_index_state SET generation=generation+1 WHERE id=1;
        END;
        CREATE TRIGGER IF NOT EXISTS color_index_insert AFTER INSERT ON library_previews WHEN NEW.palette IS NOT NULL BEGIN
            UPDATE color_index_state SET generation=generation+1 WHERE id=1;
        END;
        CREATE TRIGGER IF NOT EXISTS color_index_delete AFTER DELETE ON library_previews WHEN OLD.palette IS NOT NULL BEGIN
            UPDATE color_index_state SET generation=generation+1 WHERE id=1;
        END;
        CREATE TABLE IF NOT EXISTS removed_previews(item_id INTEGER PRIMARY KEY, data TEXT);
        CREATE TABLE IF NOT EXISTS pending_trash_cleanup(id INTEGER PRIMARY KEY CHECK(id=1));")?;
    tx.execute_batch(&format!("CREATE INDEX IF NOT EXISTS foreign_preview_owner ON library_previews(item_id)
        WHERE {}", crate::previews::FOREIGN_PREVIEW_OWNER))?;
    tx.commit()?;
    Ok(())
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Facet {
    pub value: String,
    pub count: i64,
}
#[derive(Debug, Serialize)]
pub struct MetadataCandidate {
    pub id: i64,
    pub size: i64,
    pub modified: i64,
    pub identity: String,
}
impl Catalog {
    pub fn set_attributes(
        &mut self,
        ids: &[i64],
        rating: Option<u8>,
        flag: Option<i8>,
        label: Option<&str>,
    ) -> Result<()> {
        ensure!(
            !ids.is_empty() && ids.len() <= 10000,
            "Select 1–10000 photos"
        );
        ensure!(
            rating.is_none_or(|v| v <= 5) && flag.is_none_or(|v| (-1..=1).contains(&v)),
            "Invalid attribute"
        );
        ensure!(
            label.is_none_or(|v| ["", "red", "yellow", "green", "blue", "purple"].contains(&v)),
            "Invalid label"
        );
        let tx = self.conn.transaction()?;
        for id in ids {
            ensure!(tx.prepare_cached("UPDATE items SET rating=coalesce(?,rating),flag=coalesce(?,flag),label=coalesce(?,label) WHERE id=?")?.execute(params![rating,flag,label,id])? == 1,"Photo not found");
        }
        tx.execute("UPDATE state SET generation=generation+1 WHERE id=1", [])?;
        tx.commit()?;
        Ok(())
    }
    pub fn metadata_candidates(
        &self,
        query: &Query,
        limit: usize,
    ) -> Result<Vec<MetadataCandidate>> {
        self.metadata_candidates_after(query, limit, 0)
    }

    pub fn metadata_candidates_after(
        &self, query: &Query, limit: usize, after: i64,
    ) -> Result<Vec<MetadataCandidate>> {
        ensure!((1..=32).contains(&limit) && after >= 0, "Invalid metadata batch");
        // Index the selected source, including photos hidden by the current filters.
        let scope = Query {
            root_id: query.root_id,
            folder: query.folder.clone(),
            ..Default::default()
        };
        let (condition, mut args) = filter(&scope)?;
        args.push(after.into());
        Ok(self.conn.prepare_cached(&format!("SELECT id,size,modified,identity FROM items WHERE {condition} AND id>? AND NOT EXISTS(SELECT 1 FROM photo_metadata m WHERE m.item_id=items.id AND m.source_size=items.size AND m.source_modified=items.modified AND m.source_identity=items.identity AND m.error IS NULL) ORDER BY id LIMIT {limit}"))?
            .query_map(params_from_iter(args), |r| Ok(MetadataCandidate{id:r.get(0)?,size:r.get(1)?,modified:r.get(2)?,identity:r.get(3)?}))?.collect::<rusqlite::Result<_>>()?)
    }

    pub fn metadata_source(&self, id: i64) -> Result<(PathBuf, MetadataCandidate)> {
        let (source, (size, modified, identity), _) = self.current_source(id, true)?;
        Ok((source.path, MetadataCandidate { id, size, modified, identity }))
    }

    /// Reuse only metadata bound to the original currently at the registered location.
    pub fn photo_metadata(&self, id: i64, read: impl FnOnce(&Path) -> Result<BTreeMap<String, String>>) -> Result<BTreeMap<String, String>> {
        let (path, item) = self.metadata_source(id)?;
        let MetadataCandidate { size, modified, identity, .. } = &item;
        // Some network volumes expose only a path or an empty file identifier.
        if crate::scan_moves::reliable(identity)
            && let Some(json) = self.conn.query_row(
            "SELECT fields FROM photo_metadata WHERE item_id=? AND source_size=? AND source_modified=? AND source_identity=? AND error IS NULL",
            params![id, size, modified, identity], |row| row.get::<_, String>(0),
        ).optional()? && let Ok(fields) = serde_json::from_str(&json) {
            return Ok(fields);
        }
        let fields = read(&path)?;
        self.store_photo_metadata(&path, &item, &fields)?;
        Ok(fields)
    }

    /// The decoder runs outside SQLite. Never attach its fields to a replacement or relinked file.
    pub fn store_photo_metadata(
        &self, path: &Path, item: &MetadataCandidate, fields: &BTreeMap<String, String>,
    ) -> Result<()> {
        let (source, (size, modified, identity)) = self.source_with_stamp(item.id)?;
        ensure!(size == item.size && modified == item.modified && identity == item.identity
            && source == path, "撮影情報の読み込み中に原本が変更されました。");
        self.index_metadata(item, fields, None)
    }
    pub fn index_metadata(
        &self,
        item: &MetadataCandidate,
        fields: &BTreeMap<String, String>,
        error: Option<&str>,
    ) -> Result<()> {
        let field = |key: &str| fields.get(key).cloned().unwrap_or_default();
        let date = field("撮影日時")
            .chars()
            .take(10)
            .collect::<String>()
            .replace(':', "-");
        self.conn.execute("INSERT INTO photo_metadata(item_id,source_size,source_modified,source_identity,date,camera,lens,iso,aperture,focal,fields,error)
            SELECT id,size,modified,identity,?5,?6,?7,?8,?9,?10,?11,?12 FROM items WHERE id=?1 AND size=?2 AND modified=?3 AND identity=?4 AND missing=0
            ON CONFLICT(item_id) DO UPDATE SET source_size=excluded.source_size,source_modified=excluded.source_modified,source_identity=excluded.source_identity,
                date=excluded.date,camera=excluded.camera,lens=excluded.lens,iso=excluded.iso,aperture=excluded.aperture,focal=excluded.focal,fields=excluded.fields,error=excluded.error
            WHERE excluded.error IS NULL OR photo_metadata.error IS NOT NULL OR (source_size,source_modified,source_identity) IS NOT (excluded.source_size,excluded.source_modified,excluded.source_identity)",
            params![item.id,item.size,item.modified,item.identity,date,field("カメラ"),field("レンズ"),field("ISO"),field("絞り"),field("焦点距離"),serde_json::to_string(fields)?,error])?;
        Ok(())
    }
    pub fn metadata_facets(&self, query: &Query, field: &str) -> Result<Vec<Facet>> {
        ensure!(
            [
                "date",
                "camera",
                "lens",
                "iso",
                "aperture",
                "focal",
                "label",
                "extension"
            ]
            .contains(&field),
            "Invalid metadata field"
        );
        let mut query = query.clone();
        query.metadata.remove(field);
        if field == "label" {
            query.labels.clear();
        }
        if field == "extension" {
            query.extensions.clear();
        }
        let (condition, args) = filter(&query)?;
        let expression = if field == "label" || field == "extension" {
            field.to_string()
        } else {
            format!(
                "coalesce((SELECT {field} FROM photo_metadata m WHERE m.item_id=items.id AND m.source_size=items.size AND m.source_modified=items.modified AND (m.source_identity IS NULL OR m.source_identity=items.identity)),'')"
            )
        };
        Ok(self.conn.prepare(&format!("SELECT {expression} AS value,count(*) FROM items WHERE {condition} GROUP BY value ORDER BY value"))?
            .query_map(params_from_iter(args),|r|Ok(Facet{value:r.get(0)?,count:r.get(1)?}))?.collect::<rusqlite::Result<_>>()?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn metadata_reopens_without_reading_raw_and_rechecks_legacy_or_replaced_files() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("catalog.db");
        let path = dir.path().join("photo.jpg");
        std::fs::write(&path, b"old").unwrap();
        let mut catalog = Catalog::open(&db).unwrap();
        catalog.add_root(dir.path()).unwrap();
        catalog.scan(&std::sync::atomic::AtomicBool::new(false), |_| {}).unwrap();
        let id = catalog.metadata_candidates(&Query::default(), 1).unwrap()[0].id;
        let read = |p: &Path| Ok(BTreeMap::from([("カメラ".into(), std::fs::read_to_string(p)?)]));
        assert_eq!(catalog.photo_metadata(id, read).unwrap()["カメラ"], "old");
        drop(catalog);
        let catalog = Catalog::open(&db).unwrap();
        let cached = || catalog.photo_metadata(id, |_| panic!("reopened the RAW metadata worker")).unwrap();
        assert_eq!(cached()["カメラ"], "old");
        catalog.conn.execute("UPDATE photo_metadata SET source_identity=NULL, fields='{}'", []).unwrap();
        assert_eq!(catalog.photo_metadata(id, read).unwrap()["カメラ"], "old");
        assert_eq!(cached()["カメラ"], "old");
        let time = path.metadata().unwrap().modified().unwrap();
        let (source, pending) = catalog.metadata_source(id).unwrap();
        std::fs::rename(&path, dir.path().join("old-file")).unwrap();
        std::fs::write(&path, b"new").unwrap();
        std::fs::File::options().write(true).open(&path).unwrap().set_modified(time).unwrap();
        assert!(catalog.store_photo_metadata(&source, &pending, &BTreeMap::new()).is_err());
        assert_eq!(catalog.photo_metadata(id, read).unwrap()["カメラ"], "new");
        assert_eq!(cached()["カメラ"], "new");
    }

    #[test]
    fn metadata_index_scopes_sources_without_excluding_unindexed_photos() {
        let dir = tempfile::tempdir().unwrap();
        let mut catalog = Catalog::open(dir.path().join("catalog.db")).unwrap();
        let mut roots = Vec::new();
        for root in ["first", "second"] {
            let path = dir.path().join(root);
            for folder in ["selected", "selected/child", "selected-other"] {
                let folder = path.join(folder);
                std::fs::create_dir_all(&folder).unwrap();
                std::fs::write(folder.join("photo.jpg"), b"fixture").unwrap();
            }
            roots.push(catalog.add_root(path).unwrap().id);
        }
        catalog
            .scan(&std::sync::atomic::AtomicBool::new(false), |_| {})
            .unwrap();
        let folder = Query {
            root_id: Some(roots[1]),
            folder: Some(format!("selected{}", std::path::MAIN_SEPARATOR)),
            ..Default::default()
        };
        assert_eq!(catalog.count(&folder).unwrap(), 2);
        let first = catalog.page(&folder, 1, None).unwrap();
        let second = catalog.page(&folder, 1, first.next.as_ref()).unwrap();
        assert_ne!(first.items[0].id, second.items[0].id);
        assert!(second.next.is_none());
        let query = Query {
            rating: Some(5),
            metadata: BTreeMap::from([("camera".into(), vec!["Canon".into()])]),
            ..folder
        };
        assert_eq!(catalog.count(&query).unwrap(), 0);
        let candidates = catalog.metadata_candidates(&query, 32).unwrap();
        assert_eq!(candidates.len(), 2);
        for item in candidates {
            assert_eq!(catalog.detail(item.id).unwrap().item.root_id, roots[1]);
            catalog
                .index_metadata(&item, &BTreeMap::new(), None)
                .unwrap();
        }
        assert!(catalog.metadata_candidates(&query, 1).unwrap().is_empty());
        assert_eq!(
            catalog
                .metadata_candidates(&Query::default(), 32)
                .unwrap()
                .len(),
            4
        );
        assert!(
            catalog
                .metadata_candidates(
                    &Query {
                        folder: Some("../outside".into()),
                        ..query
                    },
                    16
                )
                .is_err()
        );
    }

    #[test]
    fn attribute_and_metadata_filters_survive_reopen_and_preserve_annotations() {
        let dir = tempfile::tempdir().unwrap();
        let photos = dir.path().join("photos");
        std::fs::create_dir(&photos).unwrap();
        for name in ["a.jpg", "b.jpg", "c.jpg"] {
            std::fs::write(photos.join(name), b"fixture").unwrap();
        }
        let db = dir.path().join("catalog.db");
        let mut catalog = Catalog::open(&db).unwrap();
        catalog.add_root(&photos).unwrap();
        catalog
            .scan(&std::sync::atomic::AtomicBool::new(false), |_| {})
            .unwrap();
        let ids: Vec<_> = catalog
            .page(&Query::default(), 100, None)
            .unwrap()
            .items
            .into_iter()
            .map(|p| p.id)
            .collect();
        catalog
            .set_attributes(&[ids[0]], Some(5), Some(1), Some("red"))
            .unwrap();
        catalog
            .set_attributes(&[ids[1]], Some(3), Some(-1), None)
            .unwrap();
        assert!(
            catalog
                .set_attributes(&[ids[0], 999999], Some(0), None, None)
                .is_err()
        );
        assert_eq!(catalog.detail(ids[0]).unwrap().item.rating, 5);
        for item in catalog.metadata_candidates(&Query::default(), 32).unwrap() {
            catalog
                .index_metadata(
                    &item,
                    &BTreeMap::from([
                        (
                            "カメラ".into(),
                            if item.id == ids[0] {
                                "Canon".into()
                            } else {
                                "Sony".into()
                            },
                        ),
                        ("撮影日時".into(), "2026:10:20 12:00:00".into()),
                        ("レンズ".into(), "18–150 mm".into()),
                    ]),
                    None,
                )
                .unwrap();
        }
        drop(catalog);
        let catalog = Catalog::open(db).unwrap();
        let q = Query {
            rating: Some(3),
            rating_mode: "gte".into(),
            ..Default::default()
        };
        assert_eq!(catalog.count(&q).unwrap(), 2);
        for (mode, expected) in [("eq", 1), ("lte", 2)] {
            assert_eq!(
                catalog
                    .count(&Query {
                        rating_mode: mode.into(),
                        ..q.clone()
                    })
                    .unwrap(),
                expected
            );
        }
        assert_eq!(
            catalog
                .count(&Query {
                    flags: vec![-1, 1],
                    ..Default::default()
                })
                .unwrap(),
            2
        );
        assert_eq!(
            catalog
                .count(&Query {
                    flags: vec![-1],
                    ..Default::default()
                })
                .unwrap(),
            1
        );
        let q = Query {
            metadata: BTreeMap::from([
                ("camera".into(), vec!["Canon".into()]),
                ("date".into(), vec!["2026".into()]),
            ]),
            labels: vec!["red".into()],
            ..Default::default()
        };
        assert_eq!(catalog.count(&q).unwrap(), 1);
        assert_eq!(
            catalog
                .metadata_facets(&Query::default(), "camera")
                .unwrap()
                .len(),
            2
        );
        assert!(
            catalog
                .metadata_candidates(&Query::default(), 32)
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            catalog
                .count(&Query {
                    metadata: BTreeMap::from([("date".into(), vec!["".into()])]),
                    ..Default::default()
                })
                .unwrap(),
            0,
            "An unknown date must not match every indexed date"
        );
        assert!(
            catalog
                .metadata_facets(&q, "camera; DROP TABLE items")
                .is_err()
        );
        catalog
            .conn
            .execute("UPDATE items SET modified=modified+1 WHERE id=?", [ids[0]])
            .unwrap();
        assert_eq!(
            catalog.count(&q).unwrap(),
            0,
            "A changed source invalidates its old metadata"
        );
        let pending = catalog.metadata_candidates(&Query::default(), 32).unwrap();
        assert_eq!(pending.len(), 1);
        let unknown_date = Query {
            metadata: BTreeMap::from([("date".into(), vec![String::new()])]),
            ..Default::default()
        };
        let facets = catalog.metadata_facets(&unknown_date, "date").unwrap();
        assert_eq!(
            facets
                .iter()
                .find(|facet| facet.value.is_empty())
                .unwrap()
                .count,
            1
        );
        assert_eq!(catalog.count(&unknown_date).unwrap(), 1);
        catalog
            .index_metadata(
                &pending[0],
                &BTreeMap::new(),
                Some("unreadable test source"),
            )
            .unwrap();
        assert_eq!(catalog.count(&unknown_date).unwrap(), 1);
        let retry = catalog.metadata_candidates(&Query::default(), 1).unwrap();
        assert_eq!(retry[0].id, pending[0].id);
        assert!(catalog.metadata_candidates_after(&Query::default(), 1, retry[0].id).unwrap().is_empty());
        catalog.index_metadata(&retry[0], &BTreeMap::new(), None).unwrap();
        assert!(catalog.metadata_candidates(&Query::default(), 1).unwrap().is_empty());
    }
}
