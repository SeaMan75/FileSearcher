use std::path::Path;

/// Проверяет, является ли расширение PDF
pub fn is_pdf_ext(ext: &str) -> bool {
    ext.eq_ignore_ascii_case("pdf")
}

/// Извлекает текст из PDF-файла на диске
pub fn extract_pdf_from_path(path: &Path) -> Option<String> {
    let text = pdf_extract::extract_text(path).ok()?;
    let trimmed = text.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(text)
    }
}

/// Извлекает текст из PDF в виде массива байтов (пригодится для PDF внутри архивов)
pub fn extract_pdf_from_bytes(bytes: &[u8]) -> Option<String> {
    let text = pdf_extract::extract_text_from_mem(bytes).ok()?;
    let trimmed = text.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(text)
    }
}
