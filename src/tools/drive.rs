//! iCloud Drive: folders by id or path, file contents passed inline as text or base64.

use super::{json, time, Out, Tools};
use base64::Engine;
use quince_mobile::DItem;
use rmcp::handler::server::wrapper::Parameters;
use rmcp::{tool, tool_router};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

#[derive(Serialize)]
struct Item {
    id: String,
    name: String,
    kind: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    parent_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    size: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    modified: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    items: Option<i64>,
    /// The version, for drive_upload's if_version.
    #[serde(skip_serializing_if = "Option::is_none")]
    version: Option<String>,
}

#[derive(Deserialize, JsonSchema, Default)]
pub struct Where {
    /// The item's id.
    pub id: Option<String>,
    /// Or its path from the top of iCloud Drive, such as Documents/Taxes/2026.pdf.
    pub path: Option<String>,
}

#[derive(Deserialize, JsonSchema, Default)]
pub struct ListArgs {
    /// The folder's id. Leave out, with path, for the top of iCloud Drive.
    pub id: Option<String>,
    /// Or the folder's path, such as Documents/Taxes.
    pub path: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
pub struct SearchArgs {
    /// Words the name must contain.
    pub query: String,
    /// At most this many results. Defaults to 50.
    pub limit: Option<usize>,
}

#[derive(Deserialize, JsonSchema, Default)]
pub struct ReadDocumentArgs {
    /// The document's id.
    pub id: Option<String>,
    /// Or its path from the top of iCloud Drive, such as Documents/Report.pages.
    pub path: Option<String>,
    /// Keynote: the slides to read, as one number such as 3 or a range such as 2-5. Leave out
    /// for every slide.
    pub slides: Option<String>,
    /// Numbers: one sheet to read, by its name or its number counted from 1.
    pub sheet: Option<String>,
    /// Numbers: one table to read, by its name.
    pub table: Option<String>,
    /// Numbers: the first row of each table to show, counted from 1. Defaults to 1.
    pub start_row: Option<usize>,
    /// Numbers: at most this many rows of each table. Defaults to 100, or 500 with a sheet or
    /// table chosen.
    pub max_rows: Option<usize>,
    /// Which part to read, counted from 1, when the result says the document comes in several.
    pub part: Option<usize>,
}

#[derive(Deserialize, JsonSchema)]
pub struct UploadArgs {
    /// The folder to put a new file in, by id or path. Leave out for the top of iCloud Drive.
    pub folder_id: Option<String>,
    pub folder_path: Option<String>,
    /// The file's name, such as notes.txt. Ignored when replacing.
    pub name: Option<String>,
    /// To replace an existing file's contents instead, its id.
    pub replace_id: Option<String>,
    /// When replacing: the version from when the file was read. The replace is refused if it
    /// changed since, so nobody's newer edit is lost.
    pub if_version: Option<String>,
    /// The contents as text.
    pub text: Option<String>,
    /// Or the contents as base64, for anything that isn't text.
    pub base64: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
pub struct CreateFolderArgs {
    /// The folder to make it in, by id or path. Leave out for the top of iCloud Drive.
    pub parent_id: Option<String>,
    pub parent_path: Option<String>,
    pub name: String,
}

#[derive(Deserialize, JsonSchema)]
pub struct RenameArgs {
    pub id: String,
    pub name: String,
}

#[derive(Deserialize, JsonSchema)]
pub struct MoveArgs {
    pub id: String,
    /// The destination folder, by id or path.
    pub folder_id: Option<String>,
    pub folder_path: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
pub struct IdArgs {
    pub id: String,
}

impl Tools {
    fn item_out(&self, d: &DItem) -> Item {
        Item {
            id: d.id.clone(),
            name: d.name.clone(),
            kind: if d.folder { "folder" } else { "file" },
            parent_id: d.parent_id.clone(),
            size: d.size,
            modified: d.modified_at.map(|t| time::iso(t, &self.state.tz)),
            items: d.children,
            version: d.etag.clone(),
        }
    }

    async fn root(&self) -> Result<String, String> {
        self.state.icloud.call(|a| Ok(a.drive_root())).await
    }

    /// An id from an id or a path. Neither means the top.
    async fn resolve(&self, id: Option<String>, path: Option<String>) -> Result<String, String> {
        if let Some(id) = id.filter(|s| !s.is_empty()) {
            return Ok(id);
        }
        let mut current = self.root().await?;
        let Some(path) = path else {
            return Ok(current);
        };
        let mut walked = String::new();
        for part in path.split('/').filter(|p| !p.is_empty() && *p != ".") {
            let folder = current.clone();
            let children = self.state.icloud.call(move |a| a.drive_children(folder, false)).await?;
            let found = match children.iter().find(|c| c.name == part) {
                Some(c) => Some(c.id.clone()),
                None => {
                    // Not in what was seen before: read the folder again.
                    let folder = current.clone();
                    let fresh = self.state.icloud.call(move |a| a.drive_children(folder, true)).await?;
                    fresh
                        .iter()
                        .find(|c| c.name == part || c.name.eq_ignore_ascii_case(part))
                        .map(|c| c.id.clone())
                }
            };
            walked.push('/');
            walked.push_str(part);
            current = found.ok_or_else(|| format!("Nothing is at {walked} in iCloud Drive."))?;
        }
        Ok(current)
    }

    /// An item by id: as last seen, or looked up at Apple when it hasn't been seen yet.
    async fn item(&self, id: &str) -> Result<DItem, String> {
        let g = id.to_string();
        self.state.icloud.call(move |a| a.drive_lookup(&g)).await
    }

    fn bytes_of(&self, text: Option<String>, b64: Option<String>) -> Result<Vec<u8>, String> {
        let bytes = match (text, b64) {
            (Some(t), None) => t.into_bytes(),
            (None, Some(b)) => base64::engine::general_purpose::STANDARD
                .decode(b.trim())
                .map_err(|_| "The base64 contents couldn't be decoded.".to_string())?,
            (Some(_), Some(_)) => return Err("Give the contents as text or as base64, not both.".into()),
            (None, None) => return Err("Give the contents as text or as base64.".into()),
        };
        if bytes.len() as u64 > self.state.max_file_bytes {
            return Err(format!(
                "The contents are larger than the {} MB that can be passed at once.",
                self.state.max_file_bytes / 1024 / 1024
            ));
        }
        Ok(bytes)
    }
}

#[tool_router(router = drive_router, vis = "pub(super)")]
impl Tools {
    #[tool(
        description = "Lists a folder in iCloud Drive, by id or path. Without either, lists the top. Read fresh from iCloud.",
        annotations(read_only_hint = true)
    )]
    async fn drive_list_folder(&self, Parameters(a): Parameters<ListArgs>) -> Out {
        let folder = self.resolve(a.id, a.path).await?;
        let f = folder.clone();
        let mut items = self.state.icloud.call(move |acc| acc.drive_children(f, true)).await?;
        self.state.icloud.drive_index.mark_read(&folder);
        items.sort_by(|a, b| b.folder.cmp(&a.folder).then(a.name.to_lowercase().cmp(&b.name.to_lowercase())));
        json(&serde_json::json!({
            "folder_id": folder,
            "items": items.iter().map(|d| self.item_out(d)).collect::<Vec<_>>(),
        }))
    }

    #[tool(
        description = "Gets one file or folder's details by id or path, including its version.",
        annotations(read_only_hint = true)
    )]
    async fn drive_get_item(&self, Parameters(a): Parameters<Where>) -> Out {
        let id = self.resolve(a.id, a.path).await?;
        if id == self.root().await? {
            return json(&serde_json::json!({ "id": id, "name": "iCloud Drive", "kind": "folder" }));
        }
        let d = self.item(&id).await?;
        json(&self.item_out(&d))
    }

    #[tool(
        description = "Finds files and folders whose name contains the words given, newest first. \
        Searches an index of iCloud Drive that the server keeps up to date in the background, \
        so it answers at once. Each folder is read again about once an hour, so a file added \
        on another device in the last hour may not be found yet; drive_recents lists those. \
        The index field says whether the index covers every folder yet.",
        annotations(read_only_hint = true)
    )]
    async fn drive_search(&self, Parameters(a): Parameters<SearchArgs>) -> Out {
        let q = a.query.clone();
        let found = self.state.icloud.call(move |acc| acc.drive_search(q)).await?;
        let index = self.state.icloud.drive_index.status();
        let note = if index.complete {
            None
        } else {
            self.state.icloud.drive_index.wake();
            Some(if index.folders_known == 0 {
                "iCloud Drive is being indexed for the first time, so files may be missing from \
                 these results. Search again in a few minutes."
                    .to_string()
            } else {
                format!(
                    "iCloud Drive is still being indexed: {} of {} folders found so far are read. \
                     Files in the rest won't be found yet. Search again in a few minutes.",
                    index.folders_known - index.folders_unread,
                    index.folders_known
                )
            })
        };
        json(&serde_json::json!({
            "items": found
                .iter()
                .take(a.limit.unwrap_or(50).min(200))
                .map(|d| self.item_out(d))
                .collect::<Vec<_>>(),
            "index": {
                "complete": index.complete,
                "indexing": index.indexing,
                "folders": index.folders_known,
                "folders_unread": index.folders_unread,
                "complete_at": index.complete_at.map(|t| time::iso(t, &self.state.tz)),
                "problem": index.problem,
                "note": note,
            },
        }))
    }

    #[tool(description = "Lists the files opened most recently, newest first.", annotations(read_only_hint = true))]
    async fn drive_recents(&self) -> Out {
        let recents = self.state.icloud.call(|a| a.drive_recents()).await?;
        let tz = self.state.tz.clone();
        json(
            &recents
                .iter()
                .map(|r| {
                    let mut v = serde_json::to_value(self.item_out(&r.item)).unwrap_or_default();
                    if let (Some(o), Some(t)) = (v.as_object_mut(), r.opened_at) {
                        o.insert("opened".into(), time::iso(t, &tz).into());
                    }
                    v
                })
                .collect::<Vec<_>>(),
        )
    }

    #[tool(description = "Shows how much iCloud storage is used and how much there is.", annotations(read_only_hint = true))]
    async fn drive_storage(&self) -> Out {
        let s = self.state.icloud.call(|a| a.drive_space()).await?;
        let (used, total) = (s.first().copied().unwrap_or(0), s.get(1).copied().unwrap_or(0));
        let gb = |b: u64| (b as f64 / 1e9 * 10.0).round() / 10.0;
        json(&serde_json::json!({
            "used_bytes": used,
            "total_bytes": total,
            "used_gb": gb(used),
            "total_gb": gb(total),
            "free_gb": gb(total.saturating_sub(used)),
        }))
    }

    #[tool(
        description = "Reads a text file's contents. For Pages, Keynote and Numbers documents, use \
        drive_read_document. For other files that aren't text, use drive_download.",
        annotations(read_only_hint = true)
    )]
    async fn drive_read_file(&self, Parameters(a): Parameters<Where>) -> Out {
        let id = self.resolve(a.id, a.path).await?;
        let limit = self.state.max_file_bytes;
        let (item, bytes) = self.state.icloud.call(move |acc| acc.drive_read_bytes(&id, limit)).await?;
        let text = String::from_utf8(bytes)
            .map_err(|_| match crate::iwork::Kind::of_name(&item.name) {
                Some(_) => format!("{} is a document. Use drive_read_document to read it.", item.name),
                None => format!("{} isn't a text file. Use drive_download for its bytes.", item.name),
            })?;
        json(&serde_json::json!({ "item": self.item_out(&item), "text": text }))
    }

    #[tool(description = "Downloads a file's contents as base64.", annotations(read_only_hint = true))]
    async fn drive_download(&self, Parameters(a): Parameters<Where>) -> Out {
        let id = self.resolve(a.id, a.path).await?;
        let limit = self.state.max_file_bytes;
        let (item, bytes) = self.state.icloud.call(move |acc| acc.drive_read_bytes(&id, limit)).await?;
        json(&serde_json::json!({
            "item": self.item_out(&item),
            "base64": base64::engine::general_purpose::STANDARD.encode(&bytes),
        }))
    }

    #[tool(
        description = "Reads a Pages, Keynote or Numbers document as Markdown. Pages gives the \
        document's text with its headings, lists, tables and footnotes. Keynote gives each slide's \
        title, text and presenter notes; choose slides to read only some. Numbers gives each sheet's \
        tables as Markdown tables, and lists every sheet and table with its size; choose a sheet, a \
        table, start_row and max_rows to read more of a large one. Images and charts are only \
        named where they are. A long document comes in parts: the result says how many, and part \
        reads the next.",
        annotations(read_only_hint = true)
    )]
    async fn drive_read_document(&self, Parameters(a): Parameters<ReadDocumentArgs>) -> Out {
        let options = crate::iwork::Options {
            slides: a.slides.as_deref().map(slide_range).transpose()?,
            sheet: a.sheet.filter(|s| !s.trim().is_empty()),
            table: a.table.filter(|s| !s.trim().is_empty()),
            start_row: a.start_row,
            max_rows: a.max_rows,
        };
        let id = self.resolve(a.id, a.path).await?;
        let (item, staged) = self
            .state
            .icloud
            .call(move |acc| acc.drive_stage(&id, DOCUMENT_LIMIT))
            .await?;
        let staged = Staged(staged);
        let name = item.name.clone();
        let doc = tokio::task::spawn_blocking(move || {
            let file = std::fs::File::open(&staged.0)
                .map_err(|e| format!("The downloaded document couldn't be opened: {e}"))?;
            crate::iwork::read(std::io::BufReader::new(file), &name, &options)
        })
        .await
        .map_err(|e| format!("The request stopped unexpectedly: {e}"))??;

        let parts = split_parts(&doc.markdown, PART_CHARS);
        let count = parts.len().max(1);
        let part = a.part.unwrap_or(1).max(1);
        if part > count {
            return Err(format!("The document comes in {count} parts, so there is no part {part}."));
        }
        let mut notes = doc.notes;
        if count > 1 {
            notes.push(if part < count {
                format!("This is part {part} of {count}. Read part {} next.", part + 1)
            } else {
                format!("This is the last of {count} parts.")
            });
        }
        let mut out = serde_json::json!({
            "item": self.item_out(&item),
            "kind": doc.kind.word(),
            "markdown": parts.get(part - 1).copied().unwrap_or(""),
            "part": part,
            "parts": count,
        });
        if let Some(n) = doc.slide_count {
            out["slide_count"] = n.into();
        }
        if !doc.sheets.is_empty() {
            out["sheets"] = serde_json::to_value(&doc.sheets).map_err(|e| e.to_string())?;
        }
        if !notes.is_empty() {
            out["notes"] = notes.into();
        }
        json(&out)
    }

    #[tool(
        description = "Uploads a file as text or base64: a new file in a folder, or new contents for an \
        existing file with replace_id. A new file whose name is taken gets a new name instead of \
        replacing the other.",
        annotations(destructive_hint = true)
    )]
    async fn drive_upload(&self, Parameters(a): Parameters<UploadArgs>) -> Out {
        let bytes = self.bytes_of(a.text, a.base64)?;
        let item = match a.replace_id {
            Some(id) => {
                let version = a.if_version.clone();
                self.state
                    .icloud
                    .call(move |acc| acc.drive_replace_file(&id, &bytes, version.as_deref()))
                    .await?
            }
            None => {
                let name = a.name.filter(|n| !n.trim().is_empty()).ok_or("A new file needs a name.")?;
                if name.contains('/') {
                    return Err("A name can't contain a slash. Give the folder separately.".into());
                }
                let folder = self.resolve(a.folder_id, a.folder_path).await?;
                self.state
                    .icloud
                    .call(move |acc| acc.drive_create_file(&folder, &name, &bytes))
                    .await?
            }
        };
        json(&self.item_out(&item))
    }

    #[tool(description = "Creates a folder.", annotations(destructive_hint = false))]
    async fn drive_create_folder(&self, Parameters(a): Parameters<CreateFolderArgs>) -> Out {
        let parent = self.resolve(a.parent_id, a.parent_path).await?;
        let name = a.name.trim().to_string();
        if name.is_empty() || name.contains('/') {
            return Err("A folder needs a name without slashes.".into());
        }
        let made = self.state.icloud.call(move |acc| acc.drive_mkdir(parent, name)).await?;
        json(&self.item_out(&made))
    }

    #[tool(description = "Renames a file or folder.", annotations(destructive_hint = false))]
    async fn drive_rename(&self, Parameters(a): Parameters<RenameArgs>) -> Out {
        let name = a.name.trim().to_string();
        if name.is_empty() || name.contains('/') {
            return Err("A name can't be empty or contain a slash.".into());
        }
        self.item(&a.id).await?;
        let id = a.id.clone();
        self.state.icloud.call(move |acc| acc.drive_rename(id, name)).await?;
        Ok("Renamed.".into())
    }

    #[tool(description = "Moves a file or folder into another folder.", annotations(destructive_hint = false))]
    async fn drive_move(&self, Parameters(a): Parameters<MoveArgs>) -> Out {
        let to = self.resolve(a.folder_id, a.folder_path).await?;
        self.item(&a.id).await?;
        let id = a.id.clone();
        self.state.icloud.call(move |acc| acc.drive_move(id, to)).await?;
        Ok("Moved.".into())
    }

    #[tool(description = "Copies a file or folder into a folder.", annotations(destructive_hint = false))]
    async fn drive_copy(&self, Parameters(a): Parameters<MoveArgs>) -> Out {
        let to = self.resolve(a.folder_id, a.folder_path).await?;
        self.item(&a.id).await?;
        let id = a.id.clone();
        let made = self.state.icloud.call(move |acc| acc.drive_copy(&id, &to)).await?;
        json(&self.item_out(&made))
    }

    #[tool(
        description = "Moves a file or folder to Recently Deleted, where iCloud keeps it for 30 days.",
        annotations(destructive_hint = true)
    )]
    async fn drive_trash(&self, Parameters(a): Parameters<IdArgs>) -> Out {
        let item = self.item(&a.id).await?;
        let id = a.id.clone();
        self.state.icloud.call(move |acc| acc.drive_delete(id)).await?;
        Ok(format!("Moved {} to Recently Deleted.", item.name))
    }
}

/// The largest document drive_read_document downloads. Only its text is read, never its images
/// or movies, so a large presentation costs disk space for a moment, not memory.
const DOCUMENT_LIMIT: u64 = 250 * 1024 * 1024;

/// About how much Markdown one part of a document holds.
const PART_CHARS: usize = 100_000;

/// A downloaded file, removed when done with, however that ends.
struct Staged(std::path::PathBuf);

impl Drop for Staged {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// Slides as asked: one number, or a first and last joined by a dash.
fn slide_range(s: &str) -> Result<(usize, usize), String> {
    let bad = || format!("slides should be a slide number such as 3, or a range such as 2-5, not {s}.");
    let number = |t: &str| t.trim().parse::<usize>().ok().filter(|n| *n > 0);
    let (from, to) = match s.split_once('-') {
        Some((a, b)) => (number(a).ok_or_else(bad)?, number(b).ok_or_else(bad)?),
        None => {
            let n = number(s).ok_or_else(bad)?;
            (n, n)
        }
    };
    if from > to {
        return Err(bad());
    }
    Ok((from, to))
}

/// Markdown in parts of about `max` characters, split between paragraphs where it can be, and
/// between lines where a paragraph, such as a long table, is longer than that.
fn split_parts(markdown: &str, max: usize) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut rest = markdown;
    while rest.chars().count() > max {
        let limit = rest.char_indices().nth(max).map_or(rest.len(), |(i, _)| i);
        let window = &rest[..limit];
        let cut = window
            .rfind("\n\n")
            .filter(|i| *i > limit / 2)
            .or_else(|| window.rfind('\n').filter(|i| *i > 0))
            .unwrap_or(limit);
        parts.push(rest[..cut].trim_end());
        rest = rest[cut..].trim_start_matches('\n');
    }
    if !rest.is_empty() || parts.is_empty() {
        parts.push(rest);
    }
    parts
}

#[cfg(test)]
mod document_tests {
    use super::*;

    #[test]
    fn slide_ranges_read_one_or_two_numbers() {
        assert_eq!(slide_range("3"), Ok((3, 3)));
        assert_eq!(slide_range(" 2 - 5 "), Ok((2, 5)));
        assert!(slide_range("5-2").is_err());
        assert!(slide_range("0").is_err());
        assert!(slide_range("first").is_err());
    }

    #[test]
    fn parts_split_between_paragraphs() {
        let text = format!("{}\n\n{}\n\n{}", "a".repeat(60), "b".repeat(60), "c".repeat(10));
        let parts = split_parts(&text, 100);
        assert_eq!(parts, vec!["a".repeat(60), "b".repeat(60) + "\n\n" + &"c".repeat(10)]);
        assert_eq!(split_parts("", 100), vec![""]);
        let long = "x".repeat(250);
        assert_eq!(split_parts(&long, 100).concat(), long);
    }
}
