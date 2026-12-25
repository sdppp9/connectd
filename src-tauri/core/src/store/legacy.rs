//! Bringing data over from older ConnectD versions.

use serde_json::{Map, Value};
use std::path::Path;

// "Local State" holds the password encryption key: it must come along or the saved
// passwords can't be decrypted in the new folder.
const DATA_FILES: [&str; 4] = ["Local State", "connections.json", "history.json", "saved-queries.json"];
/// Older app-name folders whose data should be adopted, in priority order.
const LEGACY_NAMES: [&str; 2] = ["connectd", "connectdee"];

/// One-time copy from an older-named folder when this one has no connections yet.
pub fn migrate_folders(app_data: &Path, data_dir: &Path) {
    if data_dir.join("connections.json").exists() {
        return;
    }
    for name in LEGACY_NAMES {
        let dir = app_data.join(name);
        // Windows paths ignore case, so "connectd" can be this very folder.
        if dir.to_string_lossy().to_lowercase() == data_dir.to_string_lossy().to_lowercase()
            || !dir.join("connections.json").exists()
        {
            continue;
        }
        let _ = std::fs::create_dir_all(data_dir);
        for f in DATA_FILES {
            let _ = std::fs::copy(dir.join(f), data_dir.join(f));
        }
        return;
    }
}

/// UI preferences (theme, open tabs, editor size) that ConnectD 1.x kept in Chromium's
/// localStorage. Reads a temporary copy, so the original database is never modified.
pub fn read_local_storage(data_dir: &Path) -> Map<String, Value> {
    let mut out = Map::new();
    let src = data_dir.join("Local Storage").join("leveldb");
    let tmp = std::env::temp_dir().join(format!("connectd-ls-{}", uuid::Uuid::new_v4()));
    if src.is_dir() && copy_dir(&src, &tmp).is_ok() {
        // The database code can panic on a damaged file; that must not stop the app.
        let read = std::panic::catch_unwind(|| read_leveldb(&tmp));
        if let Ok(Some(found)) = read {
            out = found;
        }
    }
    let _ = std::fs::remove_dir_all(&tmp);
    out
}

fn copy_dir(from: &Path, to: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(to)?;
    for e in std::fs::read_dir(from)? {
        let e = e?;
        if e.file_name() != "LOCK" && e.file_type()?.is_file() {
            std::fs::copy(e.path(), to.join(e.file_name()))?;
        }
    }
    Ok(())
}

fn read_leveldb(dir: &Path) -> Option<Map<String, Value>> {
    use rusty_leveldb::{LdbIterator, Options, DB};
    let mut opts = Options::default();
    opts.create_if_missing = false;
    let mut db = DB::open(dir, opts).ok()?;
    let mut it = db.new_iter().ok()?;
    let mut out = Map::new();
    while let Some((k, v)) = it.next() {
        // Keys look like `_file://\0\x01theme`; a leading 1 byte marks Latin-1, 0 UTF-16LE.
        let Some(rest) = k.strip_prefix(b"_file://\0") else { continue };
        if let (Some(key), Some(value)) = (decode(rest), decode(&v)) {
            if key == "theme" || key.starts_with("connectd.") {
                out.insert(key, Value::String(value));
            }
        }
    }
    Some(out)
}

fn decode(b: &[u8]) -> Option<String> {
    let (kind, rest) = b.split_first()?;
    match kind {
        1 => Some(rest.iter().map(|c| *c as char).collect()),
        0 => {
            let units: Vec<u16> = rest.chunks_exact(2).map(|p| u16::from_le_bytes([p[0], p[1]])).collect();
            String::from_utf16(&units).ok()
        }
        _ => None,
    }
}
