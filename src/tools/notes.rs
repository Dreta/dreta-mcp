//! Notes: folders, search, reading as Markdown, writing as plain text.

use super::{json, time, Out, Tools};
use base64::Engine;
use quince_mobile::{NItem, NPart};
use rmcp::handler::server::wrapper::Parameters;
use rmcp::{tool, tool_router};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

#[derive(Serialize)]
struct Folder {
    id: String,
    title: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    parent_id: Option<String>,
    notes: u32,
    recently_deleted: bool,
}

#[derive(Serialize)]
struct NoteSummary {
    id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    folder_id: Option<String>,
    title: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    snippet: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    modified: Option<String>,
    pinned: bool,
    locked: bool,
}

#[derive(Serialize)]
struct Attachment {
    id: String,
    kind: String,
    name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    size: Option<i64>,
}

#[derive(Serialize)]
struct Note {
    id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    folder_id: Option<String>,
    title: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    modified: Option<String>,
    pinned: bool,
    locked: bool,
    editable: bool,
    /// The note as Markdown, for reading.
    markdown: String,
    /// The note's plain text. Edit this and pass it to notes_write_note.
    text: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    attachments: Vec<Attachment>,
}

#[derive(Deserialize, JsonSchema, Default)]
pub struct SearchArgs {
    /// Words the note's title or text must all contain. Leave out to list notes.
    pub query: Option<String>,
    /// Only this folder.
    pub folder_id: Option<String>,
    /// At most this many results. Defaults to 50.
    pub limit: Option<usize>,
}

#[derive(Deserialize, JsonSchema)]
pub struct IdArgs {
    pub id: String,
}

#[derive(Deserialize, JsonSchema)]
pub struct WriteArgs {
    /// The note to change. Leave out to create a new note.
    pub id: Option<String>,
    /// The whole text of the note. Its first line is the title. For an existing note, start
    /// from the text notes_read_note returned: the formatting of text that stays the same is
    /// kept. Markdown symbols are stored as typed, not turned into formatting.
    pub text: String,
    /// For a new note: the folder to put it in. Defaults to Notes.
    pub folder_id: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
pub struct MoveArgs {
    pub id: String,
    /// The folder to move it to. Leave out for Notes.
    pub folder_id: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
pub struct RestoreArgs {
    pub id: String,
    /// Where to put it back. Defaults to Notes.
    pub folder_id: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
pub struct CreateFolderArgs {
    pub title: String,
}

#[derive(Deserialize, JsonSchema)]
pub struct AttachmentArgs {
    /// The attachment's id from notes_read_note.
    pub attachment_id: String,
    /// file for the attachment itself, picture for Apple's image of it, such as a drawing.
    /// Defaults to file.
    pub part: Option<Part>,
}

#[derive(Deserialize, JsonSchema, Clone, Copy)]
#[serde(rename_all = "lowercase")]
pub enum Part {
    File,
    Picture,
}

impl Tools {
    fn note_summary(&self, n: NItem) -> NoteSummary {
        NoteSummary {
            modified: n.modified_at.map(|t| time::iso(t, &self.state.tz)),
            id: n.guid,
            folder_id: n.folder_guid,
            title: n.title,
            snippet: n.snippet,
            pinned: n.pinned,
            locked: n.locked,
        }
    }

    async fn trash_folder(&self) -> Result<Option<String>, String> {
        let folders = self.state.icloud.call(|a| a.note_folders()).await?;
        Ok(folders.into_iter().find(|f| f.trash).map(|f| f.guid))
    }

    async fn read_note(&self, id: &str) -> Out {
        let g = id.to_string();
        let doc = self.state.icloud.call(move |a| a.note(g)).await?;
        let g = id.to_string();
        let markdown = if doc.locked {
            String::new()
        } else {
            self.state.icloud.call(move |a| a.note_markdown(&g)).await?
        };
        let mut ids: Vec<String> = doc.spans.iter().filter_map(|s| s.attachment.clone()).collect();
        ids.dedup();
        let mut attachments = Vec::new();
        for att in ids {
            let a2 = att.clone();
            // Tags and mentions are drawn as text; files and pictures are listed.
            if let Ok(info) = self.state.icloud.call(move |a| a.note_attachment(a2)).await {
                if info.title.is_none() {
                    attachments.push(Attachment {
                        id: att,
                        kind: info.kind,
                        name: info.name,
                        size: info.size,
                    });
                }
            }
        }
        json(&Note {
            modified: doc.modified_at.map(|t| time::iso(t, &self.state.tz)),
            id: doc.guid,
            folder_id: doc.folder_guid,
            title: doc.title,
            pinned: doc.pinned,
            locked: doc.locked,
            editable: doc.editable,
            markdown: if doc.locked {
                "This note is locked with a password and can't be read here.".into()
            } else {
                markdown
            },
            text: if doc.locked { String::new() } else { doc.text },
            attachments,
        })
    }
}

#[tool_router(router = notes_router, vis = "pub(super)")]
impl Tools {
    #[tool(
        description = "Lists Notes folders with their ids and note counts. Recently Deleted is marked.",
        annotations(read_only_hint = true)
    )]
    async fn notes_list_folders(&self) -> Out {
        let folders = self.state.icloud.call(|a| a.note_folders()).await?;
        json(
            &folders
                .into_iter()
                .map(|f| Folder {
                    id: f.guid,
                    title: f.title,
                    parent_id: f.parent_guid,
                    notes: f.count,
                    recently_deleted: f.trash,
                })
                .collect::<Vec<_>>(),
        )
    }

    #[tool(description = "Creates a Notes folder at the top level.", annotations(destructive_hint = false))]
    async fn notes_create_folder(&self, Parameters(a): Parameters<CreateFolderArgs>) -> Out {
        let title = a.title.trim().to_string();
        if title.is_empty() {
            return Err("A folder needs a title.".into());
        }
        let t = title.clone();
        self.state.icloud.call(move |acc| acc.note_folder_create(t)).await?;
        let folders = self.state.icloud.call(|acc| acc.note_folders()).await?;
        match folders.into_iter().find(|f| f.title == title) {
            Some(f) => json(&Folder {
                id: f.guid,
                title: f.title,
                parent_id: f.parent_guid,
                notes: f.count,
                recently_deleted: f.trash,
            }),
            None => Ok(format!("Created the folder {title}.")),
        }
    }

    #[tool(
        description = "Finds notes whose title or text contains every word given, newest first. \
        Without words, lists the notes in a folder, or all notes.",
        annotations(read_only_hint = true)
    )]
    async fn notes_search_notes(&self, Parameters(a): Parameters<SearchArgs>) -> Out {
        let query = a.query.clone().unwrap_or_default();
        let folder = a.folder_id.clone();
        let mut found = self
            .state
            .icloud
            .call(move |acc| {
                if query.trim().is_empty() {
                    acc.notes(folder)
                } else {
                    let mut v = acc.search_notes(query)?;
                    if let Some(f) = folder {
                        v.retain(|n| n.folder_guid.as_deref() == Some(f.as_str()));
                    }
                    Ok(v)
                }
            })
            .await?;
        found.sort_by(|a, b| b.modified_at.cmp(&a.modified_at));
        let out: Vec<NoteSummary> = found
            .into_iter()
            .take(a.limit.unwrap_or(50).min(500))
            .map(|n| self.note_summary(n))
            .collect();
        json(&out)
    }

    #[tool(
        description = "Reads a note: its Markdown for reading, its plain text for editing, and its attachments.",
        annotations(read_only_hint = true)
    )]
    async fn notes_read_note(&self, Parameters(a): Parameters<IdArgs>) -> Out {
        self.read_note(&a.id).await
    }

    #[tool(
        description = "Creates a note, or replaces an existing note's text. The first line is the title. \
        To edit, read the note first and send back its whole text with the changes.",
        annotations(destructive_hint = true)
    )]
    async fn notes_write_note(&self, Parameters(a): Parameters<WriteArgs>) -> Out {
        if a.text.trim().is_empty() {
            return Err("A note needs some text.".into());
        }
        let id = match a.id.clone() {
            Some(id) => {
                let g = id.clone();
                let doc = self.state.icloud.call(move |acc| acc.note(g)).await?;
                if doc.locked {
                    return Err("This note is locked with a password and can't be changed here.".into());
                }
                if !doc.editable {
                    return Err("This note has content that can't be changed safely here, so it's read only.".into());
                }
                let (g, t) = (id.clone(), a.text.clone());
                self.state.icloud.call(move |acc| acc.note_save(g, t)).await?;
                id
            }
            None => {
                let (f, t) = (a.folder_id.clone(), a.text.clone());
                self.state.icloud.call(move |acc| acc.note_create(f, t)).await?
            }
        };
        self.state.icloud.kick();
        self.read_note(&id).await
    }

    #[tool(description = "Moves a note to another folder.", annotations(destructive_hint = false))]
    async fn notes_move_note(&self, Parameters(a): Parameters<MoveArgs>) -> Out {
        let (g, f) = (a.id.clone(), a.folder_id.clone());
        self.state.icloud.call(move |acc| acc.note_move(g, f)).await?;
        self.state.icloud.kick();
        Ok("Moved.".into())
    }

    #[tool(
        description = "Deletes a note by moving it to Recently Deleted, where it stays for 30 days. \
        A note already in Recently Deleted is left alone; remove it from there on a device.",
        annotations(destructive_hint = true)
    )]
    async fn notes_delete_note(&self, Parameters(a): Parameters<IdArgs>) -> Out {
        let g = a.id.clone();
        let doc = self.state.icloud.call(move |acc| acc.note(g)).await?;
        let trash = self.trash_folder().await?;
        if trash.is_some() && doc.folder_guid == trash {
            return Err("This note is already in Recently Deleted. Deleting it for good isn't done here.".into());
        }
        let g = a.id.clone();
        self.state.icloud.call(move |acc| acc.note_delete(g)).await?;
        self.state.icloud.kick();
        Ok(format!("Moved {} to Recently Deleted.", doc.title))
    }

    #[tool(
        description = "Puts a note from Recently Deleted back into a folder.",
        annotations(destructive_hint = false)
    )]
    async fn notes_restore_note(&self, Parameters(a): Parameters<RestoreArgs>) -> Out {
        let g = a.id.clone();
        let doc = self.state.icloud.call(move |acc| acc.note(g)).await?;
        let trash = self.trash_folder().await?;
        if trash.is_none() || doc.folder_guid != trash {
            return Err("This note isn't in Recently Deleted.".into());
        }
        let (g, f) = (a.id.clone(), a.folder_id.clone());
        self.state.icloud.call(move |acc| acc.note_move(g, f)).await?;
        self.state.icloud.kick();
        Ok(format!("Restored {}.", doc.title))
    }

    #[tool(
        description = "Gets a note attachment's contents as base64, with its name and kind.",
        annotations(read_only_hint = true)
    )]
    async fn notes_get_attachment(&self, Parameters(a): Parameters<AttachmentArgs>) -> Out {
        let id = a.attachment_id.clone();
        let info = self.state.icloud.call(move |acc| acc.note_attachment(id)).await?;
        let limit = self.state.max_file_bytes;
        if info.size.is_some_and(|s| s as u64 > limit) {
            return Err(format!("The attachment is larger than the {} MB that can be passed at once.", limit / 1024 / 1024));
        }
        let part = match a.part.unwrap_or(Part::File) {
            Part::File => NPart::File,
            Part::Picture => NPart::Picture,
        };
        let dir = self.state.paths.root.join("staging");
        std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        let path = dir.join(format!("note-{}-{}", std::process::id(), rand::random::<u64>()));
        let (id, p) = (a.attachment_id.clone(), path.to_string_lossy().to_string());
        let got = self.state.icloud.call(move |acc| acc.note_attachment_file(id, part, p)).await;
        let bytes = got.and_then(|()| std::fs::read(&path).map_err(|e| e.to_string()));
        let _ = std::fs::remove_file(&path);
        let bytes = bytes?;
        if bytes.len() as u64 > limit {
            return Err("The attachment is too large to pass at once.".into());
        }
        json(&serde_json::json!({
            "name": info.name,
            "kind": info.kind,
            "type": info.uti,
            "size": bytes.len(),
            "base64": base64::engine::general_purpose::STANDARD.encode(&bytes),
        }))
    }
}
