//! icloud-mcp: a remote MCP server for iCloud Notes, Reminders, Calendar, Contacts, Drive and
//! Mail, built on Skykeep's engine.

mod drive_index;
mod icloud;
mod iwork;
mod login;
mod mail;
mod paths;
mod prompt;
mod server;
mod tokens;
mod tools;
mod wechat;

use anyhow::Result;
use clap::{Parser, Subcommand};
use std::path::PathBuf;

#[derive(Parser)]
#[command(name = "icloud-mcp", version, about = "A remote MCP server for iCloud and mail")]
struct Cli {
    /// The data folder. Defaults to ICLOUD_MCP_DATA, then the user's data folder.
    #[arg(long, global = true)]
    data_dir: Option<PathBuf>,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Sign in to iCloud with your Apple ID, password and verification code.
    Login,
    /// Sign out of iCloud on this server.
    Logout,
    /// Show what is set up.
    Status,
    /// Run the MCP server.
    Serve(server::ServeArgs),
    /// Manage access tokens for MCP clients.
    #[command(subcommand)]
    Token(TokenCommand),
    /// Manage mail accounts.
    #[command(subcommand)]
    Mail(MailCommand),
}

#[derive(Subcommand)]
enum TokenCommand {
    /// Make a token for one client. It is shown once.
    Create {
        /// A name for the client, such as laptop or claude-duet.
        #[arg(long)]
        name: String,
    },
    /// List tokens and when each was last used.
    List,
    /// Revoke a token by name.
    Revoke { name: String },
}

#[derive(Subcommand)]
enum MailCommand {
    /// Add a mail account and the addresses that deliver into it.
    Add,
    /// List mail accounts and their addresses.
    List,
    /// Remove a mail account and its saved password.
    Remove { login: String },
    /// Check that a mail account can still log in.
    Test { login: String },
    /// Change the addresses of a mail account.
    #[command(subcommand)]
    Address(AddressCommand),
}

#[derive(Subcommand)]
enum AddressCommand {
    /// Add an address that delivers into the mailbox.
    Add {
        address: String,
        /// The account, when there is more than one.
        #[arg(long)]
        account: Option<String>,
    },
    /// Remove an address.
    Remove {
        address: String,
        #[arg(long)]
        account: Option<String>,
    },
    /// Make an address the default sender.
    Default {
        address: String,
        #[arg(long)]
        account: Option<String>,
    },
}

fn main() {
    if let Err(e) = run() {
        eprintln!("icloud-mcp: {e:#}");
        std::process::exit(1);
    }
}

fn run() -> Result<()> {
    let cli = Cli::parse();
    let paths = paths::Paths::resolve(cli.data_dir)?;
    match cli.command {
        Command::Login => login::login(&paths),
        Command::Logout => login::logout(&paths),
        Command::Status => login::status(&paths),
        Command::Serve(args) => server::serve(paths, args),
        Command::Token(t) => {
            paths.ensure()?;
            match t {
                TokenCommand::Create { name } => {
                    let token = tokens::create(&paths, &name)?;
                    println!("Token for {name}. It won't be shown again:");
                    println!();
                    println!("  {token}");
                    println!();
                    println!("Clients send it as the header  Authorization: Bearer <token>");
                    Ok(())
                }
                TokenCommand::List => {
                    let (list, used) = tokens::list(&paths)?;
                    if list.is_empty() {
                        println!("No tokens. Make one with: icloud-mcp token create --name <name>");
                    }
                    for t in list {
                        let last = used
                            .get(&t.name)
                            .map(|&s| when(s))
                            .unwrap_or_else(|| "never".into());
                        println!("{}  made {}, last used {}", t.name, when(t.created_at), last);
                    }
                    Ok(())
                }
                TokenCommand::Revoke { name } => {
                    tokens::revoke(&paths, &name)?;
                    println!("Revoked {name}. A running server stops accepting it at once.");
                    Ok(())
                }
            }
        }
        Command::Mail(m) => {
            let rt = tokio::runtime::Runtime::new()?;
            match m {
                MailCommand::Add => rt.block_on(mail::cli::add(&paths)),
                MailCommand::List => mail::cli::list(&paths),
                MailCommand::Remove { login } => mail::cli::remove(&paths, &login),
                MailCommand::Test { login } => rt.block_on(mail::cli::test(&paths, &login)),
                MailCommand::Address(a) => {
                    use mail::cli::AddressChange as C;
                    let (account, change) = match a {
                        AddressCommand::Add { address, account } => (account, C::Add(address)),
                        AddressCommand::Remove { address, account } => {
                            (account, C::Remove(address))
                        }
                        AddressCommand::Default { address, account } => {
                            (account, C::Default(address))
                        }
                    };
                    mail::cli::address(&paths, account.as_deref(), change)
                }
            }
        }
    }
}

fn when(unix: i64) -> String {
    jiff::Timestamp::from_second(unix)
        .map(|t| t.strftime("%Y-%m-%d %H:%M UTC").to_string())
        .unwrap_or_else(|_| "unknown".into())
}
