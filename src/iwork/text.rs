//! Text storages as Markdown. Pages, Keynote and Numbers all keep text the same way: the
//! characters as plain strings, and tables that attach styles, lists, links and inline objects
//! from a character position on, counted in UTF-16 units.

use super::pb::Msg;
use super::{types, Doc};

/// How a storage is written out.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// Paragraphs, headings and lists, for a document or a slide.
    Block,
    /// One line, for a table cell: paragraphs joined with `<br>`.
    Inline,
}

/// Entries of an attribute table, as (character position, referenced object).
fn objects_at(storage: Msg, field: u32) -> Vec<(usize, Option<u64>)> {
    let mut out: Vec<(usize, Option<u64>)> = storage
        .msg(field)
        .map(|t| {
            t.msgs(1)
                .map(|e| (e.u32(1).unwrap_or(0) as usize, e.reference(2)))
                .collect()
        })
        .unwrap_or_default();
    out.sort_by_key(|(at, _)| *at);
    out
}

/// Entries of a paragraph data table, as (character position, first value).
fn data_at(storage: Msg, field: u32) -> Vec<(usize, u32)> {
    let mut out: Vec<(usize, u32)> = storage
        .msg(field)
        .map(|t| {
            t.msgs(1)
                .map(|e| (e.u32(1).unwrap_or(0) as usize, e.u32(2).unwrap_or(0)))
                .collect()
        })
        .unwrap_or_default();
    out.sort_by_key(|(at, _)| *at);
    out
}

/// What is in effect at `at`: the last entry starting at or before it.
fn in_effect<T: Copy>(entries: &[(usize, T)], at: usize) -> Option<T> {
    let i = entries.partition_point(|(start, _)| *start <= at);
    (i > 0).then(|| entries[i - 1].1)
}

const OBJECT: u16 = 0xFFFC;
const LINE_BREAK: u16 = 0x2028;

/// Characters that end a paragraph: the newline, the paragraph separator, and page, column and
/// section breaks.
fn ends_paragraph(u: u16) -> bool {
    matches!(u, 0x0A | 0x2029 | 0x0C | 0x0E | 0x04 | 0x05)
}

/// A storage's text as Markdown.
pub fn storage(doc: &Doc, id: u64, mode: Mode) -> String {
    let Some(m) = doc.objects.msg(id) else {
        return String::new();
    };
    if doc.enter(id).is_none() {
        return String::new();
    }
    let out = render(doc, m, mode);
    doc.leave(id);
    out
}

fn render(doc: &Doc, m: Msg, mode: Mode) -> String {
    let text: String = m.strings(3).concat();
    let units: Vec<u16> = text.encode_utf16().collect();
    let tables = Tables {
        para_styles: objects_at(m, 5),
        para_data: data_at(m, 6),
        list_styles: objects_at(m, 7),
        char_styles: objects_at(m, 8),
        attachments: objects_at(m, 9),
        links: objects_at(m, 11),
        footnotes: objects_at(m, 16),
    };

    let mut blocks: Vec<(String, bool)> = Vec::new();
    let mut start = 0;
    let mut numbered = 0;
    for i in 0..=units.len() {
        if i < units.len() && !ends_paragraph(units[i]) {
            continue;
        }
        let para = paragraph(doc, &units, start, i, &tables, mode, &mut numbered);
        if let Some(p) = para {
            blocks.push(p);
        }
        start = i + 1;
    }

    match mode {
        Mode::Inline => blocks
            .into_iter()
            .map(|(b, _)| b)
            .collect::<Vec<_>>()
            .join("<br>"),
        Mode::Block => {
            let mut out = String::new();
            let mut last_list = false;
            for (b, list) in blocks {
                if !out.is_empty() {
                    out.push_str(if list && last_list { "\n" } else { "\n\n" });
                }
                out.push_str(&b);
                last_list = list;
            }
            out
        }
    }
}

struct Tables {
    para_styles: Vec<(usize, Option<u64>)>,
    para_data: Vec<(usize, u32)>,
    list_styles: Vec<(usize, Option<u64>)>,
    char_styles: Vec<(usize, Option<u64>)>,
    attachments: Vec<(usize, Option<u64>)>,
    links: Vec<(usize, Option<u64>)>,
    footnotes: Vec<(usize, Option<u64>)>,
}

/// One paragraph, and whether it is a list item. `None` when it holds nothing. `numbered`
/// counts the numbered items in a row, for text on one line, where Markdown can't number them.
fn paragraph(
    doc: &Doc,
    units: &[u16],
    start: usize,
    end: usize,
    t: &Tables,
    mode: Mode,
    numbered: &mut usize,
) -> Option<(String, bool)> {
    let body = inline(doc, units, start, end, t, mode);
    if body.trim().is_empty() {
        return None;
    }
    if mode == Mode::Inline {
        let depth = in_effect(&t.para_data, start).unwrap_or(0) as usize;
        let marker = in_effect(&t.list_styles, start)
            .flatten()
            .and_then(|l| list_marker(doc, l, depth));
        let item = match marker {
            Some("1.") => {
                *numbered += 1;
                format!("{numbered}. {}", body.trim())
            }
            Some(_) => {
                *numbered = 0;
                format!("• {}", body.trim())
            }
            None => {
                *numbered = 0;
                body.trim().to_string()
            }
        };
        return Some((item, false));
    }
    let style = in_effect(&t.para_styles, start).flatten();
    if let Some(level) = style
        .and_then(|s| heading_level(&style_name(doc, s)))
        .and_then(|l| doc.heading(l))
    {
        let one_line = body.trim().replace('\n', " ");
        return Some((format!("{} {one_line}", "#".repeat(level)), false));
    }
    let list = in_effect(&t.list_styles, start).flatten();
    let depth = in_effect(&t.para_data, start).unwrap_or(0) as usize;
    if let Some(marker) = list.and_then(|l| list_marker(doc, l, depth)) {
        let indent = "  ".repeat(depth.min(8));
        let item = body.trim().replace('\n', &format!("\n{indent}  "));
        return Some((format!("{indent}{marker} {item}"), true));
    }
    // Indents typed with tabs or spaces would make Markdown show the lines as code.
    let lines: Vec<&str> = body.trim_end().lines().map(str::trim_start).collect();
    Some((lines.join("\n"), false))
}

#[derive(Clone, PartialEq)]
struct Run {
    text: String,
    bold: bool,
    italic: bool,
    link: Option<String>,
}

/// A paragraph's characters, with emphasis, links and inline objects.
fn inline(doc: &Doc, units: &[u16], start: usize, end: usize, t: &Tables, mode: Mode) -> String {
    let mut runs: Vec<Run> = Vec::new();
    let mut i = start;
    while i < end {
        // A run lasts until the next change of character style or link.
        let next = [&t.char_styles, &t.links]
            .iter()
            .filter_map(|e| e.iter().map(|(at, _)| *at).find(|at| *at > i))
            .min()
            .unwrap_or(end)
            .min(end);
        let (bold, italic) = in_effect(&t.char_styles, i)
            .flatten()
            .map(|s| char_flags(doc, s))
            .unwrap_or((false, false));
        let link = in_effect(&t.links, i).flatten().and_then(|l| link_url(doc, l));

        let mut text = String::new();
        let mut j = i;
        while j < next {
            let u = units[j];
            if u == OBJECT {
                text.push_str(&object_at(doc, j, t, mode));
                j += 1;
                continue;
            }
            if u == LINE_BREAK {
                text.push_str(if mode == Mode::Inline { "<br>" } else { "\n" });
                j += 1;
                continue;
            }
            if u < 0x20 && u != 0x09 {
                j += 1;
                continue;
            }
            // A run of ordinary characters, decoded together so surrogate pairs stay whole.
            let mut k = j;
            while k < next && units[k] != OBJECT && units[k] != LINE_BREAK && !(units[k] < 0x20 && units[k] != 0x09) {
                k += 1;
            }
            text.push_str(&String::from_utf16_lossy(&units[j..k]));
            j = k;
        }
        let run = Run { text, bold, italic, link };
        match runs.last_mut() {
            Some(last) if last.bold == run.bold && last.italic == run.italic && last.link == run.link => {
                last.text.push_str(&run.text);
            }
            _ => runs.push(run),
        }
        i = next;
    }

    let mut out = String::new();
    let mut k = 0;
    while k < runs.len() {
        match &runs[k].link {
            Some(url) => {
                let url = url.clone();
                let mut inner = String::new();
                while k < runs.len() && runs[k].link.as_deref() == Some(url.as_str()) {
                    inner.push_str(&emphasis(&runs[k]));
                    k += 1;
                }
                if inner.trim().is_empty() {
                    out.push_str(&url);
                } else {
                    out.push_str(&format!("[{inner}]({url})"));
                }
            }
            None => {
                out.push_str(&emphasis(&runs[k]));
                k += 1;
            }
        }
    }
    out
}

fn emphasis(run: &Run) -> String {
    let marker = match (run.bold, run.italic) {
        (true, true) => "***",
        (true, false) => "**",
        (false, true) => "*",
        (false, false) => return run.text.clone(),
    };
    let core = run.text.trim();
    if core.is_empty() || core.contains('\n') || core.contains("<br>") {
        return run.text.clone();
    }
    let lead = &run.text[..run.text.len() - run.text.trim_start().len()];
    let trail = &run.text[run.text.trim_end().len()..];
    format!("{lead}{marker}{core}{marker}{trail}")
}

/// What an inline object at `at` stands for.
fn object_at(doc: &Doc, at: usize, t: &Tables, mode: Mode) -> String {
    let exact = |entries: &[(usize, Option<u64>)]| {
        entries.iter().find(|(i, _)| *i == at).and_then(|(_, o)| *o)
    };
    let Some(id) = exact(&t.attachments).or_else(|| exact(&t.footnotes)) else {
        return String::new();
    };
    let Some((ty, m)) = doc.objects.get(id) else {
        return String::new();
    };
    match ty {
        types::DRAWABLE_ATTACHMENT => match m.reference(1) {
            Some(drawable) => {
                if let Some(eq) = doc.equation(drawable) {
                    return inline_math(&eq);
                }
                let shown = doc.drawable(drawable, mode);
                if mode == Mode::Block && shown.contains('\n') {
                    format!("\n\n{shown}\n\n")
                } else {
                    shown
                }
            }
            None => String::new(),
        },
        types::FOOTNOTE_REFERENCE => {
            let text = m
                .reference(2)
                .map(|s| storage(doc, s, Mode::Block))
                .unwrap_or_default();
            format!("[^{}]", doc.footnote(text))
        }
        types::NUMBER_ATTACHMENT => m.str(3).unwrap_or_default(),
        types::TEXTUAL_ATTACHMENT | types::TEXTUAL_ATTACHMENT_2 | types::TEXTUAL_ATTACHMENT_3 | types::KN_TEXTUAL_ATTACHMENT => {
            m.str(1).unwrap_or_default()
        }
        _ => String::new(),
    }
}

/// A style's name: its own, or the nearest one it is a variation of.
pub fn style_name(doc: &Doc, id: u64) -> String {
    let mut at = Some(id);
    for _ in 0..8 {
        let Some(style) = at.and_then(|i| doc.objects.msg(i)) else { break };
        let base = style.msg(1).unwrap_or_default();
        if let Some(name) = base.str(1).filter(|n| !n.is_empty()) {
            return name;
        }
        at = base.reference(3);
    }
    String::new()
}

/// The heading level a paragraph style's name means, by Pages' and Keynote's own names.
pub fn heading_level(name: &str) -> Option<usize> {
    let n = name.trim().to_lowercase();
    if n == "title" {
        return Some(1);
    }
    if n == "subtitle" {
        return Some(2);
    }
    let rest = n.strip_prefix("heading")?.trim();
    if rest.is_empty() {
        return Some(2);
    }
    let level: usize = rest.parse().ok()?;
    Some((level + 1).clamp(2, 6))
}

/// Bold and italic for a character style, from it or the styles it varies.
fn char_flags(doc: &Doc, id: u64) -> (bool, bool) {
    let (mut bold, mut italic) = (None, None);
    let mut at = Some(id);
    for _ in 0..8 {
        let Some(style) = at.and_then(|i| doc.objects.msg(i)) else { break };
        if let Some(props) = style.msg(11) {
            bold = bold.or(props.bool(1));
            italic = italic.or(props.bool(2));
        }
        if bold.is_some() && italic.is_some() {
            break;
        }
        at = style.msg(1).and_then(|b| b.reference(3));
    }
    (bold.unwrap_or(false), italic.unwrap_or(false))
}

/// A list item's marker at `depth`, or `None` when the list style has no label there.
fn list_marker(doc: &Doc, id: u64, depth: usize) -> Option<&'static str> {
    let style = doc.objects.msg(id)?;
    let labels = style.varints(11);
    let label = labels.get(depth.min(labels.len().saturating_sub(1))).copied()?;
    match label {
        // kString or kImage: a bullet.
        1 | 2 => Some("-"),
        // kNumber.
        3 => Some("1."),
        _ => None,
    }
}

/// An equation inside a line of text: LaTeX between dollar signs, MathML as it is.
fn inline_math(source: &str) -> String {
    let one_line = source.split_whitespace().collect::<Vec<_>>().join(" ");
    if one_line.starts_with('<') {
        one_line
    } else {
        format!("${one_line}$")
    }
}

fn link_url(doc: &Doc, id: u64) -> Option<String> {
    let (ty, m) = doc.objects.get(id)?;
    (ty == types::HYPERLINK).then(|| m.str(2)).flatten().filter(|u| !u.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn equations_show_their_source() {
        assert_eq!(inline_math("n'\\neq 0"), "$n'\\neq 0$");
        assert_eq!(inline_math(" a +\n b "), "$a + b$");
        assert_eq!(inline_math("<math><mi>x</mi></math>"), "<math><mi>x</mi></math>");
    }

    #[test]
    fn heading_levels_follow_style_names() {
        assert_eq!(heading_level("Title"), Some(1));
        assert_eq!(heading_level("Heading"), Some(2));
        assert_eq!(heading_level("Heading 2"), Some(3));
        assert_eq!(heading_level("heading 9"), Some(6));
        assert_eq!(heading_level("Body"), None);
        assert_eq!(heading_level("Headings and more"), None);
    }

    #[test]
    fn emphasis_stays_off_surrounding_spaces() {
        let run = Run { text: " bold ".into(), bold: true, italic: false, link: None };
        assert_eq!(emphasis(&run), " **bold** ");
        let run = Run { text: "   ".into(), bold: true, italic: true, link: None };
        assert_eq!(emphasis(&run), "   ");
    }

    #[test]
    fn the_entry_in_effect_is_the_last_one_started() {
        let e = [(0, 'a'), (5, 'b'), (9, 'c')];
        assert_eq!(in_effect(&e, 0), Some('a'));
        assert_eq!(in_effect(&e, 7), Some('b'));
        assert_eq!(in_effect(&e, 100), Some('c'));
        assert_eq!(in_effect(&[(3, 'x')], 1), None);
    }
}
