# wechat-agent

A small program for a rooted Android phone. It reads WeChat's own database and sends new
messages to dreta-mcp's `/wechat/ingest`, so the `wechat_` MCP tools can search and read them.

It only reads. It never writes to WeChat's files, never sends WeChat messages, and never sends
images, voice or other media: the server keeps short descriptions such as `[Image]`.

## How it works

- WeChat keeps its messages in `EnMicroMsg.db`, a SQLCipher database. Its key is the first
  7 hex digits of `MD5("1234567890ABCDEF" + uin)`, where `uin` is the signed-in account's
  number from WeChat's own settings file. The agent works this out itself; nothing needs typing.
- Every 30 seconds it checks whether WeChat's database changed. If it did, the agent opens it
  read-only for a moment and sends:
  - new messages since the last one the server accepted,
  - any message from the last two days that changed, such as a recall,
  - contacts and groups, when they change and once a day.
- It sends only the last 90 days, the same window the server keeps.
- Batches stay under 800 KB, so a reverse proxy with nginx's 1 MB default lets them through.
- Every 5 minutes, even with nothing new, it tells the server it's alive. `wechat_status`
  shows that report: its state, when it last synced, and any problem.

WeChat doesn't need to be in the foreground. It only needs to keep running in the background,
connected, so new messages reach its database.

## What you need

On the phone:

- Root through KernelSU, with root granted to **Shell**, so `adb shell su` works.
- WeChat installed and signed in. A work profile, or a second user, is fine.
- USB debugging on.

On the Mac:

- `adb`, for example `brew install --cask android-platform-tools`.
- Rust through rustup, with the Android target. The agent builds with `stable`, as set in
  `rust-toolchain.toml` in this folder, apart from the server's pinned version:

  ```bash
  rustup target add aarch64-linux-android --toolchain stable
  ```

- The Android NDK, and `cargo-ndk` to build with it:

  ```bash
  brew install --cask android-ndk
  cargo install cargo-ndk
  ```

  `install.sh` finds the NDK at `/opt/homebrew/share/android-ndk`. If it's elsewhere, set
  `ANDROID_NDK_HOME` to its folder.

On the server:

- dreta-mcp with WeChat support, reachable over HTTPS, with the reverse proxy passing
  `/wechat/ingest` through as well as `/mcp`. To check, this should print `401`, meaning the
  server answered and wants a token. `404` means the proxy doesn't pass the path through.

  ```bash
  curl -s -o /dev/null -w "%{http_code}\n" -X POST https://your-host/wechat/ingest
  ```

- A token for the phone alone, so it can be revoked without touching other clients:

  ```bash
  icloud-mcp token create --name phone
  ```

  Keep it to yourself until step 3 below. Don't put it in any file in this repository.

## Install

1. **Find which Android user runs WeChat.** The main user is 0; a work profile or second user
   is usually 10 or above.

   ```bash
   adb shell pm list users
   ```

   To check which of them has WeChat:

   ```bash
   adb shell su -c "'ls -d /data/user/*/com.tencent.mm'"
   ```

2. **Build and install.** From the repository's root, with the phone connected:

   ```bash
   ./wechat-agent/install.sh
   ```

   This builds the agent, about a minute the first time and seconds after that, and then on the
   phone:

   - puts the agent in `/data/adb/dreta-wechat/wechat-agent`, readable only by root,
   - puts the boot script in `/data/adb/service.d/dreta-wechat.sh`,
   - starts the boot script at once, so no reboot is needed.

   With several devices connected, pick one first with
   `export ANDROID_SERIAL=<id from adb devices>`.

3. **Enter the server address and token.** `-t` gives the prompt a terminal, which the hidden
   token prompt needs:

   ```bash
   adb shell -t su -c /data/adb/dreta-wechat/wechat-agent setup
   ```

   It asks for:

   - the server address, such as `https://mcp.example.com`. Only `https://` is accepted, so
     the token is never sent in the clear.
   - the token, hidden as you type.
   - the Android user from step 1. It defaults to 11.

   Then it checks that it can read WeChat and that the server accepts the token, and saves
   `config.toml`. If the server refuses the token, nothing is saved.

4. **Start it with the new settings.** The boot script waits for settings, so after the first
   setup the agent starts by itself within 30 seconds. After changing settings later, restart
   it; the boot script starts it again within 30 seconds:

   ```bash
   adb shell su -c "'pkill -f \"wechat-agent run\"'"
   ```

5. **Check it.** Ask Claude for `wechat_status`, or read the log:

   ```bash
   adb shell su -c "'tail -n 20 /data/adb/dreta-wechat/agent.log'"
   ```

   The first sync sends the last 90 days, which takes a few seconds.

## The boot script

`install.sh` installs it, but here is what it is, to set it up by hand or check it.

KernelSU runs every script in `/data/adb/service.d/` as root once Android has started. The
agent's script is `phone/dreta-wechat.sh`, installed as
`/data/adb/service.d/dreta-wechat.sh`, owned by root, mode `755`. It:

1. waits until Android reports the boot completed,
2. starts `wechat-agent run` once `config.toml` exists,
3. starts it again 30 seconds after it stops for any reason.

To install it by hand, push it to the phone and copy it into place as root:

```bash
adb push wechat-agent/phone/dreta-wechat.sh /data/local/tmp/
adb shell su -c "'mkdir -p /data/adb/service.d && cat /data/local/tmp/dreta-wechat.sh > /data/adb/service.d/dreta-wechat.sh && chmod 755 /data/adb/service.d/dreta-wechat.sh && rm /data/local/tmp/dreta-wechat.sh'"
```

After a reboot, a work profile's files stay encrypted until the profile is unlocked, which
usually means unlocking the phone once. Until then the agent reports `waiting` in
`wechat_status` and keeps trying.

## Keeping WeChat receiving in the background

The agent can only send what WeChat has received. For the copy of WeChat it reads:

- In Android's app settings for that WeChat, set battery use to **Unrestricted**.
- Don't pause the work profile: pausing stops every app in it.
- If messages still stop arriving with the screen off, lock WeChat in the recent apps screen.

`wechat_status` shows when the newest message arrived and when the phone last reported, which
tells whether messages are still coming in.

## Files on the phone

Everything lives in `/data/adb/dreta-wechat/`, owned by root with mode `700`. KernelSU's
`/data/adb` is out of every app's reach.

| File | What it is |
|---|---|
| `wechat-agent` | The program. |
| `config.toml` | The server address, the token, the Android user and the check interval. Mode `600`. |
| `state.json` | How far the agent has sent, so a restart carries on where it stopped. |
| `agent.log` | One line per event, kept under 1 MB with one older file, `agent.log.1`. Never message text or the token. |
| `agent.lock` | Stops a second agent from running at the same time. |

`config.toml` holds one more setting that setup doesn't ask for: `interval_seconds`, the time
between checks, 30 by default. Edit it as root and restart the agent to change it.

## Commands

Run as root, for example `adb shell su -c "'/data/adb/dreta-wechat/wechat-agent once'"`.

| Command | What it does |
|---|---|
| `setup` | Asks for the server, token and Android user, checks them, and saves them. |
| `run` | Syncs every 30 seconds until stopped. The boot script runs this. |
| `once` | Syncs one time and prints what happened. Stop the running agent first, since only one runs at a time. |
| `version` | Prints the version. |

For testing, `DRETA_WECHAT_HOME` points the agent at another folder for its settings, state
and log, and plain `http://` is allowed to `127.0.0.1` or `localhost`, such as a server on
the Mac reached through `adb reverse tcp:8787 tcp:8787`.

## Updating

Run `./wechat-agent/install.sh` again. It replaces the program and the boot script and
restarts the agent. Settings and the saved position stay.

## Removing

Stop it and delete its files and boot script:

```bash
adb shell su -c "'pkill -f dreta-wechat.sh; pkill -f \"wechat-agent run\"; rm -rf /data/adb/dreta-wechat /data/adb/service.d/dreta-wechat.sh'"
```

Then revoke its token on the server:

```bash
icloud-mcp token revoke phone
```

## If something goes wrong

Check `wechat_status` or `agent.log` first. The common messages:

| Message | What to do |
|---|---|
| WeChat's folder for Android user N can't be read | The profile is locked or paused, or WeChat runs as another user. Unlock the phone, or run setup again with the right user. |
| WeChat's database didn't open with the key from its settings | This WeChat version uses a different key. The agent needs updating for it. |
| The server refused the token | The token is wrong or was revoked. Make a new one and run setup again. |
| answered 404 | The address is wrong, or the reverse proxy doesn't pass `/wechat/ingest` through. |
| Another wechat-agent is already running | Only one runs at a time. Stop the running one before `once`. |
| adb can't get root on the phone | In KernelSU's app, grant root to Shell. |

## Security

- The token lives only in `config.toml` on the phone, readable by root alone. It is typed at a
  hidden prompt, never passed on a command line, and never written to the log.
- Only `https://` addresses are accepted, with certificates checked against Mozilla's roots
  built into the program. The one exception is plain HTTP to the phone itself, for testing.
- Anything with root on the phone could read the token, and WeChat's messages too. That's why
  the phone gets its own token: if the phone is lost, revoke it.

## Building by hand

`install.sh` does this, but to build without installing:

```bash
cd wechat-agent
cargo ndk -t arm64-v8a -P 29 build --release
```

The program is `target/aarch64-linux-android/release/wechat-agent`. The first build compiles
OpenSSL and SQLCipher for Android, so it takes a minute; later builds take seconds. To run the
tests on the Mac:

```bash
cd wechat-agent && cargo test
```
