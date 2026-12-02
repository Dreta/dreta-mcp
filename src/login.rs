//! `icloud-mcp login`, `logout` and `status`: signing in to iCloud at the server's terminal.
//! The password is used once to sign in and is never saved.

use crate::paths::Paths;
use crate::prompt;
use anyhow::{anyhow, bail, Result};
use quince_mobile::{Account, DataState, Reopened, SignIn};

fn err(e: quince_mobile::EngineError) -> anyhow::Error {
    anyhow!("{e}")
}

fn open(paths: &Paths) -> Result<std::sync::Arc<Account>> {
    paths.ensure()?;
    Account::new(paths.account().to_string_lossy().to_string()).map_err(err)
}

/// Tells a running server to load the session again.
pub fn signal_reload(paths: &Paths) {
    let _ = crate::paths::write_private(&paths.root.join("reload"), b"");
}

pub fn login(paths: &Paths) -> Result<()> {
    let account = open(paths)?;
    if account.has_session() {
        let who = account.apple_id().unwrap_or_else(|| "an Apple Account".into());
        match account.reopen() {
            Ok(Reopened::Library) => {
                println!("This server is already signed in as {who}.");
                if !prompt::yes_no("Sign in again?", false)? {
                    return Ok(());
                }
            }
            _ => println!("The saved session for {who} has ended. Sign in again."),
        }
    }

    let apple_id = prompt::line("Apple ID: ")?;
    if apple_id.is_empty() {
        bail!("No Apple ID was entered.");
    }
    let password = prompt::secret("Password: ")?;
    println!("Signing in…");
    match account.sign_in(apple_id, password).map_err(err)? {
        SignIn::Complete => {}
        SignIn::NeedsCode => two_factor(&account)?,
    }
    let who = account.apple_id().unwrap_or_default();
    println!("Signed in as {who}.");
    data_protection(&account)?;
    signal_reload(paths);
    println!();
    println!("The session is saved in {}.", paths.account().display());
    println!("A running server picks it up within a minute. Otherwise start it with: icloud-mcp serve");
    Ok(())
}

fn two_factor(account: &Account) -> Result<()> {
    let options = account.code_options().map_err(err)?;
    if options.security_key {
        bail!(
            "This Apple Account signs in with security keys, which icloud-mcp can't use yet. \
             Remove the security keys from the account to sign in here."
        );
    }
    if options.too_many_codes_sent {
        println!("Apple has sent too many codes recently. Wait a while if no code arrives.");
    }
    if options.trusted_devices > 0 {
        println!("Apple sent a verification code to your devices.");
    } else {
        println!("Apple didn't send a code to any device.");
    }
    let phones = &options.phones;
    if !phones.is_empty() {
        println!("To get the code by text message instead, type sms.");
    }
    loop {
        let typed = prompt::line("Verification code: ")?;
        let typed = typed.trim().to_string();
        if typed.eq_ignore_ascii_case("sms") && !phones.is_empty() {
            let phone = if phones.len() == 1 {
                &phones[0]
            } else {
                for (i, p) in phones.iter().enumerate() {
                    println!("  {}: {}", i + 1, p.masked_number);
                }
                let n: usize = prompt::line("Which number? ")?.trim().parse().unwrap_or(0);
                phones
                    .get(n.wrapping_sub(1))
                    .ok_or_else(|| anyhow!("There's no number {n}."))?
            };
            account.send_sms(phone.id).map_err(err)?;
            println!("A code is on its way to {}.", phone.masked_number);
            let code = prompt::line("Code from the text message: ")?;
            return account
                .submit_sms_code(phone.id, code.trim().to_string())
                .map_err(err);
        }
        if typed.len() == 6 && typed.chars().all(|c| c.is_ascii_digit()) {
            return account.submit_code(typed).map_err(err);
        }
        println!("A code is six digits.");
    }
}

/// Advanced Data Protection: the sign-in must be approved on one of the person's devices
/// before Notes, Reminders and Drive open.
fn data_protection(account: &Account) -> Result<()> {
    let now = account.data_access_standing();
    match now.state {
        DataState::Open => return Ok(()),
        DataState::WebAccessOff => {
            println!(
                "Advanced Data Protection is on and Access iCloud Data on the Web is off. \
                 Turn it on in Settings, your name, iCloud, on your iPhone, then run login again."
            );
            return Ok(());
        }
        DataState::Terms => {
            println!("Apple has new iCloud terms waiting. Agree to them at icloud.com.");
            return Ok(());
        }
        DataState::Repair => {
            println!("Apple needs one more step on your Apple Account. Finish it at icloud.com.");
            return Ok(());
        }
        DataState::Needed | DataState::NotSent | DataState::Waiting => {}
    }
    println!("Advanced Data Protection is on. Asking Apple for approval on your devices…");
    let mut now = account.data_access_ask();
    if now.state == DataState::NotSent {
        println!(
            "Apple couldn't show the request on any device{}.",
            now.problem
                .as_deref()
                .map(|p| format!(": {p}"))
                .unwrap_or_default()
        );
        return Ok(());
    }
    println!("Approve the request on your iPhone, iPad or Mac. Waiting up to five minutes…");
    let start = std::time::Instant::now();
    while start.elapsed() < std::time::Duration::from_secs(300) {
        std::thread::sleep(std::time::Duration::from_secs(5));
        now = account.data_access_follow();
        if now.state == DataState::Open {
            println!("Approved.");
            return Ok(());
        }
    }
    println!(
        "No approval yet. The server keeps asking by itself; you can approve later on your device."
    );
    Ok(())
}

pub fn logout(paths: &Paths) -> Result<()> {
    let account = open(paths)?;
    if !account.has_session() {
        println!("This server isn't signed in to iCloud.");
        return Ok(());
    }
    let who = account.apple_id().unwrap_or_else(|| "the Apple Account".into());
    if !prompt::yes_no(&format!("Sign out of {who} on this server?"), false)? {
        return Ok(());
    }
    account.sign_out().map_err(err)?;
    signal_reload(paths);
    println!("Signed out. The local copy of iCloud data stays until you delete the data folder.");
    Ok(())
}

pub fn status(paths: &Paths) -> Result<()> {
    println!("Data folder: {}", paths.root.display());
    let account = open(paths)?;
    if account.has_session() {
        let who = account.apple_id().unwrap_or_else(|| "an Apple Account".into());
        println!("iCloud: a session is saved for {who}.");
    } else {
        println!("iCloud: not signed in. Run icloud-mcp login.");
    }
    let (tokens, _) = crate::tokens::list(paths)?;
    println!("Access tokens: {}", tokens.len());
    let mail = crate::mail::config::load(paths)?;
    println!("Mail accounts: {}", mail.accounts.len());
    Ok(())
}
