//! Contacts: read from Apple and kept for a few minutes, changed through the engine's queue.

use super::{json, Out, Tools};
use quince_mobile::{BookRead, ChangeKind, Method, Person, PhoneCard, SendState};
use rmcp::handler::server::wrapper::Parameters;
use rmcp::{tool, tool_router};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// How long a read of the address book is reused.
const FRESH: Duration = Duration::from_secs(300);

#[derive(Serialize)]
struct Summary {
    id: String,
    name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    company: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    emails: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    phones: Vec<String>,
}

#[derive(Serialize, Deserialize, JsonSchema, Clone)]
pub struct Labeled {
    /// Such as home, work or mobile.
    pub label: Option<String>,
    pub value: String,
}

#[derive(Serialize)]
struct Card {
    id: String,
    name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    first_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    middle_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    last_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    nickname: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    company: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    job_title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    department: Option<String>,
    is_company: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    birthday: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    emails: Vec<Labeled>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    phones: Vec<Labeled>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    urls: Vec<Labeled>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    addresses: Vec<Labeled>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    other: Vec<Labeled>,
    #[serde(skip_serializing_if = "Option::is_none")]
    notes: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    groups: Vec<String>,
}

fn name_of(p: &Person) -> String {
    let parts: Vec<&str> = [&p.first_name, &p.middle_name, &p.last_name]
        .iter()
        .filter_map(|x| x.as_deref())
        .filter(|s| !s.is_empty())
        .collect();
    if p.is_company || parts.is_empty() {
        if let Some(c) = p.company.as_deref().filter(|c| !c.is_empty()) {
            return c.to_string();
        }
    }
    if parts.is_empty() {
        return p
            .methods
            .iter()
            .find(|m| m.kind == "email")
            .map(|m| m.value.clone())
            .unwrap_or_else(|| "No name".into());
    }
    parts.join(" ")
}

fn of_kind(p: &Person, kind: &str) -> Vec<Labeled> {
    p.methods
        .iter()
        .filter(|m| m.kind == kind)
        .map(|m| Labeled {
            label: m.label.clone(),
            value: m.value.clone(),
        })
        .collect()
}

fn summary(p: &Person) -> Summary {
    Summary {
        id: p.guid.clone(),
        name: name_of(p),
        company: p.company.clone(),
        emails: of_kind(p, "email").into_iter().map(|l| l.value).collect(),
        phones: of_kind(p, "phone").into_iter().map(|l| l.value).collect(),
    }
}

fn card(p: &Person, lists: &[(String, String)]) -> Card {
    let addresses = match &p.addresses {
        Some(a) => a
            .iter()
            .map(|a| Labeled {
                label: a.label.clone(),
                value: a.formatted.clone(),
            })
            .collect(),
        None => of_kind(p, "address"),
    };
    Card {
        id: p.guid.clone(),
        name: name_of(p),
        first_name: p.first_name.clone(),
        middle_name: p.middle_name.clone(),
        last_name: p.last_name.clone(),
        nickname: p.nickname.clone(),
        company: p.company.clone(),
        job_title: p.job_title.clone(),
        department: p.department.clone(),
        is_company: p.is_company,
        birthday: p.birthday.clone(),
        emails: of_kind(p, "email"),
        phones: of_kind(p, "phone"),
        urls: of_kind(p, "url"),
        addresses,
        other: p
            .methods
            .iter()
            .filter(|m| !matches!(m.kind.as_str(), "email" | "phone" | "url" | "address"))
            .map(|m| Labeled {
                label: Some(m.label.clone().unwrap_or_else(|| m.kind.clone())),
                value: m.value.clone(),
            })
            .collect(),
        notes: p.notes.clone(),
        groups: p
            .groups
            .iter()
            .map(|g| {
                lists
                    .iter()
                    .find(|(id, _)| id == g)
                    .map(|(_, n)| n.clone())
                    .unwrap_or_else(|| g.clone())
            })
            .collect(),
    }
}

fn methods(kind: &str, items: &[Labeled]) -> Vec<Method> {
    items
        .iter()
        .filter(|l| !l.value.trim().is_empty())
        .map(|l| Method {
            kind: kind.into(),
            label: l.label.clone(),
            value: l.value.trim().to_string(),
        })
        .collect()
}

#[derive(Deserialize, JsonSchema)]
pub struct SearchArgs {
    /// Words to find in names, companies, email addresses and phone numbers.
    pub query: String,
    /// At most this many results. Defaults to 25.
    pub limit: Option<usize>,
}

#[derive(Deserialize, JsonSchema, Default)]
pub struct AllArgs {
    /// Skip this many, for paging. Defaults to 0.
    pub offset: Option<usize>,
    /// At most this many. Defaults to 200.
    pub limit: Option<usize>,
}

#[derive(Deserialize, JsonSchema)]
pub struct IdArgs {
    pub id: String,
}

#[derive(Deserialize, JsonSchema, Default)]
pub struct Fields {
    pub first_name: Option<String>,
    pub middle_name: Option<String>,
    pub last_name: Option<String>,
    pub nickname: Option<String>,
    pub company: Option<String>,
    pub job_title: Option<String>,
    pub department: Option<String>,
    /// True for a company's card rather than a person's.
    pub is_company: Option<bool>,
    /// YYYY-MM-DD, or --MM-DD without a year.
    pub birthday: Option<String>,
    pub notes: Option<String>,
    /// Replaces all email addresses when given.
    pub emails: Option<Vec<Labeled>>,
    /// Replaces all phone numbers when given.
    pub phones: Option<Vec<Labeled>>,
    /// Replaces all web addresses when given.
    pub urls: Option<Vec<Labeled>>,
}

#[derive(Deserialize, JsonSchema)]
pub struct UpdateArgs {
    pub id: String,
    /// The fields to change. An empty string clears a text field.
    #[serde(flatten)]
    pub fields: Fields,
}

fn apply(p: &mut Person, f: Fields) {
    let set = |slot: &mut Option<String>, v: Option<String>| {
        if let Some(v) = v {
            *slot = Some(v.trim().to_string()).filter(|s| !s.is_empty());
        }
    };
    set(&mut p.first_name, f.first_name);
    set(&mut p.middle_name, f.middle_name);
    set(&mut p.last_name, f.last_name);
    set(&mut p.nickname, f.nickname);
    set(&mut p.company, f.company);
    set(&mut p.job_title, f.job_title);
    set(&mut p.department, f.department);
    set(&mut p.birthday, f.birthday);
    set(&mut p.notes, f.notes);
    if let Some(c) = f.is_company {
        p.is_company = c;
    }
    let replace = |p: &mut Person, kind: &str, items: Option<Vec<Labeled>>| {
        if let Some(items) = items {
            p.methods.retain(|m| m.kind != kind);
            p.methods.extend(methods(kind, &items));
        }
    };
    replace(p, "email", f.emails);
    replace(p, "phone", f.phones);
    replace(p, "url", f.urls);
}

impl Tools {
    async fn book(&self, fresh: bool) -> Result<Arc<quince_mobile::Book>, String> {
        if !fresh {
            let cached = self.state.icloud.contacts.lock().unwrap_or_else(|e| e.into_inner()).clone();
            if let Some((at, book)) = cached {
                if at.elapsed() < FRESH {
                    return Ok(book);
                }
            }
        }
        let read = self.state.icloud.call(|a| a.contacts_read(true)).await?;
        let book = match read {
            BookRead::Read { book, .. } => Arc::new(book),
            BookRead::Unchanged => return Err("The address book couldn't be read.".into()),
        };
        *self.state.icloud.contacts.lock().unwrap_or_else(|e| e.into_inner()) =
            Some((Instant::now(), book.clone()));
        Ok(book)
    }

    async fn person(&self, id: &str) -> Result<(Person, Vec<(String, String)>), String> {
        let book = self.book(false).await?;
        let lists = book.lists.iter().map(|l| (l.guid.clone(), l.name.clone())).collect();
        book.people
            .iter()
            .find(|p| p.guid == id)
            .cloned()
            .map(|p| (p, lists))
            .ok_or_else(|| format!("No contact has the id {id}. Search for it first."))
    }

    async fn send_card(&self, change: PhoneCard) -> Result<String, String> {
        let guid = change.guid.clone();
        let settled = self
            .state
            .icloud
            .call(move |a| a.contacts_send(vec![change], Vec::new()))
            .await?;
        // Read again next time, so the change shows.
        *self.state.icloud.contacts.lock().unwrap_or_else(|e| e.into_inner()) = None;
        match settled.into_iter().find(|s| s.guid == guid).map(|s| s.state) {
            Some(SendState::Refused { reason }) => Err(format!("Apple turned the change down: {reason}")),
            Some(SendState::Waiting) => Ok("Saved. It will be sent to iCloud when it can be reached.".into()),
            _ => Ok("Saved to iCloud.".into()),
        }
    }
}

#[tool_router(router = contacts_router, vis = "pub(super)")]
impl Tools {
    #[tool(
        description = "Finds contacts whose name, company, email address or phone number contains every word given.",
        annotations(read_only_hint = true)
    )]
    async fn contacts_search(&self, Parameters(a): Parameters<SearchArgs>) -> Out {
        let book = self.book(false).await?;
        let words: Vec<String> = a.query.split_whitespace().map(str::to_lowercase).collect();
        let digits = |s: &str| s.chars().filter(char::is_ascii_digit).collect::<String>();
        let out: Vec<Summary> = book
            .people
            .iter()
            .filter(|p| {
                let mut hay = format!(
                    "{} {} {}",
                    name_of(p),
                    p.company.as_deref().unwrap_or(""),
                    p.nickname.as_deref().unwrap_or("")
                );
                for m in &p.methods {
                    hay.push(' ');
                    hay.push_str(&m.value);
                    if m.kind == "phone" {
                        hay.push(' ');
                        hay.push_str(&digits(&m.value));
                    }
                }
                let hay = hay.to_lowercase();
                words.iter().all(|w| hay.contains(w.as_str()))
            })
            .take(a.limit.unwrap_or(25).min(500))
            .map(summary)
            .collect();
        json(&out)
    }

    #[tool(
        description = "Lists contacts by name with their main email addresses and phone numbers, a page at a time.",
        annotations(read_only_hint = true)
    )]
    async fn contacts_get_all(&self, Parameters(a): Parameters<AllArgs>) -> Out {
        let book = self.book(false).await?;
        let mut all: Vec<Summary> = book.people.iter().map(summary).collect();
        all.sort_by_key(|s| s.name.to_lowercase());
        let total = all.len();
        let offset = a.offset.unwrap_or(0);
        let page: Vec<Summary> = all.into_iter().skip(offset).take(a.limit.unwrap_or(200).min(1000)).collect();
        json(&serde_json::json!({ "total": total, "offset": offset, "contacts": page }))
    }

    #[tool(description = "Gets one contact's full card.", annotations(read_only_hint = true))]
    async fn contacts_get(&self, Parameters(a): Parameters<IdArgs>) -> Out {
        let (p, lists) = self.person(&a.id).await?;
        json(&card(&p, &lists))
    }

    #[tool(description = "Creates a contact.", annotations(destructive_hint = false))]
    async fn contacts_create(&self, Parameters(f): Parameters<Fields>) -> Out {
        let mut p = blank_person();
        apply(&mut p, f);
        if p.first_name.is_none() && p.last_name.is_none() && p.company.is_none() {
            return Err("A contact needs a first name, last name or company.".into());
        }
        let guid = uuid_upper();
        p.guid = guid.clone();
        let said = self
            .send_card(PhoneCard {
                kind: ChangeKind::Create,
                guid: guid.clone(),
                person: Some(p.clone()),
                base: None,
                photo: None,
            })
            .await?;
        json(&serde_json::json!({ "result": said, "contact": card(&p, &[]) }))
    }

    #[tool(
        description = "Changes a contact. Only the fields given change; emails, phones and urls, when given, replace the old ones.",
        annotations(destructive_hint = false)
    )]
    async fn contacts_update(&self, Parameters(a): Parameters<UpdateArgs>) -> Out {
        let (base, lists) = self.person(&a.id).await?;
        let mut p = base.clone();
        apply(&mut p, a.fields);
        let shown = card(&p, &lists);
        let said = self
            .send_card(PhoneCard {
                kind: ChangeKind::Update,
                guid: base.guid.clone(),
                person: Some(p),
                base: Some(base),
                photo: None,
            })
            .await?;
        json(&serde_json::json!({ "result": said, "contact": shown }))
    }

    #[tool(description = "Deletes a contact. This can't be undone.", annotations(destructive_hint = true))]
    async fn contacts_delete(&self, Parameters(a): Parameters<IdArgs>) -> Out {
        let (base, _) = self.person(&a.id).await?;
        let name = name_of(&base);
        let said = self
            .send_card(PhoneCard {
                kind: ChangeKind::Delete,
                guid: base.guid.clone(),
                person: None,
                base: Some(base),
                photo: None,
            })
            .await?;
        Ok(format!("Deleted {name}. {said}"))
    }
}

fn blank_person() -> Person {
    Person {
        guid: String::new(),
        etag: None,
        first_name: None,
        middle_name: None,
        last_name: None,
        company: None,
        is_company: false,
        birthday: None,
        notes: None,
        methods: Vec::new(),
        prefix: None,
        suffix: None,
        nickname: None,
        phonetic_first_name: None,
        phonetic_last_name: None,
        job_title: None,
        department: None,
        groups: Vec::new(),
        photo: None,
        addresses: None,
    }
}

fn uuid_upper() -> String {
    let b: [u8; 16] = rand::random();
    let h: String = b.iter().map(|x| format!("{x:02X}")).collect();
    format!("{}-{}-4{}-{}-{}", &h[0..8], &h[8..12], &h[13..16], &h[16..20], &h[20..32])
}
