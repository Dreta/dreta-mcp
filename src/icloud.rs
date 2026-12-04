//! The iCloud side of the server: Skykeep's engine, kept signed in and synced in the
//! background, and called from tools on blocking threads, since the engine runs its own runtime.

use crate::drive_index::DriveIndex;
use crate::paths::{self, Paths};
use quince_mobile::{Account, DataState, EngineError, SessionState};
use serde::Serialize;
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};
use tokio::sync::Notify;

#[derive(Serialize, Clone, Default)]
pub struct SyncStatus {
    /// alive, away, code, sign_in or signed_out.
    pub session: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub apple_id: Option<String>,
    /// Unix seconds of the last finished pass.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_sync: Option<i64>,
    /// Advanced Data Protection: open, waiting, needed, not_sent, web_access_off, terms, repair.
    pub data_protection: String,
    /// Services Advanced Data Protection holds until approved on a device.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub held_services: Vec<String>,
    /// Problems from the last pass, by service.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub problems: Vec<String>,
    /// How many photos and videos the copy of iCloud Photos holds.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub photos: Option<u32>,
    /// iCloud Photos is still being read for the first time.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub photos_loading: bool,
    /// Apple is still preparing iCloud Photos for access from the web, so nothing can be read.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub photos_preparing: bool,
    /// Apple has more photos to send: the next pass comes soon, not after the usual wait.
    #[serde(skip)]
    pub photos_more: bool,
}

/// How long one pass keeps reading iCloud Photos while Apple has more. A large library comes in
/// over several passes, and the other services wait meanwhile.
const PHOTOS_BUDGET: Duration = Duration::from_secs(90);

pub struct ICloud {
    paths: Paths,
    account: RwLock<Arc<Account>>,
    kick: Notify,
    status: Mutex<SyncStatus>,
    pub contacts: Mutex<Option<(Instant, Arc<quince_mobile::Book>)>>,
    /// Events seen in recent calendar reads, by id, as the base for changes to them.
    pub events: Mutex<std::collections::HashMap<String, quince_mobile::Ev>>,
    /// Every iCloud Drive folder, read in the background for search.
    pub drive_index: DriveIndex,
}

fn session_word(s: SessionState) -> &'static str {
    match s {
        SessionState::Alive => "alive",
        SessionState::Away => "away",
        SessionState::Code => "code",
        SessionState::SignIn => "sign_in",
        SessionState::SignedOut => "signed_out",
    }
}

fn data_word(s: DataState) -> &'static str {
    match s {
        DataState::Open => "open",
        DataState::Waiting => "waiting",
        DataState::Needed => "needed",
        DataState::NotSent => "not_sent",
        DataState::WebAccessOff => "web_access_off",
        DataState::Terms => "terms",
        DataState::Repair => "repair",
    }
}

impl ICloud {
    pub fn open(paths: Paths) -> anyhow::Result<Arc<Self>> {
        let account = Account::new(paths.account().to_string_lossy().to_string())
            .map_err(|e| anyhow::anyhow!("{e}"))?;
        Ok(Arc::new(Self {
            account: RwLock::new(account),
            kick: Notify::new(),
            status: Mutex::new(SyncStatus {
                session: "unknown".into(),
                data_protection: "unknown".into(),
                ..Default::default()
            }),
            contacts: Mutex::new(None),
            events: Mutex::new(std::collections::HashMap::new()),
            drive_index: DriveIndex::open(paths.drive_index()),
            paths,
        }))
    }

    fn current(&self) -> Arc<Account> {
        self.account
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Runs `f` with the engine on a blocking thread.
    pub async fn call<T, F>(&self, f: F) -> Result<T, String>
    where
        T: Send + 'static,
        F: FnOnce(&Account) -> Result<T, EngineError> + Send + 'static,
    {
        let account = self.current();
        let out = tokio::task::spawn_blocking(move || f(&account))
            .await
            .map_err(|e| format!("The request stopped unexpectedly: {e}"))?;
        out.map_err(|e| explain(&e.to_string()))
    }

    /// Asks for a sync pass soon, after a change was made.
    pub fn kick(&self) {
        self.kick.notify_one();
    }

    pub fn status(&self) -> SyncStatus {
        self.status
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Whether tools can reach iCloud now: a short answer for errors.
    pub fn signed_in(&self) -> bool {
        self.current().has_session()
    }

    /// Syncs every `interval`, soon after each change, and soon after a new login. Never returns.
    pub async fn run(self: Arc<Self>, interval: Duration) {
        // A first pass at once, so data is fresh when the first client connects.
        let mut next = Instant::now();
        loop {
            if self.reload_if_asked().await {
                next = Instant::now();
            }
            if Instant::now() >= next {
                self.pass().await;
                // A library still coming in carries on shortly, so a first read of a large one
                // takes minutes rather than hours.
                let soon = Duration::from_secs(15);
                next = Instant::now() + if self.status().photos_more { soon } else { interval };
            }
            let wait = next
                .saturating_duration_since(Instant::now())
                .min(Duration::from_secs(30));
            tokio::select! {
                () = tokio::time::sleep(wait) => {}
                () = self.kick.notified() => {
                    // Several changes in a row go out in one pass.
                    tokio::time::sleep(Duration::from_secs(2)).await;
                    next = Instant::now();
                }
            }
        }
    }

    /// `icloud-mcp login` and `logout` leave a file asking the server to load the session again.
    async fn reload_if_asked(&self) -> bool {
        let flag = self.paths.root.join("reload");
        if !flag.exists() {
            return false;
        }
        let _ = std::fs::remove_file(&flag);
        tracing::info!("loading the iCloud session again");
        // The library is opened by one Account at a time, so wait for calls on the old one.
        let started = Instant::now();
        loop {
            let refs = Arc::strong_count(&self.current());
            // One for the RwLock and one for the clone just taken.
            if refs <= 2 || started.elapsed() > Duration::from_secs(60) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        let dir = self.paths.account().to_string_lossy().to_string();
        let mut slot = self
            .account
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        // The old account goes first, so its hold on the library is let go.
        let placeholder = std::mem::replace(&mut *slot, match Account::new(dir.clone()) {
            Ok(a) => a,
            Err(e) => {
                tracing::error!("couldn't load the session: {e}");
                return false;
            }
        });
        drop(placeholder);
        *self
            .contacts
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
        self.drive_index.reset();
        true
    }

    /// Keeps iCloud Drive's folders read for search. Never returns.
    pub async fn index_drive(self: Arc<Self>) {
        self.drive_index.run(&self).await;
    }

    async fn pass(&self) {
        let account = self.current();
        let result = tokio::task::spawn_blocking(move || {
            let mut st = SyncStatus {
                apple_id: account.apple_id(),
                ..Default::default()
            };
            if !account.has_session() {
                st.session = session_word(SessionState::SignedOut).into();
                st.data_protection = "unknown".into();
                return st;
            }
            let session = account.ensure_session();
            st.session = session_word(session).into();
            let mut access = account.data_access_standing();
            if matches!(access.state, DataState::Waiting) {
                access = account.data_access_follow();
            }
            st.data_protection = data_word(access.state).into();
            st.held_services = access.services;
            if session != SessionState::Alive {
                return st;
            }
            let mut problems = Vec::new();
            match account.notes_sync() {
                Ok(n) => problems.extend(n.refused.into_iter().map(|r| format!("notes: {r}"))),
                Err(e) => problems.push(format!("notes: {e}")),
            }
            match account.reminders_sync() {
                Ok(r) => {
                    problems.extend(r.refused.into_iter().map(|r| format!("reminders: {r}")))
                }
                Err(e) => problems.push(format!("reminders: {e}")),
            }
            // Calendar and Contacts changes are sent when made; one that couldn't be is sent
            // again here.
            if let Err(e) = account.calendar_send(Vec::new()) {
                problems.push(format!("calendar: {e}"));
            }
            if let Err(e) = account.contacts_send(Vec::new(), Vec::new()) {
                problems.push(format!("contacts: {e}"));
            }
            let started = Instant::now();
            loop {
                match account.photos_sync() {
                    Ok(p) => {
                        tracing::info!(
                            photos = p.photos,
                            more = p.more,
                            preparing = p.preparing,
                            paused = p.paused,
                            "photos synced"
                        );
                        problems.extend(p.refused.into_iter().map(|r| format!("photos: {r}")));
                        st.photos = Some(p.photos);
                        st.photos_loading = p.more;
                        st.photos_preparing = p.preparing;
                        st.photos_more = p.more && !p.paused;
                        if p.paused || !p.more || started.elapsed() > PHOTOS_BUDGET {
                            break;
                        }
                    }
                    Err(e) => {
                        problems.push(format!("photos: {e}"));
                        break;
                    }
                }
            }
            st.problems = problems;
            st.last_sync = Some(paths::now());
            st
        })
        .await;
        match result {
            Ok(st) => {
                if !st.problems.is_empty() {
                    tracing::warn!("sync problems: {}", st.problems.join("; "));
                }
                *self
                    .status
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) = st;
            }
            Err(e) => tracing::error!("sync pass stopped: {e}"),
        }
    }
}

/// The engine's words, with what to do on the server when it's about signing in.
pub fn explain(e: &str) -> String {
    if e.contains("Sign in to iCloud first") || e.contains("signed out") {
        return "iCloud isn't signed in on the server. Run icloud-mcp login there.".into();
    }
    e.to_string()
}
