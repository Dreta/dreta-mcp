//! `icloud-mcp mail …`: setting up mail accounts at the server's terminal.

use super::config::{self, icloud_domain, valid_address, MailAccount};
use crate::paths::Paths;
use crate::prompt;
use anyhow::{bail, Result};

pub async fn add(paths: &Paths) -> Result<()> {
    paths.ensure()?;
    let mut cfg = config::load(paths)?;
    let login = prompt::line("Login address: ")?.trim().to_lowercase();
    if !valid_address(&login) {
        bail!("{login} isn't an email address.");
    }
    if cfg.accounts.iter().any(|a| a.login == login) {
        bail!("{login} is already set up. Remove it first with: icloud-mcp mail remove {login}");
    }

    let (imap_host, imap_port, smtp_host, smtp_port) = if icloud_domain(&login) {
        println!("Using iCloud Mail's servers.");
        ("imap.mail.me.com".to_string(), 993, "smtp.mail.me.com".to_string(), 587)
    } else {
        let imap_host = prompt::line("IMAP server: ")?.trim().to_string();
        let imap_port = prompt::with_default("IMAP port, using TLS", "993")?.parse()?;
        let smtp_host = prompt::line("SMTP server: ")?.trim().to_string();
        let smtp_port = prompt::with_default("SMTP port, 587 for STARTTLS or 465 for TLS", "587")?
            .parse()?;
        (imap_host, imap_port, smtp_host, smtp_port)
    };
    if icloud_domain(&login) {
        println!(
            "iCloud Mail needs an app-specific password. Make one at account.apple.com, \
             under Sign-In and Security."
        );
    }
    let password = prompt::secret("Password: ")?;
    let display_name = prompt::line("Name shown on sent mail, or Return for none: ")?;
    let display_name = Some(display_name.trim().to_string()).filter(|s| !s.is_empty());

    let mut account = MailAccount {
        login: login.clone(),
        display_name,
        imap_host,
        imap_port,
        smtp_host,
        smtp_port,
        addresses: vec![login.clone()],
        default_address: login.clone(),
    };

    print!("Checking IMAP… ");
    let imap_user = super::imap::check_login(&account, &password).await?;
    println!("OK");
    if imap_user != account.login {
        println!("IMAP accepted the login {imap_user}.");
    }
    print!("Checking SMTP… ");
    super::send::check_login(&account, &password).await?;
    println!("OK");

    println!();
    println!("Add every other address that delivers into this mailbox, such as aliases and");
    println!("custom domain addresses. Press Return on an empty line to finish.");
    loop {
        let a = prompt::line("  Address: ")?.trim().to_lowercase();
        if a.is_empty() {
            break;
        }
        if !valid_address(&a) {
            println!("  That isn't an email address.");
            continue;
        }
        if account.address(&a).is_none() {
            account.addresses.push(a);
        }
    }
    if account.addresses.len() > 1 {
        let d = prompt::with_default("Default sending address", &account.login)?.to_lowercase();
        match account.address(&d) {
            Some(found) => account.default_address = found.to_string(),
            None => println!("{d} isn't one of the addresses, so {} stays the default.", account.login),
        }
    }

    config::set_password(paths, &login, &password)?;
    cfg.accounts.push(account);
    config::save(paths, &cfg)?;
    println!("Saved {login}.");
    Ok(())
}

pub fn list(paths: &Paths) -> Result<()> {
    let cfg = config::load(paths)?;
    if cfg.accounts.is_empty() {
        println!("No mail accounts. Add one with: icloud-mcp mail add");
    }
    for a in &cfg.accounts {
        println!("{}", a.login);
        println!("  IMAP {}:{}, SMTP {}:{}", a.imap_host, a.imap_port, a.smtp_host, a.smtp_port);
        for addr in &a.addresses {
            let mark = if *addr == a.default_address { ", default" } else { "" };
            println!("  {addr}{mark}");
        }
    }
    Ok(())
}

pub fn remove(paths: &Paths, login: &str) -> Result<()> {
    let mut cfg = config::load(paths)?;
    let before = cfg.accounts.len();
    cfg.accounts.retain(|a| !a.login.eq_ignore_ascii_case(login));
    if cfg.accounts.len() == before {
        bail!("No mail account logs in as {login}.");
    }
    config::save(paths, &cfg)?;
    config::remove_password(paths, login)?;
    println!("Removed {login} and its saved password.");
    Ok(())
}

pub async fn test(paths: &Paths, login: &str) -> Result<()> {
    let cfg = config::load(paths)?;
    let account = cfg.pick(Some(login))?.clone();
    let password = config::password(paths, &account.login)?;
    print!("Checking IMAP… ");
    super::imap::check_login(&account, &password).await?;
    println!("OK");
    print!("Checking SMTP… ");
    super::send::check_login(&account, &password).await?;
    println!("OK");
    Ok(())
}

pub enum AddressChange {
    Add(String),
    Remove(String),
    Default(String),
}

pub fn address(paths: &Paths, account: Option<&str>, change: AddressChange) -> Result<()> {
    let mut cfg = config::load(paths)?;
    let login = cfg.pick(account)?.login.clone();
    let a = cfg
        .accounts
        .iter_mut()
        .find(|a| a.login == login)
        .expect("picked above");
    match change {
        AddressChange::Add(addr) => {
            let addr = addr.trim().to_lowercase();
            if !valid_address(&addr) {
                bail!("{addr} isn't an email address.");
            }
            if a.address(&addr).is_some() {
                bail!("{addr} is already on {login}.");
            }
            a.addresses.push(addr.clone());
            println!("Added {addr} to {login}.");
        }
        AddressChange::Remove(addr) => {
            let Some(found) = a.address(&addr).map(str::to_string) else {
                bail!("{addr} isn't on {login}.");
            };
            if found == a.login {
                bail!("The login address can't be removed. Remove the whole account instead.");
            }
            a.addresses.retain(|x| *x != found);
            if a.default_address == found {
                a.default_address = a.login.clone();
                println!("The default sending address is now {}.", a.login);
            }
            println!("Removed {found} from {login}.");
        }
        AddressChange::Default(addr) => {
            let Some(found) = a.address(&addr).map(str::to_string) else {
                bail!("{addr} isn't on {login}. Add it first.");
            };
            a.default_address = found.clone();
            println!("{found} is now the default sending address.");
        }
    }
    config::save(paths, &cfg)
}
