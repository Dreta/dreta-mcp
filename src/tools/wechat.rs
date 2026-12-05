//! wechat_list_chats, wechat_search, wechat_read_chat, wechat_status. Read-only.

use super::{json, time, Out, Tools};
use crate::wechat::query::{Anchor, Search};
use crate::wechat::store::WINDOW_DAYS;
use jiff::Timestamp;
use rmcp::handler::server::wrapper::Parameters;
use rmcp::{tool, tool_router};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

#[derive(Deserialize, JsonSchema, Default)]
pub struct ListArgs {
    /// Only chats whose name, remark or id contains this.
    pub query: Option<String>,
    /// At most this many, most recently active first. Defaults to 30, at most 200.
    pub limit: Option<usize>,
    /// Skip this many, for paging. Defaults to 0.
    pub offset: Option<usize>,
}

#[derive(Deserialize, JsonSchema, Default)]
pub struct SearchArgs {
    /// Words in the message. Every word must appear. Media and app messages match their
    /// descriptions, such as a file name, a link title or a mini program's name.
    pub text: Option<String>,
    /// Only this chat: an id from wechat_list_chats, or a name that matches one chat.
    pub chat: Option<String>,
    /// Only messages from this person: a name, remark, group nickname or id. me means the account itself.
    pub sender: Option<String>,
    /// Sent at or after this time, ISO 8601 or a date.
    pub since: Option<String>,
    /// Sent before this time, ISO 8601 or a date.
    pub until: Option<String>,
    /// At most this many, newest first. Defaults to 20, at most 100.
    pub limit: Option<usize>,
    /// Skip this many, for paging. Defaults to 0.
    pub offset: Option<usize>,
}

#[derive(Deserialize, JsonSchema, Default)]
pub struct ReadArgs {
    /// The chat: an id from wechat_list_chats, or a name that matches one chat. Not needed with around.
    pub chat: Option<String>,
    /// A message id from wechat_search: shows the messages around it.
    #[serde(default, deserialize_with = "id_from_any")]
    #[schemars(with = "Option<String>")]
    pub around: Option<i64>,
    /// Messages before this time, for reading further back. Pass earlier_before from the last result.
    pub before: Option<String>,
    /// Messages at or after this time, oldest first.
    pub after: Option<String>,
    /// At most this many. Defaults to 50, at most 200.
    pub limit: Option<usize>,
}

#[derive(Serialize)]
struct ChatOut {
    chat: String,
    name: String,
    group: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    members: Option<usize>,
    messages: i64,
    last_at: String,
    last: String,
}

#[derive(Serialize)]
struct Hit {
    /// A string: WeChat's ids are too large for JavaScript numbers.
    id: String,
    chat: String,
    chat_name: String,
    time: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    sender: Option<String>,
    text: String,
}

#[derive(Serialize)]
struct SearchOut {
    results: Vec<Hit>,
    #[serde(skip_serializing_if = "Option::is_none")]
    next_offset: Option<usize>,
}

#[derive(Serialize)]
struct PageOut {
    chat: String,
    name: String,
    group: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    members: Option<usize>,
    /// One line per message: time, sender, text.
    messages: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    earlier_before: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    later_after: Option<String>,
}

#[derive(Serialize)]
struct StatusOut {
    #[serde(skip_serializing_if = "Option::is_none")]
    account: Option<String>,
    messages: i64,
    chats: i64,
    keeps_days: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    oldest_message: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    newest_message: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    last_upload_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    minutes_since_last_upload: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    agent: Option<serde_json::Value>,
}

#[tool_router(router = wechat_router, vis = "pub(super)")]
impl Tools {
    #[tool(
        description = "Lists WeChat chats with messages in the last 90 days, most recently \
        active first: each chat's id, name, whether it is a group, how many messages are stored, \
        and the newest message. Use it to find a chat id for wechat_read_chat or wechat_search.",
        annotations(read_only_hint = true)
    )]
    async fn wechat_list_chats(&self, Parameters(args): Parameters<ListArgs>) -> Out {
        let store = self.state.wechat.clone();
        let tz = self.state.tz.clone();
        let limit = args.limit.unwrap_or(30).clamp(1, 200);
        let offset = args.offset.unwrap_or(0);
        let chats = tokio::task::spawn_blocking(move || {
            store.list_chats(args.query.as_deref(), limit, offset)
        })
        .await
        .map_err(|e| e.to_string())??;
        let out: Vec<ChatOut> = chats
            .into_iter()
            .map(|c| ChatOut {
                chat: c.chat,
                name: c.name,
                group: c.is_group,
                members: c.members,
                messages: c.messages,
                last_at: iso_ms(c.last_time, &tz),
                last: c.last,
            })
            .collect();
        json(&out)
    }

    #[tool(
        description = "Searches WeChat messages from the last 90 days, newest first, by words, \
        chat, sender and time. Text matches anywhere in a message, in Chinese or any other \
        language. Images, voice, stickers and other media are kept only as short descriptions, \
        such as [Image] or [Voice 4s]. Each result has an id: pass it as around to \
        wechat_read_chat to see the conversation.",
        annotations(read_only_hint = true)
    )]
    async fn wechat_search(&self, Parameters(args): Parameters<SearchArgs>) -> Out {
        let store = self.state.wechat.clone();
        let tz = self.state.tz.clone();
        let limit = args.limit.unwrap_or(20).clamp(1, 100);
        let offset = args.offset.unwrap_or(0);
        let search = Search {
            text: args.text.filter(|t| !t.trim().is_empty()),
            chat: args.chat.filter(|t| !t.trim().is_empty()),
            sender: args.sender.filter(|t| !t.trim().is_empty()),
            since: args.since.as_deref().map(|s| parse_ms(s, &tz)).transpose()?,
            until: args.until.as_deref().map(|s| parse_ms(s, &tz)).transpose()?,
            limit,
            offset,
        };
        let hits = tokio::task::spawn_blocking(move || store.search(&search))
            .await
            .map_err(|e| e.to_string())??;
        let full = hits.len() == limit;
        let results: Vec<Hit> = hits
            .into_iter()
            .map(|m| Hit {
                id: m.id.to_string(),
                chat: m.chat,
                chat_name: m.chat_name,
                time: iso_ms(m.time, &tz),
                sender: m.sender,
                text: m.text,
            })
            .collect();
        json(&SearchOut { results, next_offset: full.then_some(offset + limit) })
    }

    #[tool(
        description = "Reads a WeChat chat as a transcript, oldest first, one line per message: \
        time, sender, text. You is the account's owner. Without a position it shows the newest \
        messages. Give around with a message id from wechat_search to see that message in \
        context, before to read further back, or after to read forward from a time. Only the \
        last 90 days are kept.",
        annotations(read_only_hint = true)
    )]
    async fn wechat_read_chat(&self, Parameters(args): Parameters<ReadArgs>) -> Out {
        let store = self.state.wechat.clone();
        let tz = self.state.tz.clone();
        let limit = args.limit.unwrap_or(50).clamp(1, 200);
        let anchor = match (args.around, args.before.as_deref(), args.after.as_deref()) {
            (Some(id), None, None) => Anchor::Around(id),
            (None, Some(t), None) => Anchor::Before(parse_ms(t, &tz)?),
            (None, None, Some(t)) => Anchor::After(parse_ms(t, &tz)?),
            (None, None, None) => Anchor::Newest,
            _ => return Err("Give only one of around, before and after.".into()),
        };
        let chat = args.chat.filter(|c| !c.trim().is_empty());
        let page = tokio::task::spawn_blocking(move || store.read_chat(chat.as_deref(), anchor, limit))
            .await
            .map_err(|e| e.to_string())??;
        let earlier_before = page
            .more_earlier
            .then(|| page.messages.first().map(|m| iso_ms(m.time, &tz)))
            .flatten();
        let later_after = page
            .more_later
            .then(|| page.messages.last().map(|m| iso_ms(m.time + 1, &tz)))
            .flatten();
        let messages = page
            .messages
            .into_iter()
            .map(|m| {
                let when = short(m.time, &tz);
                match m.sender {
                    Some(s) => format!("{when} {s}: {}", m.text),
                    None => format!("{when} {}", m.text),
                }
            })
            .collect();
        json(&PageOut {
            chat: page.chat,
            name: page.name,
            group: page.is_group,
            members: page.members,
            messages,
            earlier_before,
            later_after,
        })
    }

    #[tool(
        description = "Shows whether WeChat messages are arriving from the phone: when the \
        phone last uploaded, how many messages and chats are stored, the oldest and newest \
        message, and what the phone agent last reported about itself.",
        annotations(read_only_hint = true)
    )]
    async fn wechat_status(&self) -> Out {
        let store = self.state.wechat.clone();
        let tz = self.state.tz.clone();
        let o = tokio::task::spawn_blocking(move || store.overview())
            .await
            .map_err(|e| e.to_string())??;
        let now = crate::wechat::now_ms();
        json(&StatusOut {
            account: o.me,
            messages: o.messages,
            chats: o.chats,
            keeps_days: WINDOW_DAYS,
            oldest_message: o.oldest.map(|t| iso_ms(t, &tz)),
            newest_message: o.newest.map(|t| iso_ms(t, &tz)),
            last_upload_at: o.last_upload.map(|t| iso_ms(t, &tz)),
            minutes_since_last_upload: o.last_upload.map(|t| (now - t).max(0) / 60_000),
            agent: o.agent,
        })
    }
}

/// Takes a message id as a string, as tools return them, or as a number.
fn id_from_any<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<i64>, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Id {
        Num(i64),
        Text(String),
    }
    match Option::<Id>::deserialize(d)? {
        None => Ok(None),
        Some(Id::Num(n)) => Ok(Some(n)),
        Some(Id::Text(s)) if s.trim().is_empty() => Ok(None),
        Some(Id::Text(s)) => s
            .trim()
            .parse()
            .map(Some)
            .map_err(|_| serde::de::Error::custom(format!("{s} isn't a message id"))),
    }
}

/// Milliseconds as ISO 8601 in `tz`, keeping the milliseconds so a time can page exactly.
fn iso_ms(ms: i64, tz: &jiff::tz::TimeZone) -> String {
    Timestamp::from_millisecond(ms)
        .map(|t| t.to_zoned(tz.clone()).strftime("%Y-%m-%dT%H:%M:%S%.3f%:z").to_string())
        .unwrap_or_else(|_| ms.to_string())
}

/// A transcript time: date, hours and minutes in `tz`.
fn short(ms: i64, tz: &jiff::tz::TimeZone) -> String {
    Timestamp::from_millisecond(ms)
        .map(|t| t.to_zoned(tz.clone()).strftime("%Y-%m-%d %H:%M").to_string())
        .unwrap_or_else(|_| ms.to_string())
}

/// A time from a tool in milliseconds, keeping any fraction of a second it was given.
fn parse_ms(s: &str, tz: &jiff::tz::TimeZone) -> Result<i64, String> {
    let t = s.trim();
    if let Ok(ts) = t.parse::<Timestamp>() {
        return Ok(ts.as_millisecond());
    }
    if let Ok(z) = t.parse::<jiff::Zoned>() {
        return Ok(z.timestamp().as_millisecond());
    }
    time::parse(t, tz).map(|s| s * 1000)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times_keep_milliseconds() {
        let tz = jiff::tz::TimeZone::get("Asia/Shanghai").unwrap();
        let ms = 1_796_474_821_123;
        let s = iso_ms(ms, &tz);
        assert!(s.ends_with(".123+08:00"), "{s}");
        assert_eq!(parse_ms(&s, &tz).unwrap(), ms);
        assert_eq!(parse_ms("2026-12-05", &tz).unwrap() % 1000, 0);
        assert_eq!(short(ms, &tz).len(), 16);
    }

    #[test]
    fn ids_come_as_strings_or_numbers() {
        let a: ReadArgs = serde_json::from_str(r#"{"around": "7362343749102851741"}"#).unwrap();
        assert_eq!(a.around, Some(7_362_343_749_102_851_741));
        let a: ReadArgs = serde_json::from_str(r#"{"around": 42}"#).unwrap();
        assert_eq!(a.around, Some(42));
        assert!(serde_json::from_str::<ReadArgs>(r#"{"around": "abc"}"#).is_err());
    }
}
