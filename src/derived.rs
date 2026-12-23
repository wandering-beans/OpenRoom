use crate::{Catalog, HistoryEdit, Root, file_record, insert_file};
use anyhow::{Context, Result, ensure};
use rusqlite::{Transaction, TransactionBehavior, params};
use std::{fs, path::Path};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DenoiseMethod {
    #[default]
    Ai,
    Analytic,
}

impl Catalog {
    /// Publish the complete file beside its source and register it with its own editing history.
    pub fn save_denoised_copy(
        &self,
        id: i64,
        source: &Path,
        result: &Path,
        recipe: &str,
    ) -> Result<i64> {
        self.save_denoised_copy_with_method(id, source, result, recipe, DenoiseMethod::Ai)
    }

    pub fn save_denoised_copy_with_method(
        &self,
        id: i64,
        source: &Path,
        result: &Path,
        recipe: &str,
        method: DenoiseMethod,
    ) -> Result<i64> {
        let (name, label) = match method {
            DenoiseMethod::Ai => ("AI-Denoise", "AIノイズ除去"),
            DenoiseMethod::Analytic => ("Analytic-Denoise", "ノイズ除去（数理モデル）"),
        };
        ensure!(
            self.source_path(id)? == source,
            "原本の場所が変更されました。"
        );
        let parent = source.parent().context("Missing source directory")?;
        let mut staged = tempfile::NamedTempFile::new_in(parent)?;
        std::io::copy(&mut fs::File::open(result)?, staged.as_file_mut())?;
        staged.as_file().sync_all()?;

        let mut tx = Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)?;
        ensure!(
            self.source_path(id)? == source,
            "原本の場所が変更されました。"
        );
        let root = tx.query_row(
            "SELECT r.id,r.path FROM roots r JOIN items i ON i.root_id=r.id WHERE i.id=?",
            [id],
            |r| {
                Ok(Root {
                    id: r.get(0)?,
                    path: r.get(1)?,
                })
            },
        )?;
        let original = file_record(&root, source, String::new())?;
        ensure!(
            tx.query_row(
                "SELECT size=? AND modified=? AND identity=? FROM items WHERE id=?",
                params![original.size, original.modified, original.identity, id],
                |r| r.get::<_, bool>(0)
            )?,
            "原本が変更されています。フォルダーを再読み込みしてください。"
        );
        let stem = source
            .file_stem()
            .and_then(|s| s.to_str())
            .context("Invalid photo name")?;
        let mut record = file_record(&root, staged.path(), "dng".into())?;
        for n in 1..=10_000 {
            let suffix = if n == 1 {
                String::new()
            } else {
                format!("-{n}")
            };
            record.name = format!("{stem}-{name}{suffix}.dng");
            let path = parent.join(&record.name);
            record.path = path
                .strip_prefix(&root.path)?
                .to_str()
                .context("Invalid photo path")?
                .into();
            if path.try_exists()?
                || tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM items WHERE root_id=? AND path=?)",
                    params![root.id, record.path],
                    |r| r.get::<_, bool>(0),
                )?
            {
                continue;
            }
            let copy_id = insert_file(&tx, root.id, &record)?;
            let edit = HistoryEdit {
                label: label.into(),
                recipe: recipe.into(),
            };
            Self::store_develop_steps(tx.savepoint()?, copy_id, &[edit], 0, false)?;
            tx.execute("UPDATE state SET generation=generation+1", [])?;
            // A competing file creator must never lose their file, even after the existence check.
            staged.persist_noclobber(&path)?;
            if let Err(error) = tx.commit() {
                // Preserve an externally replaced file if commit failed.
                if file_record(&root, &path, "dng".into())
                    .is_ok_and(|f| f.identity == record.identity)
                {
                    fs::remove_file(&path)?;
                }
                return Err(error.into());
            }
            return Ok(copy_id);
        }
        anyhow::bail!("別名で保存できません。保存先のファイル名を確認してください。")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Query;
    use std::sync::atomic::AtomicBool;

    #[test]
    fn accepts_only_a_new_sibling_and_keeps_the_original_history() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let photos = dir.path().join("photos");
        fs::create_dir(&photos)?;
        let raw = photos.join("image.nef");
        fs::write(&raw, b"original")?;
        let staged = dir.path().join("result.dng");
        fs::write(&staged, b"denoised")?;
        let mut catalog = Catalog::open(dir.path().join("test.db"))?;
        catalog.add_root(&photos)?;
        catalog.scan(&AtomicBool::new(false), |_| {})?;
        let id = catalog.page(&Query::default(), 1, None)?.items[0].id;
        let raw = catalog.source_path(id)?;
        let recipe = r#"{"version":1,"exposure":1}"#;
        catalog.save_develop_recipe(id, recipe, 0)?;
        let before = catalog.develop_history(id, None)?.len();
        fs::write(photos.join("image-AI-Denoise.dng"), b"unrelated")?;
        assert!(catalog.save_denoised_copy(id, &raw, &staged, "{}").is_err());
        assert_eq!(catalog.count(&Query::default())?, 1);
        assert!(!photos.join("image-AI-Denoise-2.dng").exists());
        let copy = catalog.save_denoised_copy(id, &raw, &staged, recipe)?;
        assert_ne!(id, copy);
        let destination = catalog.source_path(copy)?;
        assert!(destination.ends_with("image-AI-Denoise-2.dng"));
        assert_eq!(fs::read(destination)?, b"denoised");
        assert_eq!(fs::read(photos.join("image-AI-Denoise.dng"))?, b"unrelated");
        assert_eq!(fs::read(&raw)?, b"original");
        assert_eq!(catalog.develop_recipe(id)?, (Some(recipe.into()), 1));
        assert_eq!(catalog.develop_history(id, None)?.len(), before);
        assert_eq!(catalog.develop_recipe(copy)?, (Some(recipe.into()), 1));
        let math = catalog.save_denoised_copy_with_method(
            id,
            &raw,
            &staged,
            recipe,
            DenoiseMethod::Analytic,
        )?;
        assert!(
            catalog
                .source_path(math)?
                .ends_with("image-Analytic-Denoise.dng")
        );
        assert_eq!(
            catalog.develop_history(math, None)?[0].label,
            "ノイズ除去（数理モデル）"
        );
        assert_eq!(fs::read(&raw)?, b"original");
        fs::write(&raw, b"replaced source")?;
        assert!(
            catalog
                .save_denoised_copy(id, &raw, &staged, recipe)
                .is_err()
        );
        Ok(())
    }
}
