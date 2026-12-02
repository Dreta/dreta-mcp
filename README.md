# icloud-mcp

A remote MCP server for iCloud Notes, Reminders, Calendar, Contacts and iCloud Drive, and for
mail over IMAP and SMTP. It runs on your own Linux server, and every request needs an access
token.

It is built on the engine of [Skykeep](https://github.com/YashwanthKamireddi/Skykeep), which talks
to the same web services icloud.com uses. Apple has no official API for these, so Apple can
change them at any time, and may sometimes ask you to sign in again.

## How it works

- `icloud-mcp login` signs in to iCloud at the server's terminal. The password is used once and
  never saved; the session is kept in the data folder.
- `icloud-mcp mail add` sets up a mail account and every address that delivers into it.
- `icloud-mcp token create` makes an access token for one client.
- `icloud-mcp serve` runs the server. It keeps a copy of your iCloud data synced in the
  background and answers MCP requests at `/mcp`.

Reads come from the local copy. Changes to notes, reminders, events and contacts are saved at
once and sent to iCloud right after; any Apple turns down show in `icloud_list_pending`. Drive
and mail act on the server directly.

## Build on the server

```sh
sudo apt install build-essential pkg-config libdbus-1-dev git
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh
git clone <this repository> icloud-mcp && cd icloud-mcp
cargo build --release
sudo install -m 0755 target/release/icloud-mcp /usr/local/bin/
```

The right Rust version is installed by itself on the first build: `rust-toolchain.toml` pins it.

## Set up

Make a system user and start the service:

```sh
sudo useradd --system --home /var/lib/icloud-mcp --shell /usr/sbin/nologin icloud-mcp
sudo install -m 0644 deploy/icloud-mcp.service /etc/systemd/system/
sudo systemctl daemon-reload
sudo systemctl enable --now icloud-mcp
```

Every command below runs as that user, with the same data folder:

```sh
alias icm='sudo -u icloud-mcp ICLOUD_MCP_DATA=/var/lib/icloud-mcp icloud-mcp'
icm login
icm mail add
icm token create --name laptop
```

`login` and `logout` tell a running server to load the session again within a minute. Tokens
made or revoked count at once.

### Apache

```sh
sudo a2enmod proxy proxy_http ssl headers
sudo cp deploy/apache-icloud-mcp.conf /etc/apache2/sites-available/icloud-mcp.conf
sudo a2ensite icloud-mcp && sudo systemctl reload apache2
```

Edit the host name in the file first. `flushpackets=on` and turning off compression keep streamed
replies from being held back, and the long timeout keeps big downloads from being cut off.

### Connect a client

The server is at `https://mcp.example.com/mcp`, with the header
`Authorization: Bearer <token>`. In Claude Code:

```sh
claude mcp add --transport http icloud https://mcp.example.com/mcp --header "Authorization: Bearer <token>"
```

## Commands

| Command | Does |
|---|---|
| `login` | Signs in to iCloud with Apple ID, password and a verification code. With Advanced Data Protection, waits for approval on a device. |
| `logout` | Signs out of iCloud on the server. |
| `status` | Shows what is set up. |
| `serve` | Runs the server. |
| `token create --name <name>` | Makes a token. It is shown once; only its hash is kept. |
| `token list` | Lists tokens and when each was last used. |
| `token revoke <name>` | Revokes a token. |
| `mail add` | Adds a mail account. iCloud addresses get Apple's servers filled in and need an app-specific password from account.apple.com. |
| `mail list` | Lists mail accounts and their addresses. |
| `mail remove <login>` | Removes an account and its password. |
| `mail test <login>` | Checks that an account still logs in. |
| `mail address add <address>` | Adds an alias or custom domain address that delivers into the same mailbox. |
| `mail address remove <address>` | Removes one. |
| `mail address default <address>` | Makes one the default sender. |

`serve` options, also settable as environment variables:

| Option | Variable | Default |
|---|---|---|
| `--listen` | `ICLOUD_MCP_LISTEN` | `127.0.0.1:8787` |
| `--allowed-host` | `ICLOUD_MCP_ALLOWED_HOSTS` | localhost only |
| `--sync-minutes` | `ICLOUD_MCP_SYNC_MINUTES` | 5 |
| `--timezone` | `ICLOUD_MCP_TIMEZONE` | the server's |
| `--max-file-mb` | `ICLOUD_MCP_MAX_FILE_MB` | 10 |
| `--data-dir` | `ICLOUD_MCP_DATA` | `~/.local/share/icloud-mcp` |

## Tools

63 tools. Ids come from search and list tools.

- **Status:** `icloud_status`, `icloud_sync`, `icloud_list_pending`, `icloud_resolve_pending`
- **Reminders:** `reminders_list_lists`, `reminders_create_list`, `reminders_update_list`,
  `reminders_delete_list`, `reminders_search_reminders`, `reminders_get_reminder`,
  `reminders_create_reminder`, `reminders_update_reminder`, `reminders_complete_reminder`,
  `reminders_delete_reminder`
- **Calendar:** `calendar_list_calendars`, `calendar_search_events`, `calendar_get_event`,
  `calendar_find_available_times`, `calendar_create_event`, `calendar_update_event`,
  `calendar_reschedule_event`, `calendar_cancel_event`
- **Notes:** `notes_list_folders`, `notes_create_folder`, `notes_search_notes`, `notes_read_note`,
  `notes_write_note`, `notes_move_note`, `notes_delete_note`, `notes_restore_note`,
  `notes_get_attachment`
- **Contacts:** `contacts_search`, `contacts_get_all`, `contacts_get`, `contacts_create`,
  `contacts_update`, `contacts_delete`
- **iCloud Drive:** `drive_list_folder`, `drive_get_item`, `drive_search`, `drive_recents`,
  `drive_storage`, `drive_read_file`, `drive_download`, `drive_upload`, `drive_create_folder`,
  `drive_rename`, `drive_move`, `drive_copy`, `drive_trash`
- **Mail:** `mail_list_accounts`, `mail_list_mailboxes`, `mail_search_messages`,
  `mail_get_messages`, `mail_get_thread`, `mail_get_attachment`, `mail_update_read_state`,
  `mail_move_message`, `mail_delete_message`, `mail_compose_message`, `mail_reply_message`,
  `mail_forward_message`, `mail_save_draft`

Notes are read as Markdown and written as plain text: the first line is the title, and the
formatting of text that stays the same is kept. Drive and mail files travel inline as text or
base64, up to `--max-file-mb`. Replies and forwards go out from the address the message was sent
to.

Some deletions are not done here on purpose: notes and Drive items already in Recently Deleted,
and mail already in the trash.

## Security

- A token gives full access to your iCloud data and mail, including sending mail. Use HTTPS, one
  token per client, and revoke any you no longer use.
- Tokens are stored as SHA-256 hashes. Failed requests wait half a second.
- The iCloud session and mail passwords are kept in the data folder, readable only by its owner.
  A headless server has no system keyring, so the folder's permissions are what protect them.
  Keep the data folder off shared disks and out of unencrypted backups.

## Layout

- `src/`: the CLI, the HTTP server and the tools.
- `crates/engine/`: Skykeep's `quince-mobile` crate, copied and adapted. Every change from the
  original is marked `icloud-mcp:`. The rest of Skykeep's engine comes from Git, pinned to one
  commit in `Cargo.toml`.

## License

GPL-3.0, as Skykeep.
