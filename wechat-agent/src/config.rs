//! `config.toml`: the server, the token, and which Android user runs WeChat.

use anyhow::{bail, Context, Result};
use serde::Deserialize;
use std::path::{Path, PathBuf};

#[derive(Deserialize, Clone)]
pub struct Config {
    /// The server's address, such as `https://mcp.example.com`.
    pub url: String,
    /// An access token made with `icloud-mcp token create`.
    pub token: String,
    /// The Android user that runs the WeChat to read. A work profile is usually 10 or above.
    #[serde(default = "default_user")]
    pub user: u32,
    /// Seconds between checks for new messages.
    #[serde(default = "default_interval")]
    pub interval_seconds: u64,
}

fn default_user() -> u32 {
    11
}

fn default_interval() -> u64 {
    30
}

pub fn path(home: &Path) -> PathBuf {
    home.join("config.toml")
}

impl Config {
    pub fn load(home: &Path) -> Result<Self> {
        let p = path(home);
        let text = match std::fs::read_to_string(&p) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                bail!("There are no settings at {} yet. Run wechat-agent setup first.", p.display())
            }
            Err(e) => return Err(e).with_context(|| format!("Couldn't read {}", p.display())),
        };
        let c: Config =
            toml::from_str(&text).with_context(|| format!("{} couldn't be read", p.display()))?;
        check_url(&c.url)?;
        if c.token.trim().is_empty() {
            bail!("{} has no token. Run wechat-agent setup again.", p.display());
        }
        Ok(c)
    }

    pub fn save(&self, home: &Path) -> Result<()> {
        let q = |s: &str| toml::Value::String(s.to_string()).to_string();
        let text = format!(
            "# wechat-agent settings, written by wechat-agent setup.\n\
             # Root-only: this file holds an access token for the server.\n\n\
             url = {}\n\
             token = {}\n\n\
             # The Android user that runs WeChat. A work profile is usually 10 or above.\n\
             user = {}\n\n\
             # Seconds between checks for new messages.\n\
             interval_seconds = {}\n",
            q(&self.url),
            q(&self.token),
            self.user,
            self.interval_seconds
        );
        crate::write_private(&path(home), text.as_bytes())
    }

    /// Where batches go. A bare server address gets the ingest path added.
    pub fn endpoint(&self) -> String {
        let u = self.url.trim().trim_end_matches('/');
        if u.ends_with("/wechat/ingest") {
            u.to_string()
        } else {
            format!("{u}/wechat/ingest")
        }
    }

    pub fn new(url: String, token: String, user: u32) -> Self {
        Self { url, token, user, interval_seconds: default_interval() }
    }
}

/// HTTPS only, so the token never travels in the clear. Plain HTTP is allowed to this phone
/// itself, for testing through `adb reverse`.
pub fn check_url(url: &str) -> Result<()> {
    let u = url.trim();
    if u.starts_with("https://") {
        return Ok(());
    }
    if let Some(rest) = u.strip_prefix("http://") {
        let host = rest.split(['/', ':']).next().unwrap_or("");
        if matches!(host, "localhost" | "127.0.0.1") {
            return Ok(());
        }
    }
    bail!("{u} isn't an https:// address. The token would be sent in the clear, so only https is allowed.")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        assert!(check_url("https://mcp.example.com").is_ok());
        assert!(check_url("http://127.0.0.1:8799").is_ok());
        assert!(check_url("http://localhost/x").is_ok());
        assert!(check_url("http://mcp.example.com").is_err());
        assert!(check_url("http://localhost.example.com").is_err());
        let c = Config::new("https://h.example/".into(), "t".into(), 11);
        assert_eq!(c.endpoint(), "https://h.example/wechat/ingest");
        let c = Config::new("https://h.example/wechat/ingest".into(), "t".into(), 11);
        assert_eq!(c.endpoint(), "https://h.example/wechat/ingest");
    }

    #[test]
    fn saved_settings_read_back() {
        let dir = std::env::temp_dir().join(format!("wa-cfg-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let c = Config::new("https://h.example".into(), "a\"b\\c".into(), 12);
        c.save(&dir).unwrap();
        let back = Config::load(&dir).unwrap();
        assert_eq!((back.token.as_str(), back.user, back.interval_seconds), ("a\"b\\c", 12, 30));
        std::fs::remove_dir_all(dir).unwrap();
    }
}
