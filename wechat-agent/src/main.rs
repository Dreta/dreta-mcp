//! wechat-agent: reads WeChat's database on a rooted Android phone and sends new messages to
//! dreta-mcp's `/wechat/ingest`. It only reads WeChat's files and never writes to them.
//!
//! Commands: `setup` asks for the server and token, `run` syncs forever, `once` syncs one time.

mod config;
mod log;
mod reader;
mod setup;
mod state;
mod sync;
mod upload;

use anyhow::{bail, Context, Result};
use std::path::PathBuf;

pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Where the agent keeps its settings, cursor and log: root-only, outside every app's reach.
/// `DRETA_WECHAT_HOME` overrides it, for testing.
pub fn home() -> PathBuf {
    std::env::var_os("DRETA_WECHAT_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/data/adb/dreta-wechat"))
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let result = match args.first().map(String::as_str) {
        Some("setup") => setup::run(),
        Some("run") => sync::run_forever(),
        Some("once") => sync::run_once(),
        Some("version" | "--version" | "-V") => {
            println!("wechat-agent {VERSION}");
            Ok(())
        }
        _ => {
            println!(
                "wechat-agent {VERSION}: sends WeChat messages from this phone to dreta-mcp.\n\n\
                 Commands, run as root:\n  \
                 setup    ask for the server URL and token, check both, and save them\n  \
                 run      sync every few seconds until stopped; the boot script runs this\n  \
                 once     sync one time and print what happened\n  \
                 version  print the version\n\n\
                 Files live in {}.",
                home().display()
            );
            Ok(())
        }
    };
    if let Err(e) = result {
        eprintln!("wechat-agent: {e:#}");
        std::process::exit(1);
    }
}

/// Everything here reads other apps' files and root-only folders.
pub fn require_root() -> Result<()> {
    // SAFETY: geteuid has no preconditions and can't fail.
    if unsafe { libc::geteuid() } != 0 {
        bail!("Run this as root, for example: su -c '{} …'", exe_path());
    }
    Ok(())
}

fn exe_path() -> String {
    std::env::current_exe()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|_| "wechat-agent".into())
}

/// Makes the agent's folder if needed and keeps it root-only.
pub fn ensure_home() -> Result<PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    let home = home();
    std::fs::create_dir_all(&home).with_context(|| format!("Couldn't create {}", home.display()))?;
    std::fs::set_permissions(&home, std::fs::Permissions::from_mode(0o700))
        .with_context(|| format!("Couldn't restrict {}", home.display()))?;
    Ok(home)
}

/// Writes a file whole and owner-only: to a temporary file first, then moved into place.
pub fn write_private(path: &std::path::Path, bytes: &[u8]) -> Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let tmp = path.with_extension("tmp");
    {
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&tmp)
            .with_context(|| format!("Couldn't write {}", tmp.display()))?;
        f.write_all(bytes)?;
        f.sync_all()?;
    }
    std::fs::rename(&tmp, path).with_context(|| format!("Couldn't write {}", path.display()))
}

pub fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64)
}
