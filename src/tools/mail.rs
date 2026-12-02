//! Mail over IMAP and SMTP, for the accounts set up with icloud-mcp mail add.

use super::{anyhow_text, json, Out, Tools};
use crate::mail::config::{self, MailAccount};
use crate::mail::imap::{self, Search, Session};
use crate::mail::send::{self, Outgoing};
use base64::Engine;
use rmcp::handler::server::wrapper::Parameters;
use rmcp::{tool, tool_router};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// The longest body returned by mail_get_messages, in characters.
const MAX_BODY: usize = 50_000;

#[derive(Deserialize, JsonSchema, Default)]
pub struct AccountArg {
    /// The mail account, by its login or any of its addresses. Needed only when several are set up.
    pub account: Option<String>,
}

#[derive(Deserialize, JsonSchema, Default)]
pub struct SearchArgs {
    pub account: Option<String>,
    /// Defaults to INBOX.
    pub mailbox: Option<String>,
    /// Words anywhere in the message.
    pub text: Option<String>,
    pub from: Option<String>,
    /// Sent to this address, in To or Cc. Use it to find mail that arrived at one of your aliases.
    pub to: Option<String>,
    pub subject: Option<String>,
    /// Received on or after this date, YYYY-MM-DD.
    pub since: Option<String>,
    /// Received before this date, YYYY-MM-DD.
    pub before: Option<String>,
    #[serde(default)]
    pub unread_only: bool,
    #[serde(default)]
    pub flagged_only: bool,
    /// At most this many, newest first. Defaults to 20.
    pub limit: Option<usize>,
    /// Skip this many, for paging. Defaults to 0.
    pub offset: Option<usize>,
}

#[derive(Deserialize, JsonSchema)]
pub struct MessagesArgs {
    pub account: Option<String>,
    /// Defaults to INBOX.
    pub mailbox: Option<String>,
    /// Message ids from mail_search_messages.
    pub uids: Vec<u32>,
    /// Also mark them read. Defaults to false.
    #[serde(default)]
    pub mark_read: bool,
}

#[derive(Deserialize, JsonSchema)]
pub struct OneArgs {
    pub account: Option<String>,
    /// Defaults to INBOX.
    pub mailbox: Option<String>,
    pub uid: u32,
}

#[derive(Deserialize, JsonSchema)]
pub struct AttachmentArgs {
    pub account: Option<String>,
    pub mailbox: Option<String>,
    pub uid: u32,
    /// The attachment's index from mail_get_messages.
    pub index: u32,
}

#[derive(Deserialize, JsonSchema)]
pub struct ReadStateArgs {
    pub account: Option<String>,
    pub mailbox: Option<String>,
    pub uids: Vec<u32>,
    /// True marks them read, false unread.
    pub read: Option<bool>,
    /// True flags them, false removes the flag.
    pub flagged: Option<bool>,
}

#[derive(Deserialize, JsonSchema)]
pub struct MoveArgs {
    pub account: Option<String>,
    /// Where they are now. Defaults to INBOX.
    pub mailbox: Option<String>,
    pub uids: Vec<u32>,
    /// The mailbox to move them to, or archive, junk or inbox.
    pub to: String,
}

#[derive(Deserialize, JsonSchema)]
pub struct DeleteArgs {
    pub account: Option<String>,
    pub mailbox: Option<String>,
    pub uids: Vec<u32>,
}

#[derive(Deserialize, JsonSchema, Clone)]
pub struct NewAttachment {
    pub name: String,
    /// Such as application/pdf. Defaults to application/octet-stream.
    pub content_type: Option<String>,
    pub base64: String,
}

#[derive(Deserialize, JsonSchema)]
pub struct ComposeArgs {
    pub account: Option<String>,
    /// The sending address: the login or one of the account's other addresses. Defaults to the account's default.
    pub from: Option<String>,
    /// Addresses, each plain or as Name <address>.
    pub to: Vec<String>,
    #[serde(default)]
    pub cc: Vec<String>,
    #[serde(default)]
    pub bcc: Vec<String>,
    pub subject: String,
    /// Plain text.
    pub body: String,
    #[serde(default)]
    pub attachments: Vec<NewAttachment>,
}

#[derive(Deserialize, JsonSchema)]
pub struct ReplyArgs {
    pub account: Option<String>,
    /// Where the message is. Defaults to INBOX.
    pub mailbox: Option<String>,
    pub uid: u32,
    /// Plain text. The original is quoted below it.
    pub body: String,
    /// Reply to everyone on the message, not just the sender. Defaults to false.
    #[serde(default)]
    pub reply_all: bool,
    /// The sending address. Defaults to the address the message was sent to.
    pub from: Option<String>,
    /// Save as a draft instead of sending. Defaults to false.
    #[serde(default)]
    pub draft: bool,
}

#[derive(Deserialize, JsonSchema)]
pub struct ForwardArgs {
    pub account: Option<String>,
    pub mailbox: Option<String>,
    pub uid: u32,
    pub to: Vec<String>,
    #[serde(default)]
    pub cc: Vec<String>,
    /// Plain text above the forwarded message.
    #[serde(default)]
    pub body: String,
    /// Include the original's attachments. Defaults to true.
    pub include_attachments: Option<bool>,
    /// The sending address. Defaults to the address the message was sent to.
    pub from: Option<String>,
    /// Save as a draft instead of sending. Defaults to false.
    #[serde(default)]
    pub draft: bool,
}

#[derive(Serialize)]
struct AccountOut {
    login: String,
    addresses: Vec<String>,
    default_address: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    display_name: Option<String>,
}

fn mailbox_of(m: &Option<String>) -> String {
    m.clone().filter(|s| !s.trim().is_empty()).unwrap_or_else(|| "INBOX".into())
}

fn sender(account: &MailAccount, wanted: Option<&str>, fallback: Option<&str>) -> Result<String, String> {
    match wanted.map(str::trim).filter(|s| !s.is_empty()) {
        Some(w) => account.address(w).map(str::to_string).ok_or_else(|| {
            format!(
                "{w} isn't one of this account's addresses: {}. Add it on the server with icloud-mcp mail address add.",
                account.addresses.join(", ")
            )
        }),
        None => Ok(fallback
            .and_then(|f| account.address(f))
            .unwrap_or(&account.default_address)
            .to_string()),
    }
}

fn prefixed(prefix: &str, subject: &str) -> String {
    let lower = subject.trim_start().to_lowercase();
    let p = prefix.to_lowercase();
    if lower.starts_with(&format!("{p}:")) {
        subject.to_string()
    } else {
        format!("{prefix}: {subject}")
    }
}

fn quoted(text: &str) -> String {
    text.lines().map(|l| if l.is_empty() { ">".to_string() } else { format!("> {l}") }).collect::<Vec<_>>().join("\n")
}

fn who(p: &[imap::Person]) -> String {
    p.iter()
        .map(|x| match &x.name {
            Some(n) => format!("{n} <{}>", x.address),
            None => x.address.clone(),
        })
        .collect::<Vec<_>>()
        .join(", ")
}

impl Tools {
    fn mail_account(&self, name: Option<&str>) -> Result<(MailAccount, String), String> {
        let cfg = config::load(&self.state.paths).map_err(anyhow_text)?;
        let account = cfg.pick(name).map_err(anyhow_text)?.clone();
        let password = config::password(&self.state.paths, &account.login).map_err(anyhow_text)?;
        Ok((account, password))
    }

    async fn session(&self, name: Option<&str>) -> Result<(MailAccount, String, Session), String> {
        let (account, password) = self.mail_account(name)?;
        let s = imap::open(&account, &password).await.map_err(anyhow_text)?;
        Ok((account, password, s))
    }

    /// Resolves a mailbox by role words like archive or junk, else uses the name as given.
    async fn mailbox_named(&self, s: &mut Session, name: &str) -> Result<String, String> {
        let lower = name.trim().to_lowercase();
        if lower == "inbox" {
            return Ok("INBOX".into());
        }
        let boxes = imap::mailboxes(s).await.map_err(anyhow_text)?;
        if let Some(m) = boxes.iter().find(|m| m.name == name) {
            return Ok(m.name.clone());
        }
        if let Some(m) = boxes.iter().find(|m| m.role.as_deref() == Some(lower.as_str())) {
            return Ok(m.name.clone());
        }
        if let Some(m) = boxes.iter().find(|m| m.name.eq_ignore_ascii_case(name)) {
            return Ok(m.name.clone());
        }
        Err(format!(
            "There's no mailbox called {name}. The mailboxes are: {}.",
            boxes.iter().map(|m| m.name.as_str()).collect::<Vec<_>>().join(", ")
        ))
    }

    /// Sends, or saves as a draft, and files a copy in Sent when sent.
    async fn deliver(
        &self,
        account: &MailAccount,
        password: &str,
        s: &mut Session,
        out: &Outgoing,
        draft: bool,
    ) -> Result<String, String> {
        let msg = send::build(account, out).map_err(anyhow_text)?;
        if draft {
            let drafts = imap::mailbox_for(s, "drafts")
                .await
                .map_err(anyhow_text)?
                .ok_or("This account has no Drafts mailbox.")?;
            let raw = msg.formatted();
            imap::append(s, &drafts, "(\\Draft \\Seen)", &raw).await.map_err(anyhow_text)?;
            return Ok(format!("Saved a draft in {drafts}, from {}.", out.from));
        }
        send::send(account, password, &msg).await.map_err(anyhow_text)?;
        let mut said = format!("Sent from {}.", out.from);
        match imap::mailbox_for(s, "sent").await {
            Ok(Some(sent)) => {
                if let Err(e) = imap::append(s, &sent, "(\\Seen)", &msg.formatted()).await {
                    said.push_str(&format!(" A copy couldn't be saved to {sent}: {e:#}"));
                }
            }
            _ => said.push_str(" No Sent mailbox was found, so no copy was saved."),
        }
        Ok(said)
    }
}

async fn done(mut s: Session) {
    let _ = s.logout().await;
}

#[tool_router(router = mail_router, vis = "pub(super)")]
impl Tools {
    #[tool(
        description = "Lists the mail accounts set up on the server, each with the addresses it can send from.",
        annotations(read_only_hint = true)
    )]
    async fn mail_list_accounts(&self) -> Out {
        let cfg = config::load(&self.state.paths).map_err(anyhow_text)?;
        json(
            &cfg.accounts
                .into_iter()
                .map(|a| AccountOut {
                    login: a.login,
                    addresses: a.addresses,
                    default_address: a.default_address,
                    display_name: a.display_name,
                })
                .collect::<Vec<_>>(),
        )
    }

    #[tool(
        description = "Lists an account's mailboxes, with what each is for: inbox, sent, drafts, trash, junk or archive.",
        annotations(read_only_hint = true)
    )]
    async fn mail_list_mailboxes(&self, Parameters(a): Parameters<AccountArg>) -> Out {
        let (_, _, mut s) = self.session(a.account.as_deref()).await?;
        let boxes = imap::mailboxes(&mut s).await.map_err(anyhow_text);
        done(s).await;
        json(&boxes?)
    }

    #[tool(
        description = "Searches a mailbox, newest first. Each result has its uid, sender, recipients, subject, \
        whether it's read, and which of your addresses it was sent to.",
        annotations(read_only_hint = true)
    )]
    async fn mail_search_messages(&self, Parameters(a): Parameters<SearchArgs>) -> Out {
        let (account, _, mut s) = self.session(a.account.as_deref()).await?;
        let mailbox = match a.mailbox.as_deref() {
            Some(m) => self.mailbox_named(&mut s, m).await?,
            None => "INBOX".into(),
        };
        let q = Search {
            text: a.text,
            from: a.from,
            to: a.to,
            subject: a.subject,
            since: a.since,
            before: a.before,
            unread_only: a.unread_only,
            flagged_only: a.flagged_only,
        };
        let r = imap::search(&mut s, &account, &mailbox, &q, a.limit.unwrap_or(20).min(200), a.offset.unwrap_or(0))
            .await
            .map_err(anyhow_text);
        done(s).await;
        let (messages, total) = r?;
        json(&serde_json::json!({ "mailbox": mailbox, "total": total, "messages": messages }))
    }

    #[tool(
        description = "Reads whole messages by uid: headers, plain text body and a list of attachments. \
        Doesn't mark them read unless mark_read is true.",
        annotations(read_only_hint = false, destructive_hint = false)
    )]
    async fn mail_get_messages(&self, Parameters(a): Parameters<MessagesArgs>) -> Out {
        if a.uids.is_empty() || a.uids.len() > 20 {
            return Err("Give between 1 and 20 uids.".into());
        }
        let (account, _, mut s) = self.session(a.account.as_deref()).await?;
        let mailbox = mailbox_of(&a.mailbox);
        let mut out = Vec::new();
        for uid in &a.uids {
            match imap::raw(&mut s, &mailbox, *uid).await {
                Ok((raw, read, flagged)) => {
                    match imap::parse_full(&account, &mailbox, *uid, &raw, read, flagged, MAX_BODY) {
                        Ok(m) => out.push(serde_json::to_value(m).unwrap_or_default()),
                        Err(e) => out.push(serde_json::json!({ "uid": uid, "error": format!("{e:#}") })),
                    }
                }
                Err(e) => out.push(serde_json::json!({ "uid": uid, "error": format!("{e:#}") })),
            }
        }
        if a.mark_read {
            let _ = imap::set_read(&mut s, &mailbox, &a.uids, true).await;
        }
        done(s).await;
        json(&out)
    }

    #[tool(
        description = "Gets the conversation a message belongs to, from its mailbox and Sent, oldest first.",
        annotations(read_only_hint = true)
    )]
    async fn mail_get_thread(&self, Parameters(a): Parameters<OneArgs>) -> Out {
        let (account, _, mut s) = self.session(a.account.as_deref()).await?;
        let mailbox = mailbox_of(&a.mailbox);
        let result = async {
            let (raw, _, _) = imap::raw(&mut s, &mailbox, a.uid).await.map_err(anyhow_text)?;
            let (id, mut related) = imap::thread_ids(&raw);
            related.extend(id);
            let mut all = imap::thread_in(&mut s, &account, &mailbox, &related).await.map_err(anyhow_text)?;
            if let Ok(Some(sent)) = imap::mailbox_for(&mut s, "sent").await {
                if sent != mailbox {
                    if let Ok(more) = imap::thread_in(&mut s, &account, &sent, &related).await {
                        all.extend(more);
                    }
                }
            }
            all.sort_by(|x, y| x.date.cmp(&y.date));
            Ok::<_, String>(all)
        }
        .await;
        done(s).await;
        json(&result?)
    }

    #[tool(description = "Gets one attachment of a message as base64.", annotations(read_only_hint = true))]
    async fn mail_get_attachment(&self, Parameters(a): Parameters<AttachmentArgs>) -> Out {
        let (_, _, mut s) = self.session(a.account.as_deref()).await?;
        let mailbox = mailbox_of(&a.mailbox);
        let raw = imap::raw(&mut s, &mailbox, a.uid).await.map_err(anyhow_text);
        done(s).await;
        let (raw, _, _) = raw?;
        let (name, ctype, bytes) = imap::attachment(&raw, a.index).map_err(anyhow_text)?;
        if bytes.len() as u64 > self.state.max_file_bytes {
            return Err("The attachment is too large to pass at once.".into());
        }
        json(&serde_json::json!({
            "name": name,
            "content_type": ctype,
            "size": bytes.len(),
            "base64": base64::engine::general_purpose::STANDARD.encode(&bytes),
        }))
    }

    #[tool(
        description = "Marks messages read or unread, and flags or unflags them.",
        annotations(destructive_hint = false, idempotent_hint = true)
    )]
    async fn mail_update_read_state(&self, Parameters(a): Parameters<ReadStateArgs>) -> Out {
        if a.read.is_none() && a.flagged.is_none() {
            return Err("Say read, flagged, or both.".into());
        }
        let (_, _, mut s) = self.session(a.account.as_deref()).await?;
        let mailbox = mailbox_of(&a.mailbox);
        let r = async {
            if let Some(read) = a.read {
                imap::set_read(&mut s, &mailbox, &a.uids, read).await?;
            }
            if let Some(f) = a.flagged {
                imap::set_flagged(&mut s, &mailbox, &a.uids, f).await?;
            }
            Ok::<_, anyhow::Error>(())
        }
        .await
        .map_err(anyhow_text);
        done(s).await;
        r?;
        Ok("Updated.".into())
    }

    #[tool(
        description = "Moves messages to another mailbox, such as Archive. Prefer this to deleting.",
        annotations(destructive_hint = false)
    )]
    async fn mail_move_message(&self, Parameters(a): Parameters<MoveArgs>) -> Out {
        let (_, _, mut s) = self.session(a.account.as_deref()).await?;
        let from = mailbox_of(&a.mailbox);
        let r = async {
            let to = self.mailbox_named(&mut s, &a.to).await?;
            imap::move_to(&mut s, &from, &a.uids, &to).await.map_err(anyhow_text)?;
            Ok::<_, String>(to)
        }
        .await;
        done(s).await;
        Ok(format!("Moved to {}.", r?))
    }

    #[tool(
        description = "Deletes messages by moving them to the account's trash mailbox.",
        annotations(destructive_hint = true)
    )]
    async fn mail_delete_message(&self, Parameters(a): Parameters<DeleteArgs>) -> Out {
        let (_, _, mut s) = self.session(a.account.as_deref()).await?;
        let from = mailbox_of(&a.mailbox);
        let r = async {
            let trash = imap::mailbox_for(&mut s, "trash")
                .await
                .map_err(anyhow_text)?
                .ok_or("This account has no trash mailbox, so nothing was deleted.")?;
            if trash == from {
                return Err("These messages are already in the trash. Deleting them for good isn't done here.".to_string());
            }
            imap::move_to(&mut s, &from, &a.uids, &trash).await.map_err(anyhow_text)?;
            Ok(trash)
        }
        .await;
        done(s).await;
        Ok(format!("Moved to {}.", r?))
    }

    #[tool(
        description = "Sends a new message right away. This can't be undone; use mail_save_draft when unsure.",
        annotations(destructive_hint = true, open_world_hint = true)
    )]
    async fn mail_compose_message(&self, Parameters(a): Parameters<ComposeArgs>) -> Out {
        self.compose(a, false).await
    }

    #[tool(
        description = "Saves a new message in Drafts without sending it.",
        annotations(destructive_hint = false)
    )]
    async fn mail_save_draft(&self, Parameters(a): Parameters<ComposeArgs>) -> Out {
        self.compose(a, true).await
    }

    #[tool(
        description = "Replies to a message, quoting it, from the address it was sent to unless from says otherwise. \
        Sends right away unless draft is true.",
        annotations(destructive_hint = true, open_world_hint = true)
    )]
    async fn mail_reply_message(&self, Parameters(a): Parameters<ReplyArgs>) -> Out {
        let (account, password, mut s) = self.session(a.account.as_deref()).await?;
        let mailbox = mailbox_of(&a.mailbox);
        let r = async {
            let (raw, _, _) = imap::raw(&mut s, &mailbox, a.uid).await.map_err(anyhow_text)?;
            let orig = imap::parse_full(&account, &mailbox, a.uid, &raw, true, false, MAX_BODY).map_err(anyhow_text)?;
            let from = sender(&account, a.from.as_deref(), orig.summary.received_at.as_deref())?;
            let reply_to = if orig.reply_to.is_empty() { &orig.summary.from } else { &orig.reply_to };
            let mut to: Vec<String> = reply_to.iter().map(|p| p.address.clone()).collect();
            let mut cc: Vec<String> = Vec::new();
            if a.reply_all {
                for p in orig.summary.to.iter().chain(orig.summary.cc.iter()) {
                    if account.address(&p.address).is_none() && !to.iter().any(|t| t.eq_ignore_ascii_case(&p.address)) {
                        cc.push(p.address.clone());
                    }
                }
            }
            // Your own addresses come off, unless replying to your own message leaves no one else.
            if to.iter().any(|t| account.address(t).is_none()) {
                to.retain(|t| account.address(t).is_none());
            }
            let (id, mut refs) = imap::thread_ids(&raw);
            refs.extend(id.clone());
            let intro = format!(
                "On {}, {} wrote:",
                orig.summary.date.as_deref().unwrap_or("an earlier date"),
                who(&orig.summary.from)
            );
            let out = Outgoing {
                from,
                to,
                cc,
                bcc: Vec::new(),
                subject: prefixed("Re", &orig.summary.subject),
                body: format!("{}\n\n{intro}\n{}", a.body.trim_end(), quoted(&orig.body)),
                in_reply_to: id,
                references: refs,
                attachments: Vec::new(),
            };
            let said = self.deliver(&account, &password, &mut s, &out, a.draft).await?;
            if !a.draft {
                let _ = async {
                    s.select(&mailbox).await?;
                    use futures::TryStreamExt;
                    let _: Vec<_> = s.uid_store(a.uid.to_string(), "+FLAGS.SILENT (\\Answered)").await?.try_collect().await?;
                    Ok::<_, anyhow::Error>(())
                }
                .await;
            }
            Ok::<_, String>(said)
        }
        .await;
        done(s).await;
        r
    }

    #[tool(
        description = "Forwards a message with its attachments, from the address it was sent to unless from says otherwise. \
        Sends right away unless draft is true.",
        annotations(destructive_hint = true, open_world_hint = true)
    )]
    async fn mail_forward_message(&self, Parameters(a): Parameters<ForwardArgs>) -> Out {
        let (account, password, mut s) = self.session(a.account.as_deref()).await?;
        let mailbox = mailbox_of(&a.mailbox);
        let r = async {
            let (raw, _, _) = imap::raw(&mut s, &mailbox, a.uid).await.map_err(anyhow_text)?;
            let orig = imap::parse_full(&account, &mailbox, a.uid, &raw, true, false, MAX_BODY).map_err(anyhow_text)?;
            let from = sender(&account, a.from.as_deref(), orig.summary.received_at.as_deref())?;
            let mut attachments = Vec::new();
            if a.include_attachments.unwrap_or(true) {
                let mut total = 0u64;
                for att in &orig.attachments {
                    let (name, ctype, bytes) = imap::attachment(&raw, att.index).map_err(anyhow_text)?;
                    total += bytes.len() as u64;
                    attachments.push((name, ctype, bytes));
                }
                if total > 20 * 1024 * 1024 {
                    return Err("The attachments are over 20 MB together, more than most mail servers take.".to_string());
                }
            }
            let header = format!(
                "---------- Forwarded message ----------\nFrom: {}\nDate: {}\nSubject: {}\nTo: {}\n",
                who(&orig.summary.from),
                orig.summary.date.as_deref().unwrap_or(""),
                orig.summary.subject,
                who(&orig.summary.to)
            );
            let out = Outgoing {
                from,
                to: a.to.clone(),
                cc: a.cc.clone(),
                bcc: Vec::new(),
                subject: prefixed("Fwd", &orig.summary.subject),
                body: format!("{}\n\n{header}\n{}", a.body.trim_end(), orig.body),
                in_reply_to: None,
                references: Vec::new(),
                attachments,
            };
            self.deliver(&account, &password, &mut s, &out, a.draft).await
        }
        .await;
        done(s).await;
        r
    }
}

impl Tools {
    async fn compose(&self, a: ComposeArgs, draft: bool) -> Out {
        let (account, password, mut s) = self.session(a.account.as_deref()).await?;
        let r = async {
            let from = sender(&account, a.from.as_deref(), None)?;
            let mut attachments = Vec::new();
            let mut total = 0u64;
            for att in &a.attachments {
                let bytes = base64::engine::general_purpose::STANDARD
                    .decode(att.base64.trim())
                    .map_err(|_| format!("The attachment {} isn't valid base64.", att.name))?;
                total += bytes.len() as u64;
                attachments.push((
                    att.name.clone(),
                    att.content_type.clone().unwrap_or_else(|| "application/octet-stream".into()),
                    bytes,
                ));
            }
            if total > self.state.max_file_bytes {
                return Err("The attachments are larger than can be passed at once.".to_string());
            }
            let out = Outgoing {
                from,
                to: a.to.clone(),
                cc: a.cc.clone(),
                bcc: a.bcc.clone(),
                subject: a.subject.clone(),
                body: a.body.clone(),
                in_reply_to: None,
                references: Vec::new(),
                attachments,
            };
            self.deliver(&account, &password, &mut s, &out, draft).await
        }
        .await;
        done(s).await;
        r
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn subjects_get_one_prefix() {
        assert_eq!(prefixed("Re", "Hi"), "Re: Hi");
        assert_eq!(prefixed("Re", "RE: Hi"), "RE: Hi");
        assert_eq!(prefixed("Fwd", "Re: Hi"), "Fwd: Re: Hi");
        assert_eq!(quoted("a\n\nb"), "> a\n>\n> b");
    }

    #[test]
    fn the_sender_must_be_one_of_the_account_addresses() {
        let acct = MailAccount {
            login: "me@icloud.com".into(),
            display_name: None,
            imap_host: "imap.mail.me.com".into(),
            imap_port: 993,
            smtp_host: "smtp.mail.me.com".into(),
            smtp_port: 587,
            addresses: vec!["me@icloud.com".into(), "hello@example.com".into()],
            default_address: "me@icloud.com".into(),
        };
        assert_eq!(sender(&acct, None, Some("HELLO@example.com")).unwrap(), "hello@example.com");
        assert_eq!(sender(&acct, None, None).unwrap(), "me@icloud.com");
        assert_eq!(sender(&acct, Some("hello@example.com"), None).unwrap(), "hello@example.com");
        assert!(sender(&acct, Some("other@example.com"), None).is_err());
    }
}
