use super::keychain::Keychain;
use super::transfer::{connection_key, PortableConnection};
use super::{read_list, write_list};
use crate::error::Result;
use crate::types::{ConnectionConfig, ConnectionInput, DbType, Duplicates, ImportResult};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Stored {
    id: String,
    name: String,
    #[serde(rename = "type")]
    db_type: DbType,
    host: String,
    port: u16,
    user: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    database: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    ssl: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    enc_password: Option<String>,
}

impl Stored {
    fn config(&self) -> ConnectionConfig {
        ConnectionConfig {
            id: self.id.clone(),
            name: self.name.clone(),
            db_type: self.db_type,
            host: self.host.clone(),
            port: self.port,
            user: self.user.clone(),
            database: self.database.clone(),
            ssl: self.ssl,
            has_password: self.enc_password.as_deref().is_some_and(|p| !p.is_empty()),
        }
    }

    fn key(&self) -> String {
        connection_key(self.db_type, &self.host, self.port, &self.user, self.database.as_deref())
    }
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SaveOutcome {
    pub config: ConnectionConfig,
    pub password_not_stored: bool,
}

pub struct Connections {
    file: PathBuf,
    keychain: Keychain,
    lock: Mutex<()>,
}

fn non_empty(s: Option<String>) -> Option<String> {
    s.filter(|s| !s.is_empty())
}

impl Connections {
    pub fn new(data_dir: &Path) -> Self {
        Connections {
            file: data_dir.join("connections.json"),
            keychain: Keychain::new(data_dir),
            lock: Mutex::new(()),
        }
    }

    fn read(&self) -> Vec<Stored> {
        read_list(&self.file)
    }

    pub fn list(&self) -> Vec<ConnectionConfig> {
        let _g = self.lock.lock().unwrap();
        self.read().iter().map(Stored::config).collect()
    }

    pub fn get_config(&self, id: &str) -> Option<ConnectionConfig> {
        self.list().into_iter().find(|c| c.id == id)
    }

    pub fn get_password(&self, id: &str) -> Option<String> {
        let _g = self.lock.lock().unwrap();
        let found = self.read().into_iter().find(|c| c.id == id)?;
        self.keychain.decrypt(found.enc_password.as_deref()?)
    }

    pub fn save(&self, input: ConnectionInput) -> Result<SaveOutcome> {
        let _g = self.lock.lock().unwrap();
        let mut items = self.read();
        let id = input.id.unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
        let at = items.iter().position(|c| c.id == id);
        let mut enc_password = at.and_then(|i| items[i].enc_password.clone());
        let mut password_not_stored = false;
        if let Some(p) = non_empty(input.password) {
            match self.keychain.encrypt(&p) {
                Some(enc) => enc_password = Some(enc),
                None => password_not_stored = true,
            }
        }
        let record = Stored {
            id,
            name: input.name,
            db_type: input.db_type,
            host: input.host,
            port: input.port,
            user: input.user,
            database: non_empty(input.database),
            ssl: input.ssl,
            enc_password,
        };
        let config = record.config();
        match at {
            Some(i) => items[i] = record,
            None => items.push(record),
        }
        write_list(&self.file, &items)?;
        Ok(SaveOutcome { config, password_not_stored })
    }

    pub fn remove(&self, id: &str) -> Result<()> {
        let _g = self.lock.lock().unwrap();
        let mut items = self.read();
        items.retain(|c| c.id != id);
        write_list(&self.file, &items)
    }

    /// The chosen connections (in saved order) with their passwords decrypted in memory.
    pub fn portable(&self, ids: &[String]) -> Vec<PortableConnection> {
        let _g = self.lock.lock().unwrap();
        self.read()
            .into_iter()
            .filter(|c| ids.contains(&c.id))
            .map(|c| PortableConnection {
                password: c.enc_password.as_deref().and_then(|e| self.keychain.decrypt(e)),
                name: c.name,
                db_type: c.db_type,
                host: c.host,
                port: c.port,
                user: c.user,
                database: c.database,
                ssl: c.ssl,
            })
            .collect()
    }

    /// Adds imported connections; same server + user + database means duplicate.
    pub fn import_many(&self, incoming: Vec<PortableConnection>, duplicates: Duplicates) -> Result<ImportResult> {
        let _g = self.lock.lock().unwrap();
        let mut items = self.read();
        let mut by_key: HashMap<String, usize> = HashMap::new();
        for (i, c) in items.iter().enumerate() {
            by_key.insert(c.key(), i);
        }
        let mut names: HashSet<String> = items.iter().map(|c| c.name.to_lowercase()).collect();
        let mut result = ImportResult::default();

        let encrypt = |password: Option<String>, result: &mut ImportResult| -> Option<String> {
            let enc = self.keychain.encrypt(&non_empty(password)?);
            match enc {
                Some(_) => result.passwords += 1,
                None => result.passwords_not_stored += 1,
            }
            enc
        };
        let unique = |name: &str, names: &mut HashSet<String>| -> String {
            let mut candidate = name.to_string();
            let mut n = 2;
            while !names.insert(candidate.to_lowercase()) {
                candidate = format!("{name} ({n})");
                n += 1;
            }
            candidate
        };

        for c in incoming {
            let key = c.key();
            let found = by_key.get(&key).copied();
            match (found, duplicates) {
                (Some(_), Duplicates::Skip) => {
                    result.skipped += 1;
                    continue;
                }
                (Some(i), Duplicates::Replace) => {
                    // Keep the id so open tabs stay attached; keep the old password if the file has none.
                    if c.name.to_lowercase() != items[i].name.to_lowercase() {
                        names.remove(&items[i].name.to_lowercase());
                        items[i].name = unique(&c.name, &mut names);
                    }
                    items[i].ssl = c.ssl;
                    if let Some(enc) = encrypt(c.password, &mut result) {
                        items[i].enc_password = Some(enc);
                    }
                    result.replaced += 1;
                    continue;
                }
                _ => {}
            }
            items.push(Stored {
                id: uuid::Uuid::new_v4().to_string(),
                name: unique(&c.name, &mut names),
                db_type: c.db_type,
                host: c.host,
                port: c.port,
                user: c.user,
                database: non_empty(c.database),
                ssl: c.ssl,
                enc_password: encrypt(c.password, &mut result),
            });
            by_key.entry(key).or_insert(items.len() - 1);
            result.added += 1;
        }
        write_list(&self.file, &items)?;
        Ok(result)
    }
}
