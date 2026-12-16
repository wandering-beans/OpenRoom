use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use std::{
    io::ErrorKind,
    path::{Path, PathBuf},
};

pub const APP_ID: &str = "local.openroom.desktop";
// Used only for profiles, credentials and clients created before the bundle ID changed.
pub const PREVIOUS_ID: &str = "local.advanced-explorer.desktop";

pub fn catalog_guards() -> [String; 2] {
    [APP_ID, PREVIOUS_ID].map(|id| format!("{id}/expected-catalog"))
}

// WebView can create an empty directory before OpenRoom starts. Look for our files,
// not the directory itself. Never move a live SQLite database or its WAL.
pub fn default_directory(current: PathBuf) -> PathBuf {
    let has_profile = |dir: &Path| {
        [
            "selected-catalog.json",
            "catalog.db",
            "accepted-terms.json",
            "mcp-settings.json",
            "language.json",
            "auto-update.json",
        ]
        .iter()
        .any(|file| dir.join(file).is_file())
    };
    if current.file_name().is_some_and(|name| name == APP_ID) && !has_profile(&current) {
        let previous = current.with_file_name(PREVIOUS_ID);
        if has_profile(&previous) {
            return previous;
        }
    }
    current
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub enabled: bool,
    pub port: u16,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            enabled: false,
            port: 39127,
        }
    }
}

pub fn read_config(data: &Path) -> Result<Config> {
    let bytes = match std::fs::read(data.join("mcp-settings.json")) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Config::default()),
        Err(error) => return Err(error.into()),
    };
    let config: Config = serde_json::from_slice(&bytes)?;
    ensure!(config.port > 0, "Invalid MCP port");
    Ok(config)
}

pub fn credential(data: &Path) -> Result<keyring::Entry> {
    let profile = std::fs::canonicalize(data)?;
    // Custom AE_DATA_DIR profiles also have credentials under the original service.
    let service = if data.file_name().is_some_and(|name| name == APP_ID) {
        APP_ID
    } else {
        PREVIOUS_ID
    };
    Ok(keyring::Entry::new(
        &format!("{service}.mcp"),
        &profile.to_string_lossy(),
    )?)
}
