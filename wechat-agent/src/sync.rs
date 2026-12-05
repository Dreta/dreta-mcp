//! The sync loop. Each round: skip if WeChat's files haven't changed; otherwise send contacts
//! and groups if they changed, then new messages after the saved position, then any message
//! from the last two days that changed since it was sent, such as a recall.

use crate::config::Config;
use crate::log::Log;
use crate::reader::{self, Fingerprint, Message, WeChat};
use crate::state::State;
use crate::upload::{chunks, Batch, Report, SendError, Uploader, MAX_BATCH_BYTES};
use anyhow::{bail, Result};
use serde::Serialize;
use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::path::PathBuf;
use std::time::{Duration, Instant};

const DAY_MS: i64 = 86_400_000;
/// Messages older than this aren't sent; the server keeps the same window.
const WINDOW_MS: i64 = 90 * DAY_MS;
/// How far back to look for messages that changed after they were sent.
const RECHECK_MS: i64 = 2 * DAY_MS;
/// How often to tell the server the agent is alive when nothing else is sent.
const HEARTBEAT: Duration = Duration::from_secs(5 * 60);
/// Contacts and groups are sent in full at least this often, even unchanged.
const PEOPLE_EVERY_MS: i64 = DAY_MS;
/// Rows read from WeChat per query.
const PAGE: i64 = 2000;

pub fn run_forever() -> Result<()> {
    crate::require_root()?;
    let home = crate::ensure_home()?;
    let cfg = Config::load(&home)?;
    let _lock = lock(&home)?;
    let log = Log::new(&home, false);
    log.info(&format!(
        "wechat-agent {} started for Android user {}, checking every {}s",
        crate::VERSION,
        cfg.user,
        cfg.interval_seconds
    ));
    let interval = Duration::from_secs(cfg.interval_seconds.max(5));
    let mut s = Syncer::new(cfg, home, log)?;
    loop {
        s.round(false);
        std::thread::sleep(interval);
    }
}

pub fn run_once() -> Result<()> {
    crate::require_root()?;
    let home = crate::ensure_home()?;
    let cfg = Config::load(&home)?;
    let _lock = lock(&home)?;
    let log = Log::new(&home, true);
    let mut s = Syncer::new(cfg, home, log)?;
    s.round(true);
    match s.status.detail.clone() {
        Some(e) if s.status.state != "ok" => bail!("{e}"),
        _ => Ok(()),
    }
}

/// One agent at a time: two would race on the saved position.
fn lock(home: &std::path::Path) -> Result<std::fs::File> {
    use std::os::unix::fs::OpenOptionsExt;
    let f = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(home.join("agent.lock"))?;
    match f.try_lock() {
        Ok(()) => Ok(f),
        Err(std::fs::TryLockError::WouldBlock) => bail!(
            "Another wechat-agent is already running. Stop it first: su -c 'pkill -f \"wechat-agent run\"'"
        ),
        Err(std::fs::TryLockError::Error(e)) => Err(e.into()),
    }
}

/// What the agent reports about itself; the server's wechat_status shows it.
#[derive(Serialize, Clone)]
struct Status {
    version: &'static str,
    user: u32,
    /// ok, waiting while WeChat's files can't be read, or error.
    state: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    detail: Option<String>,
    started_at: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    last_sync_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    newest_message_at: Option<String>,
    messages_sent_since_start: u64,
}

#[derive(Default)]
struct Summary {
    new: usize,
    changed: usize,
    contacts: Option<(usize, usize)>,
    stored: usize,
}

struct Syncer {
    cfg: Config,
    home: PathBuf,
    log: Log,
    up: Uploader,
    state: State,
    wechat: Option<WeChat>,
    key: Option<String>,
    me: Option<String>,
    last_fp: Option<Fingerprint>,
    /// Local id → (time, hash) of messages from the last two days, as last sent.
    recent: HashMap<i64, (i64, u64)>,
    status: Status,
    last_reported: Option<Instant>,
    /// The last round failed because WeChat's files couldn't be read, not because of an error.
    waiting: bool,
}

impl Syncer {
    fn new(cfg: Config, home: PathBuf, log: Log) -> Result<Self> {
        let up = Uploader::new(&cfg)?;
        let state = State::load(&home);
        let status = Status {
            version: crate::VERSION,
            user: cfg.user,
            state: "ok",
            detail: None,
            started_at: crate::log::timestamp(crate::now_ms()),
            last_sync_at: None,
            newest_message_at: None,
            messages_sent_since_start: 0,
        };
        Ok(Self {
            cfg,
            home,
            log,
            up,
            state,
            wechat: None,
            key: None,
            me: None,
            last_fp: None,
            recent: HashMap::new(),
            status,
            last_reported: None,
            waiting: false,
        })
    }

    /// One round. Never fails: problems become the reported status and a log line.
    fn round(&mut self, force: bool) {
        let before = (self.status.state, self.status.detail.clone());
        // Batches carry the status as it was before the round, so a round that sent anything
        // reports the updated status after it.
        let mut sent = false;
        match self.sync(force) {
            Ok(Some(sum)) => {
                self.status.state = "ok";
                self.status.detail = None;
                self.log.info(&describe(&sum));
                sent = true;
            }
            Ok(None) => {
                self.status.state = "ok";
                self.status.detail = None;
                if force {
                    self.log.info("Nothing new to send.");
                }
            }
            Err(e) => {
                self.status.state = if self.waiting { "waiting" } else { "error" };
                self.status.detail = Some(format!("{e:#}"));
                // Look for WeChat afresh next round: it may have moved or been signed out.
                self.wechat = None;
                self.key = None;
                self.last_fp = None;
            }
        }
        let after = (self.status.state, self.status.detail.clone());
        if after != before {
            match &after.1 {
                Some(d) => self.log.warn(d),
                None if before.0 != "ok" => self.log.info("Working again."),
                None => {}
            }
        }
        let due = self.last_reported.is_none_or(|t| t.elapsed() >= HEARTBEAT);
        if after != before || due || force || sent {
            // Reports the status. Failing here was already logged as the round's error, or will
            // be next round.
            if self.send(&Batch::default()).is_ok() {
                self.last_reported = Some(Instant::now());
            }
        }
    }

    fn sync(&mut self, force: bool) -> Result<Option<Summary>> {
        self.waiting = false;
        if self.wechat.is_none() {
            match WeChat::locate(self.cfg.user) {
                Ok(w) => self.wechat = Some(w),
                Err(e) => {
                    self.waiting = true;
                    return Err(e);
                }
            }
        }
        let wechat = self.wechat.as_ref().expect("located above");
        let fp = wechat.fingerprint();
        let now = crate::now_ms();
        let people_due = now - self.state.people_sent_at >= PEOPLE_EVERY_MS;
        if !force && Some(fp) == self.last_fp && !people_due {
            return Ok(None);
        }
        if self.key.is_none() {
            self.key = Some(wechat.key()?);
        }
        let conn = wechat.open(self.key.as_deref().expect("set above"))?;
        if self.me.is_none() {
            reader::check_tables(&conn)?;
            self.me = reader::me(&conn)?;
        }
        let db = wechat.db.display().to_string();
        if self.state.db != db {
            if !self.state.db.is_empty() {
                self.log.info("WeChat's database changed, such as after signing in to another account. Starting over.");
            }
            self.state = State { db, ..State::default() };
        }
        let max_id = reader::max_local_id(&conn)?;
        if self.state.cursor > max_id {
            self.log.warn("WeChat's database has fewer messages than were sent. Starting over.");
            self.state.cursor = 0;
            self.recent.clear();
        }

        let mut sum = Summary::default();
        let mut sent_any = false;

        let contacts = reader::contacts(&conn)?;
        let groups = reader::groups(&conn)?;
        let (ch, gh) = (hash_of(&contacts), hash_of(&groups));
        if ch != self.state.contacts_hash || gh != self.state.groups_hash || people_due {
            for part in chunks(&contacts, MAX_BATCH_BYTES) {
                self.send(&Batch { contacts: part, ..Batch::default() })?;
            }
            for part in chunks(&groups, MAX_BATCH_BYTES) {
                self.send(&Batch { groups: part, ..Batch::default() })?;
            }
            self.state.contacts_hash = ch;
            self.state.groups_hash = gh;
            self.state.people_sent_at = now;
            self.state.save(&self.home)?;
            sum.contacts = Some((contacts.len(), groups.len()));
            sent_any = true;
        }

        let window_start = now - WINDOW_MS;
        loop {
            let rows = reader::messages_after(&conn, self.state.cursor, window_start, PAGE)?;
            let Some(last) = rows.last().map(|m| m.local_id) else { break };
            // A message still sending has no server id yet. It's sent once it gets one, by the
            // recheck below.
            let ready: Vec<Message> = rows.iter().filter(|m| m.svr_id != 0).cloned().collect();
            // Saves the position after every batch, so a slow connection that fails partway
            // still keeps what got through.
            for part in chunks(&ready, MAX_BATCH_BYTES) {
                let r = self.send(&Batch { messages: part, ..Batch::default() })?;
                sum.stored += r.stored;
                sum.new += part.len();
                self.status.messages_sent_since_start += part.len() as u64;
                sent_any = true;
                let upto = part.last().expect("chunks are never empty").local_id;
                self.advance(&rows, upto)?;
            }
            self.advance(&rows, last)?;
        }
        // Everything after the position is older than the window, so skip past it for good.
        if max_id > self.state.cursor {
            self.state.cursor = max_id;
            self.state.save(&self.home)?;
        }

        let recheck_from = now - RECHECK_MS;
        let mut changed = Vec::new();
        for m in reader::recent(&conn, self.state.cursor, recheck_from)? {
            let h = hash_message(&m);
            if self.recent.get(&m.local_id).map(|(_, old)| *old) != Some(h) {
                if m.svr_id != 0 {
                    changed.push(m);
                } else {
                    self.recent.insert(m.local_id, (m.time, h));
                }
            }
        }
        self.recent.retain(|_, (t, _)| *t >= recheck_from);
        // A changed message counts as sent only once its batch got through, so a failed batch is
        // tried again next round.
        for part in chunks(&changed, MAX_BATCH_BYTES) {
            let r = self.send(&Batch { messages: part, ..Batch::default() })?;
            sum.stored += r.stored;
            sum.changed += part.len();
            sent_any = true;
            for m in part {
                self.recent.insert(m.local_id, (m.time, hash_message(m)));
            }
        }

        self.status.last_sync_at = Some(crate::log::timestamp(now));
        self.status.newest_message_at = reader::newest_time(&conn)?.map(crate::log::timestamp);
        drop(conn);
        self.last_fp = Some(fp);
        Ok((sent_any || force).then_some(sum))
    }

    /// Moves the saved position up to `upto`, a local id within `rows`, remembering those rows
    /// for the recheck of recent messages.
    fn advance(&mut self, rows: &[Message], upto: i64) -> Result<()> {
        if upto <= self.state.cursor {
            return Ok(());
        }
        for m in rows.iter().filter(|m| m.local_id > self.state.cursor && m.local_id <= upto) {
            self.recent.insert(m.local_id, (m.time, hash_message(m)));
        }
        self.state.cursor = upto;
        self.state.save(&self.home)
    }

    /// Sends one batch, with who the account is and the agent's status.
    fn send(&self, batch: &Batch) -> Result<Report> {
        let status = serde_json::to_value(&self.status)?;
        let full = Batch { me: self.me.as_deref(), status: Some(&status), ..*batch };
        self.up.send(&full).map_err(|e| match e {
            SendError::Refused(m) => anyhow::anyhow!("{m}"),
            SendError::Failed(e) => e,
        })
    }
}

fn describe(s: &Summary) -> String {
    let mut parts = Vec::new();
    if s.new > 0 {
        parts.push(format!("{} new messages", s.new));
    }
    if s.changed > 0 {
        parts.push(format!("{} recent messages again, to catch recalls and edits", s.changed));
    }
    if let Some((c, g)) = s.contacts {
        parts.push(format!("{c} contacts and {g} groups"));
    }
    if parts.is_empty() {
        "Nothing new to send.".into()
    } else {
        format!("Sent {}. The server stored {}.", parts.join(", "), s.stored)
    }
}

fn hash_of<T: Hash>(items: &[T]) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    items.hash(&mut h);
    h.finish()
}

fn hash_message(m: &Message) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    (m.svr_id, m.kind, m.is_send, &m.content).hash(&mut h);
    h.finish()
}
