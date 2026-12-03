//! A search index for iCloud Drive. Apple's Drive service has no search and lists one folder
//! per request, so the server reads every folder in the background, a few at a time, into
//! Skykeep's library, which is what search looks in. When each folder was last read is kept on
//! disk, so a restart picks up where the last run stopped instead of starting over.

use crate::icloud::ICloud;
use crate::paths;
use futures::StreamExt;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::Duration;
use tokio::sync::Notify;

/// A folder is read again once its last read is this old.
const REFRESH_SECS: i64 = 3600;
/// How often the index looks for folders to read.
const TICK: Duration = Duration::from_secs(300);
/// Folders read at once.
const PARALLEL: usize = 6;
/// Failures in a row that end a run, so a signed-out or busy account isn't asked over and over.
const GIVE_UP_AFTER: usize = 10;
/// Progress is saved after this many folders.
const SAVE_EVERY: usize = 50;

#[derive(Serialize, Deserialize, Default)]
struct Saved {
    /// The account the index belongs to. Another account starts it over.
    apple_id: Option<String>,
    /// Unix seconds each folder was last read from Apple, by folder id.
    read: HashMap<String, i64>,
    /// When a run last finished with every known folder read.
    complete_at: Option<i64>,
}

#[derive(Default, Clone)]
struct Progress {
    /// Folders known from what has been read so far.
    known: usize,
    /// Known folders never read.
    unread: usize,
    /// Whether a run is going on now.
    running: bool,
    /// Why the last run stopped early.
    problem: Option<String>,
}

/// How far the index is, for search results.
#[derive(Serialize)]
pub struct IndexStatus {
    /// A run has read every folder it could, so search covers all of iCloud Drive.
    pub complete: bool,
    /// Whether folders are being read right now.
    pub indexing: bool,
    pub folders_known: usize,
    pub folders_unread: usize,
    /// When every folder was last read, as Unix seconds.
    #[serde(skip)]
    pub complete_at: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub problem: Option<String>,
}

pub struct DriveIndex {
    file: PathBuf,
    saved: Mutex<Saved>,
    progress: Mutex<Progress>,
    /// Raised by a reset, so a run that began before it records nothing after it.
    generation: AtomicU64,
    wake: Notify,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

impl DriveIndex {
    pub fn open(file: PathBuf) -> Self {
        let saved: Saved = std::fs::read(&file)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        Self {
            file,
            saved: Mutex::new(saved),
            progress: Mutex::new(Progress::default()),
            generation: AtomicU64::new(0),
            wake: Notify::new(),
        }
    }

    pub fn status(&self) -> IndexStatus {
        let p = lock(&self.progress).clone();
        let complete_at = lock(&self.saved).complete_at;
        IndexStatus {
            complete: complete_at.is_some(),
            indexing: p.running,
            folders_known: p.known,
            folders_unread: p.unread,
            complete_at,
            problem: p.problem,
        }
    }

    /// Records that a tool just read `folder` from Apple.
    pub fn mark_read(&self, folder: &str) {
        lock(&self.saved).read.insert(folder.to_string(), paths::now());
    }

    /// Asks for a run soon, without waiting for the next tick.
    pub fn wake(&self) {
        self.wake.notify_one();
    }

    /// Forgets everything, after a new login: the library may be another account's.
    pub fn reset(&self) {
        self.generation.fetch_add(1, Ordering::SeqCst);
        *lock(&self.saved) = Saved::default();
        *lock(&self.progress) = Progress::default();
        let _ = std::fs::remove_file(&self.file);
        self.wake();
    }

    fn save(&self) {
        let bytes = match serde_json::to_vec(&*lock(&self.saved)) {
            Ok(b) => b,
            Err(_) => return,
        };
        if let Err(e) = paths::write_private(&self.file, &bytes) {
            tracing::warn!("couldn't save the Drive index: {e}");
        }
    }

    /// Runs forever: a run at start, then every few minutes or when woken.
    pub async fn run(&self, icloud: &ICloud) {
        loop {
            if icloud.signed_in() {
                self.run_once(icloud).await;
            }
            tokio::select! {
                () = tokio::time::sleep(TICK) => {}
                () = self.wake.notified() => {}
            }
        }
    }

    /// Reads every folder not read within the refresh time, then the folders those reads
    /// turned up, until none is left.
    async fn run_once(&self, icloud: &ICloud) {
        let generation = self.generation.load(Ordering::SeqCst);
        let same = || self.generation.load(Ordering::SeqCst) == generation;

        let apple_id = icloud.call(|a| Ok(a.apple_id())).await.ok().flatten();
        {
            let mut saved = lock(&self.saved);
            if saved.apple_id != apple_id {
                *saved = Saved {
                    apple_id,
                    ..Saved::default()
                };
            }
        }
        lock(&self.progress).running = true;

        // Folders that failed in this run, so it doesn't ask for them again and again.
        let mut failed: HashSet<String> = HashSet::new();
        let mut in_a_row = 0;
        let mut since_save = 0;
        // Why the run stopped before reading every folder it could.
        let mut stopped: Option<String> = None;

        'run: loop {
            let known = match icloud.call(|a| a.drive_known_folders()).await {
                Ok(k) => k,
                Err(e) => {
                    stopped = Some(e);
                    break;
                }
            };
            let due = {
                let saved = lock(&self.saved);
                let cutoff = paths::now() - REFRESH_SECS;
                let unread = known.iter().filter(|f| !saved.read.contains_key(*f)).count();
                *lock(&self.progress) = Progress {
                    known: known.len(),
                    unread,
                    running: true,
                    problem: None,
                };
                let mut due: Vec<(i64, String)> = known
                    .into_iter()
                    .filter(|f| !failed.contains(f))
                    .filter_map(|f| {
                        let at = saved.read.get(&f).copied().unwrap_or(0);
                        (at < cutoff).then_some((at, f))
                    })
                    .collect();
                // Never read first, then the longest ago.
                due.sort();
                due
            };
            if due.is_empty() {
                break;
            }
            tracing::debug!(folders = due.len(), "reading iCloud Drive folders for search");

            let mut reads = futures::stream::iter(due.into_iter().map(|(_, folder)| {
                let f = folder.clone();
                async move { (folder, icloud.call(move |a| a.drive_children(f, true)).await) }
            }))
            .buffer_unordered(PARALLEL);

            while let Some((folder, result)) = reads.next().await {
                if !same() {
                    return;
                }
                match result {
                    Ok(_) => {
                        in_a_row = 0;
                        let mut saved = lock(&self.saved);
                        saved.read.insert(folder, paths::now());
                        let mut p = lock(&self.progress);
                        p.unread = p.unread.saturating_sub(1);
                    }
                    Err(e) => {
                        tracing::debug!(%folder, error = %e, "couldn't read a Drive folder");
                        failed.insert(folder);
                        in_a_row += 1;
                        if in_a_row >= GIVE_UP_AFTER {
                            stopped = Some(e);
                            break 'run;
                        }
                    }
                }
                since_save += 1;
                if since_save >= SAVE_EVERY {
                    since_save = 0;
                    self.save();
                }
            }
        }

        if !same() {
            return;
        }
        if let Some(e) = &stopped {
            tracing::warn!("iCloud Drive indexing stopped early: {e}");
        } else {
            // Folders that couldn't be read, such as ones Apple holds back, are left out; they
            // are tried again in the next run.
            lock(&self.saved).complete_at = Some(paths::now());
        }
        {
            let mut p = lock(&self.progress);
            p.running = false;
            p.problem = stopped;
        }
        // Folders gone from Drive are dropped, so the file doesn't keep growing.
        if let Ok(known) = icloud.call(|a| a.drive_known_folders()).await {
            let known: HashSet<String> = known.into_iter().collect();
            lock(&self.saved).read.retain(|f, _| known.contains(f));
        }
        self.save();
    }
}
