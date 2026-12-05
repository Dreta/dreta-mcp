//! `wechat-agent setup`: asks for the server and token, checks WeChat and the server, and saves
//! `config.toml`. The token is typed at a hidden prompt, never passed as an argument.

use crate::config::{self, Config};
use crate::reader::{self, WeChat};
use crate::upload::{Batch, SendError, Uploader};
use anyhow::{bail, Context, Result};
use std::io::Write;

pub fn run() -> Result<()> {
    crate::require_root()?;
    let home = crate::ensure_home()?;
    let old = Config::load(&home).ok();
    println!(
        "wechat-agent setup\nSettings are saved to {}, readable only by root.\n",
        config::path(&home).display()
    );

    let url = loop {
        let u = ask("Server address, such as https://mcp.example.com", old.as_ref().map(|c| c.url.as_str()))?;
        match config::check_url(&u) {
            Ok(()) => break u,
            Err(e) => println!("{e}"),
        }
    };
    let token = loop {
        let prompt = if old.is_some() {
            "Access token, hidden as you type. Press Enter to keep the current one: "
        } else {
            "Access token, hidden as you type: "
        };
        let t = rpassword::prompt_password(prompt).context("Couldn't read the token. Run setup from adb shell -t, which gives it a terminal.")?;
        let t = t.trim().to_string();
        if !t.is_empty() {
            break t;
        }
        if let Some(o) = &old {
            break o.token.clone();
        }
        println!("The token can't be empty.");
    };
    let default_user = old.as_ref().map_or(11, |c| c.user).to_string();
    let user: u32 = loop {
        match ask("Android user that runs WeChat", Some(&default_user))?.parse() {
            Ok(u) => break u,
            Err(_) => println!("That isn't a user number. A work profile is usually 10 or above."),
        }
    };
    let mut cfg = Config::new(url, token, user);
    if let Some(o) = &old {
        cfg.interval_seconds = o.interval_seconds;
    }

    print!("\nChecking WeChat for Android user {user}... ");
    std::io::stdout().flush().ok();
    match check_wechat(user) {
        Ok(n) => println!("found it, with {n} messages."),
        Err(e) => println!(
            "can't read it yet.\n  {e:#}\n  The settings are saved anyway, and the agent keeps trying."
        ),
    }

    print!("Checking the server at {}... ", cfg.endpoint());
    std::io::stdout().flush().ok();
    let status = serde_json::json!({ "version": crate::VERSION, "user": user, "state": "setup" });
    match Uploader::new(&cfg)?.send(&Batch { status: Some(&status), ..Batch::default() }) {
        Ok(_) => println!("it accepted the token."),
        Err(SendError::Refused(m)) => bail!("{m} Nothing was saved."),
        Err(SendError::Failed(e)) => println!(
            "couldn't reach it.\n  {e:#}\n  The settings are saved anyway. Check the address if this keeps happening."
        ),
    }

    cfg.save(&home)?;
    println!(
        "\nSaved. A running agent reads its settings only when it starts. To restart it now:\n  \
         su -c 'pkill -f \"wechat-agent run\"'\n\
         The boot script starts it again within 30 seconds."
    );
    Ok(())
}

fn check_wechat(user: u32) -> Result<i64> {
    let w = WeChat::locate(user)?;
    let conn = w.open(&w.key()?)?;
    reader::check_tables(&conn)?;
    reader::count_messages(&conn)
}

/// Asks for one line. Enter alone takes the default, shown in brackets.
fn ask(prompt: &str, default: Option<&str>) -> Result<String> {
    loop {
        match default {
            Some(d) => print!("{prompt} [{d}]: "),
            None => print!("{prompt}: "),
        }
        std::io::stdout().flush().ok();
        let mut line = String::new();
        if std::io::stdin().read_line(&mut line)? == 0 {
            bail!("Setup needs answers typed in. Run it from adb shell -t.");
        }
        let line = line.trim();
        if !line.is_empty() {
            return Ok(line.to_string());
        }
        if let Some(d) = default {
            return Ok(d.to_string());
        }
    }
}
