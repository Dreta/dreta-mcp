//! Reading Pages, Keynote and Numbers documents, as Markdown.
//!
//! Apple keeps these documents in a private format: protobuf messages, Snappy-compressed, in a
//! zip. Its schemas aren't published; the field numbers used here are the ones worked out by
//! the open-source keynote-parser and numbers-parser projects, and by Apple's own frameworks as
//! others have dumped them. Only text and table values are read: layout, styles beyond bold and
//! italic, images and charts are named where they are, not reproduced.

mod archive;
mod keynote;
mod numbers;
mod pages;
pub(crate) mod pb;
mod table;
mod text;

use pb::Msg;
use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::io::{Read, Seek};
use text::Mode;

/// Apple's type numbers for the messages read here. Those under 1000 are each app's own, and
/// mean different things in different apps.
pub mod types {
    pub const KN_SHOW: u32 = 2;
    pub const KN_SLIDE_NODE: u32 = 4;
    pub const KN_PLACEHOLDER: u32 = 7;
    pub const KN_PLACEHOLDER_2: u32 = 12;
    pub const KN_TEXTUAL_ATTACHMENT: u32 = 14;
    pub const TN_DOCUMENT: u32 = 1;
    pub const TN_SHEET: u32 = 2;
    pub const TP_DOCUMENT: u32 = 10000;
    pub const DRAWABLE_ATTACHMENT: u32 = 2003;
    pub const TEXTUAL_ATTACHMENT: u32 = 2004;
    pub const TEXTUAL_ATTACHMENT_2: u32 = 2007;
    pub const FOOTNOTE_REFERENCE: u32 = 2008;
    pub const TEXTUAL_ATTACHMENT_3: u32 = 2009;
    pub const SHAPE: u32 = 2011;
    pub const HYPERLINK: u32 = 2032;
    pub const NUMBER_ATTACHMENT: u32 = 2043;
    pub const IMAGE: u32 = 3005;
    pub const MOVIE: u32 = 3007;
    pub const GROUP: u32 = 3008;
    pub const CHART: u32 = 5021;
    pub const TABLE_INFO: u32 = 6000;
    pub const TABLE_MODEL: u32 = 6001;
    pub const WP_TABLE_INFO: u32 = 6007;
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Pages,
    Keynote,
    Numbers,
}

impl Kind {
    pub fn word(self) -> &'static str {
        match self {
            Kind::Pages => "pages",
            Kind::Keynote => "keynote",
            Kind::Numbers => "numbers",
        }
    }

    /// The kind a file name's extension says, if any.
    pub fn of_name(name: &str) -> Option<Kind> {
        let ext = name.rsplit_once('.')?.1.to_ascii_lowercase();
        match ext.as_str() {
            "pages" => Some(Kind::Pages),
            "key" => Some(Kind::Keynote),
            "numbers" => Some(Kind::Numbers),
            _ => None,
        }
    }
}

/// What part of a document to read.
#[derive(Clone, Debug, Default)]
pub struct Options {
    /// Keynote: the first and last slide, counted from 1.
    pub slides: Option<(usize, usize)>,
    /// Numbers: a sheet, by name or by number counted from 1.
    pub sheet: Option<String>,
    /// Numbers: a table, by name.
    pub table: Option<String>,
    /// Numbers: the first row to show, counted from 1.
    pub start_row: Option<usize>,
    /// Numbers: at most this many rows per table.
    pub max_rows: Option<usize>,
}

#[derive(Debug, serde::Serialize)]
pub struct TableSummary {
    pub name: String,
    pub rows: usize,
    pub columns: usize,
}

#[derive(Debug, serde::Serialize)]
pub struct SheetSummary {
    pub name: String,
    pub tables: Vec<TableSummary>,
}

#[derive(Debug)]
pub struct Document {
    pub kind: Kind,
    pub markdown: String,
    /// Keynote: how many slides there are.
    pub slide_count: Option<usize>,
    /// Numbers: every sheet and its tables.
    pub sheets: Vec<SheetSummary>,
    /// Things worth knowing about what was read, such as what couldn't be.
    pub notes: Vec<String>,
}

/// An open document, and what is gathered while reading it.
pub struct Doc {
    objects: archive::Objects,
    /// Objects being read now, so a document that refers back to itself can't loop.
    reading: RefCell<HashSet<u64>>,
    footnotes: RefCell<Vec<String>>,
    notes: RefCell<Vec<String>>,
    /// Rows shown per table inside text, such as a table in a Pages document.
    inline_rows: usize,
    /// The Markdown heading level a paragraph styled as a title gets, or none to show headings
    /// as plain paragraphs, where the reading already has its own headings.
    title_level: Cell<Option<usize>>,
}

impl Doc {
    fn new(objects: archive::Objects) -> Self {
        Self {
            objects,
            reading: RefCell::new(HashSet::new()),
            footnotes: RefCell::new(Vec::new()),
            notes: RefCell::new(Vec::new()),
            inline_rows: 200,
            title_level: Cell::new(Some(1)),
        }
    }

    /// The Markdown heading level for a paragraph style's level, with titles at `title_level`.
    fn heading(&self, level: usize) -> Option<usize> {
        self.title_level.get().map(|t| (level + t - 1).min(6))
    }

    fn enter(&self, id: u64) -> Option<()> {
        let mut r = self.reading.borrow_mut();
        (r.len() < 64 && r.insert(id)).then_some(())
    }

    fn leave(&self, id: u64) {
        self.reading.borrow_mut().remove(&id);
    }

    /// Records a footnote and answers its number.
    fn footnote(&self, text: String) -> usize {
        let mut f = self.footnotes.borrow_mut();
        f.push(text);
        f.len()
    }

    /// Records something worth telling about the reading, once.
    fn note(&self, note: impl Into<String>) {
        let note = note.into();
        let mut n = self.notes.borrow_mut();
        if !n.contains(&note) {
            n.push(note);
        }
    }

    fn find(&self, ty: u32) -> Option<(u64, Msg<'_>)> {
        let mut found: Vec<(u64, Msg)> = self
            .objects
            .iter()
            .filter(|(_, t, _)| *t == ty)
            .map(|(id, _, m)| (id, m))
            .collect();
        found.sort_by_key(|(id, _)| *id);
        found.into_iter().next()
    }

    /// The storage holding a shape's text, for a text box, shape or Keynote placeholder.
    fn shape_storage(&self, id: u64) -> Option<u64> {
        let (ty, m) = self.objects.get(id)?;
        let shape = match ty {
            types::SHAPE => m,
            types::KN_PLACEHOLDER | types::KN_PLACEHOLDER_2 => m.msg(1)?,
            _ => return None,
        };
        // Documents saved before about 2015 keep the text in an older field.
        shape.reference(4).or_else(|| shape.reference(2))
    }

    /// The source of an equation, which iWork keeps as an image that also holds the LaTeX or
    /// MathML it was made from.
    fn equation(&self, id: u64) -> Option<String> {
        let (ty, m) = self.objects.get(id)?;
        (ty == types::IMAGE)
            .then(|| m.str(100).or_else(|| m.str(103)))
            .flatten()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
    }

    /// A drawable as Markdown: a shape's text, a table, a group's contents, or a word for what
    /// can't be shown as text.
    fn drawable(&self, id: u64, mode: Mode) -> String {
        let Some((ty, m)) = self.objects.get(id) else {
            return String::new();
        };
        if self.enter(id).is_none() {
            return String::new();
        }
        let described = |what: &str| {
            let about = m
                .msg(1)
                .and_then(|d| d.str(8))
                .filter(|s| !s.trim().is_empty());
            match about {
                Some(a) => format!("[{what}: {}]", a.trim()),
                None => format!("[{what}]"),
            }
        };
        let out = match ty {
            types::SHAPE | types::KN_PLACEHOLDER | types::KN_PLACEHOLDER_2 => self
                .shape_storage(id)
                .map(|s| text::storage(self, s, mode))
                .unwrap_or_default(),
            types::IMAGE => match self.equation(id) {
                Some(eq) if eq.starts_with('<') => eq,
                Some(eq) if mode == Mode::Block => format!("$$\n{eq}\n$$"),
                Some(eq) => format!("${}$", eq.split_whitespace().collect::<Vec<_>>().join(" ")),
                None => described("image"),
            },
            types::MOVIE => described("video"),
            types::CHART => "[chart]".to_string(),
            types::GROUP => m
                .references(2)
                .into_iter()
                .map(|c| self.drawable(c, mode))
                .filter(|s| !s.trim().is_empty())
                .collect::<Vec<_>>()
                .join(if mode == Mode::Inline { " " } else { "\n\n" }),
            types::TABLE_INFO | types::WP_TABLE_INFO => {
                match mode {
                    Mode::Block => {
                        match table::read(self, id, 0, self.inline_rows) {
                            Ok(grid) => {
                                let mut s = String::new();
                                if !grid.name.is_empty() {
                                    s.push_str(&format!("**{}**\n\n", grid.name));
                                }
                                s.push_str(&grid.markdown());
                                if let Some(n) = grid.cut_note() {
                                    s.push_str(&format!("\n\n_{n}_"));
                                }
                                s
                            }
                            Err(e) => {
                                self.note(e);
                                "[table]".into()
                            }
                        }
                    }
                    _ => "[table]".into(),
                }
            }
            _ => String::new(),
        };
        self.leave(id);
        out
    }

    fn footnotes_markdown(&self) -> String {
        self.footnotes
            .borrow()
            .iter()
            .enumerate()
            .map(|(i, t)| format!("[^{}]: {}", i + 1, t.replace('\n', "\n    ")))
            .collect::<Vec<_>>()
            .join("\n")
    }
}

/// Reads a document. `name` is its file name, for its kind; the document itself decides when
/// the name doesn't.
pub fn read<R: Read + Seek>(reader: R, name: &str, options: &Options) -> Result<Document, String> {
    let objects = archive::open(reader)?;
    let doc = Doc::new(objects);
    let kind = Kind::of_name(name)
        .or_else(|| detect(&doc))
        .ok_or("This file doesn't look like a Pages, Keynote or Numbers document.")?;
    // A slide's title and a sheet's name are already headings, so text inside them is shown
    // beneath: no headings at all on slides, where a subtitle is styled like one, and under
    // the sheet and table names in Numbers.
    doc.title_level.set(match kind {
        Kind::Pages => Some(1),
        Kind::Keynote => None,
        Kind::Numbers => Some(4),
    });
    let mut out = match kind {
        Kind::Pages => pages::read(&doc)?,
        Kind::Keynote => keynote::read(&doc, options)?,
        Kind::Numbers => numbers::read(&doc, options)?,
    };
    out.notes.extend(doc.notes.take());
    Ok(out)
}

fn detect(doc: &Doc) -> Option<Kind> {
    if doc.find(types::TP_DOCUMENT).is_some() {
        return Some(Kind::Pages);
    }
    let (_, root) = doc.find(1)?;
    if !root.references(1).is_empty() {
        return Some(Kind::Numbers);
    }
    root.reference(2).map(|_| Kind::Keynote)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Reads the documents in `ICLOUD_MCP_IWORK_SAMPLES`, a folder of Pages, Keynote and Numbers
    /// files, and prints what each reads as. Run with --ignored --nocapture.
    #[test]
    #[ignore]
    fn read_samples() {
        let Ok(dir) = std::env::var("ICLOUD_MCP_IWORK_SAMPLES") else {
            return;
        };
        let mut paths: Vec<_> = std::fs::read_dir(dir).unwrap().flatten().map(|e| e.path()).collect();
        paths.sort();
        for path in paths {
            let name = path.file_name().unwrap().to_string_lossy().to_string();
            let file = std::fs::File::open(&path).unwrap();
            println!("\n=============== {name}");
            match read(file, &name, &Options::default()) {
                Ok(d) => {
                    println!("{:?} slides={:?} sheets={:?} notes={:?}", d.kind, d.slide_count, d.sheets, d.notes);
                    println!("{}", d.markdown.chars().take(60000).collect::<String>());
                }
                Err(e) => println!("ERROR: {e}"),
            }
        }
    }
}


