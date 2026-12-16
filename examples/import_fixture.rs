//! Prepare a catalog for the Windows import benchmark without scanning its photos.
use anyhow::{Context, Result};
use openroom_catalog::Catalog;

fn main() -> Result<()> {
    let mut args = std::env::args_os().skip(1);
    let db = args.next().context("missing benchmark catalog")?;
    let folder = args.next().context("missing photo folder")?;
    println!("{}", Catalog::open(db)?.add_root(folder)?.id);
    Ok(())
}
