//! Finding and reading WeChat's database. Opened read-only, where it is, for a few moments per
//! sync, so WeChat keeps writing and checkpointing as usual.

use anyhow::{anyhow, bail, Context, Result};
use base64::Engine;
use md5::{Digest, Md5};
use rusqlite::types::ValueRef;
use rusqlite::{Connection, OpenFlags, OptionalExtension, Row};
use serde::Serialize;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

pub struct WeChat {
    /// `/data/user/<user>/com.tencent.mm`.
    pub root: PathBuf,
    /// `MicroMsg/<account hash>/EnMicroMsg.db`.
    pub db: PathBuf,
}

/// The database and its WAL file as they last looked, to skip syncs when nothing changed.
#[derive(PartialEq, Eq, Clone, Copy, Debug)]
pub struct Fingerprint {
    db: (u64, Option<SystemTime>),
    wal: (u64, Option<SystemTime>),
}

impl WeChat {
    /// Finds WeChat's database for an Android user. With several accounts, the one used last.
    pub fn locate(user: u32) -> Result<Self> {
        let root = PathBuf::from(format!("/data/user/{user}/com.tencent.mm"));
        let micro = root.join("MicroMsg");
        let entries = std::fs::read_dir(&micro).map_err(|e| {
            anyhow!(
                "WeChat's folder for Android user {user} can't be read ({e}). Either WeChat isn't \
                 installed for that user, or the profile is locked or paused and its files stay \
                 encrypted until it is unlocked."
            )
        })?;
        let mut best: Option<(SystemTime, PathBuf)> = None;
        for entry in entries.flatten() {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if name.len() != 32 || !name.bytes().all(|b| b.is_ascii_hexdigit()) {
                continue;
            }
            let db = entry.path().join("EnMicroMsg.db");
            let Ok(meta) = std::fs::metadata(&db) else { continue };
            let wal = std::fs::metadata(db.with_extension("db-wal")).ok();
            let used = [meta.modified().ok(), wal.and_then(|m| m.modified().ok())]
                .into_iter()
                .flatten()
                .max()
                .unwrap_or(SystemTime::UNIX_EPOCH);
            if best.as_ref().is_none_or(|(t, _)| used > *t) {
                best = Some((used, db));
            }
        }
        let (_, db) = best.ok_or_else(|| {
            anyhow!("No WeChat account database is in {}. Has WeChat been signed in there?", micro.display())
        })?;
        Ok(Self { root, db })
    }

    pub fn fingerprint(&self) -> Fingerprint {
        let f = |p: &Path| {
            std::fs::metadata(p).map_or((0, None), |m| (m.len(), m.modified().ok()))
        };
        Fingerprint { db: f(&self.db), wal: f(&self.db.with_extension("db-wal")) }
    }

    /// WeChat's key: the first 7 hex digits of MD5("1234567890ABCDEF" + uin), where uin is the
    /// signed-in account's number in WeChat's own settings.
    pub fn key(&self) -> Result<String> {
        let prefs = self.root.join("shared_prefs/system_config_prefs.xml");
        let xml = std::fs::read_to_string(&prefs)
            .with_context(|| format!("Couldn't read {}", prefs.display()))?;
        let uin = pref_value(&xml, "default_uin")
            .or_else(|| pref_value(&xml, "_auth_uin"))
            .filter(|v| !v.is_empty() && v != "0")
            .ok_or_else(|| anyhow!("WeChat's settings hold no signed-in account. Is WeChat signed in?"))?;
        Ok(derive_key(&uin))
    }

    pub fn open(&self, key: &str) -> Result<Connection> {
        let conn = Connection::open_with_flags(
            &self.db,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .with_context(|| format!("Couldn't open {}", self.db.display()))?;
        conn.pragma_update(None, "key", key)?;
        conn.pragma_update(None, "cipher_compatibility", 1)?;
        conn.pragma_update(None, "query_only", 1)?;
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        conn.query_row("SELECT count(*) FROM sqlite_master", [], |r| r.get::<_, i64>(0))
            .map_err(|e| {
                anyhow!(
                    "WeChat's database didn't open with the key from its settings ({e}). \
                     This WeChat version may use a different key."
                )
            })?;
        Ok(conn)
    }
}

fn pref_value(xml: &str, name: &str) -> Option<String> {
    let at = xml.find(&format!("name=\"{name}\""))?;
    let tag_end = at + xml[at..].find('>')?;
    let tag = &xml[at..tag_end];
    if let Some(v) = tag.find("value=\"") {
        let rest = &tag[v + 7..];
        return Some(rest[..rest.find('"')?].to_string());
    }
    // <string name="x">value</string>
    let rest = &xml[tag_end + 1..];
    Some(rest[..rest.find('<')?].trim().to_string())
}

pub fn derive_key(uin: &str) -> String {
    let digest = Md5::digest(format!("1234567890ABCDEF{uin}").as_bytes());
    digest.iter().map(|b| format!("{b:02x}")).collect::<String>()[..7].to_string()
}

/// A row of `message`, as the server's ingest takes it.
#[derive(Serialize, Clone)]
pub struct Message {
    #[serde(skip)]
    pub local_id: i64,
    pub svr_id: i64,
    #[serde(rename = "type")]
    pub kind: i64,
    pub is_send: i64,
    pub time: i64,
    pub talker: String,
    pub content: Option<String>,
}

#[derive(Serialize, Hash)]
pub struct Contact {
    pub username: String,
    pub alias: Option<String>,
    pub remark: Option<String>,
    pub nickname: Option<String>,
    #[serde(rename = "type")]
    pub kind: i64,
}

#[derive(Serialize, Hash)]
pub struct Group {
    pub name: String,
    pub owner: Option<String>,
    pub members: Option<String>,
    /// Base64 of the `roomdata` protobuf, which holds members' group nicknames.
    pub roomdata: Option<String>,
}

const MESSAGE_COLS: &str =
    "SELECT msgId, msgSvrId, type, isSend, createTime, talker, content FROM message";

fn message(r: &Row) -> rusqlite::Result<Option<Message>> {
    let Some(talker) = text(r, 5)? else { return Ok(None) };
    Ok(Some(Message {
        local_id: r.get(0)?,
        svr_id: r.get::<_, Option<i64>>(1)?.unwrap_or(0),
        kind: r.get::<_, Option<i64>>(2)?.unwrap_or(0),
        is_send: r.get::<_, Option<i64>>(3)?.unwrap_or(0),
        time: r.get::<_, Option<i64>>(4)?.unwrap_or(0),
        talker,
        content: text(r, 6)?,
    }))
}

/// Text that WeChat sometimes stores as a blob.
fn text(r: &Row, i: usize) -> rusqlite::Result<Option<String>> {
    Ok(match r.get_ref(i)? {
        ValueRef::Null => None,
        ValueRef::Text(t) | ValueRef::Blob(t) => Some(String::from_utf8_lossy(t).into_owned()),
        ValueRef::Integer(n) => Some(n.to_string()),
        ValueRef::Real(f) => Some(f.to_string()),
    })
}

fn collect(conn: &Connection, sql: &str, p: &[&dyn rusqlite::ToSql]) -> Result<Vec<Message>> {
    let mut q = conn.prepare(sql)?;
    let rows = q.query_map(p, message)?;
    let mut out = Vec::new();
    for r in rows {
        out.extend(r?);
    }
    Ok(out)
}

/// Messages after a position, oldest first, sent at or after `since`.
pub fn messages_after(conn: &Connection, after: i64, since: i64, limit: i64) -> Result<Vec<Message>> {
    collect(
        conn,
        &format!("{MESSAGE_COLS} WHERE msgId > ?1 AND createTime >= ?2 ORDER BY msgId LIMIT ?3"),
        &[&after, &since, &limit],
    )
}

/// Messages already passed, sent at or after `since`, to catch recalls and late server ids.
pub fn recent(conn: &Connection, upto: i64, since: i64) -> Result<Vec<Message>> {
    collect(
        conn,
        &format!("{MESSAGE_COLS} WHERE msgId <= ?1 AND createTime >= ?2 ORDER BY msgId"),
        &[&upto, &since],
    )
}

pub fn max_local_id(conn: &Connection) -> Result<i64> {
    Ok(conn.query_row("SELECT COALESCE(max(msgId), 0) FROM message", [], |r| r.get(0))?)
}

pub fn newest_time(conn: &Connection) -> Result<Option<i64>> {
    Ok(conn.query_row("SELECT max(createTime) FROM message", [], |r| r.get(0))?)
}

pub fn count_messages(conn: &Connection) -> Result<i64> {
    Ok(conn.query_row("SELECT count(*) FROM message", [], |r| r.get(0))?)
}

/// The signed-in account's own username.
pub fn me(conn: &Connection) -> Result<Option<String>> {
    Ok(conn
        .query_row("SELECT value FROM userinfo WHERE id = 2", [], |r| text(r, 0))
        .optional()?
        .flatten()
        .filter(|s| !s.is_empty()))
}

pub fn contacts(conn: &Connection) -> Result<Vec<Contact>> {
    let mut q = conn.prepare("SELECT username, alias, conRemark, nickname, type FROM rcontact")?;
    let rows = q.query_map([], |r| {
        let Some(username) = text(r, 0)? else { return Ok(None) };
        Ok(Some(Contact {
            username,
            alias: text(r, 1)?,
            remark: text(r, 2)?,
            nickname: text(r, 3)?,
            kind: r.get::<_, Option<i64>>(4)?.unwrap_or(0),
        }))
    })?;
    let mut out = Vec::new();
    for r in rows {
        out.extend(r?);
    }
    Ok(out)
}

pub fn groups(conn: &Connection) -> Result<Vec<Group>> {
    let mut q = conn.prepare("SELECT chatroomname, roomowner, memberlist, roomdata FROM chatroom")?;
    let rows = q.query_map([], |r| {
        let Some(name) = text(r, 0)? else { return Ok(None) };
        let roomdata = match r.get_ref(3)? {
            ValueRef::Blob(b) | ValueRef::Text(b) if !b.is_empty() => {
                Some(base64::engine::general_purpose::STANDARD.encode(b))
            }
            _ => None,
        };
        Ok(Some(Group { name, owner: text(r, 1)?, members: text(r, 2)?, roomdata }))
    })?;
    let mut out = Vec::new();
    for r in rows {
        out.extend(r?);
    }
    Ok(out)
}

/// For refusing to run on a database that isn't WeChat's.
pub fn check_tables(conn: &Connection) -> Result<()> {
    for t in ["message", "rcontact", "chatroom"] {
        let n: i64 = conn.query_row(
            "SELECT count(*) FROM sqlite_master WHERE type = 'table' AND name = ?1",
            [t],
            |r| r.get(0),
        )?;
        if n == 0 {
            bail!("WeChat's database has no {t} table. This WeChat version may store messages differently.");
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_and_prefs() {
        // MD5("1234567890ABCDEF0") starts with these 7 digits.
        let want = {
            let d = Md5::digest(b"1234567890ABCDEF0");
            format!("{:02x}{:02x}{:02x}{:02x}", d[0], d[1], d[2], d[3])[..7].to_string()
        };
        assert_eq!(derive_key("0"), want);
        let xml = r#"<map><int name="default_uin" value="-12345" /><string name="x">y</string></map>"#;
        assert_eq!(pref_value(xml, "default_uin").as_deref(), Some("-12345"));
        assert_eq!(pref_value(xml, "x").as_deref(), Some("y"));
        assert_eq!(pref_value(xml, "missing"), None);
    }
}
