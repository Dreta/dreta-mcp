//! Reading and organizing mail over IMAP. Each tool call opens its own connection and logs out
//! when done: simple, and nothing goes stale between calls.

use super::config::MailAccount;
use anyhow::{anyhow, bail, Context, Result};
use async_imap::types::{Fetch, NameAttribute};
use futures::TryStreamExt;
use mail_parser::{MessageParser, MimeHeaders};
use serde::Serialize;
use std::sync::Arc;
use std::time::Duration;
use tokio::net::TcpStream;
use tokio_rustls::client::TlsStream;

type Stream = TlsStream<TcpStream>;
pub type Session = async_imap::Session<Stream>;

const TIMEOUT: Duration = Duration::from_secs(30);

pub fn tls_config() -> Arc<rustls::ClientConfig> {
    let mut roots = rustls::RootCertStore::empty();
    roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    let config =
        rustls::ClientConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
            .with_safe_default_protocol_versions()
            .expect("ring supports the default TLS versions")
            .with_root_certificates(roots)
            .with_no_client_auth();
    Arc::new(config)
}

async fn connect(account: &MailAccount) -> Result<async_imap::Client<Stream>> {
    let host = account.imap_host.as_str();
    let tcp = tokio::time::timeout(TIMEOUT, TcpStream::connect((host, account.imap_port)))
        .await
        .map_err(|_| anyhow!("{host} didn't answer in time"))?
        .with_context(|| format!("Couldn't reach {host}"))?;
    let name = rustls::pki_types::ServerName::try_from(host.to_string())
        .map_err(|_| anyhow!("{host} isn't a valid server name"))?;
    let tls = tokio_rustls::TlsConnector::from(tls_config())
        .connect(name, tcp)
        .await
        .with_context(|| format!("A secure connection to {host} failed"))?;
    let mut client = async_imap::Client::new(tls);
    client
        .read_response()
        .await?
        .ok_or_else(|| anyhow!("{host} closed the connection before greeting"))?;
    Ok(client)
}

/// The usernames to try: the login itself, then for iCloud the part before the @, which some
/// older iCloud accounts need.
fn usernames(account: &MailAccount) -> Vec<String> {
    let mut v = vec![account.login.clone()];
    if account.is_icloud() {
        if let Some((local, _)) = account.login.split_once('@') {
            v.push(local.to_string());
        }
    }
    v
}

/// Logs in, trying each username in turn. Returns the session and the username that worked.
async fn login(account: &MailAccount, password: &str) -> Result<(Session, String)> {
    let mut last = None;
    for user in usernames(account) {
        let client = connect(account).await?;
        match tokio::time::timeout(TIMEOUT, client.login(&user, password)).await {
            Ok(Ok(session)) => return Ok((session, user)),
            Ok(Err((e, _))) => last = Some(anyhow!("{e}")),
            Err(_) => last = Some(anyhow!("The login didn't finish in time")),
        }
    }
    Err(last
        .unwrap_or_else(|| anyhow!("no username to try"))
        .context(format!("{} refused the login", account.imap_host)))
}

pub async fn check_login(account: &MailAccount, password: &str) -> Result<String> {
    let (mut s, user) = login(account, password).await?;
    let _ = s.logout().await;
    Ok(user)
}

pub async fn open(account: &MailAccount, password: &str) -> Result<Session> {
    Ok(login(account, password).await?.0)
}

#[derive(Serialize, Debug, Clone)]
pub struct MailboxInfo {
    pub name: String,
    /// What the mailbox is for, from the server: inbox, sent, drafts, trash, junk, archive.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
}

fn role_of(name: &str, attrs: &[NameAttribute<'_>]) -> Option<String> {
    for a in attrs {
        let r = match a {
            NameAttribute::Sent => "sent",
            NameAttribute::Drafts => "drafts",
            NameAttribute::Trash => "trash",
            NameAttribute::Junk => "junk",
            NameAttribute::Archive => "archive",
            _ => continue,
        };
        return Some(r.into());
    }
    if name.eq_ignore_ascii_case("INBOX") {
        return Some("inbox".into());
    }
    // Servers that don't mark their mailboxes: iCloud's and common names.
    let n = name.to_lowercase();
    let guess = match n.as_str() {
        "sent messages" | "sent" | "sent items" => "sent",
        "drafts" => "drafts",
        "deleted messages" | "trash" | "deleted items" => "trash",
        "junk" | "spam" => "junk",
        "archive" => "archive",
        _ => return None,
    };
    Some(guess.into())
}

pub async fn mailboxes(s: &mut Session) -> Result<Vec<MailboxInfo>> {
    let names: Vec<_> = s.list(Some(""), Some("*")).await?.try_collect().await?;
    Ok(names
        .iter()
        .filter(|n| !n.attributes().contains(&NameAttribute::NoSelect))
        .map(|n| MailboxInfo {
            name: n.name().to_string(),
            role: role_of(n.name(), n.attributes()),
        })
        .collect())
}

/// The mailbox with `role`, such as sent or trash.
pub async fn mailbox_for(s: &mut Session, role: &str) -> Result<Option<String>> {
    Ok(mailboxes(s)
        .await?
        .into_iter()
        .find(|m| m.role.as_deref() == Some(role))
        .map(|m| m.name))
}

#[derive(Serialize, Debug, Clone)]
pub struct Person {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub address: String,
}

fn people(a: Option<&mail_parser::Address<'_>>) -> Vec<Person> {
    a.map(|a| {
        a.iter()
            .filter_map(|x| {
                Some(Person {
                    name: x.name().map(str::to_string),
                    address: x.address()?.to_string(),
                })
            })
            .collect()
    })
    .unwrap_or_default()
}

#[derive(Serialize, Debug, Clone)]
pub struct Summary {
    pub mailbox: String,
    pub uid: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub date: Option<String>,
    pub from: Vec<Person>,
    pub to: Vec<Person>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub cc: Vec<Person>,
    pub subject: String,
    pub read: bool,
    pub flagged: bool,
    /// Which of the account's own addresses the message was sent to.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub received_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub preview: Option<String>,
}

#[derive(Default, Debug)]
pub struct Search {
    pub text: Option<String>,
    pub from: Option<String>,
    pub to: Option<String>,
    pub subject: Option<String>,
    /// YYYY-MM-DD
    pub since: Option<String>,
    /// YYYY-MM-DD
    pub before: Option<String>,
    pub unread_only: bool,
    pub flagged_only: bool,
}

/// IMAP quoted string: backslashes and quotes escaped, line breaks refused.
fn quote(s: &str) -> Result<String> {
    if s.contains(['\r', '\n']) {
        bail!("A search term can't contain a line break.");
    }
    Ok(format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\"")))
}

/// YYYY-MM-DD as IMAP's 1-Jan-2026.
fn imap_date(s: &str) -> Result<String> {
    let d: jiff::civil::Date = s
        .trim()
        .parse()
        .map_err(|_| anyhow!("{s} isn't a date in the form YYYY-MM-DD."))?;
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    Ok(format!(
        "{}-{}-{}",
        d.day(),
        MONTHS[(d.month() - 1) as usize],
        d.year()
    ))
}

pub fn search_query(q: &Search) -> Result<String> {
    let mut parts: Vec<String> = Vec::new();
    if let Some(t) = &q.text {
        parts.push(format!("TEXT {}", quote(t)?));
    }
    if let Some(t) = &q.from {
        parts.push(format!("FROM {}", quote(t)?));
    }
    if let Some(t) = &q.to {
        // Delivered to an address: To or Cc.
        let t = quote(t)?;
        parts.push(format!("OR TO {t} CC {t}"));
    }
    if let Some(t) = &q.subject {
        parts.push(format!("SUBJECT {}", quote(t)?));
    }
    if let Some(d) = &q.since {
        parts.push(format!("SINCE {}", imap_date(d)?));
    }
    if let Some(d) = &q.before {
        parts.push(format!("BEFORE {}", imap_date(d)?));
    }
    if q.unread_only {
        parts.push("UNSEEN".into());
    }
    if q.flagged_only {
        parts.push("FLAGGED".into());
    }
    if parts.is_empty() {
        parts.push("ALL".into());
    }
    Ok(parts.join(" "))
}

fn flags_of(f: &Fetch) -> (bool, bool) {
    let mut read = false;
    let mut flagged = false;
    for flag in f.flags() {
        match flag {
            async_imap::types::Flag::Seen => read = true,
            async_imap::types::Flag::Flagged => flagged = true,
            _ => {}
        }
    }
    (read, flagged)
}

fn received_at(account: &MailAccount, msg: &mail_parser::Message<'_>) -> Option<String> {
    let mut recipients = people(msg.to());
    recipients.extend(people(msg.cc()));
    for r in &recipients {
        if let Some(a) = account.address(&r.address) {
            return Some(a.to_string());
        }
    }
    // Delivered-To and X-Original-To name the address even for Bcc, when the server adds them.
    for h in ["Delivered-To", "X-Original-To"] {
        if let Some(v) = msg.header_raw(h) {
            if let Some(a) = account.address(v.trim().trim_matches(['<', '>'])) {
                return Some(a.to_string());
            }
        }
    }
    None
}

fn preview_of(msg: &mail_parser::Message<'_>) -> Option<String> {
    let text = msg.body_text(0)?;
    let flat: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
    Some(flat.chars().take(160).collect())
}

/// Newest first, up to `limit`, after skipping `offset`.
pub async fn search(
    s: &mut Session,
    account: &MailAccount,
    mailbox: &str,
    q: &Search,
    limit: usize,
    offset: usize,
) -> Result<(Vec<Summary>, usize)> {
    s.examine(mailbox)
        .await
        .with_context(|| format!("Couldn't open the mailbox {mailbox}"))?;
    let mut uids: Vec<u32> = s.uid_search(search_query(q)?).await?.into_iter().collect();
    uids.sort_unstable_by(|a, b| b.cmp(a));
    let total = uids.len();
    let page: Vec<u32> = uids.into_iter().skip(offset).take(limit).collect();
    let mut out = summaries(s, account, mailbox, &page).await?;
    out.sort_by(|a, b| b.uid.cmp(&a.uid));
    Ok((out, total))
}

fn uid_set(uids: &[u32]) -> String {
    uids.iter().map(u32::to_string).collect::<Vec<_>>().join(",")
}

async fn summaries(
    s: &mut Session,
    account: &MailAccount,
    mailbox: &str,
    uids: &[u32],
) -> Result<Vec<Summary>> {
    if uids.is_empty() {
        return Ok(Vec::new());
    }
    // Headers plus the start of the text, without marking anything read.
    let fetched: Vec<Fetch> = s
        .uid_fetch(uid_set(uids), "(UID FLAGS BODY.PEEK[HEADER] BODY.PEEK[TEXT]<0.2048>)")
        .await?
        .try_collect()
        .await?;
    let parser = MessageParser::default();
    let mut out = Vec::new();
    for f in &fetched {
        let Some(uid) = f.uid else { continue };
        let mut raw = f.header().unwrap_or_default().to_vec();
        raw.extend_from_slice(f.text().unwrap_or_default());
        let Some(msg) = parser.parse(&raw) else { continue };
        let (read, flagged) = flags_of(f);
        out.push(Summary {
            mailbox: mailbox.to_string(),
            uid,
            date: msg.date().map(|d| d.to_rfc3339()),
            from: people(msg.from()),
            to: people(msg.to()),
            cc: people(msg.cc()),
            subject: msg.subject().unwrap_or_default().to_string(),
            read,
            flagged,
            received_at: received_at(account, &msg),
            preview: preview_of(&msg),
        });
    }
    Ok(out)
}

#[derive(Serialize, Debug, Clone)]
pub struct AttachmentInfo {
    pub index: u32,
    pub filename: String,
    pub content_type: String,
    pub size: usize,
}

#[derive(Serialize, Debug, Clone)]
pub struct Full {
    #[serde(flatten)]
    pub summary: Summary,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message_id: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub reply_to: Vec<Person>,
    pub body: String,
    /// True when the message had only HTML and `body` is its text with the markup removed.
    pub body_from_html: bool,
    pub attachments: Vec<AttachmentInfo>,
}

/// The raw message, fetched without marking it read.
pub async fn raw(s: &mut Session, mailbox: &str, uid: u32) -> Result<(Vec<u8>, bool, bool)> {
    s.examine(mailbox)
        .await
        .with_context(|| format!("Couldn't open the mailbox {mailbox}"))?;
    let fetched: Vec<Fetch> = s
        .uid_fetch(uid.to_string(), "(UID FLAGS BODY.PEEK[])")
        .await?
        .try_collect()
        .await?;
    let f = fetched
        .iter()
        .find(|f| f.uid == Some(uid))
        .ok_or_else(|| anyhow!("No message has the id {uid} in {mailbox}."))?;
    let (read, flagged) = flags_of(f);
    Ok((f.body().unwrap_or_default().to_vec(), read, flagged))
}

pub fn parse_full(
    account: &MailAccount,
    mailbox: &str,
    uid: u32,
    raw: &[u8],
    read: bool,
    flagged: bool,
    max_body: usize,
) -> Result<Full> {
    let msg = MessageParser::default()
        .parse(raw)
        .ok_or_else(|| anyhow!("The message couldn't be read."))?;
    let (body, from_html) = match msg.body_text(0) {
        Some(t) if msg.text_body.is_empty() && !msg.html_body.is_empty() => {
            (t.to_string(), true)
        }
        Some(t) => (t.to_string(), false),
        None => (String::new(), false),
    };
    let body = if body.chars().count() > max_body {
        let cut: String = body.chars().take(max_body).collect();
        format!("{cut}\n\n[The message continues; only the first {max_body} characters are shown.]")
    } else {
        body
    };
    let attachments = msg
        .attachments()
        .enumerate()
        .map(|(i, p)| AttachmentInfo {
            index: i as u32,
            filename: p
                .attachment_name()
                .map(str::to_string)
                .unwrap_or_else(|| format!("attachment-{}", i + 1)),
            content_type: p
                .content_type()
                .map(|c| match c.subtype() {
                    Some(sub) => format!("{}/{}", c.ctype(), sub),
                    None => c.ctype().to_string(),
                })
                .unwrap_or_else(|| "application/octet-stream".into()),
            size: p.contents().len(),
        })
        .collect();
    Ok(Full {
        summary: Summary {
            mailbox: mailbox.to_string(),
            uid,
            date: msg.date().map(|d| d.to_rfc3339()),
            from: people(msg.from()),
            to: people(msg.to()),
            cc: people(msg.cc()),
            subject: msg.subject().unwrap_or_default().to_string(),
            read,
            flagged,
            received_at: received_at(account, &msg),
            preview: None,
        },
        message_id: msg.message_id().map(str::to_string),
        reply_to: people(msg.reply_to()),
        body,
        body_from_html: from_html,
        attachments,
    })
}

/// One attachment's bytes, its name and type.
pub fn attachment(raw: &[u8], index: u32) -> Result<(String, String, Vec<u8>)> {
    let msg = MessageParser::default()
        .parse(raw)
        .ok_or_else(|| anyhow!("The message couldn't be read."))?;
    let p = msg
        .attachments()
        .nth(index as usize)
        .ok_or_else(|| anyhow!("The message has no attachment number {index}."))?;
    let name = p
        .attachment_name()
        .map(str::to_string)
        .unwrap_or_else(|| format!("attachment-{}", index + 1));
    let ctype = p
        .content_type()
        .map(|c| match c.subtype() {
            Some(sub) => format!("{}/{}", c.ctype(), sub),
            None => c.ctype().to_string(),
        })
        .unwrap_or_else(|| "application/octet-stream".into());
    Ok((name, ctype, p.contents().to_vec()))
}

/// Message-ID, In-Reply-To and References of a raw message, angle brackets kept.
pub fn thread_ids(raw: &[u8]) -> (Option<String>, Vec<String>) {
    let Some(msg) = MessageParser::default().parse(raw) else {
        return (None, Vec::new());
    };
    let mut related: Vec<String> = Vec::new();
    for v in [msg.references(), msg.in_reply_to()] {
        if let Some(list) = v.as_text_list() {
            related.extend(list.iter().map(|s| s.to_string()));
        } else if let Some(t) = v.as_text() {
            related.push(t.to_string());
        }
    }
    related.dedup();
    (msg.message_id().map(str::to_string), related)
}

/// Every message in `mailbox` that is part of the thread around the ids given.
pub async fn thread_in(
    s: &mut Session,
    account: &MailAccount,
    mailbox: &str,
    ids: &[String],
) -> Result<Vec<Summary>> {
    s.examine(mailbox).await?;
    let mut uids: Vec<u32> = Vec::new();
    for id in ids.iter().take(30) {
        let id = id.trim_matches(['<', '>']);
        let q = quote(id)?;
        let query = format!("OR HEADER Message-ID {q} OR HEADER References {q} HEADER In-Reply-To {q}");
        uids.extend(s.uid_search(query).await?);
    }
    uids.sort_unstable();
    uids.dedup();
    summaries(s, account, mailbox, &uids).await
}

pub async fn set_read(s: &mut Session, mailbox: &str, uids: &[u32], read: bool) -> Result<()> {
    s.select(mailbox).await?;
    let op = if read { "+FLAGS.SILENT (\\Seen)" } else { "-FLAGS.SILENT (\\Seen)" };
    let _: Vec<_> = s.uid_store(uid_set(uids), op).await?.try_collect().await?;
    Ok(())
}

pub async fn set_flagged(s: &mut Session, mailbox: &str, uids: &[u32], flagged: bool) -> Result<()> {
    s.select(mailbox).await?;
    let op = if flagged { "+FLAGS.SILENT (\\Flagged)" } else { "-FLAGS.SILENT (\\Flagged)" };
    let _: Vec<_> = s.uid_store(uid_set(uids), op).await?.try_collect().await?;
    Ok(())
}

pub async fn move_to(s: &mut Session, from: &str, uids: &[u32], to: &str) -> Result<()> {
    if from == to {
        bail!("The messages are already in {to}.");
    }
    s.select(from).await?;
    s.uid_mv(uid_set(uids), to)
        .await
        .with_context(|| format!("Couldn't move the messages to {to}"))?;
    Ok(())
}

/// Puts a finished message into `mailbox`, as Sent or Drafts hold them.
pub async fn append(s: &mut Session, mailbox: &str, flags: &str, raw: &[u8]) -> Result<()> {
    s.append(mailbox, Some(flags), None, raw)
        .await
        .with_context(|| format!("Couldn't save the message to {mailbox}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn searches_are_built_and_quoted() {
        let q = Search {
            text: Some("say \"hi\"".into()),
            to: Some("hello@example.com".into()),
            since: Some("2026-03-05".into()),
            unread_only: true,
            ..Default::default()
        };
        assert_eq!(
            search_query(&q).unwrap(),
            "TEXT \"say \\\"hi\\\"\" OR TO \"hello@example.com\" CC \"hello@example.com\" SINCE 5-Mar-2026 UNSEEN"
        );
        assert_eq!(search_query(&Search::default()).unwrap(), "ALL");
        let bad = Search { text: Some("a\r\nLOGOUT".into()), ..Default::default() };
        assert!(search_query(&bad).is_err());
        let bad_date = Search { since: Some("March".into()), ..Default::default() };
        assert!(search_query(&bad_date).is_err());
    }

    #[test]
    fn a_message_is_read_with_its_receiving_address() {
        let account = MailAccount {
            login: "me@icloud.com".into(),
            display_name: None,
            imap_host: "imap.mail.me.com".into(),
            imap_port: 993,
            smtp_host: "smtp.mail.me.com".into(),
            smtp_port: 587,
            addresses: vec!["me@icloud.com".into(), "hello@example.com".into()],
            default_address: "me@icloud.com".into(),
        };
        let raw = b"From: Ana <ana@example.org>\r\nTo: Hello@Example.com\r\nSubject: Hi\r\nMessage-ID: <1@x>\r\nReferences: <0@x>\r\nDate: Thu, 3 Dec 2026 10:00:00 +0000\r\nContent-Type: text/plain\r\n\r\nBody here.\r\n";
        let full = parse_full(&account, "INBOX", 7, raw, false, false, 1000).unwrap();
        assert_eq!(full.summary.received_at.as_deref(), Some("hello@example.com"));
        assert_eq!(full.summary.subject, "Hi");
        assert_eq!(full.body.trim(), "Body here.");
        let (id, related) = thread_ids(raw);
        assert_eq!(id.as_deref(), Some("1@x"));
        assert_eq!(related, vec!["0@x".to_string()]);
    }
}
