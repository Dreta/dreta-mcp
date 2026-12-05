//! Reading stored WeChat messages: chats, search, a chat's messages, and status.
//! Errors are sentences for the tool to return as they are.

use super::store::{get_meta, Names, Store, WINDOW_DAYS};
use rusqlite::types::Value;
use rusqlite::{params_from_iter, Connection};
use std::collections::BTreeSet;

pub struct Chat {
    pub chat: String,
    pub name: String,
    pub is_group: bool,
    pub members: Option<usize>,
    pub messages: i64,
    pub last_time: i64,
    /// The newest message, with its sender's name in groups, cut short.
    pub last: String,
}

pub struct Message {
    pub id: i64,
    pub chat: String,
    pub chat_name: String,
    pub time: i64,
    /// The sender's name, `You` for the account itself, or None for a system notice.
    pub sender: Option<String>,
    pub text: String,
}

pub struct Page {
    pub chat: String,
    pub name: String,
    pub is_group: bool,
    pub members: Option<usize>,
    /// Oldest first.
    pub messages: Vec<Message>,
    pub more_earlier: bool,
    pub more_later: bool,
}

#[derive(Default)]
pub struct Search {
    pub text: Option<String>,
    pub chat: Option<String>,
    pub sender: Option<String>,
    /// Milliseconds.
    pub since: Option<i64>,
    pub until: Option<i64>,
    pub limit: usize,
    pub offset: usize,
}

pub enum Anchor {
    Newest,
    /// Messages before this time, in milliseconds.
    Before(i64),
    /// Messages at or after this time.
    After(i64),
    /// Messages around this message id.
    Around(i64),
}

pub struct Overview {
    pub me: Option<String>,
    pub messages: i64,
    pub chats: i64,
    pub oldest: Option<i64>,
    pub newest: Option<i64>,
    pub last_upload: Option<i64>,
    pub agent: Option<serde_json::Value>,
}

type R<T> = Result<T, String>;

fn db<T>(r: rusqlite::Result<T>) -> R<T> {
    r.map_err(|e| format!("The WeChat database couldn't be read: {e}"))
}

fn names(conn: &Connection) -> R<Names> {
    Names::load(conn).map_err(|e| format!("The WeChat database couldn't be read: {e:#}"))
}

fn me(conn: &Connection) -> String {
    get_meta(conn, "me").ok().flatten().unwrap_or_default()
}

impl Store {
    pub fn list_chats(&self, query: Option<&str>, limit: usize, offset: usize) -> R<Vec<Chat>> {
        let conn = self.lock();
        let names = names(&conn)?;
        let me = me(&conn);
        let mut q = db(conn.prepare(
            "SELECT chat, count(*), max(time) FROM messages GROUP BY chat ORDER BY max(time) DESC",
        ))?;
        let rows: Vec<(String, i64, i64)> = db(db(q.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))))?
            .collect())?;
        let needle = query.map(str::trim).filter(|s| !s.is_empty()).map(str::to_lowercase);
        let mut last = db(conn.prepare(
            "SELECT sender, text FROM messages WHERE chat = ?1 ORDER BY time DESC, svr_id DESC LIMIT 1",
        ))?;
        let mut out = Vec::new();
        for (chat, messages, last_time) in rows {
            let name = names.chat_name(&chat);
            if let Some(n) = &needle {
                let hit = chat.to_lowercase().contains(n)
                    || name.to_lowercase().contains(n)
                    || names.all_names(&chat).iter().any(|x| x.to_lowercase().contains(n));
                if !hit {
                    continue;
                }
            }
            let (sender, text): (Option<String>, String) =
                db(last.query_row([&chat], |r| Ok((r.get(0)?, r.get(1)?))))?;
            let is_group = chat.ends_with("@chatroom");
            let text = one_line(&text, 80);
            let last = match sender {
                Some(s) if is_group || s == me => format!("{}: {text}", display(&names, &me, &chat, &s)),
                _ => text,
            };
            out.push(Chat {
                members: names.member_count(&chat),
                chat,
                name,
                is_group,
                messages,
                last_time,
                last,
            });
        }
        Ok(out.into_iter().skip(offset).take(limit).collect())
    }

    pub fn search(&self, s: &Search) -> R<Vec<Message>> {
        let conn = self.lock();
        let names = names(&conn)?;
        let me = me(&conn);
        let mut sql = String::from("SELECT m.svr_id, m.chat, m.time, m.sender, m.text FROM messages m");
        let mut wh: Vec<String> = Vec::new();
        let mut args: Vec<Value> = Vec::new();
        if let Some(text) = s.text.as_deref() {
            // The trigram index needs three characters, so shorter words fall back to LIKE.
            let terms: Vec<&str> = text.split_whitespace().collect();
            let long: Vec<String> = terms
                .iter()
                .filter(|t| t.chars().count() >= 3)
                .map(|t| format!("\"{}\"", t.replace('"', "\"\"")))
                .collect();
            if !long.is_empty() {
                sql.push_str(" JOIN messages_fts ON messages_fts.rowid = m.svr_id");
                wh.push("messages_fts MATCH ?".into());
                args.push(Value::Text(long.join(" AND ")));
            }
            for t in terms.iter().filter(|t| t.chars().count() < 3) {
                wh.push("m.text LIKE ? ESCAPE '\\'".into());
                let escaped = t.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_");
                args.push(Value::Text(format!("%{escaped}%")));
            }
        }
        if let Some(chat) = s.chat.as_deref() {
            wh.push("m.chat = ?".into());
            args.push(Value::Text(resolve_chat(&conn, &names, chat)?));
        }
        if let Some(sender) = s.sender.as_deref() {
            let users = resolve_people(&conn, &names, &me, sender)?;
            wh.push(format!("m.sender IN ({})", vec!["?"; users.len()].join(", ")));
            args.extend(users.into_iter().map(Value::Text));
        }
        if let Some(t) = s.since {
            wh.push("m.time >= ?".into());
            args.push(Value::Integer(t));
        }
        if let Some(t) = s.until {
            wh.push("m.time < ?".into());
            args.push(Value::Integer(t));
        }
        if !wh.is_empty() {
            sql.push_str(" WHERE ");
            sql.push_str(&wh.join(" AND "));
        }
        sql.push_str(" ORDER BY m.time DESC, m.svr_id DESC LIMIT ? OFFSET ?");
        args.push(Value::Integer(s.limit as i64));
        args.push(Value::Integer(s.offset as i64));
        let mut q = db(conn.prepare(&sql))?;
        let rows = db(q.query_map(params_from_iter(args), row))?;
        let rows: Vec<Raw> = db(rows.collect())?;
        Ok(rows.into_iter().map(|r| r.message(&names, &me)).collect())
    }

    pub fn read_chat(&self, chat: Option<&str>, anchor: Anchor, limit: usize) -> R<Page> {
        let conn = self.lock();
        let names = names(&conn)?;
        let me = me(&conn);
        let around = match anchor {
            Anchor::Around(id) => Some(
                db(conn
                    .query_row("SELECT chat, time FROM messages WHERE svr_id = ?1", [id], |r| {
                        Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))
                    })
                    .map(Some)
                    .or_else(|e| match e {
                        rusqlite::Error::QueryReturnedNoRows => Ok(None),
                        e => Err(e),
                    }))?
                .ok_or(format!("No stored message has the id {id}. It may be older than {WINDOW_DAYS} days."))?,
            ),
            _ => None,
        };
        let chat = match (chat, &around) {
            (Some(c), _) => resolve_chat(&conn, &names, c)?,
            (None, Some((c, _))) => c.clone(),
            (None, None) => return Err("Say which chat to read, or give a message id to read around.".into()),
        };
        const COLS: &str = "SELECT svr_id, chat, time, sender, text FROM messages WHERE chat = ?1";
        let fetch = |sql: &str, p: &[&dyn rusqlite::ToSql]| -> R<Vec<Raw>> {
            let mut q = db(conn.prepare(sql))?;
            let rows = db(q.query_map(p, row))?;
            db(rows.collect())
        };
        let n = limit as i64;
        let mut msgs: Vec<Raw> = match (anchor, around) {
            (Anchor::Around(id), Some((_, t))) => {
                let half = n / 2;
                let mut older = fetch(
                    &format!("{COLS} AND (time, svr_id) < (?2, ?3) ORDER BY time DESC, svr_id DESC LIMIT ?4"),
                    &[&chat, &t, &id, &half],
                )?;
                older.reverse();
                let newer = fetch(
                    &format!("{COLS} AND (time, svr_id) >= (?2, ?3) ORDER BY time, svr_id LIMIT ?4"),
                    &[&chat, &t, &id, &(n - half)],
                )?;
                older.extend(newer);
                older
            }
            (Anchor::After(t), _) => fetch(
                &format!("{COLS} AND time >= ?2 ORDER BY time, svr_id LIMIT ?3"),
                &[&chat, &t, &n],
            )?,
            (Anchor::Before(t), _) => {
                let mut v = fetch(
                    &format!("{COLS} AND time < ?2 ORDER BY time DESC, svr_id DESC LIMIT ?3"),
                    &[&chat, &t, &n],
                )?;
                v.reverse();
                v
            }
            _ => {
                let mut v = fetch(&format!("{COLS} ORDER BY time DESC, svr_id DESC LIMIT ?2"), &[&chat, &n])?;
                v.reverse();
                v
            }
        };
        let exists = |sql: &str, t: i64, id: i64| -> R<bool> {
            db(conn.query_row(sql, rusqlite::params![chat, t, id], |r| r.get::<_, i64>(0)))
                .map(|n| n > 0)
        };
        let (more_earlier, more_later) = match (msgs.first(), msgs.last()) {
            (Some(f), Some(l)) => (
                exists(
                    "SELECT EXISTS(SELECT 1 FROM messages WHERE chat = ?1 AND (time, svr_id) < (?2, ?3))",
                    f.time,
                    f.id,
                )?,
                exists(
                    "SELECT EXISTS(SELECT 1 FROM messages WHERE chat = ?1 AND (time, svr_id) > (?2, ?3))",
                    l.time,
                    l.id,
                )?,
            ),
            _ => (false, false),
        };
        Ok(Page {
            name: names.chat_name(&chat),
            is_group: chat.ends_with("@chatroom"),
            members: names.member_count(&chat),
            messages: msgs.drain(..).map(|r| r.message(&names, &me)).collect(),
            chat,
            more_earlier,
            more_later,
        })
    }

    pub fn overview(&self) -> R<Overview> {
        let conn = self.lock();
        let names = names(&conn)?;
        let me = me(&conn);
        let (messages, chats, oldest, newest) = db(conn.query_row(
            "SELECT count(*), count(DISTINCT chat), min(time), max(time) FROM messages",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        ))?;
        let meta = |k: &str| get_meta(&conn, k).ok().flatten();
        Ok(Overview {
            me: (!me.is_empty()).then(|| {
                let name = names.get("", &me).unwrap_or_else(|| me.clone());
                if name == me { me.clone() } else { format!("{name}, {me}") }
            }),
            messages,
            chats,
            oldest,
            newest,
            last_upload: meta("last_ingest").and_then(|v| v.parse().ok()),
            agent: meta("agent_status").and_then(|v| serde_json::from_str(&v).ok()),
        })
    }
}

struct Raw {
    id: i64,
    chat: String,
    time: i64,
    sender: Option<String>,
    text: String,
}

fn row(r: &rusqlite::Row) -> rusqlite::Result<Raw> {
    Ok(Raw { id: r.get(0)?, chat: r.get(1)?, time: r.get(2)?, sender: r.get(3)?, text: r.get(4)? })
}

impl Raw {
    fn message(self, names: &Names, me: &str) -> Message {
        Message {
            id: self.id,
            chat_name: names.chat_name(&self.chat),
            time: self.time,
            sender: self.sender.as_deref().map(|s| display(names, me, &self.chat, s)),
            chat: self.chat,
            text: self.text,
        }
    }
}

fn display(names: &Names, me: &str, chat: &str, user: &str) -> String {
    if !me.is_empty() && user == me {
        "You".into()
    } else {
        names.get(chat, user).unwrap_or_else(|| user.to_string())
    }
}

/// A chat by its id, or by a name that matches only one chat.
fn resolve_chat(conn: &Connection, names: &Names, q: &str) -> R<String> {
    let q = q.trim();
    let mut stmt = db(conn.prepare("SELECT DISTINCT chat FROM messages"))?;
    let chats: Vec<String> = db(db(stmt.query_map([], |r| r.get(0)))?.collect())?;
    if chats.iter().any(|c| c == q) {
        return Ok(q.to_string());
    }
    let lower = q.to_lowercase();
    let exact: Vec<&String> = chats.iter().filter(|c| names.chat_name(c) == q).collect();
    if exact.len() == 1 {
        return Ok(exact[0].clone());
    }
    let hits: Vec<&String> = chats
        .iter()
        .filter(|c| {
            names.chat_name(c).to_lowercase().contains(&lower)
                || names.all_names(c).iter().any(|n| n.to_lowercase().contains(&lower))
        })
        .collect();
    match hits.len() {
        0 => Err(format!("No chat with messages in the last {WINDOW_DAYS} days matches {q}. wechat_list_chats lists them.")),
        1 => Ok(hits[0].clone()),
        n => {
            let list: Vec<String> =
                hits.iter().take(10).map(|c| format!("{} = {c}", names.chat_name(c))).collect();
            let more = if n > 10 { format!(", and {} more", n - 10) } else { String::new() };
            Err(format!("{q} matches {n} chats: {}{more}. Pass one chat id.", list.join("; ")))
        }
    }
}

/// Everyone a name could mean: a username, `me`, or any part of a remark, nickname or group nickname.
fn resolve_people(conn: &Connection, names: &Names, me: &str, q: &str) -> R<Vec<String>> {
    let q = q.trim();
    let lower = q.to_lowercase();
    if matches!(lower.as_str(), "me" | "you" | "myself") && !me.is_empty() {
        return Ok(vec![me.to_string()]);
    }
    let mut stmt = db(conn.prepare("SELECT DISTINCT sender FROM messages WHERE sender IS NOT NULL"))?;
    let senders: Vec<String> = db(db(stmt.query_map([], |r| r.get(0)))?.collect())?;
    let mut all: BTreeSet<&str> = names.usernames().collect();
    all.extend(senders.iter().map(String::as_str));
    if all.contains(q) {
        return Ok(vec![q.to_string()]);
    }
    let hits: Vec<String> = all
        .into_iter()
        .filter(|u| names.all_names(u).iter().any(|n| n.to_lowercase().contains(&lower)))
        .map(str::to_string)
        .collect();
    if hits.is_empty() {
        Err(format!("No one called {q} is in the stored WeChat contacts."))
    } else {
        Ok(hits)
    }
}

fn one_line(s: &str, max: usize) -> String {
    let s = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if s.chars().count() <= max {
        s
    } else {
        format!("{}…", s.chars().take(max).collect::<String>())
    }
}
