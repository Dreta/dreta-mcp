//! Where icloud-mcp keeps everything: one data folder, readable only by its owner.
//!
//! ```text
//! <data>/
//!   account/       the iCloud session and the local copy of iCloud data, written by the engine
//!   tokens.json    access tokens: names and hashes, never the tokens themselves
//!   tokens-used.json  when each token was last used, written by the server
//!   mail.json      mail accounts: servers and addresses
//!   mail-secrets.json  mail passwords
//!   wechat.db      WeChat messages from the last 90 days, sent by the phone agent
//! ```

use anyhow::{Context, Result};
use std::path::{Path, PathBuf};

#[derive(Clone, Debug)]
pub struct Paths {
    pub root: PathBuf,
}

impl Paths {
    /// The data folder: `--data-dir`, else `ICLOUD_MCP_DATA`, else the user's data folder.
    pub fn resolve(flag: Option<PathBuf>) -> Result<Self> {
        let root = match flag.or_else(|| std::env::var_os("ICLOUD_MCP_DATA").map(PathBuf::from)) {
            Some(p) => p,
            None => default_root()?,
        };
        Ok(Self { root })
    }

    /// Makes the folder if needed and keeps it owner-only.
    pub fn ensure(&self) -> Result<()> {
        std::fs::create_dir_all(&self.root)
            .with_context(|| format!("Couldn't create the data folder {}", self.root.display()))?;
        private_dir(&self.root)?;
        private_dir_if_exists(&self.account())?;
        Ok(())
    }

    pub fn account(&self) -> PathBuf {
        self.root.join("account")
    }
    pub fn tokens(&self) -> PathBuf {
        self.root.join("tokens.json")
    }
    pub fn tokens_used(&self) -> PathBuf {
        self.root.join("tokens-used.json")
    }
    pub fn mail(&self) -> PathBuf {
        self.root.join("mail.json")
    }
    pub fn mail_secrets(&self) -> PathBuf {
        self.root.join("mail-secrets.json")
    }
    pub fn drive_index(&self) -> PathBuf {
        self.root.join("drive-index.json")
    }
    pub fn wechat(&self) -> PathBuf {
        self.root.join("wechat.db")
    }
}

fn default_root() -> Result<PathBuf> {
    if let Some(x) = std::env::var_os("XDG_DATA_HOME") {
        return Ok(PathBuf::from(x).join("icloud-mcp"));
    }
    let home = std::env::var_os("HOME").context("HOME isn't set. Pass --data-dir instead.")?;
    let home = PathBuf::from(home);
    if cfg!(target_os = "macos") {
        Ok(home.join("Library/Application Support/icloud-mcp"))
    } else {
        Ok(home.join(".local/share/icloud-mcp"))
    }
}

#[cfg(unix)]
fn private_dir(p: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o700))
        .with_context(|| format!("Couldn't restrict {}", p.display()))
}

#[cfg(not(unix))]
fn private_dir(_: &Path) -> Result<()> {
    Ok(())
}

fn private_dir_if_exists(p: &Path) -> Result<()> {
    if p.exists() {
        private_dir(p)?;
    }
    Ok(())
}

/// Writes `bytes` to `path` whole: to a temporary file first, owner-only, then moved into place.
pub fn write_private(path: &Path, bytes: &[u8]) -> Result<()> {
    let tmp = path.with_extension(format!("tmp-{}", std::process::id()));
    {
        use std::io::Write;
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut f = opts
            .open(&tmp)
            .with_context(|| format!("Couldn't write {}", tmp.display()))?;
        f.write_all(bytes)?;
        f.sync_all()?;
    }
    std::fs::rename(&tmp, path).with_context(|| format!("Couldn't write {}", path.display()))?;
    Ok(())
}

/// Reads a JSON file, or the default value when it doesn't exist yet.
pub fn read_json<T: serde::de::DeserializeOwned + Default>(path: &Path) -> Result<T> {
    match std::fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .with_context(|| format!("{} couldn't be read", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(T::default()),
        Err(e) => Err(e).with_context(|| format!("Couldn't open {}", path.display())),
    }
}

pub fn write_json<T: serde::Serialize>(path: &Path, value: &T) -> Result<()> {
    let bytes = serde_json::to_vec_pretty(value)?;
    write_private(path, &bytes)
}

/// Runs `f` while holding an exclusive lock beside `path`, so the CLI and the server never
/// write the same file at once.
pub fn locked<T>(path: &Path, f: impl FnOnce() -> Result<T>) -> Result<T> {
    let lock_path = path.with_extension("lock");
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&lock_path)
        .with_context(|| format!("Couldn't open {}", lock_path.display()))?;
    file.lock()
        .with_context(|| format!("Couldn't lock {}", lock_path.display()))?;
    let out = f();
    let _ = file.unlock();
    out
}

pub fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}
