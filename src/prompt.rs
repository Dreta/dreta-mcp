//! Questions asked at the terminal.

use anyhow::{bail, Result};
use std::io::{BufRead, Write};

pub fn line(question: &str) -> Result<String> {
    print!("{question}");
    std::io::stdout().flush()?;
    let mut s = String::new();
    if std::io::stdin().lock().read_line(&mut s)? == 0 {
        bail!("No answer was typed.");
    }
    Ok(s.trim_end_matches(['\n', '\r']).to_string())
}

pub fn secret(question: &str) -> Result<String> {
    let s = rpassword::prompt_password(question)?;
    if s.is_empty() {
        bail!("Nothing was typed.");
    }
    Ok(s)
}

pub fn yes_no(question: &str, default: bool) -> Result<bool> {
    let hint = if default { "Y/n" } else { "y/N" };
    let a = line(&format!("{question} [{hint}] "))?;
    Ok(match a.trim().to_lowercase().as_str() {
        "" => default,
        "y" | "yes" => true,
        _ => false,
    })
}

/// A question with a default shown, answered by pressing Return.
pub fn with_default(question: &str, default: &str) -> Result<String> {
    let a = line(&format!("{question} [{default}]: "))?;
    Ok(if a.trim().is_empty() {
        default.to_string()
    } else {
        a.trim().to_string()
    })
}
