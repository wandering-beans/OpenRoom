use super::{FileRecord, Root, ScanReport, file_stamp, insert_file, normalize};
use anyhow::Result;
use rusqlite::{OptionalExtension, Transaction, params};
use std::{collections::HashSet, io::ErrorKind, path::Path};

#[derive(Default)]
pub(super) struct Changes {
    // A missing original may reappear under a different name later in the same scan.
    pub missing: HashSet<i64>,
    pub concurrent: bool,
}

pub(super) fn reliable(identity: &str) -> bool {
    !identity.starts_with("path:") && identity.split(':').nth(1).is_some_and(|n| n != "0")
}

impl Changes {
    pub fn index(
        &mut self,
        tx: &Transaction<'_>,
        root: &Root,
        file: &FileRecord,
        selected_only: bool,
        report: &mut ScanReport,
    ) -> Result<Option<i64>> {
        let old = tx.prepare_cached(
            "SELECT id,size,modified,identity,missing FROM items WHERE root_id=? AND path=? AND missing!=2",
        )?.query_row(params![root.id, file.path], |row| Ok((
            row.get::<_, i64>(0)?, row.get::<_, i64>(1)?, row.get::<_, i64>(2)?,
            row.get::<_, String>(3)?, row.get::<_, bool>(4)?,
        ))).optional()?;
        if let Some((id, size, modified, identity, false)) = &old
            && *size == file.size && *modified == file.modified && *identity == file.identity
        {
            report.unchanged += 1;
            return Ok(Some(*id));
        }
        // A concurrent import can also have moved the row out of this path entirely.
        if (self.concurrent || old.is_some())
            && !file_stamp(&Path::new(&root.path).join(&file.path)).is_ok_and(|(size, time, key)|
                size == file.size && time == file.modified && key == file.identity)
        {
            report.errors.push(format!("走査中に原本が変更されました：{}", file.path));
            return Ok(old.map(|row| row.0));
        }

        let owner = if old.as_ref().is_none_or(|row| row.3 != file.identity) && reliable(&file.identity) {
            moved_original(tx, root, file)?
        } else {
            None
        };
        let replace = old.as_ref().is_some_and(|row| {
            row.3 != file.identity && reliable(&row.3) && reliable(&file.identity)
        });
        if let Some((id, _, _, _, missing)) = old {
            // Even after an offline scan, a name alone cannot identify a restored original.
            if owner.is_none() && !replace {
                tx.prepare_cached("UPDATE items SET size=?,modified=?,identity=?,missing=0 WHERE id=?")?
                    .execute(params![file.size, file.modified, file.identity, id])?;
                report.indexed += 1;
                self.missing.remove(&id);
                return Ok(Some(id));
            }
            tx.prepare_cached("UPDATE items SET missing=2 WHERE id=?")?.execute([id])?;
            if !missing {
                self.missing.insert(id);
            }
        }
        // A photo-only root never implicitly selects a new file at an old name.
        if selected_only && owner.is_none() {
            return Ok(None);
        }
        let id = if let Some(id) = owner {
            tx.prepare_cached(
                "UPDATE items SET root_id=?,path=?,name=?,name_norm=?,extension=?,size=?,modified=?,
                 missing=0 WHERE id=?",
            )?.execute(params![root.id, file.path, file.name, normalize(&file.name),
                file.extension, file.size, file.modified, id])?;
            self.missing.remove(&id);
            id
        } else {
            insert_file(tx, root.id, file)?
        };
        report.indexed += 1;
        Ok(Some(id))
    }
}

/// A case-insensitive volume may resolve the previous spelling. A symlink
/// pointing at the new name must never be treated as a spelling change.
pub(super) fn direct_path(path: &Path, actual: &Path) -> bool {
    // Trailing separators make symlink_metadata follow the final symlink on Unix.
    path == actual || path.components().collect::<std::path::PathBuf>().ancestors().all(|part| {
        part.symlink_metadata().is_ok_and(|meta| !meta.is_symlink())
    })
}

// Keep the directory open across the walk so a replacement at the very same
// path cannot retire ratings or edits. A photo-only folder may be search-only.
pub(super) fn directory(path: &Path) -> Result<(std::path::PathBuf, Option<same_file::Handle>)> {
    let actual = path.canonicalize()?;
    anyhow::ensure!(actual.is_dir() && direct_path(path, &actual), "登録フォルダーの参照先が変わりました。");
    let handle = same_file::Handle::from_path(&actual).ok();
    Ok((actual, handle))
}

fn moved_original(tx: &Transaction<'_>, root: &Root, file: &FileRecord) -> Result<Option<i64>> {
    let mut owners = tx.prepare_cached(
        "SELECT i.id,r.path,i.path FROM items i JOIN roots r ON r.id=i.root_id WHERE i.identity=?",
    )?;
    let mut rows = owners.query([&file.identity])?;
    let mut candidate = None;
    let mut count = 0;
    let mut spelling = None;
    while let Some(row) = rows.next()? {
        count += 1;
        let id = row.get(0)?;
        let previous = Path::new(row.get_ref(1)?.as_str()?).join(row.get_ref(2)?.as_str()?);
        match previous.symlink_metadata() {
            Err(error) if error.kind() == ErrorKind::NotFound => candidate = Some(id),
            Ok(meta) if meta.is_file() => {
                let Ok(actual) = previous.canonicalize() else { continue };
                if !direct_path(&previous, &actual) { continue; }
                if file_stamp(&actual).is_ok_and(|stamp| stamp.2 != file.identity) {
                    candidate = Some(id);
                } else {
                    let destination = Path::new(&root.path).join(&file.path);
                    if destination.canonicalize().as_ref().ok() == Some(&actual)
                        && direct_path(&destination, &actual)
                    {
                        if spelling.is_some() { return Ok(None); }
                        spelling = Some(id);
                    }
                }
            }
            _ => (),
        }
    }
    // Hard links have the same file identity. Only the exact directory entry
    // distinguishes them, even when the filesystem folds Unicode differently.
    Ok(spelling.or(if count == 1 { candidate } else { None }))
}

#[cfg(all(test, any(unix, windows)))]
#[test]
fn case_only_rename_preserves_edits_without_merging_hard_links() -> Result<()> {
    use crate::{Catalog, Query};
    use std::{fs, sync::atomic::AtomicBool};

    let dir = tempfile::tempdir()?;
    let photos = dir.path().join("photos");
    fs::create_dir(&photos)?;
    let old = photos.join("image.jpg");
    let renamed = photos.join("IMAGE.JPG");
    fs::write(&old, b"original")?;
    let mut catalog = Catalog::open(dir.path().join("catalog.db"))?;
    catalog.add_root(&photos)?;
    let cancel = AtomicBool::new(false);
    catalog.scan(&cancel, |_| {})?;
    let id = catalog.page(&Query::default(), 1, None)?.items[0].id;
    catalog.set_attributes(&[id], Some(5), None, None)?;
    fs::rename(&old, &renamed)?;
    catalog.scan(&cancel, |_| {})?;
    let photo = catalog.detail(id)?.item;
    assert_eq!(photo.name, "IMAGE.JPG");
    assert!(!photo.missing);
    assert_eq!(photo.rating, 5);
    fs::hard_link(&renamed, photos.join("linked.jpg"))?;
    catalog.scan(&cancel, |_| {})?;
    let items = catalog.page(&Query::default(), 3, None)?.items;
    assert_eq!(items.len(), 2);
    assert_eq!(items[0].id, id);
    assert_eq!(items[1].rating, 0);
    if old.try_exists()? {
        fs::rename(&renamed, &old)?;
        assert_eq!(catalog.import_photos(&[old])?.ids, [id]);
        assert_eq!(catalog.detail(items[1].id)?.item.name, "linked.jpg");
    }
    Ok(())
}

#[cfg(all(test, any(unix, windows)))]
#[test]
fn cross_root_replacement_keeps_edits_on_moved_original() -> Result<()> {
    use crate::{Catalog, Query};
    use std::{fs, sync::atomic::AtomicBool};

    for (import, source_first) in [(true, true), (true, false), (false, true), (false, false)] {
        let dir = tempfile::tempdir()?;
        let from = dir.path().join("from");
        let to = dir.path().join("to");
        fs::create_dir(&from)?;
        fs::create_dir(&to)?;
        let old = from.join("photo.jpg");
        let new = to.join("moved.jpg");
        fs::write(&old, b"original")?;
        let mut cat = Catalog::open(dir.path().join("catalog.db"))?;
        cat.add_roots(&if source_first { [from, to] } else { [to, from] })?;
        let id = cat.import_photos(std::slice::from_ref(&old))?.ids[0];
        cat.set_attributes(&[id], Some(5), None, None)?;
        cat.save_develop_recipe(id, r#"{"version":1,"exposure":1}"#, 0)?;
        fs::rename(&old, &new)?;
        fs::write(&old, b"replacement")?;
        let cancel = AtomicBool::new(false);
        if import {
            let mut paths = [old.clone(), new.clone()];
            if !source_first {
                paths.reverse();
            }
            let result = cat.import_photos(&paths)?;
            assert_eq!(result.ids[usize::from(source_first)], id);
            assert_ne!(result.ids[usize::from(!source_first)], id);
            assert_eq!(result.report.indexed, 2);
        } else {
            let scan = cat.scan(&cancel, |_| {})?;
            assert_eq!((scan.indexed, scan.missing), (2, 0));
        }
        assert_eq!(cat.source_path(id)?, new.canonicalize()?);
        assert_eq!(cat.detail(id)?.item.rating, 5);
        assert_eq!(cat.develop_recipe(id)?.1, 1);
        let items = cat.page(&Query::default(), 3, None)?.items;
        assert_eq!(items.len(), 2);
        let replacement = items.iter().find(|item| item.id != id).unwrap();
        assert_eq!(cat.source_path(replacement.id)?, old.canonicalize()?);
        assert_eq!(replacement.rating, 0);
        assert_eq!(cat.develop_recipe(replacement.id)?.1, 0);
        assert_eq!(cat.scan(&cancel, |_| {})?.unchanged, 2);
        cat.check()?;
    }
    Ok(())
}

#[cfg(all(test, any(unix, windows)))]
mod tests {
    use super::*;
    use crate::{Catalog, Query};
    use std::{fs, sync::atomic::AtomicBool};

    #[test]
    fn reading_a_replacement_does_not_transfer_edits_between_separate_folder_scans() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let from = dir.path().join("from");
        let to = dir.path().join("to");
        fs::create_dir(&from)?;
        fs::create_dir(&to)?;
        let old = from.join("a.jpg");
        let moved = to.join("moved.jpg");
        fs::write(&old, b"first")?;
        let db = dir.path().join("catalog.db");
        let mut cat = Catalog::open(&db)?;
        let roots = cat.add_roots(&[from, to])?;
        let id = cat.import_photos(std::slice::from_ref(&old))?.ids[0];
        cat.set_attributes(&[id], Some(5), None, None)?;
        cat.save_develop_recipe(id, r#"{"version":1,"exposure":1}"#, 0)?;
        let stamp = cat.preview_stamp(id)?;
        fs::rename(&old, &moved)?;
        fs::write(&old, b"other")?;
        assert!(cat.metadata_source(id).is_err());
        assert!(cat.refresh_preview_source(id).is_err());
        assert!(cat.source_path(id).is_err());
        assert_eq!(cat.preview_stamp(id)?, stamp);
        let cancel = AtomicBool::new(false);
        cat.scan_folder(roots[0].id, Path::new(""), &cancel, |_| {})?;
        assert!(cat.detail(id)?.item.missing);
        let fresh = cat.page(&Query::default(), 1, None)?.items.remove(0);
        assert_ne!(fresh.id, id);
        assert_eq!((fresh.rating, cat.develop_recipe(fresh.id)?.1), (0, 0));
        drop(cat);
        let mut cat = Catalog::open_existing(db)?;
        cat.scan_folder(roots[1].id, Path::new(""), &cancel, |_| {})?;
        assert_eq!(cat.source_path(id)?, moved.canonicalize()?);
        assert_eq!((cat.detail(id)?.item.rating, cat.develop_recipe(id)?.1), (5, 1));
        assert_eq!(cat.scan(&cancel, |_| {})?.unchanged, 2);
        cat.check()
    }

    #[test]
    fn a_new_file_cannot_claim_the_edits_of_an_already_missing_original() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let photos = dir.path().join("photos");
        let moved = dir.path().join("moved");
        fs::create_dir(&photos)?;
        fs::create_dir(&moved)?;
        let old = photos.join("one.jpg");
        let new = moved.join("one.jpg");
        fs::write(&old, b"one")?;
        let mut cat = Catalog::open(dir.path().join("catalog.db"))?;
        cat.add_roots(&[photos, moved])?;
        let id = cat.import_photos(std::slice::from_ref(&old))?.ids[0];
        cat.set_attributes(&[id], Some(4), None, None)?;
        let outside = dir.path().join("outside");
        fs::rename(&old, &outside)?;
        let cancel = AtomicBool::new(false);
        assert_eq!(cat.scan(&cancel, |_| {})?.missing, 1);
        fs::write(&old, b"two")?;
        fs::rename(outside, &new)?;
        cat.scan(&cancel, |_| {})?;
        assert_eq!(cat.source_path(id)?, new.canonicalize()?);
        assert_eq!(cat.detail(id)?.item.rating, 4);
        let replacement = cat.import_photos(&[old])?.ids[0];
        assert_ne!(replacement, id);
        assert_eq!(cat.detail(replacement)?.item.rating, 0);
        Ok(())
    }

    #[test]
    fn a_concurrent_rename_during_enumeration_cannot_create_a_phantom_original() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let photos = dir.path().join("photos");
        fs::create_dir(&photos)?;
        let db = dir.path().join("catalog.db");
        let mut cat = Catalog::open(&db)?;
        cat.add_root(&photos)?;
        for n in 0..1000 {
            fs::write(photos.join(format!("{n}.jpg")), b"original")?;
        }
        let a = photos.join("0.jpg");
        let b = photos.join("moved.jpg");
        let id = cat.import_photos(std::slice::from_ref(&a))?.ids[0];
        cat.set_attributes(&[id], Some(5), None, None)?;
        let other = Catalog::open_existing(&db)?;
        let mut moved = false;
        let cancel = AtomicBool::new(false);
        cat.scan(&cancel, |progress| {
            if !moved && progress.visited == 1000 && progress.indexed == 0 {
                moved = true;
                fs::rename(&a, &b).unwrap();
                assert_eq!(other.import_photos(std::slice::from_ref(&b)).unwrap().ids, [id]);
            }
        })?;
        assert!(moved);
        assert_eq!(cat.source_path(id)?, b.canonicalize()?);
        assert_eq!(cat.count(&Query { include_missing: true, ..Default::default() })?, 1000);
        assert_eq!(cat.scan(&cancel, |_| {})?.unchanged, 1000);
        fs::rename(&b, &a)?;
        cat.scan(&cancel, |_| {})?;
        assert_eq!(cat.detail(id)?.item.rating, 5);
        assert_eq!(cat.source_path(id)?, a.canonicalize()?);
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn a_directory_replaced_during_the_walk_cannot_commit_stale_paths() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let photos = dir.path().join("photos");
        let moved = dir.path().join("moved");
        fs::create_dir(&photos)?;
        for i in 0..1000 {
            fs::write(photos.join(format!("{i}.jpg")), b"original")?;
        }
        let mut cat = Catalog::open(dir.path().join("catalog.db"))?;
        cat.add_root(&photos)?;
        let id = cat.import_photos(&[photos.join("0.jpg")])?.ids[0];
        let scan = cat.scan(&AtomicBool::new(false), |report| {
            if report.visited == 1000 && !moved.exists() {
                fs::rename(&photos, &moved).unwrap();
                fs::create_dir(&photos).unwrap();
            }
        });
        assert!(scan.is_err());
        assert_eq!(cat.count(&Query::default())?, 1);
        assert!(!cat.detail(id)?.item.missing);
        fs::remove_dir(&photos)?;
        std::os::unix::fs::symlink(&moved, &photos)?;
        assert!(cat.source_path(id).is_err());
        assert!(cat.original(id)?.for_export().is_err());
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn redirected_root_cannot_claim_another_roots_photos() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let live = dir.path().join("live");
        let stale = dir.path().join("stale");
        fs::create_dir(&live)?;
        fs::create_dir(&stale)?;
        let mut cat = Catalog::open(dir.path().join("catalog.db"))?;
        let roots = cat.add_roots(&[live.clone(), stale.clone()])?;
        let a = live.join("photo.jpg");
        fs::write(&a, b"photo")?;
        let id = cat.import_photos(&[a])?.ids[0];
        cat.set_attributes(&[id], Some(5), None, None)?;
        fs::remove_dir(&stale)?;
        std::os::unix::fs::symlink(live, stale)?;
        let scan = cat.scan(&AtomicBool::new(false), |_| {})?;
        assert!(!scan.errors.is_empty());
        assert_eq!((scan.unchanged, scan.indexed, scan.missing), (1, 0, 0));
        assert_eq!(cat.detail(id)?.item.root_id, roots[0].id);
        Ok(())
    }

    #[test]
    fn committed_root_is_never_replayed_over_a_newer_import() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let first = dir.path().join("first");
        let second = dir.path().join("second");
        fs::create_dir(&first)?;
        fs::create_dir(&second)?;
        let path = first.join("image.jpg");
        fs::write(&path, b"original")?;
        let db = dir.path().join("catalog.db");
        let mut cat = Catalog::open(&db)?;
        cat.add_roots(&[first, second])?;
        cat.import_photos(std::slice::from_ref(&path))?;
        fs::rename(&path, dir.path().join("moved"))?;
        fs::write(&path, b"early")?;
        let concurrent = Catalog::open_existing(&db)?;
        let mut imported = None;
        cat.scan(&AtomicBool::new(false), |_| {
            if imported.is_none() {
                fs::write(&path, b"newer data").unwrap();
                imported = Some(concurrent.import_photos(std::slice::from_ref(&path)).unwrap().ids[0]);
            }
        })?;
        assert_eq!(cat.detail(imported.unwrap())?.item.size, 10);
        cat.check()
    }

    #[test]
    fn occupied_destination_retains_both_originals_and_can_relink_the_displaced_one() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let photos = dir.path().join("photos");
        let outside = dir.path().join("elsewhere");
        fs::create_dir(&photos)?;
        fs::create_dir(&outside)?;
        let a = photos.join("a.jpg");
        let b = photos.join("b.jpg");
        let moved = outside.join("b.jpg");
        fs::write(&a, b"first")?;
        fs::write(&b, b"second")?;
        let mut cat = Catalog::open(dir.path().join("catalog.db"))?;
        let root = cat.add_root(&photos)?;
        let ids = cat.import_photos(&[a.clone(), b.clone()])?.ids;
        for (&id, rating) in ids.iter().zip([3, 5]) {
            cat.set_attributes(&[id], Some(rating), None, None)?;
            cat.save_develop_recipe(id, &format!(r#"{{"version":1,"exposure":{rating}}}"#), 0)?;
        }
        fs::rename(&b, &moved)?;
        fs::rename(&a, &b)?;
        let cancel = AtomicBool::new(false);
        let scan = cat.scan(&cancel, |_| {})?;
        assert_eq!((scan.indexed, scan.missing), (1, 1));
        assert_eq!(cat.source_path(ids[0])?, b.canonicalize()?);
        assert!(cat.detail(ids[1])?.item.missing);
        assert_eq!(cat.detail(ids[1])?.item.path, "b.jpg");
        assert_eq!(cat.scan(&cancel, |_| {})?.unchanged, 1);
        let relink = cat.relink_folder(root.id, Path::new(""), &outside, || false)?;
        assert_eq!(relink.linked, 1);
        assert_eq!(cat.source_path(ids[1])?, moved.canonicalize()?);
        for (&id, rating) in ids.iter().zip([3, 5]) {
            assert_eq!(cat.detail(id)?.item.rating, rating);
            assert_eq!(cat.develop_recipe(id)?.1, 1);
        }
        cat.check()
    }

    #[test]
    fn selected_unicode_spelling_and_parent_case_follow_the_directory_entry() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let parent = dir.path().join("Photos");
        fs::create_dir(&parent)?;
        let old = parent.join("Σ.jpg");
        fs::write(&old, b"data")?;
        let mut cat = Catalog::open(dir.path().join("catalog.db"))?;
        let id = cat.import_photos(std::slice::from_ref(&old))?.ids[0];
        cat.set_attributes(&[id], Some(4), None, None)?;
        fs::rename(&old, parent.join("ς.jpg"))?;
        fs::rename(&parent, dir.path().join("PHOTOS"))?;
        if !old.try_exists()? {
            return Ok(()); // A case-sensitive volume requires a new selection.
        }
        let scan = cat.scan(&AtomicBool::new(false), |_| {})?;
        assert_eq!((scan.indexed, scan.missing), (1, 0));
        let item = cat.detail(id)?.item;
        assert_eq!(item.name, "ς.jpg");
        assert_eq!(item.rating, 4);
        assert_eq!(cat.source_path(id)?, old.canonicalize()?);
        Ok(())
    }
}
