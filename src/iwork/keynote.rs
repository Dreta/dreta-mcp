//! Keynote: each slide's title, the text of its other objects in stacking order, and its
//! presenter notes. Slides skipped in the presentation are marked, not left out.

use super::text::{self, Mode};
use super::{types, Doc, Document, Kind, Options};

/// Every slide in order, with whether it is skipped. Slides grouped under another follow it.
fn slides(doc: &Doc) -> Result<Vec<(u64, bool)>, String> {
    let (_, show) = doc
        .find(types::KN_SHOW)
        .ok_or("This Keynote document couldn't be read: its slides are missing.")?;
    let tree = show.msg(3).unwrap_or_default();
    let mut top = tree.references(2);
    if top.is_empty() {
        // Older documents keep the slides under one root node.
        if let Some(root) = tree.reference(1).and_then(|r| doc.objects.msg(r)) {
            top = root.references(1);
        }
    }
    let mut out = Vec::new();
    let mut stack: Vec<u64> = top.into_iter().rev().collect();
    let mut seen = std::collections::HashSet::new();
    while let Some(node_id) = stack.pop() {
        if !seen.insert(node_id) {
            continue;
        }
        let Some((ty, node)) = doc.objects.get(node_id) else { continue };
        if ty != types::KN_SLIDE_NODE {
            continue;
        }
        if let Some(slide) = node.reference(2) {
            out.push((slide, node.bool(4).unwrap_or(false)));
        }
        stack.extend(node.references(1).into_iter().rev());
    }
    Ok(out)
}

fn slide_markdown(doc: &Doc, number: usize, slide: u64, skipped: bool) -> String {
    let mut out = format!("## Slide {number}");
    if skipped {
        out.push_str("\n\n_Skipped when presenting._");
    }
    let Some(m) = doc.objects.msg(slide) else {
        return out;
    };
    let title = m.reference(5);
    let mut order = m.references(42);
    if order.is_empty() {
        order = m.references(7);
    }
    // The title placeholder shows only when it is on the slide.
    if let Some(t) = title.filter(|t| order.contains(t)) {
        let text = doc
            .shape_storage(t)
            .map(|s| text::storage(doc, s, Mode::Inline))
            .unwrap_or_default()
            .replace("<br>", " ");
        if !text.trim().is_empty() {
            out.push_str(&format!("\n\n### {}", text.trim()));
        }
    }
    for id in order.into_iter().filter(|id| Some(*id) != title) {
        let shown = doc.drawable(id, Mode::Block);
        if !shown.trim().is_empty() {
            out.push_str("\n\n");
            out.push_str(shown.trim());
        }
    }
    let notes = m
        .reference(27)
        .and_then(|n| doc.objects.msg(n))
        .and_then(|n| n.reference(1))
        .map(|s| text::storage(doc, s, Mode::Block))
        .unwrap_or_default();
    if !notes.trim().is_empty() {
        out.push_str("\n\n**Presenter notes:**\n\n");
        out.push_str(notes.trim());
    }
    out
}

pub fn read(doc: &Doc, options: &Options) -> Result<Document, String> {
    let all = slides(doc)?;
    let count = all.len();
    let (from, to) = options.slides.unwrap_or((1, count.max(1)));
    let from = from.max(1);
    let to = to.min(count);
    let mut parts = Vec::new();
    for (i, (slide, skipped)) in all.into_iter().enumerate() {
        let number = i + 1;
        if number < from || number > to {
            continue;
        }
        parts.push(slide_markdown(doc, number, slide, skipped));
    }
    let footnotes = doc.footnotes_markdown();
    if !footnotes.is_empty() {
        parts.push(footnotes);
    }
    let mut notes = Vec::new();
    if options.slides.is_some() && from > count {
        notes.push(format!("The presentation has {count} slides."));
    }
    Ok(Document {
        kind: Kind::Keynote,
        markdown: parts.join("\n\n"),
        slide_count: Some(count),
        sheets: Vec::new(),
        notes,
    })
}
