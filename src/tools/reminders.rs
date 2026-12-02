//! Reminders: lists and reminders, read from the local copy, changed through the engine's queue.

use super::{json, time, Out, Tools};
use quince_mobile::{REdit, RItem, RView};
use rmcp::handler::server::wrapper::Parameters;
use rmcp::{tool, tool_router};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

#[derive(Serialize)]
struct List {
    id: String,
    title: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    color: Option<String>,
    open_reminders: u32,
}

#[derive(Serialize)]
struct Reminder {
    id: String,
    list_id: String,
    title: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    notes: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    due: Option<String>,
    all_day: bool,
    flagged: bool,
    /// none, high, medium or low.
    priority: &'static str,
    completed: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    completed_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    parent_id: Option<String>,
    repeats: bool,
}

fn priority_word(p: i64) -> &'static str {
    match p {
        1..=4 => "high",
        5 => "medium",
        6..=9 => "low",
        _ => "none",
    }
}

fn priority_number(p: &Priority) -> i64 {
    match p {
        Priority::None => 0,
        Priority::High => 1,
        Priority::Medium => 5,
        Priority::Low => 9,
    }
}

#[derive(Deserialize, JsonSchema, Clone, Copy)]
#[serde(rename_all = "lowercase")]
pub enum Priority {
    None,
    High,
    Medium,
    Low,
}

impl Tools {
    fn reminder_out(&self, r: RItem) -> Reminder {
        let tz = &self.state.tz;
        Reminder {
            due: r.due_at.map(|d| {
                if r.all_day {
                    time::day(d, tz)
                } else {
                    time::iso(d, tz)
                }
            }),
            completed: r.completed_at.is_some(),
            completed_at: r.completed_at.map(|d| time::iso(d, tz)),
            priority: priority_word(r.priority),
            id: r.guid,
            list_id: r.list_guid,
            title: r.title,
            notes: r.notes,
            all_day: r.all_day,
            flagged: r.flagged,
            parent_id: r.parent_guid,
            repeats: r.repeats,
        }
    }

    async fn find_reminder(&self, id: &str) -> Result<RItem, String> {
        let all = self
            .state
            .icloud
            .call(|a| {
                let mut v = a.reminders(RView::All)?;
                v.extend(a.reminders(RView::Completed)?);
                Ok(v)
            })
            .await?;
        all.into_iter()
            .find(|r| r.guid == id)
            .ok_or_else(|| format!("No reminder has the id {id}. Search for it first."))
    }

    /// The due time from a tool: a date alone makes it all-day.
    fn due_of(&self, due: &str) -> Result<(i64, bool), String> {
        let tz = &self.state.tz;
        if due.trim().len() == 10 {
            let d = time::parse_date(due)?;
            Ok((time::midnight(d, tz)?, true))
        } else {
            Ok((time::parse(due, tz)?, false))
        }
    }
}

#[derive(Deserialize, JsonSchema)]
pub struct CreateListArgs {
    pub title: String,
}

#[derive(Deserialize, JsonSchema)]
pub struct UpdateListArgs {
    pub list_id: String,
    /// A new name.
    pub title: Option<String>,
    /// A color as #rrggbb.
    pub color: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
pub struct DeleteListArgs {
    pub list_id: String,
    /// The list's current title, typed exactly, to confirm. Every reminder in the list is deleted too.
    pub confirm_title: String,
}

#[derive(Deserialize, JsonSchema, Default)]
pub struct SearchArgs {
    /// Words to find in titles and notes. Leave out to list everything that matches the other filters.
    pub query: Option<String>,
    /// Only this list.
    pub list_id: Option<String>,
    /// today: due today or overdue. scheduled: has a due date. flagged. all: every open reminder. Defaults to all.
    pub view: Option<View>,
    /// Include completed reminders. Defaults to false.
    #[serde(default)]
    pub include_completed: bool,
    /// Due on or after this time, ISO 8601.
    pub due_after: Option<String>,
    /// Due before this time, ISO 8601.
    pub due_before: Option<String>,
    /// At most this many results. Defaults to 50.
    pub limit: Option<usize>,
}

#[derive(Deserialize, JsonSchema, Clone, Copy, Default)]
#[serde(rename_all = "lowercase")]
pub enum View {
    Today,
    Scheduled,
    Flagged,
    #[default]
    All,
}

#[derive(Deserialize, JsonSchema)]
pub struct IdArgs {
    pub id: String,
}

#[derive(Deserialize, JsonSchema)]
pub struct CreateArgs {
    pub title: String,
    /// The list to add it to. Defaults to the first list.
    pub list_id: Option<String>,
    /// When it's due: a date such as 2026-12-03 for all day, or a time such as 2026-12-03T09:00.
    pub due: Option<String>,
    pub notes: Option<String>,
    #[serde(default)]
    pub flagged: bool,
    pub priority: Option<Priority>,
}

#[derive(Deserialize, JsonSchema)]
pub struct UpdateArgs {
    pub id: String,
    pub title: Option<String>,
    /// New notes. An empty string clears them.
    pub notes: Option<String>,
    /// A new due date or time. An empty string clears it.
    pub due: Option<String>,
    pub flagged: Option<bool>,
    pub priority: Option<Priority>,
    /// Move it to another list.
    pub list_id: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
pub struct CompleteArgs {
    pub id: String,
    /// False puts a completed reminder back. Defaults to true.
    pub completed: Option<bool>,
}

#[tool_router(router = reminders_router, vis = "pub(super)")]
impl Tools {
    #[tool(
        description = "Lists the reminder lists, each with its id and how many open reminders it has.",
        annotations(read_only_hint = true)
    )]
    async fn reminders_list_lists(&self) -> Out {
        let lists = self.state.icloud.call(|a| a.reminder_lists()).await?;
        json(
            &lists
                .into_iter()
                .map(|l| List {
                    id: l.guid,
                    title: l.title,
                    color: l.colour,
                    open_reminders: l.open,
                })
                .collect::<Vec<_>>(),
        )
    }

    #[tool(description = "Creates a reminder list.", annotations(destructive_hint = false))]
    async fn reminders_create_list(&self, Parameters(a): Parameters<CreateListArgs>) -> Out {
        let title = a.title.trim().to_string();
        if title.is_empty() {
            return Err("A list needs a title.".into());
        }
        let t = title.clone();
        self.state.icloud.call(move |acc| acc.reminder_list_create(t)).await?;
        let lists = self.state.icloud.call(|a| a.reminder_lists()).await?;
        match lists.into_iter().rev().find(|l| l.title == title) {
            Some(l) => json(&List {
                id: l.guid,
                title: l.title,
                color: l.colour,
                open_reminders: l.open,
            }),
            None => Ok(format!("Created the list {title}.")),
        }
    }

    #[tool(description = "Renames a reminder list or changes its color.", annotations(destructive_hint = false))]
    async fn reminders_update_list(&self, Parameters(a): Parameters<UpdateListArgs>) -> Out {
        if a.title.is_none() && a.color.is_none() {
            return Err("Give a new title, a new color, or both.".into());
        }
        if let Some(t) = a.title.clone() {
            let id = a.list_id.clone();
            self.state.icloud.call(move |acc| acc.reminder_list_rename(id, t)).await?;
        }
        if let Some(c) = a.color.clone() {
            let ok = c.len() == 7 && c.starts_with('#') && c[1..].chars().all(|x| x.is_ascii_hexdigit());
            if !ok {
                return Err("A color is written as #rrggbb.".into());
            }
            let id = a.list_id.clone();
            self.state.icloud.call(move |acc| acc.reminder_list_colour(id, c)).await?;
        }
        Ok("Updated.".into())
    }

    #[tool(
        description = "Deletes a reminder list and every reminder in it. Needs the list's exact title to confirm.",
        annotations(destructive_hint = true)
    )]
    async fn reminders_delete_list(&self, Parameters(a): Parameters<DeleteListArgs>) -> Out {
        let lists = self.state.icloud.call(|acc| acc.reminder_lists()).await?;
        let list = lists
            .iter()
            .find(|l| l.guid == a.list_id)
            .ok_or_else(|| format!("No list has the id {}.", a.list_id))?;
        if list.title != a.confirm_title {
            return Err(format!(
                "The confirmation doesn't match. The list is called {}.",
                list.title
            ));
        }
        let id = a.list_id.clone();
        self.state.icloud.call(move |acc| acc.reminder_list_delete(id)).await?;
        Ok(format!("Deleted the list {} and its reminders.", list.title))
    }

    #[tool(
        description = "Finds reminders by words, list, view and due dates. Open reminders only unless include_completed is true.",
        annotations(read_only_hint = true)
    )]
    async fn reminders_search_reminders(&self, Parameters(a): Parameters<SearchArgs>) -> Out {
        let tz = self.state.tz.clone();
        let after = a.due_after.as_deref().map(|s| time::parse(s, &tz)).transpose()?;
        let before = a.due_before.as_deref().map(|s| time::parse(s, &tz)).transpose()?;
        let view = a.view.unwrap_or_default();
        let list = a.list_id.clone();
        let completed = a.include_completed;
        let found = self
            .state
            .icloud
            .call(move |acc| {
                let mut v = match (&list, view) {
                    (Some(g), _) => acc.reminders(RView::List { guid: g.clone(), completed: false })?,
                    (None, View::Today) => acc.reminders(RView::Today)?,
                    (None, View::Scheduled) => acc.reminders(RView::Scheduled)?,
                    (None, View::Flagged) => acc.reminders(RView::Flagged)?,
                    (None, View::All) => acc.reminders(RView::All)?,
                };
                if completed {
                    match &list {
                        Some(g) => v.extend(acc.reminders(RView::List { guid: g.clone(), completed: true })?),
                        None => v.extend(acc.reminders(RView::Completed)?),
                    }
                }
                Ok(v)
            })
            .await?;
        let words: Vec<String> = a
            .query
            .as_deref()
            .unwrap_or("")
            .split_whitespace()
            .map(str::to_lowercase)
            .collect();
        let mut seen = std::collections::HashSet::new();
        let out: Vec<Reminder> = found
            .into_iter()
            .filter(|r| seen.insert(r.guid.clone()))
            .filter(|r| {
                let hay = format!("{} {}", r.title, r.notes.as_deref().unwrap_or("")).to_lowercase();
                words.iter().all(|w| hay.contains(w))
            })
            .filter(|r| match (after, r.due_at) {
                (Some(t), Some(d)) => d >= t,
                (Some(_), None) => false,
                _ => true,
            })
            .filter(|r| match (before, r.due_at) {
                (Some(t), Some(d)) => d < t,
                (Some(_), None) => false,
                _ => true,
            })
            .take(a.limit.unwrap_or(50).min(500))
            .map(|r| self.reminder_out(r))
            .collect();
        json(&out)
    }

    #[tool(description = "Gets one reminder by id, with all its details.", annotations(read_only_hint = true))]
    async fn reminders_get_reminder(&self, Parameters(a): Parameters<IdArgs>) -> Out {
        let r = self.find_reminder(&a.id).await?;
        json(&self.reminder_out(r))
    }

    #[tool(description = "Creates a reminder.", annotations(destructive_hint = false))]
    async fn reminders_create_reminder(&self, Parameters(a): Parameters<CreateArgs>) -> Out {
        let title = a.title.trim().to_string();
        if title.is_empty() {
            return Err("A reminder needs a title.".into());
        }
        let list = match a.list_id {
            Some(l) => l,
            None => self
                .state
                .icloud
                .call(|acc| acc.reminder_lists())
                .await?
                .into_iter()
                .next()
                .map(|l| l.guid)
                .ok_or("There are no reminder lists. Create one first.")?,
        };
        let (due, all_day) = match a.due.as_deref().filter(|s| !s.trim().is_empty()) {
            Some(d) => {
                let (t, all) = self.due_of(d)?;
                (Some(t), all)
            }
            None => (None, false),
        };
        let t = title.clone();
        let id = self
            .state
            .icloud
            .call(move |acc| acc.reminder_create(list, t, due, all_day))
            .await?;
        let needs_edit = a.notes.is_some() || a.flagged || a.priority.is_some();
        if needs_edit {
            let edit = REdit {
                title: None,
                notes: a.notes.clone(),
                clear_notes: false,
                due_at: None,
                all_day: None,
                clear_due: false,
                flagged: a.flagged.then_some(true),
                priority: a.priority.as_ref().map(priority_number),
                list_guid: None,
            };
            let g = id.clone();
            self.state.icloud.call(move |acc| acc.reminder_edit(g, edit)).await?;
        }
        self.state.icloud.kick();
        let r = self.find_reminder(&id).await?;
        json(&self.reminder_out(r))
    }

    #[tool(
        description = "Changes a reminder: title, notes, due date or time, flag, priority or list. Only what's given changes.",
        annotations(destructive_hint = false)
    )]
    async fn reminders_update_reminder(&self, Parameters(a): Parameters<UpdateArgs>) -> Out {
        let mut edit = REdit {
            title: a.title.clone().filter(|t| !t.trim().is_empty()),
            notes: None,
            clear_notes: false,
            due_at: None,
            all_day: None,
            clear_due: false,
            flagged: a.flagged,
            priority: a.priority.as_ref().map(priority_number),
            list_guid: a.list_id.clone(),
        };
        match a.notes.as_deref() {
            Some("") => edit.clear_notes = true,
            Some(n) => edit.notes = Some(n.to_string()),
            None => {}
        }
        match a.due.as_deref().map(str::trim) {
            Some("") => edit.clear_due = true,
            Some(d) => {
                let (t, all) = self.due_of(d)?;
                edit.due_at = Some(t);
                edit.all_day = Some(all);
            }
            None => {}
        }
        let id = a.id.clone();
        self.find_reminder(&id).await?;
        self.state.icloud.call(move |acc| acc.reminder_edit(id, edit)).await?;
        self.state.icloud.kick();
        let r = self.find_reminder(&a.id).await?;
        json(&self.reminder_out(r))
    }

    #[tool(
        description = "Marks a reminder completed, or puts it back with completed false.",
        annotations(destructive_hint = false, idempotent_hint = true)
    )]
    async fn reminders_complete_reminder(&self, Parameters(a): Parameters<CompleteArgs>) -> Out {
        let done = a.completed.unwrap_or(true);
        let id = a.id.clone();
        self.find_reminder(&id).await?;
        self.state.icloud.call(move |acc| acc.reminder_tick(id, done)).await?;
        self.state.icloud.kick();
        Ok(if done { "Completed." } else { "Marked not completed." }.into())
    }

    #[tool(description = "Deletes a reminder.", annotations(destructive_hint = true))]
    async fn reminders_delete_reminder(&self, Parameters(a): Parameters<IdArgs>) -> Out {
        let r = self.find_reminder(&a.id).await?;
        let id = a.id.clone();
        self.state.icloud.call(move |acc| acc.reminder_delete(id)).await?;
        self.state.icloud.kick();
        Ok(format!("Deleted {}.", r.title))
    }
}
