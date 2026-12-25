//! Query history and saved queries.

use super::{read_list, write_list};
use crate::error::Result;
use crate::types::{DbType, HistoryEntry, SavedQuery};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

const MAX_HISTORY: usize = 200;

pub struct History {
    file: PathBuf,
    lock: Mutex<()>,
}

impl History {
    pub fn new(data_dir: &Path) -> Self {
        History { file: data_dir.join("history.json"), lock: Mutex::new(()) }
    }

    pub fn list(&self) -> Vec<HistoryEntry> {
        let _g = self.lock.lock().unwrap();
        read_list(&self.file)
    }

    pub fn add(&self, mut entry: HistoryEntry) -> Result<()> {
        let _g = self.lock.lock().unwrap();
        entry.id = uuid::Uuid::new_v4().to_string();
        entry.ts = chrono::Utc::now().timestamp_millis();
        let mut items = vec![entry];
        items.extend(read_list::<HistoryEntry>(&self.file));
        items.truncate(MAX_HISTORY);
        write_list(&self.file, &items)
    }

    pub fn clear(&self) -> Result<()> {
        let _g = self.lock.lock().unwrap();
        write_list::<HistoryEntry>(&self.file, &[])
    }
}

pub struct SavedQueries {
    file: PathBuf,
    lock: Mutex<()>,
}

impl SavedQueries {
    pub fn new(data_dir: &Path) -> Self {
        SavedQueries { file: data_dir.join("saved-queries.json"), lock: Mutex::new(()) }
    }

    pub fn list(&self) -> Vec<SavedQuery> {
        let _g = self.lock.lock().unwrap();
        let mut items: Vec<SavedQuery> = read_list(&self.file);
        items.sort_by(|a, b| b.ts.cmp(&a.ts));
        items
    }

    pub fn add(&self, name: String, sql: String, db_type: Option<DbType>) -> Result<SavedQuery> {
        let _g = self.lock.lock().unwrap();
        let q = SavedQuery {
            id: uuid::Uuid::new_v4().to_string(),
            name,
            sql,
            db_type,
            ts: chrono::Utc::now().timestamp_millis(),
        };
        let mut items = vec![q.clone()];
        items.extend(read_list::<SavedQuery>(&self.file));
        write_list(&self.file, &items)?;
        Ok(q)
    }

    pub fn remove(&self, id: &str) -> Result<()> {
        let _g = self.lock.lock().unwrap();
        let mut items: Vec<SavedQuery> = read_list(&self.file);
        items.retain(|q| q.id != id);
        write_list(&self.file, &items)
    }
}
