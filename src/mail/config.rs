//! Mail accounts: one login per mailbox, with every address that delivers into it.

use crate::paths::{self, Paths};
use anyhow::{anyhow, bail, Result};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct MailAccount {
    /// The address used to log in to IMAP and SMTP. Also the account's name in tools.
    pub login: String,
    /// The name shown beside the address on sent mail.
    #[serde(default)]
    pub display_name: Option<String>,
    pub imap_host: String,
    pub imap_port: u16,
    pub smtp_host: String,
    pub smtp_port: u16,
    /// Addresses that receive into this mailbox and may be used as the sender.
    pub addresses: Vec<String>,
    /// The sender when none is given.
    pub default_address: String,
}

impl MailAccount {
    pub fn is_icloud(&self) -> bool {
        self.imap_host.ends_with(".mail.me.com")
    }

    /// The address `wanted` names, as configured, ignoring case.
    pub fn address(&self, wanted: &str) -> Option<&str> {
        self.addresses
            .iter()
            .find(|a| a.eq_ignore_ascii_case(wanted.trim()))
            .map(String::as_str)
    }
}

#[derive(Serialize, Deserialize, Default, Clone, Debug)]
pub struct MailConfig {
    pub accounts: Vec<MailAccount>,
}

impl MailConfig {
    /// The account `name` picks: its login, or any of its addresses. With no name, the only
    /// account there is.
    pub fn pick(&self, name: Option<&str>) -> Result<&MailAccount> {
        match name.map(str::trim).filter(|n| !n.is_empty()) {
            Some(n) => self
                .accounts
                .iter()
                .find(|a| a.login.eq_ignore_ascii_case(n) || a.address(n).is_some())
                .ok_or_else(|| anyhow!("No mail account is set up for {n}.")),
            None => match self.accounts.as_slice() {
                [] => bail!("No mail account is set up. Run icloud-mcp mail add on the server."),
                [only] => Ok(only),
                _ => bail!(
                    "Several mail accounts are set up, so say which one: {}.",
                    self.accounts
                        .iter()
                        .map(|a| a.login.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
            },
        }
    }
}

type Secrets = HashMap<String, String>;

pub fn load(paths: &Paths) -> Result<MailConfig> {
    paths::read_json(&paths.mail())
}

pub fn save(paths: &Paths, config: &MailConfig) -> Result<()> {
    paths::write_json(&paths.mail(), config)
}

pub fn password(paths: &Paths, login: &str) -> Result<String> {
    let s: Secrets = paths::read_json(&paths.mail_secrets())?;
    s.get(&login.to_lowercase())
        .cloned()
        .ok_or_else(|| anyhow!("No password is saved for {login}. Run icloud-mcp mail add again."))
}

pub fn set_password(paths: &Paths, login: &str, password: &str) -> Result<()> {
    paths::locked(&paths.mail_secrets(), || {
        let mut s: Secrets = paths::read_json(&paths.mail_secrets())?;
        s.insert(login.to_lowercase(), password.to_string());
        paths::write_json(&paths.mail_secrets(), &s)
    })
}

pub fn remove_password(paths: &Paths, login: &str) -> Result<()> {
    paths::locked(&paths.mail_secrets(), || {
        let mut s: Secrets = paths::read_json(&paths.mail_secrets())?;
        s.remove(&login.to_lowercase());
        paths::write_json(&paths.mail_secrets(), &s)
    })
}

/// Whether `domain` is one of Apple's own mail domains.
pub fn icloud_domain(address: &str) -> bool {
    let domain = address.rsplit('@').next().unwrap_or("").to_lowercase();
    matches!(domain.as_str(), "icloud.com" | "me.com" | "mac.com")
}

pub fn valid_address(a: &str) -> bool {
    let a = a.trim();
    let Some((local, domain)) = a.split_once('@') else {
        return false;
    };
    !local.is_empty()
        && domain.contains('.')
        && !domain.starts_with('.')
        && !domain.ends_with('.')
        && !a.chars().any(|c| c.is_whitespace() || c == '<' || c == '>' || c == ',')
}

#[cfg(test)]
mod tests {
    use super::*;

    fn acct(login: &str, addrs: &[&str]) -> MailAccount {
        MailAccount {
            login: login.into(),
            display_name: None,
            imap_host: "imap.mail.me.com".into(),
            imap_port: 993,
            smtp_host: "smtp.mail.me.com".into(),
            smtp_port: 587,
            addresses: addrs.iter().map(|s| s.to_string()).collect(),
            default_address: addrs[0].into(),
        }
    }

    #[test]
    fn an_account_is_picked_by_login_or_any_address() {
        let c = MailConfig {
            accounts: vec![
                acct("me@icloud.com", &["me@icloud.com", "hi@example.com"]),
                acct("work@example.org", &["work@example.org"]),
            ],
        };
        assert_eq!(c.pick(Some("HI@example.com")).unwrap().login, "me@icloud.com");
        assert_eq!(c.pick(Some("work@example.org")).unwrap().login, "work@example.org");
        assert!(c.pick(None).is_err(), "two accounts need a name");
        assert!(c.pick(Some("nobody@x.com")).is_err());
        let one = MailConfig { accounts: vec![c.accounts[0].clone()] };
        assert_eq!(one.pick(None).unwrap().login, "me@icloud.com");
    }

    #[test]
    fn addresses_are_checked() {
        assert!(valid_address("a@b.co"));
        assert!(!valid_address("a@b"));
        assert!(!valid_address("a b@c.com"));
        assert!(!valid_address("@c.com"));
        assert!(icloud_domain("x@ME.com"));
        assert!(!icloud_domain("x@example.com"));
    }
}
