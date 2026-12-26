use crate::{office_parser, pdf_parser};
use flate2::read::GzDecoder;
use std::fs::File;
use std::io::{BufReader, Read};
use std::path::Path;
use tar::Archive as TarArchive;
use zip::ZipArchive;

/// Разделитель между путём к архиву на диске и внутренним путём файла внутри архива
pub const ARCHIVE_SEP: &str = "::";

/// Максимальный размер одного распакованного файла внутри архива (чтобы не съесть всю RAM на гигантских дампах)
const MAX_ENTRY_BYTES: u64 = 32 * 1024 * 1024;

/// Проверяет, является ли путь файлом поддерживаемого архива
pub fn is_archive_path(path: &Path) -> bool {
    let name_low = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();

    if name_low.ends_with(".tar.gz") || name_low.ends_with(".tar.xz") {
        return name_low.ends_with(".tar.gz");
    }

    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();

    matches!(ext.as_str(), "zip" | "7z" | "tar" | "tgz" | "rar")
}

/// Проверка массива байтов в памяти на бинарность
pub fn is_binary_bytes(slice: &[u8]) -> bool {
    if slice.is_empty() {
        return true;
    }
    let check_len = slice.len().min(4096);
    let sample = &slice[..check_len];
    if sample.contains(&0) {
        return true;
    }
    let ctrl_count = sample
        .iter()
        .filter(|&&b| b < 32 && b != b'\t' && b != b'\n' && b != b'\r')
        .count();
    ctrl_count * 10 > check_len
}

/// Единая функция превращения байтов любого файла (PDF, Office или обычного текста) в строку
pub fn decode_file_bytes(
    ext: &str,
    bytes: &[u8],
    all_files_mode: bool,
    skip_binaries: bool,
) -> Option<String> {
    if pdf_parser::is_pdf_ext(ext) {
        return pdf_parser::extract_pdf_from_bytes(bytes);
    }
    if office_parser::is_office_ext(ext) {
        return office_parser::extract_office_from_bytes(ext, bytes);
    }
    if all_files_mode && skip_binaries && is_binary_bytes(bytes) {
        return None;
    }
    let text = String::from_utf8_lossy(bytes).into_owned();
    if text.trim().is_empty() {
        None
    } else {
        Some(text)
    }
}

fn entry_matches_filter(inner_name: &str, exts: &[String], all_files_mode: bool) -> bool {
    if all_files_mode {
        return true;
    }
    let ext = Path::new(inner_name)
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase())
        .unwrap_or_default();
    exts.iter().any(|x| x == &ext)
}

fn inner_ext(inner_name: &str) -> String {
    Path::new(inner_name)
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase())
        .unwrap_or_default()
}

/// Извлекает все подходящие текстовые/офисные/PDF файлы из архива для индексации.
/// Возвращает список пар: (виртуальный_путь "архив::внутренний_файл", извлечённый_текст)
pub fn extract_archive_entries(
    archive_path: &Path,
    exts: &[String],
    all_files_mode: bool,
    skip_binaries: bool,
) -> Vec<(String, String)> {
    let mut results = Vec::new();
    let archive_str = archive_path.to_string_lossy().to_string();
    let name_low = archive_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();

    if name_low.ends_with(".zip") {
        if let Ok(file) = File::open(archive_path) {
            if let Ok(mut zip) = ZipArchive::new(BufReader::new(file)) {
                for i in 0..zip.len() {
                    if let Ok(mut entry) = zip.by_index(i) {
                        if entry.is_dir() || entry.size() == 0 || entry.size() > MAX_ENTRY_BYTES {
                            continue;
                        }
                        let inner_name = entry.name().to_string();
                        if !entry_matches_filter(&inner_name, exts, all_files_mode) {
                            continue;
                        }
                        let mut buf = Vec::with_capacity(entry.size() as usize);
                        if entry.read_to_end(&mut buf).is_ok() {
                            let ext = inner_ext(&inner_name);
                            if let Some(text) =
                                decode_file_bytes(&ext, &buf, all_files_mode, skip_binaries)
                            {
                                results.push((
                                    format!("{}{}{}", archive_str, ARCHIVE_SEP, inner_name),
                                    text,
                                ));
                            }
                        }
                    }
                }
            }
        }
    } else if name_low.ends_with(".7z") {
        let _ = sevenz_rust::decompress_file_with_extract_fn(
            archive_path,
            ".",
            |entry, reader, _dest| {
                if entry.is_directory() || entry.size() == 0 || entry.size() > MAX_ENTRY_BYTES {
                    return Ok(true);
                }
                let inner_name = entry.name().to_string();
                if !entry_matches_filter(&inner_name, exts, all_files_mode) {
                    return Ok(true);
                }
                let mut buf = Vec::new();
                if reader.read_to_end(&mut buf).is_ok() {
                    let ext = inner_ext(&inner_name);
                    if let Some(text) =
                        decode_file_bytes(&ext, &buf, all_files_mode, skip_binaries)
                    {
                        results.push((
                            format!("{}{}{}", archive_str, ARCHIVE_SEP, inner_name),
                            text,
                        ));
                    }
                }
                Ok(true)
            },
        );
    } else if name_low.ends_with(".tar")
        || name_low.ends_with(".tar.gz")
        || name_low.ends_with(".tgz")
    {
        if let Ok(file) = File::open(archive_path) {
            let reader: Box<dyn Read> =
                if name_low.ends_with(".tar.gz") || name_low.ends_with(".tgz") {
                    Box::new(GzDecoder::new(BufReader::new(file)))
                } else {
                    Box::new(BufReader::new(file))
                };
            let mut archive = TarArchive::new(reader);
            if let Ok(entries) = archive.entries() {
                for entry in entries.flatten() {
                    let size = entry.header().size().unwrap_or(0);
                    if !entry.header().entry_type().is_file()
                        || size == 0
                        || size > MAX_ENTRY_BYTES
                    {
                        continue;
                    }
                    let inner_name = entry
                        .path()
                        .map(|p| p.to_string_lossy().to_string())
                        .unwrap_or_default();
                    if inner_name.is_empty()
                        || !entry_matches_filter(&inner_name, exts, all_files_mode)
                    {
                        continue;
                    }
                    let mut entry_mut = entry;
                    let mut buf = Vec::with_capacity(size as usize);
                    if entry_mut.read_to_end(&mut buf).is_ok() {
                        let ext = inner_ext(&inner_name);
                        if let Some(text) =
                            decode_file_bytes(&ext, &buf, all_files_mode, skip_binaries)
                        {
                            results.push((
                                format!("{}{}{}", archive_str, ARCHIVE_SEP, inner_name),
                                text,
                            ));
                        }
                    }
                }
            }
        }
    } else if name_low.ends_with(".rar") {
        if let Ok(archive) = unrar::Archive::new(archive_path).open_for_processing() {
            let mut cursor = Some(archive);
            while let Some(current) = cursor {
                match current.read_header() {
                    Ok(Some(header)) => {
                        let entry = header.entry();
                        let inner_name = entry.filename.to_string_lossy().to_string();
                        let is_file = entry.is_file();
                        let size = entry.unpacked_size;

                        if is_file
                            && size > 0
                            && size <= MAX_ENTRY_BYTES
                            && entry_matches_filter(&inner_name, exts, all_files_mode)
                        {
                            if let Ok((data, next)) = header.read() {
                                let ext = inner_ext(&inner_name);
                                if let Some(text) =
                                    decode_file_bytes(&ext, &data, all_files_mode, skip_binaries)
                                {
                                    results.push((
                                        format!("{}{}{}", archive_str, ARCHIVE_SEP, inner_name),
                                        text,
                                    ));
                                }
                                cursor = Some(next);
                            } else {
                                break;
                            }
                        } else if let Ok(next) = header.skip() {
                            cursor = Some(next);
                        } else {
                            break;
                        }
                    }
                    _ => break,
                }
            }
        }
    }

    results
}

/// Читает содержимое одного конкретного файла из архива по виртуальному пути "архив::внутренний_путь"
/// (используется при клике на файл для ленивого поиска строк и предпросмотра в правой панели)
pub fn read_single_archive_entry(virtual_path: &str) -> Option<String> {
    let (archive_str, inner_target) = virtual_path.split_once(ARCHIVE_SEP)?;
    let archive_path = Path::new(archive_str);
    let name_low = archive_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let ext = inner_ext(inner_target);

    if name_low.ends_with(".zip") {
        let file = File::open(archive_path).ok()?;
        let mut zip = ZipArchive::new(BufReader::new(file)).ok()?;
        let mut entry = zip.by_name(inner_target).ok()?;
        let mut buf = Vec::new();
        entry.read_to_end(&mut buf).ok()?;
        return decode_file_bytes(&ext, &buf, false, false);
    } else if name_low.ends_with(".7z") {
        let mut found_text: Option<String> = None;
        let _ = sevenz_rust::decompress_file_with_extract_fn(
            archive_path,
            ".",
            |entry, reader, _dest| {
                if found_text.is_some() {
                    return Ok(false);
                }
                if entry.name() == inner_target {
                    let mut buf = Vec::new();
                    if reader.read_to_end(&mut buf).is_ok() {
                        found_text = decode_file_bytes(&ext, &buf, false, false);
                    }
                    return Ok(false);
                }
                Ok(true)
            },
        );
        return found_text;
    } else if name_low.ends_with(".tar")
        || name_low.ends_with(".tar.gz")
        || name_low.ends_with(".tgz")
    {
        let file = File::open(archive_path).ok()?;
        let reader: Box<dyn Read> =
            if name_low.ends_with(".tar.gz") || name_low.ends_with(".tgz") {
                Box::new(GzDecoder::new(BufReader::new(file)))
            } else {
                Box::new(BufReader::new(file))
            };
        let mut archive = TarArchive::new(reader);
        for entry in archive.entries().ok()?.flatten() {
            let inner_name = entry
                .path()
                .map(|p| p.to_string_lossy().to_string())
                .unwrap_or_default();
            if inner_name == inner_target {
                let mut entry_mut = entry;
                let mut buf = Vec::new();
                entry_mut.read_to_end(&mut buf).ok()?;
                return decode_file_bytes(&ext, &buf, false, false);
            }
        }
    } else if name_low.ends_with(".rar") {
        let archive = unrar::Archive::new(archive_path)
            .open_for_processing()
            .ok()?;
        let mut cursor = Some(archive);
        while let Some(current) = cursor {
            match current.read_header() {
                Ok(Some(header)) => {
                    let inner_name = header.entry().filename.to_string_lossy().to_string();
                    if inner_name == inner_target {
                        let (data, _) = header.read().ok()?;
                        return decode_file_bytes(&ext, &data, false, false);
                    } else if let Ok(next) = header.skip() {
                        cursor = Some(next);
                    } else {
                        break;
                    }
                }
                _ => break,
            }
        }
    }

    None
}
