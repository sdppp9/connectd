//! Saved-password encryption, compatible with Electron's `safeStorage` on Windows:
//! `"v10" + 12-byte nonce + AES-256-GCM(ciphertext + tag)`, with the key stored in
//! `Local State` (`os_crypt.encrypted_key`) protected by DPAPI for the current Windows user.
//! Using the same format keeps passwords saved by ConnectD 1.x working.

use crate::error::{err, Result};
use aes_gcm::aead::{Aead, KeyInit};
use aes_gcm::{Aes256Gcm, Nonce};
use base64::{engine::general_purpose::STANDARD as B64, Engine};
use rand::Rng;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

const PREFIX: &[u8] = b"v10";

pub struct Keychain {
    file: PathBuf,
    key: OnceLock<Option<[u8; 32]>>,
}

pub fn random_bytes<const N: usize>() -> [u8; N] {
    let mut b = [0u8; N];
    rand::rng().fill_bytes(&mut b);
    b
}

impl Keychain {
    pub fn new(data_dir: &Path) -> Self {
        Keychain { file: data_dir.join("Local State"), key: OnceLock::new() }
    }

    /// False when passwords can't be stored on this machine.
    pub fn available(&self) -> bool {
        self.key().is_some()
    }

    fn key(&self) -> Option<&[u8; 32]> {
        self.key.get_or_init(|| load_or_create(&self.file)).as_ref()
    }

    pub fn encrypt(&self, text: &str) -> Option<String> {
        let nonce = random_bytes::<12>();
        let body = gcm(self.key()?).encrypt(&Nonce::from(nonce), text.as_bytes()).ok()?;
        Some(B64.encode([PREFIX, &nonce, &body].concat()))
    }

    pub fn decrypt(&self, enc: &str) -> Option<String> {
        let raw = B64.decode(enc).ok()?;
        let plain = match raw.strip_prefix(PREFIX) {
            Some(rest) if rest.len() >= 28 => {
                let (nonce, body) = rest.split_at(12);
                let nonce: [u8; 12] = nonce.try_into().ok()?;
                gcm(self.key()?).decrypt(&Nonce::from(nonce), body).ok()?
            }
            Some(_) => return None,
            None => dpapi(&raw, false).ok()?,
        };
        String::from_utf8(plain).ok()
    }
}

fn gcm(key: &[u8; 32]) -> Aes256Gcm {
    Aes256Gcm::new(&(*key).into())
}

fn load_or_create(file: &Path) -> Option<[u8; 32]> {
    let mut state: Value = std::fs::read_to_string(file)
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .filter(Value::is_object)
        .unwrap_or_else(|| json!({}));

    let stored = state["os_crypt"]["encrypted_key"].as_str().map(str::to_string);
    if let Some(stored) = &stored {
        let raw = B64.decode(stored).ok();
        let key = raw
            .as_deref()
            .and_then(|r| r.strip_prefix(b"DPAPI"))
            .and_then(|r| dpapi(r, false).ok())
            .and_then(|k| <[u8; 32]>::try_from(k.as_slice()).ok());
        if key.is_some() {
            return key;
        }
        // Made by another Windows account or machine: it can't be read here. Keep it aside.
        state["os_crypt"]["unreadable_key"] = json!(stored);
    }

    let key = random_bytes::<32>();
    let protected = dpapi(&key, true).ok()?;
    if !state["os_crypt"].is_object() {
        state["os_crypt"] = json!({});
    }
    state["os_crypt"]["encrypted_key"] = json!(B64.encode([b"DPAPI", protected.as_slice()].concat()));
    super::write_atomic(file, state.to_string().as_bytes()).ok()?;
    Some(key)
}

#[cfg(windows)]
fn dpapi(data: &[u8], protect: bool) -> Result<Vec<u8>> {
    use std::ptr::{null, null_mut};
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Cryptography::{
        CryptProtectData, CryptUnprotectData, CRYPT_INTEGER_BLOB,
    };
    let input = CRYPT_INTEGER_BLOB { cbData: data.len() as u32, pbData: data.as_ptr() as *mut u8 };
    let mut output = CRYPT_INTEGER_BLOB { cbData: 0, pbData: null_mut() };
    // SAFETY: `input` points at `data` for the whole call (the API only reads it); `output` is
    // allocated by Windows, copied out and released with LocalFree.
    unsafe {
        let ok = if protect {
            CryptProtectData(&input, null(), null(), null(), null(), 0, &mut output)
        } else {
            CryptUnprotectData(&input, null_mut(), null(), null(), null(), 0, &mut output)
        };
        if ok == 0 || output.pbData.is_null() {
            return err("Windows could not protect the data");
        }
        let out = std::slice::from_raw_parts(output.pbData, output.cbData as usize).to_vec();
        LocalFree(output.pbData as _);
        Ok(out)
    }
}

#[cfg(not(windows))]
fn dpapi(_data: &[u8], _protect: bool) -> Result<Vec<u8>> {
    err("Password storage is only available on Windows")
}
