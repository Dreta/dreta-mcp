//! Calendar: read from Apple in date windows, changed through the engine's queue.

use super::{json, time, Out, Tools};
use quince_mobile::{ChangeKind, Ev, PhoneEvent, RepeatRead, SendState};
use rmcp::handler::server::wrapper::Parameters;
use rmcp::{tool, tool_router};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// The longest window one search reads.
const MAX_DAYS: i64 = 366;

#[derive(Serialize)]
struct Calendar {
    id: String,
    title: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    color: Option<String>,
    writable: bool,
}

#[derive(Serialize)]
struct Event {
    id: String,
    calendar_id: String,
    title: String,
    start: String,
    end: String,
    all_day: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    location: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    notes: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    time_zone: Option<String>,
    /// One occurrence of a repeating event. Changing it changes this occurrence only.
    occurrence: bool,
}

#[derive(Deserialize, JsonSchema, Default)]
pub struct SearchArgs {
    /// Start of the range, a date or time. Defaults to today.
    pub from: Option<String>,
    /// End of the range, a date or time. Defaults to 30 days after from. At most a year.
    pub to: Option<String>,
    /// Words the title, location or notes must all contain.
    pub query: Option<String>,
    /// Only these calendars.
    pub calendar_ids: Option<Vec<String>>,
    /// At most this many events. Defaults to 100.
    pub limit: Option<usize>,
}

#[derive(Deserialize, JsonSchema)]
pub struct IdArgs {
    /// The event's id from calendar_search_events.
    pub id: String,
}

#[derive(Deserialize, JsonSchema)]
pub struct FreeArgs {
    /// First day to look at, a date. Defaults to today.
    pub from: Option<String>,
    /// Last day to look at, a date. Defaults to 7 days after from.
    pub to: Option<String>,
    /// How long the free time must be, in minutes.
    pub duration_minutes: i64,
    /// Start of the day, such as 09:00. Defaults to 09:00.
    pub day_start: Option<String>,
    /// End of the day, such as 17:00. Defaults to 17:00.
    pub day_end: Option<String>,
    /// Include Saturdays and Sundays. Defaults to false.
    #[serde(default)]
    pub include_weekends: bool,
    /// Only count events in these calendars as busy. Defaults to all.
    pub calendar_ids: Option<Vec<String>>,
}

#[derive(Deserialize, JsonSchema)]
pub struct CreateArgs {
    pub title: String,
    /// A time such as 2026-12-03T09:00, or a date for an all-day event.
    pub start: String,
    /// A time, or for all-day events the last day. Defaults to an hour after start, or the same day.
    pub end: Option<String>,
    /// Defaults to the first calendar that takes new events.
    pub calendar_id: Option<String>,
    pub location: Option<String>,
    pub notes: Option<String>,
    pub url: Option<String>,
    /// A repeat rule in iCalendar form, such as FREQ=WEEKLY;BYDAY=MO,WE or FREQ=MONTHLY;COUNT=6.
    pub repeat: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
pub struct UpdateArgs {
    pub id: String,
    pub title: Option<String>,
    /// An empty string clears it.
    pub location: Option<String>,
    /// An empty string clears them.
    pub notes: Option<String>,
    /// Move it to another calendar. Not possible for a single occurrence.
    pub calendar_id: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
pub struct RescheduleArgs {
    pub id: String,
    /// The new start: a time, or a date for an all-day event.
    pub start: String,
    /// The new end. Defaults to keeping the event's length.
    pub end: Option<String>,
}

impl Tools {
    fn event_out(&self, e: &Ev) -> Event {
        let tz = &self.state.tz;
        let (start, end) = if e.all_day {
            // Apple ends an all-day event at the next midnight; show its last day.
            (time::day(e.starts_at, tz), time::day((e.ends_at - 1).max(e.starts_at), tz))
        } else {
            (time::iso(e.starts_at, tz), time::iso(e.ends_at, tz))
        };
        Event {
            id: e.guid.clone(),
            calendar_id: e.calendar_guid.clone(),
            title: e.title.clone(),
            start,
            end,
            all_day: e.all_day,
            location: e.location.clone(),
            notes: e.notes.clone(),
            url: e.url.clone(),
            time_zone: e.timezone.clone(),
            occurrence: e.guid.contains("__"),
        }
    }

    /// Calendars and events from `from` to `to`, both dates, remembered for later changes.
    async fn window(
        &self,
        from: jiff::civil::Date,
        to: jiff::civil::Date,
    ) -> Result<quince_mobile::CalendarWindow, String> {
        let days = (to - from).get_days() as i64;
        if days < 0 {
            return Err("The range ends before it starts.".into());
        }
        if days > MAX_DAYS {
            return Err(format!("A range can be at most {MAX_DAYS} days."));
        }
        let zone = time::zone_name(&self.state.tz);
        let (f, t) = (from.to_string(), to.to_string());
        let w = self
            .state
            .icloud
            .call(move |a| a.calendar_window(f, t, zone))
            .await?;
        let mut cache = self.state.icloud.events.lock().unwrap_or_else(|e| e.into_inner());
        if cache.len() > 20_000 {
            cache.clear();
        }
        for e in &w.events {
            cache.insert(e.guid.clone(), e.clone());
        }
        Ok(w)
    }

    /// An event by id: from recent reads, else read around today.
    async fn event(&self, id: &str) -> Result<Ev, String> {
        if let Some(e) = self.cached(id) {
            return Ok(e);
        }
        let today = time::today(&self.state.tz);
        let from = today.checked_sub(jiff::Span::new().days(90)).map_err(|e| e.to_string())?;
        let to = today.checked_add(jiff::Span::new().days(270)).map_err(|e| e.to_string())?;
        self.window(from, to).await?;
        self.cached(id).ok_or_else(|| {
            format!("No event with the id {id} was found. Search for it with calendar_search_events first.")
        })
    }

    fn cached(&self, id: &str) -> Option<Ev> {
        self.state
            .icloud
            .events
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(id)
            .cloned()
    }

    async fn send(&self, change: PhoneEvent) -> Result<String, String> {
        let guid = change.guid.clone();
        let sent = self
            .state
            .icloud
            .call(move |a| a.calendar_send(vec![change]))
            .await?;
        {
            let mut cache = self.state.icloud.events.lock().unwrap_or_else(|e| e.into_inner());
            for e in &sent.kept {
                cache.insert(e.guid.clone(), e.clone());
            }
        }
        let state = sent.settled.into_iter().find(|s| s.guid == guid).map(|s| s.state);
        match state {
            Some(SendState::Refused { reason }) => Err(format!("Apple turned the change down: {reason}")),
            Some(SendState::Waiting) => Ok("Saved. It will be sent to iCloud when it can be reached.".into()),
            _ => Ok("Saved to iCloud.".into()),
        }
    }

    /// Start and end for an event from tool input.
    fn span_of(&self, start: &str, end: Option<&str>, keep_len: Option<i64>) -> Result<(i64, i64, bool), String> {
        let tz = &self.state.tz;
        let all_day = start.trim().len() == 10;
        if all_day {
            let first = time::parse_date(start)?;
            let last = match end {
                Some(e) => time::parse_date(e)?,
                None => match keep_len {
                    Some(len) => {
                        let days = ((len + 86_399) / 86_400).max(1) - 1;
                        first.checked_add(jiff::Span::new().days(days)).map_err(|e| e.to_string())?
                    }
                    None => first,
                },
            };
            if last < first {
                return Err("The event ends before it starts.".into());
            }
            let next = last.checked_add(jiff::Span::new().days(1)).map_err(|e| e.to_string())?;
            // All-day days are the process's own midnights, as the engine reads them.
            let sys = jiff::tz::TimeZone::system();
            Ok((time::midnight(first, &sys)?, time::midnight(next, &sys)?, true))
        } else {
            let s = time::parse(start, tz)?;
            let e = match end {
                Some(e) => time::parse(e, tz)?,
                None => s + keep_len.unwrap_or(3600),
            };
            if e <= s {
                return Err("The event ends before it starts.".into());
            }
            Ok((s, e, false))
        }
    }
}

fn hhmm(s: &str) -> Result<(i8, i8), String> {
    let t: jiff::civil::Time = s
        .trim()
        .parse()
        .map_err(|_| format!("{s} isn't a time of day such as 09:00."))?;
    Ok((t.hour(), t.minute()))
}

#[tool_router(router = calendar_router, vis = "pub(super)")]
impl Tools {
    #[tool(
        description = "Lists calendars with their ids, and whether each takes new events.",
        annotations(read_only_hint = true)
    )]
    async fn calendar_list_calendars(&self) -> Out {
        let today = time::today(&self.state.tz);
        let w = self.window(today, today).await?;
        json(
            &w.calendars
                .into_iter()
                .map(|c| Calendar {
                    id: c.guid,
                    title: c.title,
                    color: c.colour,
                    writable: c.writable,
                })
                .collect::<Vec<_>>(),
        )
    }

    #[tool(
        description = "Finds events in a date range, optionally by words and calendar. Repeating \
        events come as their separate occurrences.",
        annotations(read_only_hint = true)
    )]
    async fn calendar_search_events(&self, Parameters(a): Parameters<SearchArgs>) -> Out {
        let tz = self.state.tz.clone();
        let from = match &a.from {
            Some(f) => time::parse(f, &tz).map(|t| jiff::Timestamp::from_second(t).unwrap().to_zoned(tz.clone()).date())?,
            None => time::today(&tz),
        };
        let to = match &a.to {
            Some(t) => time::parse(t, &tz).map(|t| jiff::Timestamp::from_second(t).unwrap().to_zoned(tz.clone()).date())?,
            None => from.checked_add(jiff::Span::new().days(30)).map_err(|e| e.to_string())?,
        };
        let w = self.window(from, to).await?;
        let words: Vec<String> = a
            .query
            .as_deref()
            .unwrap_or("")
            .split_whitespace()
            .map(str::to_lowercase)
            .collect();
        let mut events: Vec<&Ev> = w
            .events
            .iter()
            .filter(|e| a.calendar_ids.as_ref().is_none_or(|ids| ids.contains(&e.calendar_guid)))
            .filter(|e| {
                let hay = format!(
                    "{} {} {}",
                    e.title,
                    e.location.as_deref().unwrap_or(""),
                    e.notes.as_deref().unwrap_or("")
                )
                .to_lowercase();
                words.iter().all(|w| hay.contains(w))
            })
            .collect();
        events.sort_by_key(|e| e.starts_at);
        let out: Vec<Event> = events
            .into_iter()
            .take(a.limit.unwrap_or(100).min(1000))
            .map(|e| self.event_out(e))
            .collect();
        json(&out)
    }

    #[tool(description = "Gets one event by id.", annotations(read_only_hint = true))]
    async fn calendar_get_event(&self, Parameters(a): Parameters<IdArgs>) -> Out {
        let e = self.event(&a.id).await?;
        json(&self.event_out(&e))
    }

    #[tool(
        description = "Finds free times of at least the given length between events, within the \
        working hours of each day.",
        annotations(read_only_hint = true)
    )]
    async fn calendar_find_available_times(&self, Parameters(a): Parameters<FreeArgs>) -> Out {
        let tz = self.state.tz.clone();
        if a.duration_minutes <= 0 {
            return Err("The length must be more than zero minutes.".into());
        }
        let from = match &a.from {
            Some(f) => time::parse_date(f)?,
            None => time::today(&tz),
        };
        let to = match &a.to {
            Some(t) => time::parse_date(t)?,
            None => from.checked_add(jiff::Span::new().days(7)).map_err(|e| e.to_string())?,
        };
        let (sh, sm) = hhmm(a.day_start.as_deref().unwrap_or("09:00"))?;
        let (eh, em) = hhmm(a.day_end.as_deref().unwrap_or("17:00"))?;
        let w = self.window(from, to).await?;
        let mut busy: Vec<(i64, i64)> = w
            .events
            .iter()
            .filter(|e| !e.all_day)
            .filter(|e| a.calendar_ids.as_ref().is_none_or(|ids| ids.contains(&e.calendar_guid)))
            .map(|e| (e.starts_at, e.ends_at))
            .collect();
        busy.sort();
        let need = a.duration_minutes * 60;
        let now = crate::paths::now();
        let mut free = Vec::new();
        let mut day = from;
        while day <= to {
            let weekend = matches!(day.weekday(), jiff::civil::Weekday::Saturday | jiff::civil::Weekday::Sunday);
            if a.include_weekends || !weekend {
                let open = day.at(sh, sm, 0, 0).to_zoned(tz.clone()).map_err(|e| e.to_string())?;
                let close = day.at(eh, em, 0, 0).to_zoned(tz.clone()).map_err(|e| e.to_string())?;
                let mut cursor = open.timestamp().as_second().max(now);
                let end = close.timestamp().as_second();
                for &(s, e) in &busy {
                    if e <= cursor || s >= end {
                        continue;
                    }
                    if s - cursor >= need {
                        free.push((cursor, s));
                    }
                    cursor = cursor.max(e);
                }
                if end - cursor >= need {
                    free.push((cursor, end));
                }
            }
            day = day.tomorrow().map_err(|e| e.to_string())?;
        }
        let out: Vec<serde_json::Value> = free
            .into_iter()
            .map(|(s, e)| {
                serde_json::json!({
                    "start": time::iso(s, &tz),
                    "end": time::iso(e, &tz),
                    "minutes": (e - s) / 60,
                })
            })
            .collect();
        json(&out)
    }

    #[tool(
        description = "Creates an event. A date for start makes it all-day. A repeat rule makes it repeat.",
        annotations(destructive_hint = false)
    )]
    async fn calendar_create_event(&self, Parameters(a): Parameters<CreateArgs>) -> Out {
        let title = a.title.trim().to_string();
        if title.is_empty() {
            return Err("An event needs a title.".into());
        }
        let (starts_at, ends_at, all_day) = self.span_of(&a.start, a.end.as_deref(), None)?;
        let calendar = match a.calendar_id.clone() {
            Some(c) => c,
            None => {
                let today = time::today(&self.state.tz);
                self.window(today, today)
                    .await?
                    .calendars
                    .into_iter()
                    .find(|c| c.writable)
                    .map(|c| c.guid)
                    .ok_or("No calendar takes new events.")?
            }
        };
        let zone = time::zone_name(&self.state.tz);
        let repeat = match a.repeat.as_deref().map(str::trim).filter(|r| !r.is_empty()) {
            None => None,
            Some(rule) => {
                let rule = rule.trim_start_matches("RRULE:").to_string();
                match quince_mobile::read_repeat(rule, starts_at, all_day, Some(zone.clone()), zone.clone()) {
                    RepeatRead::Once => None,
                    RepeatRead::Repeats { repeat } => Some(repeat),
                    RepeatRead::Refused { reason } => return Err(format!("The repeat rule can't be used: {reason}")),
                }
            }
        };
        let guid = uuid_upper();
        let event = Ev {
            guid: guid.clone(),
            calendar_guid: calendar,
            title,
            location: a.location.filter(|s| !s.is_empty()),
            starts_at,
            ends_at,
            all_day,
            timezone: (!all_day).then(|| zone.clone()),
            notes: a.notes.filter(|s| !s.is_empty()),
            url: a.url.filter(|s| !s.is_empty()),
            etag: None,
        };
        let shown = self.event_out(&event);
        let said = self
            .send(PhoneEvent {
                kind: ChangeKind::Create,
                guid,
                event: Some(event),
                base: None,
                repeat,
                base_has_url: true,
            })
            .await?;
        json(&serde_json::json!({ "result": said, "event": shown }))
    }

    #[tool(
        description = "Changes an event's title, location, notes or calendar. For a repeating \
        event's occurrence, only that occurrence changes.",
        annotations(destructive_hint = false)
    )]
    async fn calendar_update_event(&self, Parameters(a): Parameters<UpdateArgs>) -> Out {
        let base = self.event(&a.id).await?;
        let mut e = base.clone();
        if let Some(t) = a.title.filter(|t| !t.trim().is_empty()) {
            e.title = t;
        }
        if let Some(l) = a.location {
            e.location = Some(l).filter(|s| !s.is_empty());
        }
        if let Some(n) = a.notes {
            e.notes = Some(n).filter(|s| !s.is_empty());
        }
        if let Some(c) = a.calendar_id {
            if base.guid.contains("__") && c != base.calendar_guid {
                return Err("A single occurrence can't move to another calendar; move the whole series instead.".into());
            }
            e.calendar_guid = c;
        }
        let shown = self.event_out(&e);
        let said = self
            .send(PhoneEvent {
                kind: ChangeKind::Update,
                guid: base.guid.clone(),
                event: Some(e),
                base: Some(base),
                repeat: None,
                base_has_url: true,
            })
            .await?;
        json(&serde_json::json!({ "result": said, "event": shown }))
    }

    #[tool(
        description = "Moves an event to a new time. Without an end, it keeps its length.",
        annotations(destructive_hint = false)
    )]
    async fn calendar_reschedule_event(&self, Parameters(a): Parameters<RescheduleArgs>) -> Out {
        let base = self.event(&a.id).await?;
        let len = base.ends_at - base.starts_at;
        let (starts_at, ends_at, all_day) = self.span_of(&a.start, a.end.as_deref(), Some(len))?;
        let mut e = base.clone();
        e.starts_at = starts_at;
        e.ends_at = ends_at;
        if all_day != base.all_day {
            e.all_day = all_day;
            e.timezone = (!all_day).then(|| time::zone_name(&self.state.tz));
        }
        let shown = self.event_out(&e);
        let said = self
            .send(PhoneEvent {
                kind: ChangeKind::Update,
                guid: base.guid.clone(),
                event: Some(e),
                base: Some(base),
                repeat: None,
                base_has_url: true,
            })
            .await?;
        json(&serde_json::json!({ "result": said, "event": shown }))
    }

    #[tool(
        description = "Deletes an event. For a repeating event's occurrence, only that occurrence is deleted. This can't be undone.",
        annotations(destructive_hint = true)
    )]
    async fn calendar_cancel_event(&self, Parameters(a): Parameters<IdArgs>) -> Out {
        let base = self.event(&a.id).await?;
        let title = base.title.clone();
        let said = self
            .send(PhoneEvent {
                kind: ChangeKind::Delete,
                guid: base.guid.clone(),
                event: None,
                base: Some(base),
                repeat: None,
                base_has_url: true,
            })
            .await?;
        self.state
            .icloud
            .events
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&a.id);
        Ok(format!("Deleted {title}. {said}"))
    }
}

fn uuid_upper() -> String {
    let b: [u8; 16] = rand::random();
    let h: String = b.iter().map(|x| format!("{x:02X}")).collect();
    format!("{}-{}-4{}-{}-{}", &h[0..8], &h[8..12], &h[13..16], &h[16..20], &h[20..32])
}
