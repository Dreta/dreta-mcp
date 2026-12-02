//! Access tokens. Each one is shown once when made; only its SHA-256 hash is kept.

use crate::paths::{self, Paths};
use anyhow::{bail, Result};
use base64::Engine;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::sync::Mutex;
use subtle::ConstantTimeEq;

const PREFIX: &str = "icm_";

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Token {
    pub name: String,
    /// Hex SHA-256 of the whole token.
    pub hash: String,
    pub created_at: i64,
}

#[derive(Serialize, Deserialize, Default)]
pub struct TokenFile {
    pub tokens: Vec<Token>,
}

/// When each token was last used, by name. Written by the server only.
pub type Used = HashMap<String, i64>;

pub fn hash(token: &str) -> String {
    let d = Sha256::digest(token.as_bytes());
    d.iter().map(|b| format!("{b:02x}")).collect()
}

fn new_secret() -> String {
    let mut bytes = [0u8; 32];
    rand::fill(&mut bytes);
    format!(
        "{PREFIX}{}",
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
    )
}

fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.')
}

/// Makes a token named `name` and returns it. The token itself is never stored.
pub fn create(paths: &Paths, name: &str) -> Result<String> {
    if !valid_name(name) {
        bail!("A token name uses letters, digits, dots, dashes or underscores, up to 64 characters.");
    }
    paths::locked(&paths.tokens(), || {
        let mut file: TokenFile = paths::read_json(&paths.tokens())?;
        if file.tokens.iter().any(|t| t.name == name) {
            bail!("A token named {name} already exists. Revoke it first, or pick another name.");
        }
        let secret = new_secret();
        file.tokens.push(Token {
            name: name.to_string(),
            hash: hash(&secret),
            created_at: paths::now(),
        });
        paths::write_json(&paths.tokens(), &file)?;
        Ok(secret)
    })
}

pub fn revoke(paths: &Paths, name: &str) -> Result<()> {
    paths::locked(&paths.tokens(), || {
        let mut file: TokenFile = paths::read_json(&paths.tokens())?;
        let before = file.tokens.len();
        file.tokens.retain(|t| t.name != name);
        if file.tokens.len() == before {
            bail!("No token is named {name}.");
        }
        paths::write_json(&paths.tokens(), &file)
    })
}

pub fn list(paths: &Paths) -> Result<(Vec<Token>, Used)> {
    let file: TokenFile = paths::read_json(&paths.tokens())?;
    let used: Used = paths::read_json(&paths.tokens_used())?;
    Ok((file.tokens, used))
}

/// The server's view of the tokens: read again whenever the file changes, so a token made or
/// revoked from the terminal counts at once, with no restart.
pub struct Verifier {
    paths: Paths,
    state: Mutex<VerifierState>,
}

struct VerifierState {
    modified: Option<std::time::SystemTime>,
    tokens: Vec<Token>,
    used: Used,
    used_dirty: bool,
}

impl Verifier {
    pub fn new(paths: Paths) -> Self {
        let used = paths::read_json(&paths.tokens_used()).unwrap_or_default();
        Self {
            paths,
            state: Mutex::new(VerifierState {
                modified: None,
                tokens: Vec::new(),
                used,
                used_dirty: false,
            }),
        }
    }

    pub fn count(&self) -> usize {
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        self.refresh(&mut s);
        s.tokens.len()
    }

    fn refresh(&self, s: &mut VerifierState) {
        let modified = std::fs::metadata(self.paths.tokens())
            .and_then(|m| m.modified())
            .ok();
        if modified != s.modified || s.modified.is_none() {
            match paths::read_json::<TokenFile>(&self.paths.tokens()) {
                Ok(file) => {
                    s.tokens = file.tokens;
                    s.modified = modified;
                }
                Err(e) => tracing::error!("tokens file unreadable: {e:#}"),
            }
        }
    }

    /// The name of the token `presented` is, if it is one.
    pub fn check(&self, presented: &str) -> Option<String> {
        if !presented.starts_with(PREFIX) {
            return None;
        }
        let h = hash(presented);
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        self.refresh(&mut s);
        // Every stored hash compared in constant time, and all of them compared.
        let mut found: Option<String> = None;
        for t in &s.tokens {
            if bool::from(t.hash.as_bytes().ct_eq(h.as_bytes())) {
                found = Some(t.name.clone());
            }
        }
        if let Some(name) = &found {
            s.used.insert(name.clone(), paths::now());
            s.used_dirty = true;
        }
        found
    }

    /// Writes last-used times, when any changed. Called now and then by the server.
    pub fn flush(&self) {
        let used = {
            let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if !s.used_dirty {
                return;
            }
            s.used_dirty = false;
            s.used.clone()
        };
        if let Err(e) = paths::write_json(&self.paths.tokens_used(), &used) {
            tracing::warn!("couldn't record token use: {e:#}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp() -> Paths {
        let dir = std::env::temp_dir().join(format!(
            "icloud-mcp-test-{}-{}",
            std::process::id(),
            rand::random::<u64>()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        Paths { root: dir }
    }

    #[test]
    fn a_made_token_is_accepted_and_a_revoked_one_is_not() {
        let p = temp();
        let t = create(&p, "phone").unwrap();
        assert!(t.starts_with(PREFIX));
        let v = Verifier::new(p.clone());
        assert_eq!(v.check(&t).as_deref(), Some("phone"));
        assert_eq!(v.check("icm_wrong"), None);
        assert_eq!(v.check("not-a-token"), None);
        // The file holds the hash, never the token.
        let raw = std::fs::read_to_string(p.tokens()).unwrap();
        assert!(!raw.contains(&t));
        std::thread::sleep(std::time::Duration::from_millis(20));
        revoke(&p, "phone").unwrap();
        // Same-second modification times are possible on some filesystems: force a reread.
        v.state.lock().unwrap().modified = None;
        assert_eq!(v.check(&t), None);
    }

    #[test]
    fn names_are_checked_and_unique() {
        let p = temp();
        assert!(create(&p, "bad name").is_err());
        create(&p, "a").unwrap();
        assert!(create(&p, "a").is_err());
        assert!(revoke(&p, "missing").is_err());
    }
}
