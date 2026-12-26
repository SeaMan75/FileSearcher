use calamine::{open_workbook_auto, open_workbook_auto_from_rs, Data, Reader};
use quick_xml::events::Event;
use quick_xml::Reader as XmlReader;
use std::io::{Cursor, Read};
use std::path::Path;
use zip::ZipArchive;

/// Проверяет, относится ли расширение к поддерживаемым документам Word / Excel
pub fn is_office_ext(ext: &str) -> bool {
    matches!(
        ext.to_ascii_lowercase().as_str(),
        "docx" | "xlsx" | "xls" | "ods" | "xlsm" | "xlsb"
    )
}

/// Извлекает текст из Word (.docx) из байтов
pub fn extract_docx_from_bytes(bytes: &[u8]) -> Option<String> {
    let cursor = Cursor::new(bytes);
    let mut archive = ZipArchive::new(cursor).ok()?;
    let mut doc_xml = archive.by_name("word/document.xml").ok()?;
    let mut xml_str = String::new();
    doc_xml.read_to_string(&mut xml_str).ok()?;

    let mut reader = XmlReader::from_str(&xml_str);
    reader.config_mut().trim_text(false);

    let mut out = String::new();
    let mut buf = Vec::new();
    let mut in_text_tag = false;

    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(ref e)) => {
                let name = e.name();
                if name.as_ref() == b"w:t" {
                    in_text_tag = true;
                }
            }
            Ok(Event::End(ref e)) => {
                let name = e.name();
                if name.as_ref() == b"w:t" {
                    in_text_tag = false;
                } else if name.as_ref() == b"w:p" || name.as_ref() == b"w:tr" {
                    out.push('\n');
                } else if name.as_ref() == b"w:tc" {
                    out.push('\t');
                }
            }
            Ok(Event::Empty(ref e)) => {
                let name = e.name();
                if name.as_ref() == b"w:br" || name.as_ref() == b"w:cr" {
                    out.push('\n');
                } else if name.as_ref() == b"w:tab" {
                    out.push('\t');
                }
            }
            Ok(Event::Text(e)) => {
                if in_text_tag {
                    if let Ok(t) = e.unescape() {
                        out.push_str(&t);
                    }
                }
            }
            Ok(Event::Eof) => break,
            Err(_) => break,
            _ => {}
        }
        buf.clear();
    }

    if out.trim().is_empty() {
        None
    } else {
        Some(out)
    }
}

fn format_spreadsheet_workbook<RS: std::io::Read + std::io::Seek>(
    mut workbook: calamine::Sheets<RS>,
) -> Option<String> {
    let sheet_names = workbook.sheet_names().to_vec();
    let mut out = String::new();

    for sheet_name in sheet_names {
        if let Ok(range) = workbook.worksheet_range(&sheet_name) {
            out.push_str(&format!("=== Лист: {} ===\n", sheet_name));
            for row in range.rows() {
                let mut row_parts = Vec::new();
                for cell in row {
                    let cell_str = match cell {
                        Data::Empty => String::new(),
                        Data::String(s) => s.clone(),
                        Data::Float(f) => f.to_string(),
                        Data::Int(i) => i.to_string(),
                        Data::Bool(b) => b.to_string(),
                        Data::DateTime(dt) => dt.to_string(),
                        Data::DateTimeIso(s) => s.clone(),
                        Data::DurationIso(s) => s.clone(),
                        Data::Error(e) => format!("{:?}", e),
                    };
                    row_parts.push(cell_str);
                }
                let joined = row_parts.join("\t");
                if !joined.trim().is_empty() {
                    out.push_str(joined.trim_end());
                    out.push('\n');
                }
            }
            out.push('\n');
        }
    }

    if out.trim().is_empty() {
        None
    } else {
        Some(out)
    }
}

/// Извлекает текст из офисного файла на диске (.docx, .xlsx, .xls, .ods)
pub fn extract_office_from_path(path: &Path) -> Option<String> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    if ext == "docx" {
        let bytes = std::fs::read(path).ok()?;
        extract_docx_from_bytes(&bytes)
    } else if matches!(ext.as_str(), "xlsx" | "xls" | "ods" | "xlsm" | "xlsb") {
        let workbook = open_workbook_auto(path).ok()?;
        format_spreadsheet_workbook(workbook)
    } else {
        None
    }
}

/// Извлекает текст из офисного файла в памяти (пригодится для документов внутри архивов)
pub fn extract_office_from_bytes(ext: &str, bytes: &[u8]) -> Option<String> {
    let low = ext.to_ascii_lowercase();
    if low == "docx" {
        extract_docx_from_bytes(bytes)
    } else if matches!(low.as_str(), "xlsx" | "xls" | "ods" | "xlsm" | "xlsb") {
        let cursor = Cursor::new(bytes);
        let workbook = open_workbook_auto_from_rs(cursor).ok()?;
        format_spreadsheet_workbook(workbook)
    } else {
        None
    }
}
