//! iCloud Photos: the library as synced on the server, searched by words, dates, albums and
//! place, with pictures passed to the client as images it can look at.

use super::{json, time, Out, Tools};
use base64::Engine;
use futures::StreamExt;
use quince_core::photos::{After, Kind, Order, OrderBy, Photo, Source, View};
use quince_mobile::PSize;
use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::{CallToolResult, ContentBlock as Content};
use rmcp::{tool, tool_router};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};

const DEFAULT_LIMIT: usize = 50;
const MAX_LIMIT: usize = 200;
/// Photos looked through in one search before it answers with what it found and a cursor.
const SCAN_LIMIT: usize = 25_000;
/// Photos read from the library at a time while searching.
const PAGE: usize = 500;
/// The longer side of a small picture: enough to tell what a photo shows.
const SMALL_SIDE: u32 = 512;
/// The longer side of a large picture: the most a model takes in before shrinking it itself.
const LARGE_SIDE: u32 = 1568;
const MAX_SMALL: usize = 16;
const MAX_LARGE: usize = 4;
/// Apple's medium picture is used for a large one when it is at least this long; a smaller one
/// gives way to the full picture.
const MEDIUM_ENOUGH: u32 = 1400;
/// The full picture is only decoded up to this many pixels, so a huge photo can't use up the
/// server's memory. Above it, the medium picture stands.
const MOST_PIXELS: i64 = 30_000_000;

#[derive(Deserialize, JsonSchema, Clone, Copy, PartialEq, Eq, Debug)]
#[serde(rename_all = "snake_case")]
pub enum PhotoView {
    Library,
    Favorites,
    Videos,
    Screenshots,
    Panoramas,
    Portraits,
    RecentlyAdded,
}

#[derive(Deserialize, JsonSchema, Clone, Copy, Debug)]
pub struct Near {
    pub latitude: f64,
    pub longitude: f64,
    /// How far from the point, in kilometers. Defaults to 1.
    pub radius_km: Option<f64>,
}

#[derive(Deserialize, JsonSchema, Default)]
pub struct SearchArgs {
    /// Words to find in a photo's file name, title, caption or keywords, or the year or month it
    /// was taken, such as 2025 or march. Every word must match. Apple doesn't say what a picture
    /// shows, so a word like beach only finds photos someone titled, captioned or tagged that
    /// way. To see what photos show, pass their ids to photos_view.
    pub query: Option<String>,
    /// Only photos taken at or after this time, in ISO 8601, such as 2026-06-01 or
    /// 2026-06-01T18:00.
    pub from: Option<String>,
    /// Only photos taken at or before this time. A date alone means the end of that day.
    pub to: Option<String>,
    /// Only photos in this album, by its id from photos_list_albums.
    pub album_id: Option<String>,
    /// Only photos in this shared album, by its id from photos_list_albums.
    pub shared_album_id: Option<String>,
    /// Only one of Photos' own collections. Defaults to library: every photo and video that
    /// isn't hidden or deleted. recently_added is ordered by when photos came into the library.
    pub view: Option<PhotoView>,
    /// Only photos taken near this point. Photos without a location are left out.
    pub near: Option<Near>,
    /// Oldest first instead of newest first. Albums keep their own order.
    pub oldest_first: Option<bool>,
    /// At most this many photos. Defaults to 50, at most 200.
    pub limit: Option<usize>,
    /// The next_cursor from an earlier search with the same filters, to carry on from there.
    pub cursor: Option<String>,
}

#[derive(Deserialize, JsonSchema, Default)]
pub struct OverviewArgs {
    /// Count by month within this year instead of by year.
    pub year: Option<i16>,
}

#[derive(Deserialize, JsonSchema, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum PictureSize {
    /// 512 pixels on the longer side: enough to tell what a photo shows.
    Small,
    /// 1568 pixels on the longer side: for reading text or seeing detail.
    Large,
}

#[derive(Deserialize, JsonSchema)]
pub struct ViewArgs {
    /// The photos' ids, from photos_search. Up to 16 small or 4 large.
    pub ids: Vec<String>,
    /// Defaults to large for one photo and small for several. A video shows as its poster frame.
    pub size: Option<PictureSize>,
}

#[derive(Serialize, Debug, PartialEq)]
struct Location {
    latitude: f64,
    longitude: f64,
}

#[derive(Serialize, Debug)]
struct PhotoOut {
    id: String,
    taken: String,
    kind: &'static str,
    width: i64,
    height: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    duration_seconds: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    filename: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    caption: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    keywords: Vec<String>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    favorite: bool,
    #[serde(skip_serializing_if = "is_zero")]
    stars: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    location: Option<Location>,
    /// How many photos its burst holds, when it is one.
    #[serde(skip_serializing_if = "Option::is_none")]
    burst_of: Option<i64>,
}

fn is_zero(n: &i64) -> bool {
    *n == 0
}

fn round5(x: f64) -> f64 {
    (x * 100_000.0).round() / 100_000.0
}

fn photo_out(p: Photo, tz: &jiff::tz::TimeZone) -> PhotoOut {
    PhotoOut {
        taken: time::iso(p.taken_at, tz),
        kind: match p.kind {
            Kind::Image => "photo",
            Kind::Video => "video",
            Kind::Live => "live_photo",
        },
        width: p.width,
        height: p.height,
        duration_seconds: p.duration.map(|d| (d * 10.0).round() / 10.0),
        filename: p.filename,
        title: p.title.filter(|t| !t.trim().is_empty()),
        caption: p.caption.filter(|t| !t.trim().is_empty()),
        keywords: p.keywords,
        favorite: p.favorite,
        stars: p.rating,
        location: match (p.latitude, p.longitude) {
            (Some(la), Some(lo)) if la != 0.0 || lo != 0.0 => Some(Location {
                latitude: round5(la),
                longitude: round5(lo),
            }),
            _ => None,
        },
        burst_of: p.burst.as_ref().and(Some(p.burst_count)).filter(|n| *n > 1),
        id: p.id,
    }
}

/// Kilometers between two points on the Earth's surface.
fn distance_km(a: (f64, f64), b: (f64, f64)) -> f64 {
    let (la1, lo1, la2, lo2) = (
        a.0.to_radians(),
        a.1.to_radians(),
        b.0.to_radians(),
        b.1.to_radians(),
    );
    let h = ((la2 - la1) / 2.0).sin().powi(2)
        + la1.cos() * la2.cos() * ((lo2 - lo1) / 2.0).sin().powi(2);
    2.0 * 6371.0 * h.sqrt().asin()
}

/// The end of a range: a date alone means the last second of that day.
fn range_end(s: &str, tz: &jiff::tz::TimeZone) -> Result<i64, String> {
    if let Ok(d) = time::parse_date(s) {
        let next = d.tomorrow().map_err(|e| e.to_string())?;
        return Ok(time::midnight(next, tz)? - 1);
    }
    time::parse(s, tz)
}

fn encode_cursor(a: &After) -> String {
    format!("{}:{}", a.key, a.id)
}

fn decode_cursor(s: &str) -> Result<After, String> {
    let bad = || "That cursor isn't one photos_search gave.".to_string();
    let (key, id) = s.split_once(':').ok_or_else(bad)?;
    Ok(After {
        key: key.parse().map_err(|_| bad())?,
        id: id.to_string(),
    })
}

/// What a source's pages are ordered by, which decides where a range can start and stop.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Keyed {
    /// By when taken, newest first.
    TakenNewest,
    /// By when taken, oldest first.
    TakenOldest,
    /// By when added to the library.
    Added,
    /// An order of its own: an album's.
    Own,
}

/// A search worked out from its arguments: where the photos come from and how to filter them.
struct Plan {
    source: Source,
    order: Option<Order>,
    keyed: Keyed,
    /// Only these ids, found by the words typed, when the words narrow another source.
    words: Option<String>,
    from: Option<i64>,
    to: Option<i64>,
    near: Option<Near>,
}

impl Plan {
    fn new(a: &SearchArgs, tz: &jiff::tz::TimeZone) -> Result<Self, String> {
        let from = a.from.as_deref().map(|s| time::parse(s, tz)).transpose()?;
        let to = a.to.as_deref().map(|s| range_end(s, tz)).transpose()?;
        if let (Some(f), Some(t)) = (from, to) {
            if f > t {
                return Err("from is after to.".into());
            }
        }
        if let Some(n) = a.near {
            if !(-90.0..=90.0).contains(&n.latitude) || !(-180.0..=180.0).contains(&n.longitude) {
                return Err(
                    "near needs a latitude from -90 to 90 and a longitude from -180 to 180.".into(),
                );
            }
            if n.radius_km.is_some_and(|r| r <= 0.0 || !r.is_finite()) {
                return Err("radius_km must be more than 0.".into());
            }
        }
        let chosen = [
            a.album_id.is_some(),
            a.shared_album_id.is_some(),
            a.view.is_some(),
        ]
        .iter()
        .filter(|b| **b)
        .count();
        if chosen > 1 {
            return Err("Choose at most one of album_id, shared_album_id and view.".into());
        }
        let words = a
            .query
            .as_deref()
            .map(str::trim)
            .filter(|q| !q.is_empty())
            .map(str::to_string);
        let oldest = a.oldest_first.unwrap_or(false);
        let taken = Some(Order {
            by: OrderBy::Taken,
            oldest,
        });
        let taken_keyed = if oldest {
            Keyed::TakenOldest
        } else {
            Keyed::TakenNewest
        };
        let (source, order, keyed, words) = if let Some(id) = &a.album_id {
            (Source::Album(id.clone()), None, Keyed::Own, words)
        } else if let Some(zone) = &a.shared_album_id {
            (Source::Shared(zone.clone()), None, Keyed::Own, words)
        } else {
            match a.view.unwrap_or(PhotoView::Library) {
                PhotoView::RecentlyAdded => (
                    Source::View(View::Recents),
                    Some(Order {
                        by: OrderBy::Added,
                        oldest,
                    }),
                    Keyed::Added,
                    words,
                ),
                // Words alone are searched through the library's own index, newest first.
                PhotoView::Library if a.view.is_none() && !oldest && words.is_some() => (
                    Source::Query(words.clone().unwrap_or_default()),
                    None,
                    Keyed::TakenNewest,
                    None,
                ),
                v => {
                    let view = match v {
                        PhotoView::Favorites => View::Favorites,
                        PhotoView::Videos => View::Videos,
                        PhotoView::Screenshots => View::Screenshots,
                        PhotoView::Panoramas => View::Panoramas,
                        PhotoView::Portraits => View::Portrait,
                        _ => View::Library,
                    };
                    (Source::View(view), taken, taken_keyed, words)
                }
            }
        };
        Ok(Self {
            source,
            order,
            keyed,
            words,
            from,
            to,
            near: a.near,
        })
    }

    /// Where the first page starts when no cursor is given: a range's near end, for a source
    /// ordered by when taken, so the photos before it are never read.
    fn start(&self) -> Option<After> {
        let at = |key| After {
            key,
            id: String::new(),
        };
        match self.keyed {
            Keyed::TakenNewest => self.to.map(at),
            Keyed::TakenOldest => self.from.map(at),
            Keyed::Added | Keyed::Own => None,
        }
    }

    /// Past the range's far end, for a source ordered by when taken: nothing after it can match.
    fn past(&self, p: &Photo) -> bool {
        match self.keyed {
            Keyed::TakenNewest => self.from.is_some_and(|f| p.taken_at < f),
            Keyed::TakenOldest => self.to.is_some_and(|t| p.taken_at > t),
            Keyed::Added | Keyed::Own => false,
        }
    }

    fn key(&self, p: &Photo) -> i64 {
        match self.keyed {
            Keyed::Added => p.added_at.unwrap_or(p.taken_at),
            _ => p.taken_at,
        }
    }

    fn matches(&self, p: &Photo, ids: Option<&HashSet<String>>) -> bool {
        if self.from.is_some_and(|f| p.taken_at < f) || self.to.is_some_and(|t| p.taken_at > t) {
            return false;
        }
        if ids.is_some_and(|ids| !ids.contains(&p.id)) {
            return false;
        }
        if let Some(n) = self.near {
            let (Some(la), Some(lo)) = (p.latitude, p.longitude) else {
                return false;
            };
            if la == 0.0 && lo == 0.0 {
                return false;
            }
            if distance_km((n.latitude, n.longitude), (la, lo)) > n.radius_km.unwrap_or(1.0) {
                return false;
            }
        }
        true
    }
}

struct Found {
    photos: Vec<Photo>,
    /// Where to carry on, when there may be more.
    next: Option<After>,
    /// Stopped after looking through as many photos as one search may.
    scanned_out: bool,
}

/// Pages read from `page` until `limit` photos match, the source ends, or the range is passed.
fn scan(
    plan: &Plan,
    ids: Option<&HashSet<String>>,
    start: Option<After>,
    limit: usize,
    scan_limit: usize,
    mut page: impl FnMut(Option<&After>) -> quince_core::Result<Vec<Photo>>,
) -> quince_core::Result<Found> {
    let mut after = start;
    let mut photos = Vec::new();
    let mut looked = 0;
    loop {
        let got = page(after.as_ref())?;
        if got.is_empty() {
            return Ok(Found {
                photos,
                next: None,
                scanned_out: false,
            });
        }
        for p in got {
            if plan.past(&p) {
                return Ok(Found {
                    photos,
                    next: None,
                    scanned_out: false,
                });
            }
            looked += 1;
            after = Some(After {
                key: plan.key(&p),
                id: p.id.clone(),
            });
            if plan.matches(&p, ids) {
                photos.push(p);
                if photos.len() >= limit {
                    return Ok(Found {
                        photos,
                        next: after,
                        scanned_out: false,
                    });
                }
            }
            if looked >= scan_limit {
                return Ok(Found {
                    photos,
                    next: after,
                    scanned_out: true,
                });
            }
        }
    }
}

#[derive(Serialize)]
struct SearchOut {
    photos: Vec<PhotoOut>,
    #[serde(skip_serializing_if = "Option::is_none")]
    next_cursor: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    note: Option<String>,
}

#[derive(Serialize)]
struct Period {
    period: String,
    photos: i64,
    videos: i64,
}

#[derive(Serialize)]
struct Overview {
    counts: BTreeMap<&'static str, i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    first_taken: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    last_taken: Option<String>,
    /// By year, or by month within the year asked for.
    taken: Vec<Period>,
    albums: usize,
    shared_albums: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    note: Option<String>,
}

#[derive(Serialize)]
struct AlbumOut {
    id: String,
    name: String,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    folder: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    folder_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    photos: Option<i64>,
}

#[derive(Serialize)]
struct SharedAlbumOut {
    id: String,
    title: Option<String>,
    photos: i64,
    /// Made by this account, rather than joined.
    owned: bool,
}

#[derive(Serialize)]
struct Albums {
    albums: Vec<AlbumOut>,
    shared_albums: Vec<SharedAlbumOut>,
}

fn view_name(v: View) -> Option<&'static str> {
    Some(match v {
        View::Library => "library",
        View::Favorites => "favorites",
        View::Videos => "videos",
        View::Screenshots => "screenshots",
        View::Panoramas => "panoramas",
        View::Portrait => "portraits",
        View::Rated => "rated",
        View::RecentlyDeleted => "recently_deleted",
        View::Recents | View::Hidden => return None,
    })
}

/// Counts of photos and videos by year, or by month within `year`, from when each was taken.
fn by_period(
    keys: &[i64],
    marks: &[u8],
    year: Option<i16>,
    tz: &jiff::tz::TimeZone,
) -> Vec<Period> {
    let mut counts: BTreeMap<String, (i64, i64)> = BTreeMap::new();
    for (key, mark) in keys.iter().zip(marks) {
        let Ok(t) = jiff::Timestamp::from_second(*key) else {
            continue;
        };
        let d = t.to_zoned(tz.clone()).date();
        let period = match year {
            Some(y) if d.year() != y => continue,
            Some(_) => format!("{:04}-{:02}", d.year(), d.month()),
            None => format!("{:04}", d.year()),
        };
        let c = counts.entry(period).or_default();
        if mark & 0b11 == 1 {
            c.1 += 1;
        } else {
            c.0 += 1;
        }
    }
    counts
        .into_iter()
        .map(|(period, (photos, videos))| Period {
            period,
            photos,
            videos,
        })
        .collect()
}

fn mime_of(bytes: &[u8]) -> &'static str {
    if bytes.starts_with(b"\x89PNG") {
        "image/png"
    } else {
        "image/jpeg"
    }
}

impl Tools {
    fn photos_note(&self) -> Option<String> {
        let st = self.state.icloud.status();
        if st.photos_preparing {
            Some("Apple is still preparing iCloud Photos for access from the web, which can take \
                  hours the first time. Photos will appear once it's done, with nothing to do \
                  meanwhile.".into())
        } else if st.photos_loading {
            Some("iCloud Photos is still being read on the server, so some photos may be missing for now.".into())
        } else if st.photos.is_none() && st.last_sync.is_none() {
            Some("iCloud Photos hasn't synced on the server yet.".into())
        } else {
            None
        }
    }

    /// One picture of a photo, at `size`, as an image to pass on: Apple's own rendition made
    /// the size asked for.
    async fn picture(
        &self,
        p: &Photo,
        size: PictureSize,
    ) -> Result<Option<(Vec<u8>, &'static str)>, String> {
        let dir = self.state.paths.root.join("staging");
        std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        let fetch = |which: PSize| {
            let path = dir.join(format!(
                "photo-{}-{}",
                std::process::id(),
                rand::random::<u64>()
            ));
            let (id, at) = (p.id.clone(), path.to_string_lossy().to_string());
            async move {
                let got = self
                    .state
                    .icloud
                    .call(move |a| a.photo_file(id, which, at))
                    .await;
                let bytes = match got {
                    Ok(true) => std::fs::read(&path).map(Some).map_err(|e| e.to_string()),
                    Ok(false) => Ok(None),
                    Err(e) => Err(e),
                };
                let _ = std::fs::remove_file(&path);
                bytes
            }
        };
        let (bytes, side) = match size {
            PictureSize::Small => (fetch(PSize::Thumb).await?, SMALL_SIDE),
            PictureSize::Large => {
                let medium = fetch(PSize::Medium).await?;
                let short = medium
                    .as_deref()
                    .and_then(quince_media::long_side)
                    .is_none_or(|l| l < MEDIUM_ENOUGH);
                let full = if short && p.width.saturating_mul(p.height) <= MOST_PIXELS {
                    fetch(PSize::Full).await.ok().flatten()
                } else {
                    None
                };
                (full.or(medium), LARGE_SIDE)
            }
        };
        let Some(bytes) = bytes else {
            return Ok(None);
        };
        let fitted = tokio::task::spawn_blocking(move || match quince_media::fit(&bytes, side) {
            Ok(Some(smaller)) => smaller,
            _ => bytes,
        })
        .await
        .map_err(|e| e.to_string())?;
        let mime = mime_of(&fitted);
        Ok(Some((fitted, mime)))
    }
}

#[tool_router(router = photos_router, vis = "pub(super)")]
impl Tools {
    #[tool(
        description = "Gives an overview of iCloud Photos: how many photos and videos there \
        are in each collection, when the first and last were taken, how many were taken each \
        year or each month of one year, and how many albums there are.",
        annotations(read_only_hint = true)
    )]
    async fn photos_overview(&self, Parameters(a): Parameters<OverviewArgs>) -> Out {
        let tz = self.state.tz.clone();
        let (counts, index, albums, shared) = self
            .state
            .icloud
            .call(|acc| {
                acc.library_read(|l| {
                    Ok((
                        l.photo_counts()?,
                        l.photo_index(&Source::View(View::Library), None)?,
                        l.albums()?.into_iter().filter(|a| !a.folder).count(),
                        l.shared_albums()?.len(),
                    ))
                })
            })
            .await?;
        json(&Overview {
            counts: counts
                .into_iter()
                .filter_map(|(v, n)| view_name(v).map(|name| (name, n)))
                .collect(),
            first_taken: index.first.map(|t| time::iso(t, &tz)),
            last_taken: index.last.map(|t| time::iso(t, &tz)),
            taken: by_period(&index.keys, &index.marks, a.year, &tz),
            albums,
            shared_albums: shared,
            note: self.photos_note(),
        })
    }

    #[tool(
        description = "Lists the albums in iCloud Photos with how many photos each holds, and \
        the shared albums this account made or joined. Folders of albums are listed too, and \
        each album says which folder it is in.",
        annotations(read_only_hint = true)
    )]
    async fn photos_list_albums(&self) -> Out {
        let (albums, shared) = self
            .state
            .icloud
            .call(|acc| acc.library_read(|l| Ok((l.albums_counted()?, l.shared_albums()?))))
            .await?;
        json(&Albums {
            albums: albums
                .into_iter()
                .map(|(a, n, _)| AlbumOut {
                    photos: (!a.folder).then_some(n),
                    id: a.id,
                    name: a.name,
                    folder: a.folder,
                    folder_id: a.parent,
                })
                .collect(),
            shared_albums: shared
                .into_iter()
                .map(|s| SharedAlbumOut {
                    owned: s.owned(),
                    id: s.zone,
                    title: s.title,
                    photos: s.count,
                })
                .collect(),
        })
    }

    #[tool(
        description = "Finds photos and videos in iCloud Photos by when they were taken, words \
        in their name, title, caption or keywords, an album, a collection such as favorites or \
        screenshots, or how near to a place they were taken. Returns each one's id, time, size, \
        location and descriptions, newest first. Apple doesn't describe what a picture shows, \
        so to see photos, pass their ids to photos_view. For a place, give its latitude and \
        longitude in near.",
        annotations(read_only_hint = true)
    )]
    async fn photos_search(&self, Parameters(a): Parameters<SearchArgs>) -> Out {
        let tz = self.state.tz.clone();
        let plan = Plan::new(&a, &tz)?;
        let limit = a.limit.unwrap_or(DEFAULT_LIMIT).clamp(1, MAX_LIMIT);
        let start = match a.cursor.as_deref() {
            Some(c) => Some(decode_cursor(c)?),
            None => plan.start(),
        };
        let found = self
            .state
            .icloud
            .call(move |acc| {
                acc.library_read(|l| {
                    let ids = match &plan.words {
                        Some(w) => Some(
                            l.photo_index(&Source::Query(w.clone()), None)?
                                .ids
                                .into_iter()
                                .collect::<HashSet<_>>(),
                        ),
                        None => None,
                    };
                    scan(&plan, ids.as_ref(), start, limit, SCAN_LIMIT, |after| {
                        l.photo_page(&plan.source, plan.order, after, PAGE)
                    })
                })
            })
            .await?;
        let mut note = self.photos_note();
        if found.scanned_out {
            note = Some(format!(
                "Looked through {SCAN_LIMIT} photos without filling the list. Pass next_cursor \
                 to keep looking, or narrow the search with from and to."
            ));
        }
        json(&SearchOut {
            photos: found
                .photos
                .into_iter()
                .map(|p| photo_out(p, &tz))
                .collect(),
            next_cursor: found.next.as_ref().map(encode_cursor),
            note,
        })
    }

    #[tool(
        description = "Shows photos from iCloud Photos as images, so their contents can be \
        seen, with each one's details. Takes ids from photos_search: up to 16 at small size to \
        look through many, or up to 4 at large size to read text or see detail. A video shows \
        as its poster frame.",
        annotations(read_only_hint = true)
    )]
    async fn photos_view(
        &self,
        Parameters(a): Parameters<ViewArgs>,
    ) -> Result<CallToolResult, String> {
        let mut ids: Vec<String> = Vec::new();
        for id in a.ids {
            if !ids.contains(&id) {
                ids.push(id);
            }
        }
        if ids.is_empty() {
            return Err("Give at least one photo id from photos_search.".into());
        }
        let size = a.size.unwrap_or(if ids.len() == 1 {
            PictureSize::Large
        } else {
            PictureSize::Small
        });
        let most = if size == PictureSize::Large {
            MAX_LARGE
        } else {
            MAX_SMALL
        };
        if ids.len() > most {
            return Err(match size {
                PictureSize::Large => {
                    format!("At most {MAX_LARGE} photos can be shown large at once.")
                }
                PictureSize::Small => format!("At most {MAX_SMALL} photos can be shown at once."),
            });
        }
        let wanted = ids.clone();
        let photos = self
            .state
            .icloud
            .call(move |acc| acc.library_read(|l| l.photos_by_ids(&wanted)))
            .await?;
        let tz = self.state.tz.clone();
        let mut shown = Vec::new();
        let mut missing = Vec::new();
        for id in &ids {
            match photos.iter().find(|p| &p.id == id) {
                Some(p) if p.hidden => missing.push(format!("{id} is hidden in Photos.")),
                Some(p) => shown.push(p.clone()),
                None => missing.push(format!("{id} isn't in iCloud Photos.")),
            }
        }
        // A few at a time: each is its own download from Apple.
        let pictures: Vec<_> = futures::stream::iter(shown.clone())
            .map(|p| async move { self.picture(&p, size).await })
            .buffered(if size == PictureSize::Large { 2 } else { 4 })
            .collect()
            .await;
        let mut content = Vec::new();
        for (p, picture) in shown.into_iter().zip(pictures) {
            let id = p.id.clone();
            let details = serde_json::to_string(&photo_out(p, &tz)).map_err(|e| e.to_string())?;
            match picture {
                Ok(Some((bytes, mime))) => {
                    content.push(Content::text(details));
                    content.push(Content::image(
                        base64::engine::general_purpose::STANDARD.encode(&bytes),
                        mime,
                    ));
                }
                Ok(None) => missing.push(format!("Apple has no picture of {id} at this size.")),
                Err(e) => missing.push(format!("{id} couldn't be fetched: {e}")),
            }
        }
        if content.is_empty() {
            return Err(missing.join(" "));
        }
        if !missing.is_empty() {
            content.push(Content::text(missing.join(" ")));
        }
        Ok(CallToolResult::success(content))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn photo(id: &str, taken: i64) -> Photo {
        Photo {
            id: id.into(),
            master: format!("m{id}"),
            taken_at: taken,
            added_at: None,
            kind: Kind::Image,
            width: 4032,
            height: 3024,
            duration: None,
            filename: None,
            size: None,
            uti: None,
            favorite: false,
            hidden: false,
            deleted: false,
            deleted_at: None,
            expunge_at: None,
            title: None,
            caption: None,
            rating: 0,
            keywords: Vec::new(),
            latitude: None,
            longitude: None,
            rendered: 0,
            subtype: 0,
            burst: None,
            burst_pick: false,
            burst_count: 0,
            live_size: None,
            change_tag: None,
        }
    }

    /// A source of `photos` newest first, paged as the library pages a keyset source.
    fn pager(
        photos: Vec<Photo>,
        reads: &std::cell::Cell<usize>,
    ) -> impl FnMut(Option<&After>) -> quince_core::Result<Vec<Photo>> + '_ {
        move |after| {
            reads.set(reads.get() + 1);
            Ok(photos
                .iter()
                .filter(|p| match after {
                    None => true,
                    Some(a) => p.taken_at < a.key || (p.taken_at == a.key && p.id > a.id),
                })
                .take(3)
                .cloned()
                .collect())
        }
    }

    fn utc() -> jiff::tz::TimeZone {
        jiff::tz::TimeZone::UTC
    }

    #[test]
    fn a_range_starts_and_stops_at_its_ends() {
        let all: Vec<Photo> = (0..20)
            .rev()
            .map(|i| photo(&format!("p{i:02}"), i * 100))
            .collect();
        let args = SearchArgs {
            from: Some("1970-01-01T00:05:00Z".into()),
            to: Some("1970-01-01T00:15:00Z".into()),
            ..Default::default()
        };
        let plan = Plan::new(&args, &utc()).unwrap();
        let reads = std::cell::Cell::new(0);
        let found = scan(&plan, None, plan.start(), 50, 1000, pager(all, &reads)).unwrap();
        let taken: Vec<i64> = found.photos.iter().map(|p| p.taken_at).collect();
        assert_eq!(taken, vec![900, 800, 700, 600, 500, 400, 300]);
        assert!(found.next.is_none());
        // Started at the range's end, not the newest photo, and stopped past its start.
        assert!(reads.get() <= 4, "read {} pages", reads.get());
    }

    #[test]
    fn a_full_page_gives_a_cursor_that_carries_on() {
        let all: Vec<Photo> = (0..10)
            .rev()
            .map(|i| photo(&format!("p{i}"), i * 10))
            .collect();
        let plan = Plan::new(&SearchArgs::default(), &utc()).unwrap();
        let reads = std::cell::Cell::new(0);
        let first = scan(&plan, None, None, 4, 1000, pager(all.clone(), &reads)).unwrap();
        assert_eq!(first.photos.len(), 4);
        let cursor = encode_cursor(first.next.as_ref().unwrap());
        let second = scan(
            &plan,
            None,
            Some(decode_cursor(&cursor).unwrap()),
            4,
            1000,
            pager(all, &reads),
        )
        .unwrap();
        let ids: Vec<&str> = second.photos.iter().map(|p| p.id.as_str()).collect();
        assert_eq!(ids, vec!["p5", "p4", "p3", "p2"]);
    }

    #[test]
    fn places_and_words_narrow_the_photos() {
        let mut paris = photo("paris", 300);
        (paris.latitude, paris.longitude) = (Some(48.8584), Some(2.2945));
        let mut versailles = photo("versailles", 200);
        (versailles.latitude, versailles.longitude) = (Some(48.8049), Some(2.1204));
        let nowhere = photo("nowhere", 100);
        let all = vec![paris, versailles, nowhere];
        let args = SearchArgs {
            near: Some(Near {
                latitude: 48.8566,
                longitude: 2.3522,
                radius_km: Some(8.0),
            }),
            ..Default::default()
        };
        let plan = Plan::new(&args, &utc()).unwrap();
        let reads = std::cell::Cell::new(0);
        let found = scan(&plan, None, None, 50, 1000, pager(all.clone(), &reads)).unwrap();
        assert_eq!(found.photos.len(), 1);
        assert_eq!(found.photos[0].id, "paris");
        let wider = Plan {
            near: Some(Near {
                latitude: 48.8566,
                longitude: 2.3522,
                radius_km: Some(25.0),
            }),
            ..plan
        };
        let ids: HashSet<String> = ["versailles".to_string()].into();
        let found = scan(&wider, Some(&ids), None, 50, 1000, pager(all, &reads)).unwrap();
        assert_eq!(found.photos.len(), 1);
        assert_eq!(found.photos[0].id, "versailles");
    }

    #[test]
    fn a_long_search_stops_with_a_cursor() {
        let all: Vec<Photo> = (0..10).rev().map(|i| photo(&format!("p{i}"), i)).collect();
        let args = SearchArgs {
            near: Some(Near {
                latitude: 0.5,
                longitude: 0.5,
                radius_km: None,
            }),
            ..Default::default()
        };
        let plan = Plan::new(&args, &utc()).unwrap();
        let reads = std::cell::Cell::new(0);
        let found = scan(&plan, None, None, 50, 5, pager(all, &reads)).unwrap();
        assert!(found.scanned_out);
        assert!(found.photos.is_empty());
        assert_eq!(found.next.unwrap().id, "p5");
    }

    #[test]
    fn words_alone_use_the_library_search() {
        let args = SearchArgs {
            query: Some(" tokyo ".into()),
            ..Default::default()
        };
        let plan = Plan::new(&args, &utc()).unwrap();
        assert_eq!(plan.source, Source::Query("tokyo".into()));
        assert!(plan.words.is_none());
        let args = SearchArgs {
            query: Some("tokyo".into()),
            view: Some(PhotoView::Favorites),
            ..Default::default()
        };
        let plan = Plan::new(&args, &utc()).unwrap();
        assert_eq!(plan.source, Source::View(View::Favorites));
        assert_eq!(plan.words.as_deref(), Some("tokyo"));
        let args = SearchArgs {
            album_id: Some("a".into()),
            view: Some(PhotoView::Videos),
            ..Default::default()
        };
        assert!(Plan::new(&args, &utc()).is_err());
    }

    #[test]
    fn a_date_alone_ends_at_the_end_of_its_day() {
        let tz = jiff::tz::TimeZone::get("America/Toronto").unwrap();
        let end = range_end("2026-03-07", &tz).unwrap();
        assert_eq!(time::iso(end, &tz), "2026-03-07T23:59:59-05:00");
    }

    #[test]
    fn periods_count_photos_and_videos_apart() {
        let tz = utc();
        let y2025 = 1_740_000_000; // February 2025
        let y2026 = 1_770_000_000; // February 2026
        let keys = [y2026, y2026, y2025];
        let marks = [0, 1, 2];
        let years = by_period(&keys, &marks, None, &tz);
        assert_eq!(years.len(), 2);
        assert_eq!(
            (years[0].period.as_str(), years[0].photos, years[0].videos),
            ("2025", 1, 0)
        );
        assert_eq!(
            (years[1].period.as_str(), years[1].photos, years[1].videos),
            ("2026", 1, 1)
        );
        let months = by_period(&keys, &marks, Some(2026), &tz);
        assert_eq!(months.len(), 1);
        assert_eq!(months[0].period, "2026-02");
    }

    #[test]
    fn distances_are_close_to_the_real_ones() {
        // Paris to London is about 344 km.
        let d = distance_km((48.8566, 2.3522), (51.5074, -0.1278));
        assert!((d - 344.0).abs() < 3.0, "{d}");
    }
}
