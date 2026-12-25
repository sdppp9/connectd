//! Portable connection file (export / import between machines).
//!
//! Saved passwords are encrypted for one Windows account, so an export either leaves them out or
//! re-encrypts them with a passphrase the user chooses (scrypt → AES-256-GCM). Passwords are
//! never written as plain text.

use super::keychain::random_bytes;
use crate::error::{err, Result};
use crate::types::{ConnectionConfig, DbType, ImportPreviewItem};
use aes_gcm::aead::{Aead, KeyInit};
use aes_gcm::{Aes256Gcm, Nonce};
use base64::{engine::general_purpose::STANDARD as B64, Engine};
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const FILE_FORMAT: &str = "connectd-connections";
const FILE_VERSION: u64 = 1;
const MAX_CONNECTIONS: usize = 1000;
const MIN_PASSPHRASE: usize = 8;
/// Encrypted with the key so a wrong passphrase is caught even without passwords.
const CHECK_TEXT: &str = "connectd";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Sealed {
    iv: String,
    tag: String,
    data: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Kdf {
    name: String,
    salt: String,
    #[serde(rename = "N")]
    n: u64,
    r: u32,
    p: u32,
}

#[derive(Debug, Clone, Serialize)]
pub struct FileConnection {
    pub name: String,
    #[serde(rename = "type")]
    pub db_type: DbType,
    pub host: String,
    pub port: u16,
    pub user: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub database: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ssl: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub password: Option<Sealed>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ConnectionFile {
    format: &'static str,
    version: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exported_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    kdf: Option<Kdf>,
    #[serde(skip_serializing_if = "Option::is_none")]
    check: Option<Sealed>,
    pub connections: Vec<FileConnection>,
}

/// A connection as it moves in or out of the store (password in memory only).
#[derive(Debug, Clone)]
pub struct PortableConnection {
    pub name: String,
    pub db_type: DbType,
    pub host: String,
    pub port: u16,
    pub user: String,
    pub database: Option<String>,
    pub ssl: Option<bool>,
    pub password: Option<String>,
}

impl PortableConnection {
    pub fn key(&self) -> String {
        connection_key(self.db_type, &self.host, self.port, &self.user, self.database.as_deref())
    }
}

/// Same server + login + default database ⇒ the same connection.
pub fn connection_key(t: DbType, host: &str, port: u16, user: &str, database: Option<&str>) -> String {
    [t.as_str(), &host.to_lowercase(), &port.to_string(), user, database.unwrap_or("")].join("\0")
}

fn derive_key(passphrase: &str, kdf: &Kdf) -> Result<[u8; 32]> {
    let bad = "Connections file is damaged (encryption header)";
    let salt = B64.decode(&kdf.salt).map_err(|_| bad)?;
    if !kdf.n.is_power_of_two() || kdf.n < 2 {
        return err(bad);
    }
    // Same ceiling as 1.x: a hostile file must not be able to ask for gigabytes.
    if 128 * kdf.n * u64::from(kdf.r) > 256 * 1024 * 1024 {
        return err("This file asks for too much memory to unlock");
    }
    let params = scrypt::Params::new(kdf.n.trailing_zeros() as u8, kdf.r, kdf.p).map_err(|_| bad)?;
    let mut key = [0u8; 32];
    scrypt::scrypt(passphrase.as_bytes(), &salt, &params, &mut key).map_err(|_| bad)?;
    Ok(key)
}

fn seal(key: &[u8; 32], text: &str) -> Result<Sealed> {
    let iv = random_bytes::<12>();
    let mut data = Aes256Gcm::new(&(*key).into())
        .encrypt(&Nonce::from(iv), text.as_bytes())
        .map_err(|_| "Encryption failed")?;
    let tag = data.split_off(data.len() - 16);
    Ok(Sealed { iv: B64.encode(iv), tag: B64.encode(tag), data: B64.encode(data) })
}

fn open(key: &[u8; 32], s: &Sealed) -> Option<String> {
    let iv: [u8; 12] = B64.decode(&s.iv).ok()?.try_into().ok()?;
    let tag: [u8; 16] = B64.decode(&s.tag).ok()?.try_into().ok()?;
    let mut body = B64.decode(&s.data).ok()?;
    body.extend_from_slice(&tag);
    let plain = Aes256Gcm::new(&(*key).into()).decrypt(&Nonce::from(iv), body.as_slice()).ok()?;
    String::from_utf8(plain).ok()
}

/// Builds the export file. Passwords are included only when a passphrase is given.
pub fn build_file(items: &[PortableConnection], passphrase: Option<&str>) -> Result<ConnectionFile> {
    let mut file = ConnectionFile {
        format: FILE_FORMAT,
        version: FILE_VERSION,
        exported_at: Some(chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)),
        kdf: None,
        check: None,
        connections: vec![],
    };
    let mut key = None;
    if let Some(p) = passphrase {
        if p.encode_utf16().count() < MIN_PASSPHRASE {
            return err(format!("Passphrase must be at least {MIN_PASSPHRASE} characters"));
        }
        let kdf = Kdf {
            name: "scrypt".into(),
            salt: B64.encode(random_bytes::<16>()),
            n: 1 << 15,
            r: 8,
            p: 1,
        };
        let k = derive_key(p, &kdf)?;
        file.check = Some(seal(&k, CHECK_TEXT)?);
        file.kdf = Some(kdf);
        key = Some(k);
    }
    for c in items {
        let password = match (&key, c.password.as_deref().filter(|p| !p.is_empty())) {
            (Some(k), Some(p)) => Some(seal(k, p)?),
            _ => None,
        };
        file.connections.push(FileConnection {
            name: c.name.clone(),
            db_type: c.db_type,
            host: c.host.clone(),
            port: c.port,
            user: c.user.clone(),
            database: c.database.clone().filter(|d| !d.is_empty()),
            ssl: c.ssl.filter(|s| *s),
            password,
        });
    }
    Ok(file)
}

/// Parses and validates an import file; fails with a readable error when it isn't one.
pub fn parse_file(text: &str) -> Result<ConnectionFile> {
    let raw: Value = serde_json::from_str(text.trim_start_matches('\u{feff}'))
        .map_err(|_| "Not a ConnectD connections file (invalid JSON)")?;
    let list = match raw["connections"].as_array() {
        Some(l) if raw["format"] == FILE_FORMAT => l,
        _ => return err("Not a ConnectD connections file"),
    };
    match raw["version"].as_f64() {
        Some(v) if v <= FILE_VERSION as f64 => {}
        _ => return err("This file was made by a newer version of ConnectD"),
    }
    if list.len() > MAX_CONNECTIONS {
        return err("Too many connections in file");
    }

    let has_field = |v: &Value, k: &str| v.get(k).is_some();
    let (mut kdf, mut check) = (None, None);
    if list.iter().any(|c| has_field(c, "password")) || raw.get("kdf").is_some_and(|k| !k.is_null()) {
        kdf = serde_json::from_value::<Kdf>(raw["kdf"].clone()).ok().filter(|k| {
            k.name == "scrypt" && k.n > 0 && k.r > 0 && k.p > 0 && k.n <= 1 << 20 && k.r <= 32 && k.p <= 16
        });
        check = serde_json::from_value::<Sealed>(raw["check"].clone()).ok();
        if kdf.is_none() || check.is_none() {
            return err("Connections file is damaged (encryption header)");
        }
    }

    let mut connections = vec![];
    for (i, c) in list.iter().enumerate() {
        let at = format!("Invalid connection #{}", i + 1);
        if !c.is_object() {
            return err(at);
        }
        let text = |k: &str| c[k].as_str().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string);
        let Some(name) = text("name") else { return err(format!("{at}: missing name")) };
        let Ok(db_type) = serde_json::from_value::<DbType>(c["type"].clone()) else {
            return err(format!("{at}: unknown type"));
        };
        let Some(host) = text("host") else { return err(format!("{at}: missing host")) };
        let port = match c["port"].as_u64() {
            Some(p @ 1..=65535) => p as u16,
            _ => return err(format!("{at}: bad port")),
        };
        let Some(user) = c["user"].as_str() else { return err(format!("{at}: missing user")) };
        let database = match c.get("database") {
            None => None,
            Some(Value::String(s)) => Some(s.clone()).filter(|s| !s.is_empty()),
            Some(_) => return err(format!("{at}: bad database")),
        };
        let password = match c.get("password") {
            None => None,
            Some(v) => match serde_json::from_value::<Sealed>(v.clone()) {
                Ok(s) => Some(s),
                Err(_) => return err(format!("{at}: damaged password")),
            },
        };
        connections.push(FileConnection {
            name,
            db_type,
            host,
            port,
            user: user.to_string(),
            database,
            ssl: Some(c["ssl"] == true),
            password,
        });
    }
    Ok(ConnectionFile {
        format: FILE_FORMAT,
        version: FILE_VERSION,
        exported_at: raw["exportedAt"].as_str().map(str::to_string),
        kdf,
        check,
        connections,
    })
}

pub fn has_passwords(file: &ConnectionFile) -> bool {
    file.connections.iter().any(|c| c.password.is_some())
}

/// Decodes the connections. With `passphrase` the passwords are decrypted (fails on a wrong
/// passphrase); without it they are left out.
pub fn read_file(file: &ConnectionFile, passphrase: Option<&str>) -> Result<Vec<PortableConnection>> {
    let mut key = None;
    if let (Some(p), Some(kdf), Some(check)) = (passphrase, &file.kdf, &file.check) {
        let k = derive_key(p, kdf)?;
        if open(&k, check).as_deref() != Some(CHECK_TEXT) {
            return err("Wrong passphrase");
        }
        key = Some(k);
    }
    file.connections
        .iter()
        .map(|c| {
            let password = match (&key, &c.password) {
                (Some(k), Some(s)) => Some(open(k, s).ok_or_else(|| {
                    format!("Password of \"{}\" could not be decrypted (file damaged)", c.name)
                })?),
                _ => None,
            };
            Ok(PortableConnection {
                name: c.name.clone(),
                db_type: c.db_type,
                host: c.host.clone(),
                port: c.port,
                user: c.user.clone(),
                database: c.database.clone(),
                ssl: c.ssl,
                password,
            })
        })
        .collect()
}

pub fn preview_items(file: &ConnectionFile, existing: &[ConnectionConfig]) -> Vec<ImportPreviewItem> {
    file.connections
        .iter()
        .map(|c| {
            let key = connection_key(c.db_type, &c.host, c.port, &c.user, c.database.as_deref());
            let found = existing.iter().rev().find(|e| {
                connection_key(e.db_type, &e.host, e.port, &e.user, e.database.as_deref()) == key
            });
            ImportPreviewItem {
                name: c.name.clone(),
                db_type: c.db_type,
                host: c.host.clone(),
                port: c.port,
                user: c.user.clone(),
                database: c.database.clone(),
                has_password: c.password.is_some(),
                existing_name: found.map(|e| e.name.clone()),
            }
        })
        .collect()
}
