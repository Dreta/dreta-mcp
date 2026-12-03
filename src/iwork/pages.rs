//! Pages: the body text, then what floats outside it, such as text boxes and images, then
//! footnotes. Headers and footers are left out.

use super::text::{self, Mode};
use super::{types, Doc, Document, Kind};

pub fn read(doc: &Doc) -> Result<Document, String> {
    let (_, root) = doc
        .find(types::TP_DOCUMENT)
        .ok_or("This Pages document couldn't be read: its main part is missing.")?;
    let mut parts = Vec::new();
    if let Some(body) = root.reference(4) {
        let text = text::storage(doc, body, Mode::Block);
        if !text.trim().is_empty() {
            parts.push(text);
        }
    }
    // Floating objects, front to back as the page stacks them: in a page layout document,
    // this is all of the content.
    let floating = root
        .reference(20)
        .and_then(|z| doc.objects.msg(z))
        .map(|z| z.references(1))
        .unwrap_or_default();
    for id in floating {
        let shown = doc.drawable(id, Mode::Block);
        if !shown.trim().is_empty() {
            parts.push(shown);
        }
    }
    let notes = doc.footnotes_markdown();
    if !notes.is_empty() {
        parts.push(notes);
    }
    Ok(Document {
        kind: Kind::Pages,
        markdown: parts.join("\n\n"),
        slide_count: None,
        sheets: Vec::new(),
        notes: Vec::new(),
    })
}
