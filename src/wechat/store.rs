//! WeChat messages from the last 90 days, in `wechat.db` in the data folder.
//!
//! The phone sends raw rows; the server describes each message once on arrival and keeps the raw
//! content beside the description, so a better parser can describe everything again without the
//! phone sending it twice. Messages are keyed by WeChat's server id, so a row sent again replaces
//! the old copy: retries never duplicate, and a recalled message replaces its original.

use super::parse::{self, Ctx, Input};
use crate::iwork::pb::Msg;
use anyhow::{Context, Result};
use base64::Engine;
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::Path;
use std::sync::{Mutex, MutexGuard};

/// How long messages are kept.
pub const WINDOW_DAYS: i64 = 90;
const DAY_MS: i64 = 86_400_000;

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS messages (
    svr_id INTEGER PRIMARY KEY,
    chat TEXT NOT NULL,
    sender TEXT,
    time INTEGER NOT NULL,
    type INTEGER NOT NULL,
    is_send INTEGER NOT NULL,
    text TEXT NOT NULL,
    raw TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS messages_by_chat ON messages(chat, time);
CREATE INDEX IF NOT EXISTS messages_by_time ON messages(time);
CREATE VIRTUAL TABLE IF NOT EXISTS messages_fts USING fts5(
    text, content='messages', content_rowid='svr_id', tokenize='trigram'
);
CREATE TRIGGER IF NOT EXISTS messages_ai AFTER INSERT ON messages BEGIN
    INSERT INTO messages_fts(rowid, text) VALUES (new.svr_id, new.text);
END;
CREATE TRIGGER IF NOT EXISTS messages_ad AFTER DELETE ON messages BEGIN
    INSERT INTO messages_fts(messages_fts, rowid, text) VALUES ('delete', old.svr_id, old.text);
END;
CREATE TRIGGER IF NOT EXISTS messages_au AFTER UPDATE OF text ON messages BEGIN
    INSERT INTO messages_fts(messages_fts, rowid, text) VALUES ('delete', old.svr_id, old.text);
    INSERT INTO messages_fts(rowid, text) VALUES (new.svr_id, new.text);
END;
CREATE TABLE IF NOT EXISTS contacts (
    username TEXT PRIMARY KEY,
    alias TEXT,
    remark TEXT,
    nickname TEXT,
    type INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE IF NOT EXISTS groups (
    name TEXT PRIMARY KEY,
    owner TEXT,
    members TEXT
);
CREATE TABLE IF NOT EXISTS group_members (
    chat TEXT NOT NULL,
    username TEXT NOT NULL,
    display TEXT NOT NULL,
    PRIMARY KEY (chat, username)
);
CREATE TABLE IF NOT EXISTS meta (
    key TEXT PRIMARY KEY,
    value TEXT NOT NULL
);
";

/// One upload from the phone. Every part is optional, so a batch can carry only messages.
#[derive(Deserialize, Default)]
pub struct Batch {
    /// The account's own username.
    #[serde(default)]
    pub me: Option<String>,
    #[serde(default)]
    pub contacts: Vec<Contact>,
    #[serde(default)]
    pub groups: Vec<Group>,
    #[serde(default)]
    pub messages: Vec<Message>,
    /// Whatever the agent reports about itself, kept as is for the status tool.
    #[serde(default)]
    pub status: Option<serde_json::Value>,
}

/// A row of WeChat's `message` table.
#[derive(Deserialize)]
pub struct Message {
    /// `msgSvrId`.
    pub svr_id: i64,
    #[serde(rename = "type")]
    pub kind: i64,
    #[serde(default)]
    pub is_send: i64,
    /// `createTime`, in milliseconds.
    pub time: i64,
    pub talker: String,
    #[serde(default)]
    pub content: Option<String>,
}

/// A row of WeChat's `rcontact` table.
#[derive(Deserialize)]
pub struct Contact {
    pub username: String,
    #[serde(default)]
    pub alias: Option<String>,
    /// `conRemark`: the name you gave them.
    #[serde(default)]
    pub remark: Option<String>,
    #[serde(default)]
    pub nickname: Option<String>,
    #[serde(default, rename = "type")]
    pub kind: i64,
}

/// A row of WeChat's `chatroom` table.
#[derive(Deserialize)]
pub struct Group {
    pub name: String,
    #[serde(default)]
    pub owner: Option<String>,
    /// `memberlist`: usernames separated by semicolons.
    #[serde(default)]
    pub members: Option<String>,
    /// `roomdata` in base64: a protobuf holding each member's group nickname.
    #[serde(default)]
    pub roomdata: Option<String>,
}

#[derive(Serialize, Default, Debug)]
pub struct Report {
    /// Messages added or changed.
    pub stored: usize,
    /// Messages already stored as sent.
    pub unchanged: usize,
    /// Messages older than the window, or without a server id, which are dropped.
    pub skipped: usize,
    pub contacts: usize,
    pub groups: usize,
}

pub struct Store {
    conn: Mutex<Connection>,
}

impl Store {
    pub fn open(path: &Path) -> Result<Self> {
        let conn = Connection::open(path)
            .with_context(|| format!("Couldn't open {}", path.display()))?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        conn.busy_timeout(std::time::Duration::from_secs(10))?;
        conn.execute_batch(SCHEMA)
            .context("Couldn't set up the WeChat database")?;
        let store = Self { conn: Mutex::new(conn) };
        store.reparse_if_needed()?;
        Ok(store)
    }

    pub(super) fn lock(&self) -> MutexGuard<'_, Connection> {
        self.conn.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn ingest(&self, batch: Batch, now_ms: i64) -> Result<Report> {
        let mut conn = self.lock();
        let tx = conn.transaction()?;
        let mut report = Report::default();
        if let Some(me) = batch.me.as_deref().filter(|m| !m.is_empty()) {
            set_meta(&tx, "me", me)?;
        }
        {
            let mut up = tx.prepare(
                "INSERT INTO contacts (username, alias, remark, nickname, type)
                 VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT(username) DO UPDATE SET alias = excluded.alias,
                    remark = excluded.remark, nickname = excluded.nickname, type = excluded.type",
            )?;
            for c in &batch.contacts {
                up.execute(params![c.username, c.alias, c.remark, c.nickname, c.kind])?;
                report.contacts += 1;
            }
        }
        for g in &batch.groups {
            tx.execute(
                "INSERT INTO groups (name, owner, members) VALUES (?1, ?2, ?3)
                 ON CONFLICT(name) DO UPDATE SET owner = excluded.owner, members = excluded.members",
                params![g.name, g.owner, g.members],
            )?;
            if let Some(data) = g.roomdata.as_deref() {
                let bytes = base64::engine::general_purpose::STANDARD
                    .decode(data.trim())
                    .unwrap_or_default();
                tx.execute("DELETE FROM group_members WHERE chat = ?1", [&g.name])?;
                let mut ins = tx.prepare_cached(
                    "INSERT OR REPLACE INTO group_members (chat, username, display) VALUES (?1, ?2, ?3)",
                )?;
                for (user, display) in group_nicknames(&bytes) {
                    ins.execute(params![g.name, user, display])?;
                }
            }
            report.groups += 1;
        }

        let me = get_meta(&tx, "me")?.unwrap_or_default();
        let names = Names::load(&tx)?;
        let lookup = |chat: &str, user: &str| names.get(chat, user);
        let cx = Ctx { me: &me, name: &lookup };
        let cutoff = now_ms - WINDOW_DAYS * DAY_MS;
        {
            let mut up = tx.prepare(
                "INSERT INTO messages (svr_id, chat, sender, time, type, is_send, text, raw)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
                 ON CONFLICT(svr_id) DO UPDATE SET chat = excluded.chat, sender = excluded.sender,
                    time = excluded.time, type = excluded.type, is_send = excluded.is_send,
                    text = excluded.text, raw = excluded.raw
                 WHERE messages.type IS NOT excluded.type OR messages.raw IS NOT excluded.raw
                    OR messages.text IS NOT excluded.text OR messages.sender IS NOT excluded.sender",
            )?;
            for m in &batch.messages {
                if m.svr_id == 0 || m.time < cutoff {
                    report.skipped += 1;
                    continue;
                }
                let raw = m.content.as_deref().unwrap_or("");
                let p = parse::parse(
                    &Input { kind: m.kind, is_send: m.is_send != 0, chat: &m.talker, content: raw },
                    &cx,
                );
                let changed = up.execute(params![
                    m.svr_id, m.talker, p.sender, m.time, m.kind, m.is_send, p.text, raw
                ])?;
                if changed > 0 {
                    report.stored += 1;
                } else {
                    report.unchanged += 1;
                }
            }
        }
        set_meta(&tx, "last_ingest", &now_ms.to_string())?;
        if let Some(status) = &batch.status {
            set_meta(&tx, "agent_status", &status.to_string())?;
        }
        tx.commit()?;
        Ok(report)
    }

    /// Deletes messages older than the window. Contacts and groups stay: they are small, and the
    /// phone only sends them when they change, so a deleted one wouldn't come back.
    pub fn prune(&self, now_ms: i64) -> Result<usize> {
        let conn = self.lock();
        let cutoff = now_ms - WINDOW_DAYS * DAY_MS;
        let n = conn.execute("DELETE FROM messages WHERE time < ?1", [cutoff])?;
        Ok(n)
    }

    /// Describes every stored message again when the parser has changed since they were stored.
    fn reparse_if_needed(&self) -> Result<()> {
        let mut conn = self.lock();
        let tx = conn.transaction()?;
        let stored: Option<i64> = get_meta(&tx, "parser_version")?.and_then(|v| v.parse().ok());
        if stored == Some(parse::VERSION) {
            return Ok(());
        }
        let me = get_meta(&tx, "me")?.unwrap_or_default();
        let names = Names::load(&tx)?;
        let lookup = |chat: &str, user: &str| names.get(chat, user);
        let cx = Ctx { me: &me, name: &lookup };
        let rows: Vec<(i64, String, i64, i64, String)> = {
            let mut q = tx.prepare("SELECT svr_id, chat, type, is_send, raw FROM messages")?;
            let rows = q
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)))?
                .collect::<rusqlite::Result<_>>()?;
            rows
        };
        if !rows.is_empty() {
            tracing::info!("describing {} WeChat messages again for the new parser", rows.len());
        }
        {
            let mut up = tx.prepare(
                "UPDATE messages SET sender = ?2, text = ?3 WHERE svr_id = ?1
                 AND (text IS NOT ?3 OR sender IS NOT ?2)",
            )?;
            for (id, chat, kind, is_send, raw) in &rows {
                let p = parse::parse(
                    &Input { kind: *kind, is_send: *is_send != 0, chat, content: raw },
                    &cx,
                );
                up.execute(params![id, p.sender, p.text])?;
            }
        }
        set_meta(&tx, "parser_version", &parse::VERSION.to_string())?;
        tx.commit()?;
        Ok(())
    }
}

/// Display names, loaded once per batch or query: a few thousand rows at most.
pub(super) struct Names {
    remarks: HashMap<String, String>,
    nicknames: HashMap<String, String>,
    members: HashMap<(String, String), String>,
    groups: HashMap<String, Vec<String>>,
}

impl Names {
    pub(super) fn load(conn: &Connection) -> Result<Self> {
        let mut remarks = HashMap::new();
        let mut nicknames = HashMap::new();
        let mut q = conn.prepare(
            "SELECT username, NULLIF(remark, ''), COALESCE(NULLIF(nickname, ''), NULLIF(alias, ''))
             FROM contacts",
        )?;
        let mut rows = q.query([])?;
        while let Some(r) = rows.next()? {
            let user: String = r.get(0)?;
            if let Some(remark) = r.get::<_, Option<String>>(1)? {
                remarks.insert(user.clone(), remark);
            }
            if let Some(nick) = r.get::<_, Option<String>>(2)? {
                nicknames.insert(user, nick);
            }
        }
        let mut members = HashMap::new();
        let mut q = conn.prepare("SELECT chat, username, display FROM group_members WHERE display != ''")?;
        let mut rows = q.query([])?;
        while let Some(r) = rows.next()? {
            members.insert((r.get(0)?, r.get(1)?), r.get(2)?);
        }
        let mut groups = HashMap::new();
        let mut q = conn.prepare("SELECT name, members FROM groups")?;
        let mut rows = q.query([])?;
        while let Some(r) = rows.next()? {
            let list: Option<String> = r.get(1)?;
            let list = list
                .unwrap_or_default()
                .split(';')
                .filter(|u| !u.is_empty())
                .map(str::to_string)
                .collect();
            groups.insert(r.get(0)?, list);
        }
        Ok(Self { remarks, nicknames, members, groups })
    }

    /// As WeChat shows people: a remark you gave them, else their nickname in this group, else
    /// their own name.
    pub(super) fn get(&self, chat: &str, user: &str) -> Option<String> {
        self.remarks
            .get(user)
            .or_else(|| self.members.get(&(chat.to_string(), user.to_string())))
            .or_else(|| self.nicknames.get(user))
            .cloned()
    }

    /// A chat's name. An unnamed group is called after its first members, as WeChat does.
    pub(super) fn chat_name(&self, chat: &str) -> String {
        if let Some(n) = self.remarks.get(chat).or_else(|| self.nicknames.get(chat)) {
            return n.clone();
        }
        if let Some(list) = self.groups.get(chat) {
            let names: Vec<String> = list
                .iter()
                .take(3)
                .map(|u| self.get(chat, u).unwrap_or_else(|| u.clone()))
                .collect();
            if !names.is_empty() {
                let more = if list.len() > 3 { "…" } else { "" };
                return format!("{}{more}", names.join("、"));
            }
        }
        chat.to_string()
    }

    pub(super) fn member_count(&self, chat: &str) -> Option<usize> {
        self.groups.get(chat).map(Vec::len)
    }

    /// Every name a username goes by, for matching what a person typed.
    pub(super) fn all_names(&self, user: &str) -> Vec<&str> {
        let mut out: Vec<&str> = Vec::new();
        out.extend(self.remarks.get(user).map(String::as_str));
        out.extend(self.nicknames.get(user).map(String::as_str));
        out.extend(
            self.members
                .iter()
                .filter(|((_, u), _)| u == user)
                .map(|(_, d)| d.as_str()),
        );
        out
    }

    /// Usernames known from contacts and groups.
    pub(super) fn usernames(&self) -> impl Iterator<Item = &str> {
        self.remarks
            .keys()
            .chain(self.nicknames.keys())
            .chain(self.members.keys().map(|(_, u)| u))
            .map(String::as_str)
    }
}

/// Reads `roomdata`: repeated field 1 holds members, each with username 1 and group nickname 2.
fn group_nicknames(bytes: &[u8]) -> Vec<(String, String)> {
    Msg(bytes)
        .msgs(1)
        .filter_map(|m| {
            let user = m.str(1)?;
            let display = m.str(2).unwrap_or_default();
            (!user.is_empty()).then_some((user, display))
        })
        .collect()
}

pub(super) fn get_meta(conn: &Connection, key: &str) -> Result<Option<String>> {
    Ok(conn
        .query_row("SELECT value FROM meta WHERE key = ?1", [key], |r| r.get(0))
        .optional()?)
}

fn set_meta(conn: &Connection, key: &str, value: &str) -> Result<()> {
    conn.execute(
        "INSERT INTO meta (key, value) VALUES (?1, ?2)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        [key, value],
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: i64 = 1_800_000_000_000;

    fn msg(svr_id: i64, kind: i64, time: i64, talker: &str, content: &str) -> Message {
        Message { svr_id, kind, is_send: 0, time, talker: talker.into(), content: Some(content.into()) }
    }

    fn temp() -> (Store, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!("wechat-test-{}-{}", std::process::id(), rand::random::<u32>()));
        std::fs::create_dir_all(&dir).unwrap();
        (Store::open(&dir.join("wechat.db")).unwrap(), dir)
    }

    #[test]
    fn ingest_dedupe_recall_and_prune() {
        let (store, dir) = temp();
        let batch = Batch {
            me: Some("wxid_me".into()),
            contacts: vec![Contact {
                username: "wxid_alice".into(),
                alias: None,
                remark: None,
                nickname: Some("Alice".into()),
                kind: 3,
            }],
            messages: vec![
                msg(1, 1, NOW - 1000, "9@chatroom", "wxid_alice:\nhello there"),
                msg(2, 1, NOW - 100 * DAY_MS, "wxid_alice", "too old"),
                msg(0, 1, NOW, "wxid_alice", "no server id"),
            ],
            ..Default::default()
        };
        let r = store.ingest(batch, NOW).unwrap();
        assert_eq!((r.stored, r.skipped, r.contacts), (1, 2, 1));

        // The same row again changes nothing; a recall replaces it.
        let again = Batch { messages: vec![msg(1, 1, NOW - 1000, "9@chatroom", "wxid_alice:\nhello there")], ..Default::default() };
        assert_eq!(store.ingest(again, NOW).unwrap().unchanged, 1);
        let recall = Batch { messages: vec![msg(1, 10000, NOW - 1000, "9@chatroom", "\"Alice\" recalled a message")], ..Default::default() };
        assert_eq!(store.ingest(recall, NOW).unwrap().stored, 1);
        {
            let conn = store.lock();
            let hits: i64 = conn
                .query_row("SELECT count(*) FROM messages_fts WHERE text MATCH 'recalled'", [], |r| r.get(0))
                .unwrap();
            assert_eq!(hits, 1);
            let old: i64 = conn
                .query_row("SELECT count(*) FROM messages_fts WHERE text MATCH 'hello'", [], |r| r.get(0))
                .unwrap();
            assert_eq!(old, 0);
        }

        assert_eq!(store.prune(NOW + 91 * DAY_MS).unwrap(), 1);
        drop(store);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn group_nicknames_from_roomdata() {
        use crate::iwork::pb::tests::Build;
        let data = Build::default()
            .msg(1, Build::default().str(1, "wxid_alice").str(2, "Al"))
            .msg(1, Build::default().str(1, "wxid_bob"))
            .0;
        assert_eq!(
            group_nicknames(&data),
            vec![("wxid_alice".into(), "Al".into()), ("wxid_bob".into(), String::new())]
        );
    }
}
