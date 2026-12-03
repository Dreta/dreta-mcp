//! Tables, as Numbers keeps them and as Pages and Keynote embed them.
//!
//! A table's cells are packed into tiles of rows. Each row is one buffer of cells, with an
//! offset per column into it; each cell starts with a small header saying which values follow:
//! a decimal, a double, a date, and keys into the table's lists of strings, rich text and
//! formats. This follows numbers-parser's reading of the format Numbers has written since
//! 2019, and SheetJS's reading of the one before it.

use super::pb::Msg;
use super::text::{self, Mode};
use super::{types, Doc};
use std::collections::{BTreeMap, HashMap};

pub struct Grid {
    pub name: String,
    pub rows: usize,
    pub columns: usize,
    pub header_rows: usize,
    /// The first row shown, counted from 0.
    pub first: usize,
    /// The rows shown: the header row, when there is one, then the rows asked for.
    pub cells: Vec<Vec<String>>,
    /// Whether `cells` starts with the table's header row.
    pub has_header: bool,
}

const DEFAULT_TILE_SIZE: usize = 256;

/// A table's list of strings, rich texts or formats, by key.
fn data_list<'a>(doc: &'a Doc, id: Option<u64>) -> HashMap<u32, Msg<'a>> {
    let mut out = HashMap::new();
    let Some(list) = id.and_then(|i| doc.objects.msg(i)) else {
        return out;
    };
    let segments = list.references(4).into_iter().filter_map(|s| doc.objects.msg(s));
    for entries in std::iter::once(list).chain(segments) {
        for e in entries.msgs(3) {
            if let Some(key) = e.u32(1) {
                out.insert(key, e);
            }
        }
    }
    out
}

/// A table's name and size, as it shows: with its category and summary rows, when it has them.
pub struct Shape {
    pub name: String,
    pub rows: usize,
    pub columns: usize,
    pub header_rows: usize,
}

/// The table model behind a table drawable, and the table drawable itself: Pages wraps the one
/// a Numbers table has in its own.
fn table_info<'a>(doc: &'a Doc, info: u64) -> Option<(Msg<'a>, Msg<'a>)> {
    let (ty, m) = doc.objects.get(info)?;
    let info = match ty {
        types::TABLE_INFO => m,
        types::WP_TABLE_INFO => m.msg(1)?,
        _ => return None,
    };
    let (ty, model) = doc.objects.get(info.reference(2)?)?;
    (ty == types::TABLE_MODEL).then_some((info, model))
}

/// Where a table's rows and columns show. Kept for tables grouped into categories, and pivot
/// tables, whose rows show in an order of their own, between rows of totals.
struct Layout {
    rows: Vec<Uid>,
    columns: Vec<Uid>,
}

type Uid = (u64, u64);

impl Layout {
    /// A ColumnRowUIDMap: ids sorted, and for each place, which id is there.
    fn read(m: Msg) -> Layout {
        let ids = |sorted: u32, order: u32| -> Vec<Uid> {
            let sorted: Vec<Uid> = m
                .msgs(sorted)
                .map(|u| (u.varint(1).unwrap_or(0), u.varint(2).unwrap_or(0)))
                .collect();
            m.varints(order)
                .into_iter()
                .filter_map(|i| sorted.get(i as usize).copied())
                .collect()
        };
        Layout { columns: ids(1, 3), rows: ids(4, 6) }
    }

    fn places(ids: &[Uid]) -> HashMap<Uid, usize> {
        ids.iter().enumerate().map(|(i, u)| (*u, i)).collect()
    }
}

pub fn shape(doc: &Doc, info: u64) -> Option<Shape> {
    let (info, model) = table_info(doc, info)?;
    Some(shape_of(doc, info, model))
}

fn layout_of(doc: &Doc, info: Msg) -> Option<Layout> {
    info.reference(6)
        .and_then(|v| doc.objects.msg(v))
        .map(Layout::read)
        .filter(|l| !l.rows.is_empty() && !l.columns.is_empty())
}

fn shape_of(doc: &Doc, info: Msg, model: Msg) -> Shape {
    let (rows, columns) = match layout_of(doc, info) {
        Some(l) => (l.rows.len(), l.columns.len()),
        None => (model.u32(6).unwrap_or(0) as usize, model.u32(7).unwrap_or(0) as usize),
    };
    Shape {
        name: model.str(8).unwrap_or_default(),
        rows,
        columns,
        header_rows: model.u32(9).unwrap_or(0) as usize,
    }
}

/// Reads up to `max` rows of the table drawn by `info`, from row `first`.
pub fn read(doc: &Doc, info: u64, first: usize, max: usize) -> Result<Grid, String> {
    let (info, model) = table_info(doc, info).ok_or("A table in this document couldn't be read.")?;
    let Shape { name, rows, columns, header_rows } = shape_of(doc, info, model);

    let first = first.min(rows);
    let last = first.saturating_add(max).min(rows);
    let has_header = header_rows > 0 && first > 0;
    let mut cells: Vec<Vec<String>> = vec![vec![String::new(); columns]; last - first + usize::from(has_header)];
    let row_slot = |r: usize| -> Option<usize> {
        if has_header && r == 0 {
            Some(0)
        } else if r >= first && r < last {
            Some(r - first + usize::from(has_header))
        } else {
            None
        }
    };
    let store = model.msg(4).unwrap_or_default();
    let model_columns = model.u32(7).unwrap_or(0) as usize;

    let Some(layout) = layout_of(doc, info) else {
        for (row, values) in store_rows(doc, store, model_columns, |r| row_slot(r).is_some()) {
            if let Some(slot) = row_slot(row) {
                cells[slot] = values;
            }
        }
        return Ok(Grid { name, rows, columns, header_rows, first, cells, has_header });
    };

    // Rows grouped into categories, or a pivot table: the table's own rows go where the
    // layout shows them, and the rows and columns of totals between them come from a store of
    // their own, laid out the same way.
    let shown_rows = Layout::places(&layout.rows);
    let shown_columns = Layout::places(&layout.columns);
    let mut from_table = vec![false; cells.len()];
    let mut place = |store: Msg, ids: Layout, overlay: bool| {
        let row_at: Vec<Option<usize>> = ids.rows.iter().map(|u| shown_rows.get(u).copied()).collect();
        let column_at: Vec<Option<usize>> = ids.columns.iter().map(|u| shown_columns.get(u).copied()).collect();
        let wanted = |r: usize| row_at.get(r).copied().flatten().and_then(row_slot).is_some();
        for (row, values) in store_rows(doc, store, column_at.len(), wanted) {
            let Some(slot) = row_at.get(row).copied().flatten().and_then(row_slot) else { continue };
            if !overlay {
                from_table[slot] = true;
            }
            for (c, v) in values.into_iter().enumerate() {
                let Some(col) = column_at.get(c).copied().flatten() else { continue };
                let cell = &mut cells[slot][col];
                if !v.is_empty() && (!overlay || cell.is_empty()) {
                    *cell = v;
                }
            }
        }
    };
    if let Some(ids) = model.reference(46).and_then(|m| doc.objects.msg(m)).map(Layout::read) {
        place(store, ids, false);
    }
    let summary = info.reference(4).and_then(|s| doc.objects.msg(s));
    if let Some(summary) = summary {
        if let Some(ids) = summary.reference(3).and_then(|m| doc.objects.msg(m)).map(Layout::read) {
            place(summary.msg(2).unwrap_or_default(), ids, true);
        }
    }
    // A pivot table's subtotal rows hold only the group's name: Numbers adds the word.
    if info.bool(16).unwrap_or(false) {
        for (slot, row) in cells.iter_mut().enumerate() {
            if from_table[slot] {
                continue;
            }
            if let Some(label) = row.iter_mut().find(|c| !c.is_empty()) {
                if !label.ends_with("Total") {
                    label.push_str(" Total");
                }
            }
        }
    }
    Ok(Grid { name, rows, columns, header_rows, first, cells, has_header })
}

/// The values of the rows `wanted` says from a store of cells, by row number.
pub(super) fn store_rows(
    doc: &Doc,
    store: Msg,
    columns: usize,
    wanted: impl Fn(usize) -> bool,
) -> BTreeMap<usize, Vec<String>> {
    let lists = Lists {
        strings: data_list(doc, store.reference(4)),
        rich: data_list(doc, store.reference(17)),
        formats: data_list(doc, store.reference(22).or_else(|| store.reference(11))),
    };
    let mut out = BTreeMap::new();
    let tiles = store.msg(3).unwrap_or_default();
    let tile_size = tiles.u32(2).map_or(DEFAULT_TILE_SIZE, |s| s as usize).max(1);
    for t in tiles.msgs(1) {
        let tile_id = t.u32(1).unwrap_or(0) as usize;
        let Some(tile) = t.reference(2).and_then(|r| doc.objects.msg(r)) else {
            continue;
        };
        for info in tile.msgs(5) {
            let row = tile_id * tile_size + info.u32(1).unwrap_or(0) as usize;
            if !wanted(row) {
                continue;
            }
            // Rows last saved before 2019 keep their cells in older fields, in an older layout.
            let (Some(buffer), Some(offsets)) = (
                info.bytes(6).filter(|b| !b.is_empty()).or_else(|| info.bytes(3)),
                info.bytes(7).filter(|b| !b.is_empty()).or_else(|| info.bytes(4)),
            ) else {
                continue;
            };
            let wide = info.bool(8).unwrap_or(false);
            let values = row_cells(buffer, offsets, columns, wide)
                .into_iter()
                .map(|cell| cell.map(|c| value(doc, &lists, c)).unwrap_or_default())
                .chain(std::iter::repeat(String::new()))
                .take(columns)
                .collect();
            out.insert(row, values);
        }
    }
    out
}

/// Each column's slice of a row's cell buffer, or `None` for an empty cell.
fn row_cells<'a>(buffer: &'a [u8], offsets: &[u8], columns: usize, wide: bool) -> Vec<Option<&'a [u8]>> {
    let offsets: Vec<i32> = offsets
        .as_chunks::<2>()
        .0
        .iter()
        .map(|c| i32::from(i16::from_le_bytes(*c)) * if wide { 4 } else { 1 })
        .collect();
    let mut out = Vec::with_capacity(columns);
    for col in 0..columns.min(offsets.len()) {
        let start = offsets[col];
        if start < 0 {
            out.push(None);
            continue;
        }
        let end = offsets[col + 1..]
            .iter()
            .copied()
            .find(|o| *o >= 0)
            .map_or(buffer.len(), |o| o as usize);
        out.push(buffer.get(start as usize..end));
    }
    out
}

struct Lists<'a> {
    strings: HashMap<u32, Msg<'a>>,
    rich: HashMap<u32, Msg<'a>>,
    formats: HashMap<u32, Msg<'a>>,
}

/// What a cell's buffer holds.
#[derive(Default, Debug, PartialEq)]
struct Cell {
    kind: u8,
    decimal: Option<(bool, u128, i32)>,
    double: Option<f64>,
    seconds: Option<f64>,
    string: Option<u32>,
    rich: Option<u32>,
    number_format: Option<u32>,
    currency_format: Option<u32>,
    date_format: Option<u32>,
    duration_format: Option<u32>,
    bool_format: Option<u32>,
}

fn parse_cell(b: &[u8]) -> Option<Cell> {
    match *b.first()? {
        5 => {}
        0..=4 => return parse_old_cell(b),
        _ => return None,
    }
    let flags = u32::from_le_bytes(b.get(8..12)?.try_into().ok()?);
    let mut at = 12;
    let mut take = |n: usize| -> Option<&[u8]> {
        let s = b.get(at..at + n)?;
        at += n;
        Some(s)
    };
    let mut cell = Cell { kind: b[1], ..Cell::default() };
    let int = |s: &[u8]| u32::from_le_bytes(s.try_into().unwrap_or([0; 4]));
    let dbl = |s: &[u8]| f64::from_le_bytes(s.try_into().unwrap_or([0; 8]));
    if flags & 0x1 != 0 {
        cell.decimal = Some(decimal128(take(16)?));
    }
    if flags & 0x2 != 0 {
        cell.double = Some(dbl(take(8)?));
    }
    if flags & 0x4 != 0 {
        cell.seconds = Some(dbl(take(8)?));
    }
    // Keys in the order they follow, by the flag that says each is there.
    let mut key = |bit: u32| -> Option<Option<u32>> {
        if flags & bit != 0 {
            Some(Some(int(take(4)?)))
        } else {
            Some(None)
        }
    };
    cell.string = key(0x8)?;
    cell.rich = key(0x10)?;
    for bit in [0x20, 0x40, 0x80, 0x100, 0x200, 0x400, 0x800, 0x1000] {
        key(bit)?; // styles, formulas, controls and suggestions: not needed to read a value
    }
    cell.number_format = key(0x2000)?;
    cell.currency_format = key(0x4000)?;
    cell.date_format = key(0x8000)?;
    cell.duration_format = key(0x10000)?;
    key(0x20000)?; // text format
    cell.bool_format = key(0x40000)?;
    Some(cell)
}

/// A cell as Numbers wrote it before 2019, after SheetJS's reading of it: the values that
/// follow the header are found by counting the flags for those before them.
fn parse_old_cell(b: &[u8]) -> Option<Cell> {
    let version = b[0];
    let flags = u32::from_le_bytes(b.get(4..8)?.try_into().ok()?);
    let (start, before_rich, before_string) = if version > 1 {
        (12, 0x0D8E, 0x3000)
    } else {
        (8, 0x018E, 0x1000)
    };
    let mut at = start + (flags & before_rich).count_ones() as usize * 4;
    let mut take = |n: usize| -> Option<&[u8]> {
        let s = b.get(at..at + n)?;
        at += n;
        Some(s)
    };
    let int = |s: &[u8]| u32::from_le_bytes(s.try_into().unwrap_or([0; 4]));
    let dbl = |s: &[u8]| f64::from_le_bytes(s.try_into().unwrap_or([0; 8]));
    let mut cell = Cell { kind: *b.get(1)?, ..Cell::default() };
    if flags & 0x200 != 0 {
        cell.rich = Some(int(take(4)?));
    }
    take((flags & before_string).count_ones() as usize * 4)?;
    if flags & 0x10 != 0 {
        cell.string = Some(int(take(4)?));
    }
    if flags & 0x20 != 0 {
        cell.double = Some(dbl(take(8)?));
    }
    if flags & 0x40 != 0 {
        cell.seconds = Some(dbl(take(8)?));
    }
    Some(cell)
}

/// An IEEE 754 decimal128 as sign, coefficient and exponent, as Numbers writes it.
fn decimal128(b: &[u8]) -> (bool, u128, i32) {
    let exp = ((i32::from(b[15] & 0x7f) << 7) | i32::from(b[14] >> 1)) - 0x1820;
    let mut m = u128::from(b[14] & 1);
    for i in (0..14).rev() {
        m = m * 256 + u128::from(b[i]);
    }
    (b[15] & 0x80 != 0, m, exp)
}

/// A decimal written exactly, without trailing zeros after the point.
fn decimal_text(negative: bool, m: u128, exp: i32) -> String {
    let digits = m.to_string();
    let mut s = if m == 0 {
        "0".to_string()
    } else if exp >= 0 {
        if exp > 30 {
            return format!("{}{}e{}", if negative { "-" } else { "" }, digits, exp);
        }
        format!("{digits}{}", "0".repeat(exp as usize))
    } else {
        let point = exp.unsigned_abs() as usize;
        let padded = if digits.len() <= point {
            format!("{}{digits}", "0".repeat(point - digits.len() + 1))
        } else {
            digits
        };
        let (int, frac) = padded.split_at(padded.len() - point);
        let frac = frac.trim_end_matches('0');
        if frac.is_empty() {
            int.to_string()
        } else {
            format!("{int}.{frac}")
        }
    };
    if negative && m != 0 {
        s.insert(0, '-');
    }
    s
}

fn as_f64(d: (bool, u128, i32)) -> f64 {
    let v = d.1 as f64 * 10f64.powi(d.2);
    if d.0 {
        -v
    } else {
        v
    }
}

/// `v` with `places` decimals and, when asked, thousands separators.
fn fixed(v: f64, places: Option<u32>, thousands: bool) -> String {
    let s = match places {
        // Halves away from zero, as Numbers shows them; formatting alone would round to even.
        Some(p) if p <= 15 => {
            let scale = 10f64.powi(p as i32);
            format!("{:.*}", p as usize, (v * scale).round() / scale)
        }
        _ => {
            let s = format!("{v}");
            if s.contains('e') {
                return s;
            }
            s
        }
    };
    if !thousands {
        return s;
    }
    let (sign, rest) = s.strip_prefix('-').map_or(("", s.as_str()), |r| ("-", r));
    let (int, frac) = rest.split_once('.').map_or((rest, None), |(i, f)| (i, Some(f)));
    let mut grouped = String::new();
    for (i, c) in int.chars().enumerate() {
        if i > 0 && (int.len() - i) % 3 == 0 {
            grouped.push(',');
        }
        grouped.push(c);
    }
    match frac {
        Some(f) => format!("{sign}{grouped}.{f}"),
        None => format!("{sign}{grouped}"),
    }
}

/// Decimal places a format asks for. Numbers writes 253 for "as many as needed".
fn places(format: Msg) -> Option<u32> {
    format.u32(2).filter(|p| *p < 100)
}

fn currency_symbol(code: &str) -> Option<&'static str> {
    Some(match code {
        "USD" => "$",
        "EUR" => "€",
        "GBP" => "£",
        "JPY" | "CNY" => "¥",
        "TWD" => "NT$",
        "HKD" => "HK$",
        "KRW" => "₩",
        "INR" => "₹",
        "CAD" => "CA$",
        "AUD" => "A$",
        _ => return None,
    })
}

const CHECKBOX: u32 = 263;
const RATING: u32 = 267;

fn value(doc: &Doc, lists: &Lists, buffer: &[u8]) -> String {
    let Some(c) = parse_cell(buffer) else {
        return String::new();
    };
    let format = |key: Option<u32>| key.and_then(|k| lists.formats.get(&k)).and_then(|e| e.msg(6));
    match c.kind {
        // Number, and currency.
        2 | 10 => {
            let Some(d) = c.decimal.or_else(|| c.double.map(|v| (v < 0.0, 0, 0))) else {
                return String::new();
            };
            let v = c.decimal.map_or_else(|| c.double.unwrap_or(0.0), as_f64);
            if let Some(f) = format(c.currency_format) {
                let code = f.str(3).unwrap_or_default();
                let amount = fixed(v.abs(), places(f).or(Some(2)), true);
                let sign = if v < 0.0 { "-" } else { "" };
                return match currency_symbol(&code) {
                    Some(sym) => format!("{sign}{sym}{amount}"),
                    None if code.is_empty() => format!("{sign}{amount}"),
                    None => format!("{sign}{amount} {code}"),
                };
            }
            if let Some(f) = format(c.number_format) {
                let thousands = f.bool(5).unwrap_or(false);
                match f.u32(1).unwrap_or(0) {
                    // Percent.
                    258 => return format!("{}%", fixed(v * 100.0, places(f), thousands)),
                    // Scientific.
                    259 => return format!("{v:.*e}", places(f).unwrap_or(2) as usize),
                    CHECKBOX => return if v > 0.0 { "☑".into() } else { "☐".into() },
                    RATING => return "★".repeat(v.clamp(0.0, 5.0) as usize),
                    // Decimal, with its places and separators.
                    256 if places(f).is_some() || thousands => return fixed(v, places(f), thousands),
                    _ => {}
                }
            }
            if c.decimal.is_some() {
                decimal_text(d.0, d.1, d.2)
            } else {
                fixed(v, None, false)
            }
        }
        // Text.
        3 => c
            .string
            .and_then(|k| lists.strings.get(&k))
            .and_then(|e| e.str(3))
            .unwrap_or_default(),
        // Date: seconds since the start of 2001, in no time zone.
        5 => {
            let pattern = format(c.date_format).and_then(|f| f.str(14)).filter(|p| !p.trim().is_empty());
            c.seconds
                .map(|t| match pattern.as_deref().and_then(|p| date_formatted(t, p)) {
                    Some(d) => d,
                    None => date_text(t),
                })
                .unwrap_or_default()
        }
        // True or false.
        6 => {
            let on = c.double.unwrap_or(0.0) > 0.0;
            if format(c.bool_format).and_then(|f| f.u32(1)) == Some(CHECKBOX) {
                if on { "☑" } else { "☐" }.into()
            } else if on {
                "TRUE".into()
            } else {
                "FALSE".into()
            }
        }
        7 => c.double.map(duration_text).unwrap_or_default(),
        8 => "#ERROR".into(),
        // Rich text: text with styles, lists or links.
        9 => c
            .rich
            .and_then(|k| lists.rich.get(&k))
            .and_then(|e| e.reference(9).or_else(|| e.reference(4)))
            .and_then(|p| doc.objects.msg(p))
            .and_then(|p| p.reference(1))
            .map(|s| text::storage(doc, s, Mode::Inline))
            .unwrap_or_default(),
        _ => String::new(),
    }
}

/// A date and time from seconds since the start of 2001, in no time zone.
fn civil(seconds: f64) -> Option<jiff::civil::DateTime> {
    let epoch = jiff::civil::date(2001, 1, 1).at(0, 0, 0, 0);
    let span = jiff::SignedDuration::try_from_secs_f64(seconds).ok()?;
    epoch.checked_add(span).ok()
}

fn date_text(seconds: f64) -> String {
    let Some(at) = civil(seconds) else {
        return String::new();
    };
    if at.time() == jiff::civil::Time::midnight() {
        at.date().to_string()
    } else if at.second() == 0 {
        at.strftime("%Y-%m-%d %H:%M").to_string()
    } else {
        at.strftime("%Y-%m-%d %H:%M:%S").to_string()
    }
}

const MONTHS: [&str; 12] = [
    "January", "February", "March", "April", "May", "June", "July", "August", "September",
    "October", "November", "December",
];
const WEEKDAYS: [&str; 7] = ["Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday", "Sunday"];

/// A date as its format shows it, in the Unicode pattern letters Numbers uses, such as
/// "MMMM d, yyyy", in English. Letters for time zones and others not known are left out.
fn date_formatted(seconds: f64, pattern: &str) -> Option<String> {
    let at = civil(seconds)?;
    let chars: Vec<char> = pattern.chars().collect();
    let mut out = String::new();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c == '\'' {
            // Quoted text, where two quotes are one.
            if chars.get(i + 1) == Some(&'\'') {
                out.push('\'');
                i += 2;
                continue;
            }
            i += 1;
            while i < chars.len() {
                if chars[i] == '\'' {
                    if chars.get(i + 1) == Some(&'\'') {
                        out.push('\'');
                        i += 2;
                        continue;
                    }
                    i += 1;
                    break;
                }
                out.push(chars[i]);
                i += 1;
            }
            continue;
        }
        if !c.is_ascii_alphabetic() {
            out.push(c);
            i += 1;
            continue;
        }
        let mut n = 1;
        while chars.get(i + n) == Some(&c) {
            n += 1;
        }
        i += n;
        out.push_str(&date_field(at, c, n));
    }
    Some(out)
}

fn date_field(at: jiff::civil::DateTime, letter: char, n: usize) -> String {
    let pad = |v: i64| format!("{v:0n$}");
    let month = at.month() as usize;
    let hour = i64::from(at.hour());
    match letter {
        'y' | 'Y' | 'u' if n == 2 => pad(i64::from(at.year()).rem_euclid(100)),
        'y' | 'Y' | 'u' => pad(i64::from(at.year())),
        'M' | 'L' => match n {
            1 | 2 => pad(month as i64),
            3 => MONTHS[month - 1][..3].to_string(),
            _ => MONTHS[month - 1].to_string(),
        },
        'd' => pad(i64::from(at.day())),
        'D' => pad(i64::from(at.date().day_of_year())),
        'E' | 'e' | 'c' => {
            let day = WEEKDAYS[at.weekday().to_monday_zero_offset() as usize];
            if n >= 4 { day.to_string() } else { day[..3].to_string() }
        }
        'H' => pad(hour),
        'k' => pad(if hour == 0 { 24 } else { hour }),
        'h' => pad(if hour % 12 == 0 { 12 } else { hour % 12 }),
        'K' => pad(hour % 12),
        'm' => pad(i64::from(at.minute())),
        's' => pad(i64::from(at.second())),
        'S' => format!("{:09}", at.subsec_nanosecond()).chars().take(n.min(9)).collect(),
        'a' => if hour < 12 { "AM" } else { "PM" }.to_string(),
        'Q' | 'q' => {
            let q = (month - 1) / 3 + 1;
            match n {
                1 | 2 => pad(q as i64),
                3 => format!("Q{q}"),
                _ => format!("Quarter {q}"),
            }
        }
        'G' => "AD".to_string(),
        'w' => pad(i64::from(at.date().iso_week_date().week())),
        _ => String::new(),
    }
}

fn duration_text(seconds: f64) -> String {
    let negative = seconds < 0.0;
    let mut s = seconds.abs();
    let mut parts = Vec::new();
    for (unit, size) in [("w", 604_800.0), ("d", 86_400.0), ("h", 3_600.0), ("m", 60.0)] {
        let n = (s / size).floor();
        if n >= 1.0 {
            parts.push(format!("{n}{unit}"));
            s -= n * size;
        }
    }
    if s > 0.0005 || parts.is_empty() {
        let secs = format!("{:.3}", s);
        let secs = secs.trim_end_matches('0').trim_end_matches('.');
        parts.push(format!("{secs}s"));
    }
    let out = parts.join(" ");
    if negative {
        format!("-{out}")
    } else {
        out
    }
}

/// A column's letter name, as Numbers shows it: A to Z, then AA.
fn column_name(mut i: usize) -> String {
    let mut s = String::new();
    loop {
        s.insert(0, char::from(b'A' + (i % 26) as u8));
        if i < 26 {
            break;
        }
        i = i / 26 - 1;
    }
    s
}

fn cell_text(s: &str) -> String {
    s.replace('|', "\\|").replace("\r\n", "<br>").replace('\n', "<br>")
}

impl Grid {
    /// The rows shown as a Markdown table. The table's header row heads it when there is one;
    /// column letters do otherwise. Columns and rows empty at the end are left off.
    pub fn markdown(&self) -> String {
        let used_columns = self
            .cells
            .iter()
            .map(|r| r.iter().rposition(|c| !c.trim().is_empty()).map_or(0, |i| i + 1))
            .max()
            .unwrap_or(0)
            .max(1);
        let mut rows: Vec<&Vec<String>> = self.cells.iter().collect();
        let header: Vec<String> = if self.header_rows > 0 && !rows.is_empty() {
            rows.remove(0)[..used_columns.min(self.columns)].to_vec()
        } else {
            (0..used_columns).map(column_name).collect()
        };
        while rows.last().is_some_and(|r| r.iter().all(|c| c.trim().is_empty())) {
            rows.pop();
        }
        let line = |cells: &[String]| {
            let mut s = String::from("|");
            for i in 0..used_columns {
                s.push(' ');
                s.push_str(&cell_text(cells.get(i).map_or("", String::as_str)));
                s.push_str(" |");
            }
            s
        };
        let mut out = vec![line(&header), format!("|{}", " --- |".repeat(used_columns))];
        out.extend(rows.into_iter().map(|r| line(r)));
        out.join("\n")
    }

    /// Says which rows are shown, when not all of them are.
    pub fn cut_note(&self) -> Option<String> {
        let shown = self.cells.len() - usize::from(self.has_header);
        if self.first == 0 && shown >= self.rows {
            return None;
        }
        if shown == 0 {
            return Some(format!("The table has {} rows; none are in the range asked for.", self.rows));
        }
        Some(format!(
            "Rows {} to {} of {} are shown.",
            self.first + 1,
            self.first + shown,
            self.rows
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decimal_bytes(negative: bool, m: u128, exp: i32) -> [u8; 16] {
        let mut b = [0u8; 16];
        let biased = (exp + 0x1820) as u32;
        let bits = m.to_le_bytes();
        b[..14].copy_from_slice(&bits[..14]);
        b[14] = (bits[14] & 1) | ((biased & 0x7f) << 1) as u8;
        b[15] = ((biased >> 7) & 0x7f) as u8 | if negative { 0x80 } else { 0 };
        b
    }

    #[test]
    fn decimals_read_exactly() {
        assert_eq!(decimal128(&decimal_bytes(false, 12345, -2)), (false, 12345, -2));
        assert_eq!(decimal_text(false, 12345, -2), "123.45");
        assert_eq!(decimal_text(true, 5, -3), "-0.005");
        assert_eq!(decimal_text(false, 1200, -2), "12");
        assert_eq!(decimal_text(false, 7, 3), "7000");
        assert_eq!(decimal_text(true, 0, 0), "0");
    }

    #[test]
    fn cells_parse_their_flagged_values() {
        let mut b = vec![5u8, 2, 0, 0, 0, 0, 0, 0];
        b.extend((0x1u32 | 0x2000).to_le_bytes());
        b.extend(decimal_bytes(false, 25, -2));
        b.extend(7u32.to_le_bytes());
        let c = parse_cell(&b).unwrap();
        assert_eq!(c.kind, 2);
        assert_eq!(c.decimal, Some((false, 25, -2)));
        assert_eq!(c.number_format, Some(7));
        assert!(parse_cell(&[4, 2, 0]).is_none());
    }

    #[test]
    fn row_offsets_split_cells() {
        let buffer = [1u8, 2, 3, 4, 5, 6];
        let offsets: Vec<u8> = [0i16, -1, 4].iter().flat_map(|o| o.to_le_bytes()).collect();
        let cells = row_cells(&buffer, &offsets, 3, false);
        assert_eq!(cells, vec![Some(&buffer[0..4]), None, Some(&buffer[4..6])]);
        let wide: Vec<u8> = [0i16, 1].iter().flat_map(|o| o.to_le_bytes()).collect();
        assert_eq!(row_cells(&buffer, &wide, 2, true), vec![Some(&buffer[0..4]), Some(&buffer[4..6])]);
    }

    #[test]
    fn dates_follow_their_format() {
        // 22 January 2000, 13:05:09, a Saturday.
        let t = seconds_at(2000, 1, 22, 13, 5, 9);
        assert_eq!(date_formatted(t, "MMMM").as_deref(), Some("January"));
        assert_eq!(date_formatted(t, "EEEE, d MMM yyyy").as_deref(), Some("Saturday, 22 Jan 2000"));
        assert_eq!(date_formatted(t, "dd/MM/yy h:mm a").as_deref(), Some("22/01/00 1:05 PM"));
        assert_eq!(date_formatted(t, "QQQ 'of' y, HH:mm:ss").as_deref(), Some("Q1 of 2000, 13:05:09"));
        assert_eq!(date_formatted(t, "'it''s' D").as_deref(), Some("it's 22"));
    }

    fn seconds_at(y: i16, mo: i8, d: i8, h: i8, mi: i8, s: i8) -> f64 {
        let at = jiff::civil::date(y, mo, d).at(h, mi, s, 0);
        let epoch = jiff::civil::date(2001, 1, 1).at(0, 0, 0, 0);
        at.duration_since(epoch).as_secs_f64()
    }

    #[test]
    fn values_read_as_numbers_shows_them() {
        assert_eq!(fixed(1234567.891, Some(2), true), "1,234,567.89");
        assert_eq!(fixed(-1234.5, Some(0), true), "-1,235");
        assert_eq!(date_text(0.0), "2001-01-01");
        assert_eq!(date_text(86_400.0 * 365.0 + 3_600.0 * 13.5), "2002-01-01 13:30");
        assert_eq!(duration_text(5_400.0), "1h 30m");
        assert_eq!(duration_text(0.0), "0s");
        assert_eq!(column_name(0), "A");
        assert_eq!(column_name(25), "Z");
        assert_eq!(column_name(26), "AA");
        assert_eq!(column_name(701), "ZZ");
    }

    #[test]
    fn markdown_tables_trim_empty_edges() {
        let g = Grid {
            name: "T".into(),
            rows: 3,
            columns: 3,
            header_rows: 1,
            first: 0,
            cells: vec![
                vec!["Name".into(), "Age".into(), String::new()],
                vec!["A|B".into(), "3".into(), String::new()],
                vec![String::new(), String::new(), String::new()],
            ],
            has_header: false,
        };
        assert_eq!(g.markdown(), "| Name | Age |\n| --- | --- |\n| A\\|B | 3 |");
        assert_eq!(g.cut_note(), None);
    }
}
