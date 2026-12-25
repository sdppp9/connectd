//! Files in the user's data folder (`%APPDATA%\ConnectD`). The formats are the ones the
//! 1.x (Electron) versions used, so an existing installation keeps its data.

pub mod connections;
pub mod keychain;
pub mod legacy;
pub mod lists;
pub mod transfer;

use crate::error::Result;
use serde::{de::DeserializeOwned, Serialize};
use std::path::Path;

/// Reads a JSON array file; items that don't parse are dropped, a bad file reads as empty.
pub(crate) fn read_list<T: DeserializeOwned>(path: &Path) -> Vec<T> {
    let Ok(text) = std::fs::read_to_string(path) else {
        return vec![];
    };
    match serde_json::from_str::<Vec<serde_json::Value>>(&text) {
        Ok(items) => items
            .into_iter()
            .filter_map(|v| serde_json::from_value(v).ok())
            .collect(),
        Err(_) => vec![],
    }
}

/// Writes through a temporary file so a crash can't leave a half-written list behind. If the
/// current file holds something this version can't read, a copy is kept as `<name>.bak`.
pub(crate) fn write_list<T: Serialize + DeserializeOwned>(path: &Path, items: &[T]) -> Result<()> {
    if let Ok(text) = std::fs::read_to_string(path) {
        if serde_json::from_str::<Vec<T>>(&text).is_err() {
            let _ = std::fs::copy(path, path.with_extension("json.bak"));
        }
    }
    write_atomic(path, serde_json::to_string_pretty(items)?.as_bytes())
}

pub(crate) fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(".tmp");
    let tmp = path.with_file_name(name);
    std::fs::write(&tmp, bytes)?;
    std::fs::rename(&tmp, path)?;
    Ok(())
}
