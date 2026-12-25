//! Saving a result set as CSV, JSON or Excel.

use crate::error::{err, Result};
use rust_xlsxwriter::{Color, Format, Workbook};
use serde_json::{Map, Value};
use std::path::Path;

type Rows = [Map<String, Value>];

fn cell_text(v: Option<&Value>) -> String {
    match v {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(s)) => s.clone(),
        Some(other) => other.to_string(),
    }
}

fn csv_field(s: String) -> String {
    if s.contains(['"', ',', '\n', '\r']) { format!("\"{}\"", s.replace('"', "\"\"")) } else { s }
}

pub fn csv(path: &Path, columns: &[String], rows: &Rows) -> Result<()> {
    // The BOM makes Excel open UTF-8 correctly.
    let mut out = String::from("\u{feff}");
    out += &columns.iter().cloned().map(csv_field).collect::<Vec<_>>().join(",");
    for row in rows {
        out += "\r\n";
        out += &columns.iter().map(|c| csv_field(cell_text(row.get(c)))).collect::<Vec<_>>().join(",");
    }
    Ok(std::fs::write(path, out)?)
}

pub fn json(path: &Path, rows: &Rows) -> Result<()> {
    Ok(std::fs::write(path, serde_json::to_string_pretty(rows)?)?)
}

/// Excel's own limits.
const MAX_ROWS: usize = 1_048_575;
const MAX_CELL: usize = 32_767;

pub fn xlsx(path: &Path, columns: &[String], rows: &Rows) -> Result<()> {
    if rows.len() > MAX_ROWS {
        return err("Excel files can hold at most 1,048,575 rows. Export as CSV instead.");
    }
    let mut book = Workbook::new();
    let head = Format::new().set_bold().set_background_color(Color::RGB(0xEEF2FF));
    let sheet = book.add_worksheet();
    let fail = |e: rust_xlsxwriter::XlsxError| e.to_string();
    sheet.set_name("Result").map_err(fail)?;
    for (i, name) in columns.iter().enumerate() {
        let c = u16::try_from(i).map_err(|_| "Excel files can hold at most 16,384 columns")?;
        sheet.write_string_with_format(0, c, name.as_str(), &head).map_err(fail)?;
        let mut width = name.chars().count();
        for (r, row) in rows.iter().enumerate() {
            let r = r as u32 + 1;
            let v = row.get(name);
            let text = cell_text(v);
            width = width.max(text.chars().count());
            match v {
                Some(Value::Number(n)) if n.as_f64().is_some() => {
                    sheet.write_number(r, c, n.as_f64().unwrap_or_default()).map_err(fail)?;
                }
                Some(Value::Bool(b)) => {
                    sheet.write_boolean(r, c, *b).map_err(fail)?;
                }
                _ if text.is_empty() => {}
                _ => {
                    // Longer text would make the whole file unreadable for Excel.
                    let text = if text.len() > MAX_CELL { shorten(&text) } else { text };
                    sheet.write_string(r, c, text).map_err(fail)?;
                }
            }
        }
        sheet.set_column_width(c, (width + 2).clamp(10, 60) as f64).map_err(fail)?;
    }
    book.save(path).map_err(fail)?;
    Ok(())
}

fn shorten(s: &str) -> String {
    let mut units = 0;
    s.chars()
        .take_while(|c| {
            units += c.len_utf16();
            units <= MAX_CELL
        })
        .collect()
}
