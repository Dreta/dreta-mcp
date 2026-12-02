//! Sending mail over SMTP, and building messages for Sent and Drafts.

use super::config::MailAccount;
use anyhow::{anyhow, bail, Context, Result};
use lettre::message::header::ContentType;
use lettre::message::{Attachment, Mailbox, MultiPart, SinglePart};
use lettre::transport::smtp::authentication::Credentials;
use lettre::{AsyncSmtpTransport, AsyncTransport, Message, Tokio1Executor};

fn transport(account: &MailAccount, password: &str) -> Result<AsyncSmtpTransport<Tokio1Executor>> {
    let host = account.smtp_host.as_str();
    let builder = if account.smtp_port == 465 {
        AsyncSmtpTransport::<Tokio1Executor>::relay(host)?
    } else {
        AsyncSmtpTransport::<Tokio1Executor>::starttls_relay(host)?
    };
    Ok(builder
        .port(account.smtp_port)
        .credentials(Credentials::new(account.login.clone(), password.to_string()))
        .timeout(Some(std::time::Duration::from_secs(60)))
        .build())
}

pub async fn check_login(account: &MailAccount, password: &str) -> Result<()> {
    let ok = transport(account, password)?
        .test_connection()
        .await
        .with_context(|| format!("{} refused the login", account.smtp_host))?;
    if !ok {
        bail!("{} didn't accept the connection", account.smtp_host);
    }
    Ok(())
}

pub struct Outgoing {
    pub from: String,
    pub to: Vec<String>,
    pub cc: Vec<String>,
    pub bcc: Vec<String>,
    pub subject: String,
    pub body: String,
    pub in_reply_to: Option<String>,
    pub references: Vec<String>,
    /// Name, content type, bytes.
    pub attachments: Vec<(String, String, Vec<u8>)>,
}

fn mailbox(display: Option<&str>, address: &str) -> Result<Mailbox> {
    let addr = address
        .trim()
        .parse()
        .map_err(|_| anyhow!("{address} isn't a valid email address."))?;
    Ok(Mailbox::new(display.map(str::to_string), addr))
}

fn recipient(text: &str) -> Result<Mailbox> {
    text.trim()
        .parse()
        .map_err(|_| anyhow!("{text} isn't a valid email address."))
}

fn angle(id: &str) -> String {
    let id = id.trim();
    if id.starts_with('<') {
        id.to_string()
    } else {
        format!("<{id}>")
    }
}

/// Builds the message. `from` must already be one of the account's addresses.
pub fn build(account: &MailAccount, m: &Outgoing) -> Result<Message> {
    if m.to.is_empty() && m.cc.is_empty() && m.bcc.is_empty() {
        bail!("Add at least one recipient.");
    }
    let mut b = Message::builder()
        .from(mailbox(account.display_name.as_deref(), &m.from)?)
        .subject(m.subject.clone())
        .date_now()
        .user_agent("icloud-mcp".into());
    for t in &m.to {
        b = b.to(recipient(t)?);
    }
    for t in &m.cc {
        b = b.cc(recipient(t)?);
    }
    for t in &m.bcc {
        b = b.bcc(recipient(t)?);
    }
    if let Some(id) = &m.in_reply_to {
        b = b.in_reply_to(angle(id));
    }
    if !m.references.is_empty() {
        b = b.references(m.references.iter().map(|r| angle(r)).collect::<Vec<_>>().join(" "));
    }
    let text = SinglePart::plain(m.body.clone());
    let msg = if m.attachments.is_empty() {
        b.singlepart(text)?
    } else {
        let mut mixed = MultiPart::mixed().singlepart(text);
        for (name, ctype, bytes) in &m.attachments {
            let ct = ContentType::parse(ctype)
                .unwrap_or_else(|_| ContentType::parse("application/octet-stream").expect("valid"));
            mixed = mixed.singlepart(Attachment::new(name.clone()).body(bytes.clone(), ct));
        }
        b.multipart(mixed)?
    };
    Ok(msg)
}

pub async fn send(account: &MailAccount, password: &str, msg: &Message) -> Result<()> {
    transport(account, password)?
        .send(msg.clone())
        .await
        .with_context(|| format!("{} didn't accept the message", account.smtp_host))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_reply_carries_its_thread_headers() {
        let account = MailAccount {
            login: "me@icloud.com".into(),
            display_name: Some("Me".into()),
            imap_host: "imap.mail.me.com".into(),
            imap_port: 993,
            smtp_host: "smtp.mail.me.com".into(),
            smtp_port: 587,
            addresses: vec!["me@icloud.com".into()],
            default_address: "me@icloud.com".into(),
        };
        let m = Outgoing {
            from: "me@icloud.com".into(),
            to: vec!["Ana <ana@example.org>".into()],
            cc: vec![],
            bcc: vec![],
            subject: "Re: Hi".into(),
            body: "Thanks!".into(),
            in_reply_to: Some("1@x".into()),
            references: vec!["0@x".into(), "1@x".into()],
            attachments: vec![("a.txt".into(), "text/plain".into(), b"hello".to_vec())],
        };
        let raw = String::from_utf8(build(&account, &m).unwrap().formatted()).unwrap();
        assert!(raw.contains("In-Reply-To: <1@x>"), "{raw}");
        assert!(raw.contains("References: <0@x> <1@x>"), "{raw}");
        assert!(raw.contains("From: Me <me@icloud.com>"), "{raw}");
        assert!(raw.contains("a.txt"), "{raw}");
        let none = Outgoing { to: vec![], ..m };
        assert!(build(&account, &none).is_err());
    }
}
