//! Numbers: each sheet, and each table on it as a Markdown table, with the text of shapes and
//! text boxes beside them.

use super::text::Mode;
use super::{table, types, Doc, Document, Kind, Options, SheetSummary, TableSummary};

/// Rows shown per table when no table is asked for, and when one is.
const ROWS_EACH: usize = 100;
const ROWS_ONE: usize = 500;

pub fn read(doc: &Doc, options: &Options) -> Result<Document, String> {
    let (_, root) = doc
        .objects
        .get(1)
        .filter(|(ty, _)| *ty == types::TN_DOCUMENT)
        .or_else(|| doc.find(types::TN_DOCUMENT).and_then(|(id, _)| doc.objects.get(id)))
        .ok_or("This Numbers document couldn't be read: its sheets are missing.")?;
    let sheets: Vec<(String, Vec<u64>)> = root
        .references(1)
        .into_iter()
        .filter_map(|s| {
            let (ty, m) = doc.objects.get(s)?;
            (ty == types::TN_SHEET).then(|| (m.str(1).unwrap_or_default(), m.references(2)))
        })
        .collect();

    let wanted_sheet = |i: usize, name: &str| match options.sheet.as_deref().map(str::trim) {
        None | Some("") => true,
        Some(s) => s.parse::<usize>().is_ok_and(|n| n == i + 1) || s.eq_ignore_ascii_case(name),
    };
    let wanted_table = |name: &str| match options.table.as_deref().map(str::trim) {
        None | Some("") => true,
        Some(t) => t.eq_ignore_ascii_case(name),
    };
    let narrowed = options.table.is_some() || options.sheet.is_some();
    let max_rows = options
        .max_rows
        .unwrap_or(if narrowed { ROWS_ONE } else { ROWS_EACH })
        .max(1);
    let first = options.start_row.unwrap_or(1).max(1) - 1;

    let mut summaries = Vec::new();
    let mut parts = Vec::new();
    let mut matched_sheet = false;
    let mut matched_table = false;
    for (i, (name, drawables)) in sheets.iter().enumerate() {
        let mut summary = SheetSummary { name: name.clone(), tables: Vec::new() };
        let show_sheet = wanted_sheet(i, name);
        matched_sheet |= show_sheet;
        let mut sheet_parts = Vec::new();
        for &d in drawables {
            let Some(ty) = doc.objects.get(d).map(|(ty, _)| ty) else { continue };
            if ty == types::TABLE_INFO {
                let Some(shape) = table::shape(doc, d) else { continue };
                let table_name = shape.name.clone();
                summary.tables.push(TableSummary {
                    name: shape.name,
                    rows: shape.rows,
                    columns: shape.columns,
                });
                if !show_sheet || !wanted_table(&table_name) {
                    continue;
                }
                matched_table = true;
                let mut s = format!("### {table_name}");
                match table::read(doc, d, first, max_rows) {
                    Ok(grid) => {
                        s.push_str("\n\n");
                        s.push_str(&grid.markdown());
                        if let Some(n) = grid.cut_note() {
                            s.push_str(&format!(
                                "\n\n_{n} Use start_row and max_rows to read other rows._"
                            ));
                        }
                    }
                    Err(e) => s.push_str(&format!("\n\n_{e}_")),
                }
                sheet_parts.push(s);
            } else if show_sheet && options.table.is_none() {
                let shown = doc.drawable(d, Mode::Block);
                if !shown.trim().is_empty() {
                    sheet_parts.push(shown);
                }
            }
        }
        if show_sheet && !sheet_parts.is_empty() {
            parts.push(format!("## {name}\n\n{}", sheet_parts.join("\n\n")));
        }
        summaries.push(summary);
    }

    let mut notes = Vec::new();
    if options.sheet.is_some() && !matched_sheet {
        notes.push("No sheet has that name or number. The sheets are listed with the result.".into());
    } else if options.table.is_some() && !matched_table {
        notes.push("No table has that name. The tables are listed with the result.".into());
    }
    Ok(Document {
        kind: Kind::Numbers,
        markdown: parts.join("\n\n"),
        slide_count: None,
        sheets: summaries,
        notes,
    })
}
