//! icloud-mcp: calls the MCP server needs that the phone never did. Everything here is built
//! from the engine's own pieces, the same ones the phone and desktop use, so nothing reaches
//! Apple by a path Skykeep doesn't already take.

use crate::drive::{ditem, DItem, Session};
use quince_core::drive::DriveItem;
use crate::notes::{gone, stored_runs};
use crate::{failed, runtime, Account, EngineError};
use quince_vfs::Remote;

/// A file opened recently, as icloud.com's Recents lists it.
pub struct Recent {
    pub item: DItem,
    pub opened_at: Option<i64>,
}

/// An item in iCloud Drive's Recently Deleted.
pub struct Trashed {
    pub item: DItem,
}

impl Account {
    /// `read` run over the library as synced, holding it while it reads: Photos' queries,
    /// which the phone's facade only offers as grids. Nothing is asked of Apple.
    pub fn library_read<T>(
        &self,
        read: impl FnOnce(&quince_core::Library) -> quince_core::Result<T>,
    ) -> Result<T, EngineError> {
        let (lock, _) = self.library()?;
        runtime().block_on(async {
            let l = lock.lock().await;
            read(&l).map_err(failed)
        })
    }

    /// A note as Markdown: title, headings, lists, checklists, quotes, bold, italic, links.
    pub fn note_markdown(&self, guid: &str) -> Result<String, EngineError> {
        let (lock, _) = self.library()?;
        runtime().block_on(async {
            let l = lock.lock().await;
            let get = || -> quince_core::Result<String> {
                l.note(guid)?.ok_or_else(gone)?;
                let text = l.note_body(guid)?.unwrap_or_default();
                let runs = stored_runs(&l, guid)?.unwrap_or_default();
                Ok(quince_icloud::markdown::note_to_markdown(&text, &runs))
            };
            get().map_err(failed)
        })
    }

    /// Every iCloud Drive folder the library knows, from the top down, read from the library
    /// alone: nothing is asked of Apple. Folders shared with this account are left out, since
    /// Skykeep can't list them yet.
    pub fn drive_known_folders(&self) -> Result<Vec<String>, EngineError> {
        let (lock, _) = self.library()?;
        runtime().block_on(async {
            let l = lock.lock().await;
            let mut found = Vec::new();
            let mut seen = std::collections::HashSet::new();
            let mut queue =
                std::collections::VecDeque::from([quince_core::drive::ROOT.to_string()]);
            while let Some(id) = queue.pop_front() {
                if !seen.insert(id.clone()) {
                    continue;
                }
                for child in l.drive_children(&id).map_err(failed)? {
                    if child.is_container() && !child.shared_with_me() {
                        queue.push_back(child.drivewsid);
                    }
                }
                found.push(id);
            }
            Ok(found)
        })
    }

    /// An item the library has never seen, such as one found through Recents, looked up at
    /// Apple by its id. Its folder is then listed, so the library knows it and everything
    /// beside it from then on.
    pub(crate) fn known_from_apple(&self, id: &str) -> Result<DriveItem, EngineError> {
        let remote = self.drive()?;
        let found = self.renewing(|| runtime().block_on(item_at_apple(&remote.0, id)))?;
        let item = found.ok_or_else(|| failed("That item isn't in iCloud Drive any more."))?;
        if let Some(parent) = item.parent_id.clone() {
            if self.renewing(|| runtime().block_on(remote.list(&parent))).is_ok() {
                let (lock, _) = self.library()?;
                let stored = runtime()
                    .block_on(async { lock.lock().await.drive_item(id) })
                    .map_err(failed)?;
                if let Some(stored) = stored {
                    return Ok(stored);
                }
            }
        }
        Ok(item)
    }

    /// One item by id: from the library, or from Apple when the library hasn't seen it.
    pub fn drive_lookup(&self, id: &str) -> Result<DItem, EngineError> {
        Ok(ditem(&self.known(id)?))
    }

    /// A copy of `id` put in the folder `destination`.
    pub fn drive_copy(&self, id: &str, destination: &str) -> Result<DItem, EngineError> {
        let remote = self.drive()?;
        let item = self.known(id)?;
        let made = self.renewing(|| {
            runtime().block_on(quince_icloud::drive::copy_to(
                &remote.0.http,
                &remote.0.docws,
                &remote.0.drivews,
                remote.0.params.clone(),
                &item,
                destination,
            ))
        })?;
        let _ = runtime().block_on(remote.list(destination));
        Ok(ditem(&made))
    }

    /// The files opened most recently, newest first.
    pub fn drive_recents(&self) -> Result<Vec<Recent>, EngineError> {
        let remote = self.drive()?;
        let items = self.renewing(|| {
            runtime().block_on(quince_icloud::drive::recents(
                &remote.0.http,
                &remote.0.docws,
                remote.0.params.clone(),
            ))
        })?;
        Ok(items
            .iter()
            .map(|r| Recent {
                item: ditem(&r.item),
                opened_at: r.opened_at,
            })
            .collect())
    }

    /// What iCloud Drive's Recently Deleted holds.
    pub fn drive_trash(&self) -> Result<Vec<Trashed>, EngineError> {
        let remote = self.drive()?;
        let items = self.renewing(|| {
            runtime().block_on(quince_icloud::drive::trash(
                &remote.0.http,
                &remote.0.drivews,
                remote.0.params.clone(),
            ))
        })?;
        Ok(items.iter().map(|i| Trashed { item: ditem(i) }).collect())
    }

    /// A file's bytes, read whole. Refused above `limit` bytes.
    pub fn drive_read_bytes(&self, id: &str, limit: u64) -> Result<(DItem, Vec<u8>), EngineError> {
        let (item, staged) = self.drive_stage(id, limit)?;
        let bytes = std::fs::read(&staged).map_err(failed);
        let _ = std::fs::remove_file(&staged);
        Ok((item, bytes?))
    }

    /// A file downloaded whole into a new file of its own, to be read there and then removed by
    /// the caller. Refused above `limit` bytes. A Pages, Keynote or Numbers document is listed
    /// at the size of its parts, which Apple serves zipped together, often much smaller: for
    /// those, the listed size only turns away what is far too large, and the size that arrives
    /// decides.
    pub fn drive_stage(&self, id: &str, limit: u64) -> Result<(DItem, std::path::PathBuf), EngineError> {
        let item = self.known(id)?;
        if item.kind == "FOLDER" || item.kind == "APP_LIBRARY" {
            return Err(failed("That is a folder, not a file."));
        }
        let shown = ditem(&item);
        let too_big = |size: u64| {
            failed(format!(
                "The file is {size} bytes, more than the {limit} bytes that can be read at once."
            ))
        };
        let listed = item.size.and_then(|s| u64::try_from(s).ok()).unwrap_or(0);
        let package = is_package_document(&shown.name);
        if listed > if package { limit.saturating_mul(4) } else { limit } {
            return Err(too_big(listed));
        }
        let staged = staging_dir(self)?.join(format!("read-{}", unique()));
        let path = staged.to_string_lossy().to_string();
        self.drive_download(id.to_string(), path)?;
        let size = std::fs::metadata(&staged).map_err(failed)?.len();
        if size > limit {
            let _ = std::fs::remove_file(&staged);
            return Err(too_big(size));
        }
        Ok((shown, staged))
    }

    /// A new file named `name` in `folder`, holding `bytes`. One of that name there already is
    /// kept, and this goes beside it as a copy with a new name.
    pub fn drive_create_file(
        &self,
        folder: &str,
        name: &str,
        bytes: &[u8],
    ) -> Result<DItem, EngineError> {
        quince_icloud::drive::typed_name(name).map_err(failed)?;
        let dir = staging_dir(self)?.join(format!("new-{}", unique()));
        std::fs::create_dir_all(&dir).map_err(failed)?;
        let staged = dir.join(name);
        std::fs::write(&staged, bytes).map_err(failed)?;
        let sent = self.drive_write_back(folder.to_string(), staged.to_string_lossy().to_string());
        let _ = std::fs::remove_dir_all(&dir);
        sent
    }

    /// The file `id`'s contents replaced with `bytes`. Refused when it changed at Apple since
    /// the version `etag` names, so another device's newer edit is never written over.
    pub fn drive_replace_file(
        &self,
        id: &str,
        bytes: &[u8],
        etag: Option<&str>,
    ) -> Result<DItem, EngineError> {
        let remote = self.drive()?;
        let known = self.known(id)?;
        let parent = known
            .parent_id
            .clone()
            .ok_or_else(|| failed("That file has no folder."))?;
        // Read the folder again, so the version replaced is Apple's current one.
        let now = self.renewing(|| runtime().block_on(remote.list(&parent)))?;
        let item = now
            .into_iter()
            .find(|i| i.drivewsid == id)
            .ok_or_else(|| failed("That file isn't in iCloud Drive any more."))?;
        if let Some(want) = etag {
            if item.etag.as_deref() != Some(want) {
                return Err(failed(
                    "The file changed in iCloud since it was read. Read it again before replacing it.",
                ));
            }
        }
        let staged = staging_dir(self)?.join(format!("replace-{}", unique()));
        std::fs::write(&staged, bytes).map_err(failed)?;
        let sent = runtime().block_on(async { remote.replace(&item, &staged).await });
        let _ = std::fs::remove_file(&staged);
        match sent.map_err(failed)? {
            Some(now) => {
                let _ = runtime().block_on(remote.list(&parent));
                Ok(ditem(&now))
            }
            None => Err(failed(
                "The file changed in iCloud while it was being replaced. Nothing was written.",
            )),
        }
    }
}

/// One item as Apple holds it now, read with `retrieveItemDetails`, as icloud.com reads one.
/// `None` when Apple has no such item.
async fn item_at_apple(s: &Session, id: &str) -> Result<Option<DriveItem>, String> {
    let url = format!("{}/retrieveItemDetails", s.drivews.trim_end_matches('/'));
    let body = serde_json::json!({ "items": [{ "drivewsid": id, "includeHierarchy": false }] });
    let response = s
        .http
        .post(url)
        .query(&s.params)
        .json(&body)
        .send()
        .await
        .map_err(|e| e.to_string())?;
    let status = response.status();
    let text = response.text().await.map_err(|e| e.to_string())?;
    if matches!(status.as_u16(), 421 | 450) {
        // Worded as Skykeep words it, so `renewing` signs in again and asks once more.
        return Err(quince_icloud::Error::ReauthRequired.to_string());
    }
    if !status.is_success() {
        return Err(format!(
            "Drive returned {status}: {}",
            text.chars().take(160).collect::<String>()
        ));
    }
    let reply: serde_json::Value =
        serde_json::from_str(&text).map_err(|e| format!("Drive returned invalid JSON: {e}"))?;
    let item = reply
        .get("items")
        .and_then(serde_json::Value::as_array)
        .and_then(|items| {
            items
                .iter()
                .find(|i| i.get("drivewsid").and_then(serde_json::Value::as_str) == Some(id))
        })
        .filter(|i| {
            i.get("status")
                .and_then(serde_json::Value::as_str)
                .is_none_or(|s| s == "OK")
        });
    // Skykeep's folder parser reads an item the same way, given it inside a folder's answer.
    Ok(item.and_then(|i| {
        quince_icloud::drive::parse_folder(&serde_json::json!([{ "items": [i] }]))
            .into_iter()
            .next()
    }))
}

/// Where file bytes wait on their way to or from Apple: inside the account's own folder.
fn staging_dir(account: &Account) -> Result<std::path::PathBuf, EngineError> {
    let dir = account.dir.join("staging");
    std::fs::create_dir_all(&dir).map_err(failed)?;
    Ok(dir)
}

/// Whether a file of this name is a document Apple keeps as a package of parts.
fn is_package_document(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    [".pages", ".key", ".numbers"].iter().any(|e| lower.ends_with(e))
}

fn unique() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    let t = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    format!("{t}-{}", N.fetch_add(1, Ordering::Relaxed))
}
