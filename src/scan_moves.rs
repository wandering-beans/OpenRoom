use super::{FileRecord, Root, file_record, normalize};
use anyhow::Result;
use rusqlite::{Transaction, params};
use std::{collections::HashSet, io::ErrorKind, path::Path};

/// Work backwards from the destination until the old name is free or a swap closes.
/// Only move a catalog row when its identity has exactly one recorded owner.
pub(super) fn relocate(
    tx: &Transaction<'_>,
    root: &Root,
    file: &FileRecord,
    occupant: Option<i64>,
    moved: &mut HashSet<i64>,
) -> Result<Option<i64>> {
    let mut owners = tx.prepare_cached(
        "SELECT i.id,r.id,r.path,i.path FROM items i JOIN roots r ON r.id=i.root_id
         WHERE i.identity=? LIMIT 2",
    )?;
    let mut moves = Vec::new();
    let mut visited = HashSet::new();
    let mut dest_root = root.id;
    let mut dest = file.clone();
    loop {
        let mut rows = owners.query([&dest.identity])?;
        let Some(row) = rows.next()? else { break };
        let id = row.get(0)?;
        let previous_root = Root {
            id: row.get(1)?,
            path: row.get(2)?,
        };
        let previous_path: String = row.get(3)?;
        if rows.next()?.is_some() || !visited.insert(id) {
            break;
        }
        if Some(id) == occupant {
            moves.push((id, dest_root, dest));
            break;
        }
        let previous = Path::new(&previous_root.path).join(previous_path);
        let next = match previous.symlink_metadata() {
            Err(error) if error.kind() == ErrorKind::NotFound => None,
            Ok(meta)
                if meta.file_type().is_file()
                    && previous.canonicalize().ok().as_ref() == Some(&previous)
                    && !previous.ancestors().skip(1).any(super::excluded_directory) =>
            {
                let ext = previous
                    .extension()
                    .and_then(|ext| ext.to_str())
                    .unwrap_or("")
                    .to_lowercase();
                let Ok(next) = file_record(&previous_root, &previous, ext) else {
                    break;
                };
                // Both names still refer to the same file (e.g. a hard link).
                if next.identity == dest.identity {
                    break;
                }
                Some(next)
            }
            _ => break,
        };
        moves.push((id, dest_root, dest));
        let Some(next) = next else { break };
        dest_root = previous_root.id;
        dest = next;
    }

    let Some((owner, _, _)) = moves.first() else {
        return Ok(None);
    };
    let owner = *owner;
    if let Some(id) = occupant {
        if moves.last().map(|step| step.0) != Some(id) {
            return Ok(None);
        }
        // A filesystem name cannot contain NUL. The temporary key is transaction-local.
        tx.execute("UPDATE items SET path=char(0)||id WHERE id=?", [id])?;
    }
    let mut update = tx.prepare_cached(
        "UPDATE items SET root_id=?,path=?,name=?,name_norm=?,
        extension=?,size=?,modified=?,missing=0 WHERE id=?",
    )?;
    for (id, root_id, file) in moves {
        update.execute(params![
            root_id,
            file.path,
            file.name,
            normalize(&file.name),
            file.extension,
            file.size,
            file.modified,
            id
        ])?;
        moved.insert(id);
    }
    Ok(Some(owner))
}

#[cfg(windows)]
pub(super) fn windows_identity(path: &Path) -> Option<String> {
    use std::os::windows::{fs::OpenOptionsExt, io::AsRawHandle};
    use windows_sys::Win32::Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, FILE_READ_ATTRIBUTES, GetFileInformationByHandle,
    };
    let file = std::fs::File::options()
        .access_mode(FILE_READ_ATTRIBUTES)
        .open(path)
        .ok()?;
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // The handle remains open throughout the call and info is a writable output buffer.
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
        return None;
    }
    let index = (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow);
    let created = (u64::from(info.ftCreationTime.dwHighDateTime) << 32)
        | u64::from(info.ftCreationTime.dwLowDateTime);
    (index != 0).then(|| format!("win:{}:{index}:{created}", info.dwVolumeSerialNumber))
}
