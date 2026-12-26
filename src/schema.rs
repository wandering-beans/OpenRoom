//! Opening, backing up and upgrading OpenRoom catalogs.
use super::{CATALOG_APPLICATION_ID, Catalog, library, photo_colors};
use anyhow::{Result, ensure};
use rusqlite::{Connection, Transaction, TransactionBehavior};
use std::path::Path;

impl Catalog {
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        if path != Path::new(":memory:") && !path.try_exists()? {
            ensure!(
                !reserved(path)?,
                "同名のカタログの関連ファイルが残っています。別の名前を指定してください。"
            );
        }
        Self::connect(path, rusqlite::OpenFlags::default())
    }

    /// Opening a selected catalog must never initialize a missing or empty file.
    pub fn open_existing(path: impl AsRef<Path>) -> Result<Self> {
        use rusqlite::OpenFlags;
        Self::connect(
            path.as_ref(),
            OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
    }

    fn connect(path: &Path, flags: rusqlite::OpenFlags) -> Result<Self> {
        let catalog = Self {
            conn: Connection::open_with_flags(path, flags)?,
        };
        let conn = &catalog.conn;
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        // Identify the format before any journal-mode change or migration.
        let application_id: i64 = conn.query_row("PRAGMA application_id", [], |r| r.get(0))?;
        let (version, indexed_previews): (i64, bool) = conn.query_row(
            "SELECT user_version, EXISTS(SELECT 1 FROM sqlite_schema WHERE type='index' AND name='foreign_preview_owner') FROM pragma_user_version",
            [], |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        ensure!(
            application_id == 0 || application_id == CATALOG_APPLICATION_ID,
            "This is not an OpenRoom catalog"
        );
        ensure!(
            (0..=12).contains(&version),
            "unsupported database schema {version}"
        );
        if version == 0 {
            ensure!(
                flags.contains(rusqlite::OpenFlags::SQLITE_OPEN_CREATE),
                "カタログの整合性を確認できません"
            );
            let tables: i64 = conn.query_row(
                "SELECT count(*) FROM sqlite_master WHERE name NOT LIKE 'sqlite_%'",
                [],
                |r| r.get(0),
            )?;
            ensure!(tables == 0, "This is not an OpenRoom catalog");
        } else if application_id == 0 {
            // Older OpenRoom catalogs have no application_id.
            ensure!(version <= 3, "Unrecognized catalog format");
            conn.prepare("SELECT i.id,i.root_id,i.path,i.identity,i.rating,i.tags,i.memo,r.path,s.generation,t.tag FROM items i,roots r,state s,item_tags t LIMIT 0")?;
        }
        backup_before_upgrade(&catalog, path, version)?;
        conn.execute_batch(
            "PRAGMA foreign_keys=ON; PRAGMA journal_mode=WAL; PRAGMA synchronous=FULL;",
        )?;
        if version == 0 {
            conn.execute_batch(&format!("BEGIN IMMEDIATE;
CREATE TABLE state (id INTEGER PRIMARY KEY CHECK(id=1), generation INTEGER NOT NULL);
INSERT INTO state VALUES(1,0);
CREATE TABLE roots(id INTEGER PRIMARY KEY AUTOINCREMENT, path TEXT NOT NULL UNIQUE);
CREATE TABLE items({});
CREATE UNIQUE INDEX item_location ON items(root_id,path) WHERE missing!=2;
CREATE TABLE item_tags(item_id INTEGER NOT NULL REFERENCES items(id) ON DELETE CASCADE,tag TEXT NOT NULL,PRIMARY KEY(item_id,tag));
CREATE INDEX tags_lookup ON item_tags(tag,item_id);
CREATE VIRTUAL TABLE search USING fts5(name_norm,tags_norm,memo_norm,content='items',content_rowid='id',tokenize='trigram');
{}
PRAGMA user_version=1; COMMIT;", FIELDS, ITEM_INDEXES))?;
        }
        if version < 2 {
            conn.execute_batch(
                "BEGIN IMMEDIATE;
CREATE INDEX IF NOT EXISTS item_extension_name ON items(extension,missing,name_norm,id);
PRAGMA user_version=2; COMMIT;",
            )?;
        }
        if version < 3 {
            conn.execute_batch("BEGIN IMMEDIATE;
CREATE TABLE IF NOT EXISTS develop_edits(item_id INTEGER PRIMARY KEY REFERENCES items(id) ON DELETE CASCADE,recipe TEXT NOT NULL,revision INTEGER NOT NULL,updated INTEGER NOT NULL);
PRAGMA user_version=3; COMMIT;")?;
        }
        if version < 4 {
            conn.execute_batch(&format!(
                "BEGIN IMMEDIATE; PRAGMA application_id={CATALOG_APPLICATION_ID}; PRAGMA user_version=4; COMMIT;"
            ))?;
        }
        if version < 5 {
            conn.execute_batch("BEGIN IMMEDIATE;
CREATE TABLE IF NOT EXISTS develop_history(id INTEGER PRIMARY KEY AUTOINCREMENT,item_id INTEGER NOT NULL REFERENCES items(id) ON DELETE CASCADE,recipe TEXT NOT NULL,label TEXT NOT NULL,created INTEGER NOT NULL);
CREATE INDEX IF NOT EXISTS history_item ON develop_history(item_id,id);
INSERT INTO develop_history(item_id,recipe,label,created)
SELECT item_id,recipe,'移行時の設定',updated FROM develop_edits d WHERE NOT EXISTS(SELECT 1 FROM develop_history h WHERE h.item_id=d.item_id);
PRAGMA user_version=5; COMMIT;")?;
        }
        if version < 6 {
            conn.execute_batch("BEGIN IMMEDIATE;
CREATE TABLE saved_recipes(id INTEGER PRIMARY KEY AUTOINCREMENT,item_id INTEGER REFERENCES items(id) ON DELETE CASCADE,name TEXT NOT NULL,recipe TEXT NOT NULL,created INTEGER NOT NULL);
CREATE INDEX saved_recipe_item ON saved_recipes(item_id);
PRAGMA user_version=6; COMMIT;")?;
        }
        if version < 7 {
            conn.execute_batch("BEGIN IMMEDIATE;
ALTER TABLE items ADD COLUMN flag INTEGER NOT NULL DEFAULT 0 CHECK(flag BETWEEN -1 AND 1);
ALTER TABLE items ADD COLUMN label TEXT NOT NULL DEFAULT '';
CREATE INDEX items_flag_rating ON items(flag,rating);
CREATE INDEX items_label ON items(label);
CREATE TABLE photo_metadata(item_id INTEGER PRIMARY KEY REFERENCES items(id) ON DELETE CASCADE,source_size INTEGER NOT NULL,source_modified INTEGER NOT NULL,date TEXT NOT NULL,camera TEXT NOT NULL,lens TEXT NOT NULL,iso TEXT NOT NULL,aperture TEXT NOT NULL,focal TEXT NOT NULL,fields TEXT NOT NULL,error TEXT);
CREATE INDEX metadata_date ON photo_metadata(date,item_id);
CREATE INDEX metadata_camera ON photo_metadata(camera,item_id);
CREATE INDEX metadata_lens ON photo_metadata(lens,item_id);
PRAGMA user_version=7; COMMIT;")?;
        }
        if version < 8 {
            conn.execute_batch("BEGIN IMMEDIATE;
CREATE TABLE IF NOT EXISTS library_previews(item_id INTEGER PRIMARY KEY REFERENCES items(id) ON DELETE CASCADE,stamp TEXT NOT NULL,data TEXT,error TEXT,updated INTEGER NOT NULL);
PRAGMA user_version=8; COMMIT;")?;
        }
        if version < 9 {
            conn.execute_batch("BEGIN IMMEDIATE;
DELETE FROM develop_history WHERE id IN (SELECT id FROM (SELECT id,row_number() OVER (PARTITION BY item_id ORDER BY id DESC) AS position FROM develop_history) WHERE position>11);
CREATE TABLE IF NOT EXISTS develop_preview_updates(item_id INTEGER PRIMARY KEY REFERENCES items(id) ON DELETE CASCADE,revision INTEGER NOT NULL,ready INTEGER NOT NULL DEFAULT 0);
PRAGMA user_version=9; COMMIT;")?;
        }
        if version < 10 {
            photo_colors::migrate(conn)?;
        }
        if version < 10 || !indexed_previews {
            library::migrate(conn)?;
        }
        if version < 11 {
            conn.execute_batch("BEGIN IMMEDIATE;
                CREATE TABLE IF NOT EXISTS photo_only_roots(root_id INTEGER PRIMARY KEY REFERENCES roots(id) ON DELETE CASCADE);
                PRAGMA user_version=11; COMMIT;")?;
        }
        if version < 12 {
            allow_displaced_photos(conn)?;
        }
        photo_colors::register(conn)?;
        Ok(catalog)
    }
    /// A consistent, compact, standalone snapshot, including committed WAL changes.
    /// Includes preview records; desktop backup also copies their companion images.
    pub fn backup(&self, destination: impl AsRef<Path>) -> Result<()> {
        let destination = destination.as_ref();
        ensure!(
            !reserved(destination)?,
            "保存先はすでに存在します。別の名前を指定してください。"
        );
        let parent = destination
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        let temporary = tempfile::Builder::new()
            .prefix(".openroom-")
            .tempfile_in(parent)?;
        self.conn.execute(
            "VACUUM INTO ?",
            [temporary
                .path()
                .to_str()
                .ok_or_else(|| anyhow::anyhow!("non-UTF8 catalog path"))?],
        )?;
        temporary.as_file().sync_all()?;
        ensure!(
            !reserved(destination)?,
            "保存先はすでに存在します。別の名前を指定してください。"
        );
        temporary.persist_noclobber(destination)?;
        Ok(())
    }
}

// SQLite may replay an old journal into an unrelated database with the same
// name. Never remove recovery files or attach a previous catalog's previews.
fn reserved(path: &Path) -> std::io::Result<bool> {
    for suffix in ["", "-wal", "-shm", "-journal", ".previews"] {
        let mut name = path.as_os_str().to_owned();
        name.push(suffix);
        match std::fs::symlink_metadata(name) {
            Ok(_) => return Ok(true),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => (),
            Err(err) => return Err(err),
        }
    }
    Ok(false)
}

fn backup_before_upgrade(catalog: &Catalog, path: &Path, version: i64) -> Result<()> {
    // A previous restore or an unrelated file may already occupy a backup name.
    let snapshots: &[&str] = match version {
        1..=7 => &["previews", "history-limit"],
        8 => &["history-limit"],
        9..=11 => &["moves"],
        _ => &[],
    };
    for name in snapshots {
        let mut backup = path.with_added_extension(format!("before-{name}.openroom"));
        let mut index = 1;
        while reserved(&backup)? {
            index += 1;
            backup = path.with_added_extension(format!("before-{name}-{index}.openroom"));
        }
        catalog.backup(backup)?;
    }
    Ok(())
}

const FIELDS: &str = "
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    root_id INTEGER NOT NULL REFERENCES roots(id),
    path TEXT NOT NULL,name TEXT NOT NULL,name_norm TEXT NOT NULL,
    extension TEXT NOT NULL,size INTEGER NOT NULL,modified INTEGER NOT NULL,added INTEGER NOT NULL,
    identity TEXT NOT NULL,missing INTEGER NOT NULL DEFAULT 0,
    rating INTEGER NOT NULL DEFAULT 0 CHECK(rating BETWEEN 0 AND 5),
    tags TEXT NOT NULL DEFAULT '[]',tags_norm TEXT NOT NULL DEFAULT '',
    memo TEXT NOT NULL DEFAULT '',memo_norm TEXT NOT NULL DEFAULT ''";

const ITEM_INDEXES: &str = "
CREATE INDEX item_identity ON items(identity);
CREATE INDEX item_name ON items(missing,name_norm,id);
CREATE INDEX item_added ON items(missing,added,id);
CREATE INDEX item_modified ON items(missing,modified,id);
CREATE INDEX item_size ON items(missing,size,id);
CREATE INDEX item_root ON items(root_id,missing);
CREATE INDEX item_extension ON items(extension,missing);
CREATE TRIGGER items_ai AFTER INSERT ON items BEGIN INSERT INTO search(rowid,name_norm,tags_norm,memo_norm) VALUES(new.id,new.name_norm,new.tags_norm,new.memo_norm); END;
CREATE TRIGGER items_ad AFTER DELETE ON items BEGIN INSERT INTO search(search,rowid,name_norm,tags_norm,memo_norm) VALUES('delete',old.id,old.name_norm,old.tags_norm,old.memo_norm); END;
CREATE TRIGGER items_au AFTER UPDATE OF name_norm,tags_norm,memo_norm ON items BEGIN INSERT INTO search(search,rowid,name_norm,tags_norm,memo_norm) VALUES('delete',old.id,old.name_norm,old.tags_norm,old.memo_norm); INSERT INTO search(rowid,name_norm,tags_norm,memo_norm) VALUES(new.id,new.name_norm,new.tags_norm,new.memo_norm); END;";

/// missing=0 is present, 1 is temporarily unavailable, 2 is displaced by another
/// original. Only a matching file identity or an explicit relink can recover 2.
fn allow_displaced_photos(conn: &Connection) -> Result<()> {
    // Older catalogs have UNIQUE(root_id,path) in the table definition. Rebuild it
    // without cascading deletions into edits, tags and previews. FTS rowids stay put.
    conn.execute_batch("PRAGMA foreign_keys=OFF")?;
    let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate)?;
    if tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_index_list('items') WHERE origin='u')",
        [],
        |row| row.get::<_, bool>(0),
    )? {
        tx.execute_batch(&format!(
            "
            CREATE TABLE new_items({FIELDS},
                flag INTEGER NOT NULL DEFAULT 0 CHECK(flag BETWEEN -1 AND 1),
                label TEXT NOT NULL DEFAULT '');
            INSERT INTO new_items SELECT * FROM items;
            UPDATE sqlite_sequence SET seq=max(seq,coalesce(
                (SELECT seq FROM sqlite_sequence WHERE name='items'),0)) WHERE name='new_items';
            DROP TABLE items;
            ALTER TABLE new_items RENAME TO items;
            CREATE UNIQUE INDEX item_location ON items(root_id,path) WHERE missing!=2;
            {ITEM_INDEXES}
            CREATE INDEX item_extension_name ON items(extension,missing,name_norm,id);
            CREATE INDEX items_flag_rating ON items(flag,rating);
            CREATE INDEX items_label ON items(label);"
        ))?;
        ensure!(
            !tx.prepare("PRAGMA foreign_key_check")?.exists([])?,
            "Invalid catalog references"
        );
    }
    tx.execute_batch("
        CREATE INDEX IF NOT EXISTS item_missing_location ON items(root_id,path) WHERE missing!=0;
        CREATE TRIGGER IF NOT EXISTS invalidate_legacy_metadata AFTER UPDATE OF identity ON items WHEN OLD.identity!=NEW.identity BEGIN
            DELETE FROM photo_metadata WHERE item_id=NEW.id AND source_identity IS NOT NEW.identity;
        END;
        CREATE TRIGGER IF NOT EXISTS color_source_changed AFTER UPDATE OF identity,size,modified ON items WHEN OLD.identity!=NEW.identity OR OLD.size!=NEW.size OR OLD.modified!=NEW.modified BEGIN
            UPDATE library_previews SET palette=NULL WHERE item_id=NEW.id;
        END;
        PRAGMA user_version=12;")?;
    tx.commit()?;
    conn.execute_batch("PRAGMA foreign_keys=ON")?;
    Ok(())
}

#[cfg(test)]
#[test]
fn v11_migration_keeps_edits_search_and_retired_ids() -> Result<()> {
    use crate::{Annotation, Catalog, Query};
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("catalog.db");
    let photo = dir.path().join("first.jpg");
    std::fs::write(&photo, b"first")?;
    let mut original = Catalog::open(&path)?;
    let id = original.import_photos(&[photo])?.ids[0];
    original.annotate(
        &[id],
        &Annotation {
            rating: 4,
            tags: vec!["portrait".into()],
            memo: "original".into(),
        },
    )?;
    original.save_develop_recipe(id, r#"{"version":1,"exposure":1}"#, 0)?;
    // Recreate the table constraint used before v12, including a gap in AUTOINCREMENT.
    original.conn.execute_batch(&format!(
        "
        PRAGMA foreign_keys=OFF;
        CREATE TABLE previous({FIELDS},flag INTEGER NOT NULL DEFAULT 0,
            label TEXT NOT NULL DEFAULT '',UNIQUE(root_id,path));
        INSERT INTO previous SELECT * FROM items;
        DROP TABLE items;
        ALTER TABLE previous RENAME TO items;
        UPDATE sqlite_sequence SET seq=100 WHERE name='items';
        PRAGMA user_version=11;"
    ))?;
    drop(original);

    let previous = dir.path().join("catalog.db.before-moves.openroom");
    std::fs::write(&previous, b"older snapshot")?;
    let journal = dir.path().join("catalog.db.before-moves-2.openroom-wal");
    std::fs::write(&journal, b"recovery data")?;
    let upgraded = Catalog::open_existing(&path)?;
    assert_eq!(std::fs::read(previous)?, b"older snapshot");
    assert_eq!(std::fs::read(journal)?, b"recovery data");
    let backup = Connection::open_with_flags(
        dir.path().join("catalog.db.before-moves-3.openroom"),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )?;
    assert_eq!(
        backup.pragma_query_value(None, "user_version", |r| r.get::<_, i64>(0))?,
        11
    );
    assert!(
        upgraded
            .conn
            .pragma_query_value(None, "foreign_keys", |r| r.get::<_, bool>(0))?
    );
    assert_eq!(upgraded.develop_recipe(id)?.1, 1);
    let query = Query {
        text: "portrait".into(),
        ..Default::default()
    };
    assert_eq!(upgraded.page(&query, 2, None)?.items[0].rating, 4);
    let second = dir.path().join("other.jpg");
    std::fs::write(&second, b"second")?;
    assert_eq!(upgraded.import_photos(&[second])?.ids, [101]);
    upgraded.check()
}

#[cfg(test)]
#[test]
fn creating_and_copying_catalogs_leave_orphaned_recovery_files_untouched() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let target = dir.path().join("photo.openroom");
    let catalog = crate::Catalog::open(":memory:")?;
    for suffix in ["-wal", "-shm", "-journal", ".previews"] {
        let old = dir.path().join(format!("photo.openroom{suffix}"));
        std::fs::write(&old, b"recover me")?;
        assert!(catalog.backup(&target).is_err());
        assert!(crate::Catalog::open(&target).is_err());
        assert!(!target.exists());
        assert_eq!(std::fs::read(&old)?, b"recover me");
        std::fs::remove_file(old)?;
    }
    catalog.backup(&target)?;
    crate::Catalog::open_existing(&target)?.check()
}
