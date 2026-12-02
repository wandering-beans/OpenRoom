use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use std::{io::ErrorKind, path::Path};

pub const APP_ID: &str = "local.advanced-explorer.desktop";
pub const CATALOG_GUARD: &str = "local.advanced-explorer.desktop/expected-catalog";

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
    Ok(keyring::Entry::new(
        &format!("{APP_ID}.mcp"),
        &profile.to_string_lossy(),
    )?)
}
