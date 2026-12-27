#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
mod archive_parser;
mod office_parser;
mod pdf_parser;
mod folder_tree;


use eframe::egui;
use rayon::prelude::*;
use regex::{Regex, RegexBuilder};
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use tantivy::collector::DocSetCollector;
use tantivy::query::QueryParser;
use tantivy::schema::*;
use tantivy::{Index, TantivyDocument, doc};

const MAX_DEPTH: usize = 30;
const BASE_INDEX_DIR: &str = ".search_index";
const GLOBAL_CFG_FILE: &str = "./filesearcher.cfg";
const INDEX_META_FILE: &str = "meta.cfg";
const MAX_HISTORY: usize = 50;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    Indexing,
}

#[derive(Clone, Copy, Default)]
struct SearchOptions {
    case_sensitive: bool,
    use_regex: bool,
    whole_word: bool,
}

#[derive(Default)]
struct IndexProgress {
    total: AtomicUsize,
    done: AtomicUsize,
    current_name: Mutex<String>,
    phase: Mutex<Option<Phase>>,
    finished: AtomicBool,
    error: Mutex<Option<String>>,
}

#[derive(Clone)]
struct IndexProfile {
    name: String,
    active: bool,
    folders: Vec<PathBuf>,
    extensions: String,
    skip_binaries: bool,
}

impl IndexProfile {
    fn new(name: String) -> Self {
        Self {
            name,
            active: true,
            folders: Vec::new(),
            extensions: String::new(),
            skip_binaries: true,
        }
    }

    fn dir_path(&self) -> PathBuf {
        PathBuf::from(BASE_INDEX_DIR).join(&self.name)
    }

    fn meta_path(&self) -> PathBuf {
        self.dir_path().join(INDEX_META_FILE)
    }

    fn save_meta(&self) {
        let dir = self.dir_path();
        let _ = std::fs::create_dir_all(&dir);
        let mut s = String::new();
        s.push_str(&self.extensions);
        s.push('\n');
        s.push_str(if self.skip_binaries { "1\n" } else { "0\n" });
        for f in &self.folders {
            s.push_str(&f.to_string_lossy());
            s.push('\n');
        }
        let _ = std::fs::write(self.meta_path(), s);
    }

    fn load_from_dir(dir: &Path) -> Option<Self> {
        let name = dir.file_name()?.to_string_lossy().to_string();
        let meta_file = dir.join(INDEX_META_FILE);
        let mut profile = Self::new(name);
        if let Ok(data) = std::fs::read_to_string(meta_file) {
            let lines: Vec<&str> = data.lines().collect();
            if !lines.is_empty() {
                profile.extensions = lines[0].to_string();
            }
            if lines.len() >= 2 {
                profile.skip_binaries = lines[1].trim() != "0";
            }
            for line in lines.iter().skip(2) {
                let trimmed = line.trim();
                if !trimmed.is_empty() {
                    profile.folders.push(PathBuf::from(trimmed));
                }
            }
        }
        Some(profile)
    }
}

struct SearchIndex {
    index: Index,
    content_field: Field,
    path_field: Field,
    mtime_field: Field,
}

impl SearchIndex {
    fn new(index_path: &Path) -> tantivy::Result<Self> {
        let mut sb = Schema::builder();
        let content_field = sb.add_text_field("content", TEXT);
        let path_field = sb.add_text_field("path", STRING | STORED);
        let mtime_field = sb.add_u64_field("mtime", STORED);
        let schema = sb.build();

        std::fs::create_dir_all(index_path)
            .map_err(|e| tantivy::TantivyError::IoError(e.into()))?;

        let index = Index::create_in_dir(index_path, schema)?;
        Ok(Self {
            index,
            content_field,
            path_field,
            mtime_field,
        })
    }

    fn open(index_path: &Path) -> tantivy::Result<Self> {
        let index = Index::open_in_dir(index_path)?;
        let schema = index.schema();
        let mtime_field = schema
            .get_field("mtime")
            .map_err(|_| tantivy::TantivyError::SchemaError("Старый формат индекса".into()))?;
        Ok(Self {
            index,
            content_field: schema.get_field("content").unwrap(),
            path_field: schema.get_field("path").unwrap(),
            mtime_field,
        })
    }

    fn load_indexed_mtimes(&self) -> tantivy::Result<std::collections::HashMap<String, u64>> {
        let reader = self.index.reader()?;
        let searcher = reader.searcher();
        let mut map = std::collections::HashMap::new();
        for segment_reader in searcher.segment_readers() {
            let store_reader = segment_reader.get_store_reader(1)?;
            for doc_id in 0..segment_reader.max_doc() {
                if segment_reader.is_deleted(doc_id) {
                    continue;
                }
                if let Ok(d) = store_reader.get::<TantivyDocument>(doc_id) {
                    if let (Some(p), Some(mt)) = (
                        d.get_first(self.path_field).and_then(|v| v.as_str()),
                        d.get_first(self.mtime_field).and_then(|v| v.as_u64()),
                    ) {
                        map.insert(p.to_string(), mt);
                    }
                }
            }
        }
        Ok(map)
    }

    fn search_candidates(&self, q: &str) -> tantivy::Result<Vec<String>> {
        let reader = self.index.reader()?;
        let searcher = reader.searcher();
        let mut qp = QueryParser::for_index(&self.index, vec![self.content_field]);
        qp.set_conjunction_by_default();

        let query = qp.parse_query(q)?;
        let doc_addresses = searcher.search(&query, &DocSetCollector)?;

        let mut paths = Vec::with_capacity(doc_addresses.len());
        for addr in doc_addresses {
            let d: TantivyDocument = searcher.doc(addr)?;
            if let Some(p) = d.get_first(self.path_field).and_then(|v| v.as_str()) {
                paths.push(p.to_string());
            }
        }
        Ok(paths)
    }

    fn all_indexed_paths(&self) -> tantivy::Result<Vec<String>> {
        let reader = self.index.reader()?;
        let searcher = reader.searcher();
        let mut paths = Vec::new();
        for segment_reader in searcher.segment_readers() {
            let store_reader = segment_reader.get_store_reader(1)?;
            for doc_id in 0..segment_reader.max_doc() {
                if segment_reader.is_deleted(doc_id) {
                    continue;
                }
                if let Ok(d) = store_reader.get::<TantivyDocument>(doc_id) {
                    if let Some(p) = d.get_first(self.path_field).and_then(|v| v.as_str()) {
                        paths.push(p.to_string());
                    }
                }
            }
        }
        Ok(paths)
    }
}

fn parse_extensions(raw: &str) -> (Vec<String>, bool) {
    let items: Vec<String> = raw
        .split(',')
        .map(|s| {
            s.trim()
                .trim_start_matches('*')
                .trim_start_matches('.')
                .to_lowercase()
        })
        .filter(|s| !s.is_empty())
        .collect();

    if items.is_empty() || items.iter().any(|x| x == "*") {
        (Vec::new(), true)
    } else {
        (items, false)
    }
}

fn is_likely_binary_file(path: &Path) -> bool {
    let mut file = match std::fs::File::open(path) {
        Ok(f) => f,
        Err(_) => return true,
    };
    let mut buf = [0u8; 4096];
    let n = match file.read(&mut buf) {
        Ok(0) => return true,
        Ok(n) => n,
        Err(_) => return true,
    };
    let slice = &buf[..n];
    if slice.contains(&0) {
        return true;
    }
    let ctrl_count = slice
        .iter()
        .filter(|&&b| b < 32 && b != b'\t' && b != b'\n' && b != b'\r')
        .count();
    ctrl_count * 10 > n
}

/// Универсальное чтение текста для поиска строк и предпросмотра (поддерживает архивы, PDF, Office и обычный текст)
fn load_any_text_by_virtual_path(virtual_path: &str) -> Option<String> {
    if virtual_path.contains(archive_parser::ARCHIVE_SEP) {
        return archive_parser::read_single_archive_entry(virtual_path);
    }
    let path = Path::new(virtual_path);
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();

    if pdf_parser::is_pdf_ext(&ext) {
        return pdf_parser::extract_pdf_from_path(path);
    }
    if office_parser::is_office_ext(&ext) {
        return office_parser::extract_office_from_path(path);
    }
    let bytes = std::fs::read(path).ok()?;
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

fn build_highlight_regex(raw_query: &str, opts: SearchOptions) -> Result<Option<Regex>, String> {
    let q = raw_query.trim();
    if q.is_empty() {
        return Ok(None);
    }

    let pattern = if opts.use_regex {
        if opts.whole_word {
            format!(r"\b(?:{})\b", q)
        } else {
            q.to_string()
        }
    } else if q.starts_with('"') && q.ends_with('"') && q.len() >= 2 {
        let inner = regex::escape(&q[1..q.len() - 1]);
        if inner.is_empty() {
            return Ok(None);
        }
        if opts.whole_word {
            format!(r"\b{}\b", inner)
        } else {
            inner
        }
    } else {
        let mut positive_parts = Vec::new();
        let mut skip_next = false;

        let tokens: Vec<&str> = q.split_whitespace().collect();
        for &tok in &tokens {
            if skip_next {
                skip_next = false;
                continue;
            }
            if matches!(tok, "AND" | "OR") {
                continue;
            }
            if tok == "NOT" {
                skip_next = true;
                continue;
            }
            if tok.starts_with('-') {
                continue;
            }
            let clean = tok.trim_start_matches('+').trim_matches('"');
            if clean.is_empty() {
                continue;
            }
            let mut escaped = String::new();
            for ch in clean.chars() {
                match ch {
                    '*' => escaped.push_str(r"\w*"),
                    '?' => escaped.push('.'),
                    _ => escaped.push_str(&regex::escape(&ch.to_string())),
                }
            }
            if opts.whole_word {
                positive_parts.push(format!(r"\b{}\b", escaped));
            } else {
                positive_parts.push(escaped);
            }
        }

        if positive_parts.is_empty() {
            return Ok(None);
        }
        positive_parts.join("|")
    };

    RegexBuilder::new(&pattern)
        .case_insensitive(!opts.case_sensitive)
        .build()
        .map(Some)
        .map_err(|e| format!("Ошибка в регулярном выражении: {}", e))
}

fn extract_excluded_words(raw_query: &str, opts: SearchOptions) -> Vec<String> {
    if opts.use_regex {
        return Vec::new();
    }
    let mut excluded = Vec::new();
    let tokens: Vec<&str> = raw_query.split_whitespace().collect();
    let mut next_is_not = false;
    for tok in tokens {
        if tok == "NOT" {
            next_is_not = true;
            continue;
        }
        if next_is_not {
            next_is_not = false;
            let clean = tok.trim_matches('"');
            if !clean.is_empty() {
                excluded.push(if opts.case_sensitive {
                    clean.to_string()
                } else {
                    clean.to_lowercase()
                });
            }
            continue;
        }
        if let Some(rest) = tok.strip_prefix('-') {
            let clean = rest.trim_matches('"');
            if !clean.is_empty() {
                excluded.push(if opts.case_sensitive {
                    clean.to_string()
                } else {
                    clean.to_lowercase()
                });
            }
        }
    }
    excluded
}

fn find_line_spans(line: &str, re: &Option<Regex>) -> Vec<(usize, usize)> {
    match re {
        Some(r) => r
            .find_iter(line)
            .filter(|m| m.start() < m.end())
            .map(|m| (m.start(), m.end()))
            .collect(),
        None => Vec::new(),
    }
}

fn get_file_mtime(path: &Path) -> u64 {
    std::fs::metadata(path)
        .and_then(|m| m.modified())
        .and_then(|t| {
            t.duration_since(std::time::UNIX_EPOCH)
                .map_err(|e| std::io::Error::new(std::io::ErrorKind::Other, e))
        })
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn stream_files(
    root: &Path,
    exts: &[String],
    all_files_mode: bool,
    depth: usize,
    stop: &AtomicBool,
    tx: &std::sync::mpsc::SyncSender<PathBuf>,
    found_counter: &AtomicUsize,
) {
    if stop.load(Ordering::Relaxed) || depth > MAX_DEPTH {
        return;
    }
    let entries = match std::fs::read_dir(root) {
        Ok(e) => e,
        Err(_) => return,
    };
    for entry in entries.flatten() {
        if stop.load(Ordering::Relaxed) {
            return;
        }
        let path = entry.path();
        let ft = match entry.file_type() {
            Ok(t) => t,
            Err(_) => continue,
        };
        if ft.is_dir() {
            stream_files(
                &path,
                exts,
                all_files_mode,
                depth + 1,
                stop,
                tx,
                found_counter,
            );
        } else if ft.is_file() {
            let ok = if all_files_mode || archive_parser::is_archive_path(&path) {
                true
            } else {
                path.extension()
                    .and_then(|e| e.to_str())
                    .map(|e| exts.iter().any(|x| x == &e.to_lowercase()))
                    .unwrap_or(false)
            };
            if ok {
                found_counter.fetch_add(1, Ordering::Relaxed);
                if tx.send(path).is_err() {
                    return;
                }
            }
        }
    }
}

struct SearchResultData {
    results: BTreeMap<String, Vec<(u64, String)>>,
    status: String,
    regex: Option<Regex>,
}

enum ResultRow {
    FileHeader {
        path: String,
        name: String,
        count: usize,
        expanded: bool,
    },
    FilePath(String),
    MatchLine {
        path: String,
        ln: u64,
        content: String,
    },
}

struct FileSearcherApp {
    profiles: Vec<IndexProfile>,
    selected_profile_idx: usize,
    new_index_name: String,
    pending_delete_after_merge: Option<(String, Vec<String>)>,

    query: String,
    search_opts: SearchOptions,
    compiled_regex: Option<Regex>,
    show_help: bool,
    results: BTreeMap<String, Vec<(u64, String)>>,
    selected_file: Option<String>,
    file_content: String,
    matched_lines: Vec<u64>,
    status: String,

    is_indexing: bool,
    progress: Arc<IndexProgress>,
    stop: Arc<AtomicBool>,
    cancel_confirm: bool,

    search_history: Vec<String>,
    show_history: bool,
    target_scroll_line: Option<u64>,

    is_searching: bool,
    search_rx: Option<std::sync::mpsc::Receiver<SearchResultData>>,
    expanded_files: HashSet<String>,
    cached_rows: Vec<ResultRow>,
    lazy_lines: bool,
    result_filter: String,
    folder_tree_dialog: folder_tree::FolderTreeDialog,
}

impl Default for FileSearcherApp {
    fn default() -> Self {
        let mut profiles = Vec::new();
        let base_dir = PathBuf::from(BASE_INDEX_DIR);
        let _ = std::fs::create_dir_all(&base_dir);

        if let Ok(entries) = std::fs::read_dir(&base_dir) {
            for entry in entries.flatten() {
                if entry.file_type().map(|t| t.is_dir()).unwrap_or(false) {
                    if let Some(prof) = IndexProfile::load_from_dir(&entry.path()) {
                        profiles.push(prof);
                    }
                }
            }
        }
        profiles.sort_by(|a, b| a.name.cmp(&b.name));

        if profiles.is_empty() {
            let def = IndexProfile::new("default".to_string());
            def.save_meta();
            profiles.push(def);
        }

        let mut app = Self {
            profiles,
            selected_profile_idx: 0,
            new_index_name: String::new(),
            pending_delete_after_merge: None,

            query: String::new(),
            search_opts: SearchOptions::default(),
            compiled_regex: None,
            show_help: false,
            results: BTreeMap::new(),
            selected_file: None,
            file_content: String::new(),
            matched_lines: Vec::new(),
            status: "Готов к работе".to_string(),

            is_indexing: false,
            progress: Arc::new(IndexProgress::default()),
            stop: Arc::new(AtomicBool::new(false)),
            cancel_confirm: false,

            search_history: Vec::new(),
            show_history: false,
            target_scroll_line: None,

            is_searching: false,
            search_rx: None,
            expanded_files: HashSet::new(),
            cached_rows: Vec::new(),
            lazy_lines: true,
            result_filter: String::new(),
            folder_tree_dialog: folder_tree::FolderTreeDialog::default(),
        };

        if let Ok(data) = std::fs::read_to_string(GLOBAL_CFG_FILE) {
            let lines: Vec<&str> = data.lines().collect();
            let mut idx = 0;
            if idx < lines.len() && (lines[idx] == "0" || lines[idx] == "1") {
                app.lazy_lines = lines[idx] == "1";
                idx += 1;
            }
            if idx < lines.len() {
                let active_names: HashSet<&str> =
                    lines[idx].split('|').filter(|s| !s.is_empty()).collect();
                if !active_names.is_empty() {
                    for p in &mut app.profiles {
                        p.active = active_names.contains(p.name.as_str());
                    }
                }
                idx += 1;
            }
            while idx < lines.len() {
                let h = lines[idx].trim();
                if !h.is_empty() {
                    app.search_history.push(h.to_string());
                }
                idx += 1;
            }
        }

        app
    }
}

fn matches_result_filter(path: &str, filter_raw: &str) -> bool {
    let trimmed = filter_raw.trim();
    if trimmed.is_empty() {
        return true;
    }
    let path_low = path.to_lowercase();
    let file_name_low = path
        .rsplit('\\')
        .next()
        .or_else(|| path.rsplit('/').next())
        .unwrap_or(path)
        .to_lowercase();

    let mut include_patterns = Vec::new();
    let mut exclude_patterns = Vec::new();

    for part in trimmed.split(',') {
        let p = part.trim().to_lowercase();
        if p.is_empty() {
            continue;
        }
        if let Some(ex) = p.strip_prefix('!').or_else(|| p.strip_prefix('-')) {
            if !ex.is_empty() {
                exclude_patterns.push(ex.to_string());
            }
        } else {
            include_patterns.push(p);
        }
    }

    let wildcard_match = |pat: &str, text: &str| -> bool {
        if !pat.contains('*') && !pat.contains('?') {
            return text.contains(pat);
        }
        let mut re_str = String::from("^");
        for ch in pat.chars() {
            match ch {
                '*' => re_str.push_str(".*"),
                '?' => re_str.push('.'),
                _ => re_str.push_str(&regex::escape(&ch.to_string())),
            }
        }
        re_str.push('$');
        Regex::new(&re_str).map(|r| r.is_match(text)).unwrap_or(false)
    };

    // Сначала проверяем исключения (!*.bak) по имени файла или полному пути
    for ex in &exclude_patterns {
        let target = if ex.contains('\\') || ex.contains('/') {
            &path_low
        } else {
            &file_name_low
        };
        if wildcard_match(ex, target) {
            return false;
        }
    }

    if include_patterns.is_empty() {
        return true;
    }

    // Должно совпасть хотя бы с одной положительной маской
    include_patterns.iter().any(|inc| {
        let target = if inc.contains('\\') || inc.contains('/') {
            &path_low
        } else {
            &file_name_low
        };
        wildcard_match(inc, target)
    })
}

impl FileSearcherApp {
    fn save_global_config(&self) {
        let mut s = String::new();
        s.push_str(if self.lazy_lines { "1\n" } else { "0\n" });
        let active_list: Vec<&str> = self
            .profiles
            .iter()
            .filter(|p| p.active)
            .map(|p| p.name.as_str())
            .collect();
        s.push_str(&active_list.join("|"));
        s.push('\n');
        for h in &self.search_history {
            s.push_str(h);
            s.push('\n');
        }
        let _ = std::fs::write(GLOBAL_CFG_FILE, s);
    }

    fn add_to_history(&mut self, query: String) {
        if query.trim().is_empty() {
            return;
        }
        self.search_history.retain(|h| h != &query);
        self.search_history.insert(0, query);
        if self.search_history.len() > MAX_HISTORY {
            self.search_history.truncate(MAX_HISTORY);
        }
        self.save_global_config();
    }

    fn rebuild_rows(&mut self) {
        self.cached_rows.clear();
        for (path, lines) in &self.results {
            if !matches_result_filter(path, &self.result_filter) {
                continue;
            }
            let base_name = path
                .rsplit('\\')
                .next()
                .or_else(|| path.rsplit('/').next())
                .unwrap_or(path);
            let name = if path.contains(archive_parser::ARCHIVE_SEP) {
                format!("📦 {}", base_name)
            } else {
                base_name.to_string()
            };
            let expanded = self.expanded_files.contains(path);

            self.cached_rows.push(ResultRow::FileHeader {
                path: path.clone(),
                name,
                count: lines.len(),
                expanded,
            });

            if expanded {
                self.cached_rows.push(ResultRow::FilePath(path.clone()));
                for (ln, content) in lines {
                    self.cached_rows.push(ResultRow::MatchLine {
                        path: path.clone(),
                        ln: *ln,
                        content: content.clone(),
                    });
                }
            }
        }
    }

    fn run_indexing_profiles(&mut self, targets: Vec<IndexProfile>, full_rebuild: bool) {
        if self.is_indexing || targets.is_empty() {
            return;
        }
        for p in &targets {
            p.save_meta();
        }
        self.save_global_config();

        let progress = Arc::new(IndexProgress::default());
        *progress.phase.lock().unwrap() = Some(Phase::Indexing);
        self.progress = progress.clone();
        let stop = Arc::new(AtomicBool::new(false));
        self.stop = stop.clone();
        self.is_indexing = true;
        self.cancel_confirm = false;
        self.status = if full_rebuild {
            "Полная пересборка выбранных индексов…".to_string()
        } else {
            "Инкрементальное обновление выбранных индексов…".to_string()
        };
        self.results.clear();
        self.cached_rows.clear();

        thread::spawn(move || {
            for prof in targets {
                if stop.load(Ordering::Relaxed) {
                    break;
                }
                if prof.folders.is_empty() {
                    continue;
                }
                *progress.current_name.lock().unwrap() = prof.name.clone();
                let index_path = prof.dir_path();
                let (extensions, all_files_mode) = parse_extensions(&prof.extensions);
                let skip_binaries = prof.skip_binaries && all_files_mode;

                let (idx, existing_mtimes) = if !full_rebuild {
                    match SearchIndex::open(&index_path) {
                        Ok(existing) => {
                            let mtimes = existing.load_indexed_mtimes().unwrap_or_default();
                            (existing, mtimes)
                        }
                        Err(_) => {
                            let _ = std::fs::remove_dir_all(&index_path);
                            match SearchIndex::new(&index_path) {
                                Ok(i) => (i, std::collections::HashMap::new()),
                                Err(e) => {
                                    *progress.error.lock().unwrap() = Some(e.to_string());
                                    progress.finished.store(true, Ordering::Release);
                                    return;
                                }
                            }
                        }
                    }
                } else {
                    let _ = std::fs::remove_dir_all(&index_path);
                    match SearchIndex::new(&index_path) {
                        Ok(i) => (i, std::collections::HashMap::new()),
                        Err(e) => {
                            *progress.error.lock().unwrap() = Some(e.to_string());
                            progress.finished.store(true, Ordering::Release);
                            return;
                        }
                    }
                };
                prof.save_meta();

                let mut writer = match idx.index.writer(150_000_000) {
                    Ok(w) => w,
                    Err(e) => {
                        *progress.error.lock().unwrap() = Some(e.to_string());
                        progress.finished.store(true, Ordering::Release);
                        return;
                    }
                };

                let (tx, rx) = std::sync::mpsc::sync_channel::<PathBuf>(2048);
                let stop_walker = stop.clone();
                let progress_walker = progress.clone();
                let folders = prof.folders.clone();

                let walker_extensions = extensions.clone();
                let walker_handle = thread::spawn(move || {
                    for f in &folders {
                        if stop_walker.load(Ordering::Relaxed) {
                            break;
                        }
                        stream_files(
                            f,
                            &walker_extensions,
                            all_files_mode,
                            0,
                            &stop_walker,
                            &tx,
                            &progress_walker.total,
                        );
                    }
                });


                let seen_paths = Mutex::new(HashSet::with_capacity(existing_mtimes.len()));

                rx.into_iter().par_bridge().for_each(|file_path| {
                    if stop.load(Ordering::Relaxed) {
                        return;
                    }
                    let path_str = file_path.to_string_lossy().to_string();
                    let mtime = get_file_mtime(&file_path);

                    // 1. Ветка для архивов (.zip, .7z, .tar.gz, .rar)
                    if archive_parser::is_archive_path(&file_path) {
                        let prefix = format!("{}{}", path_str, archive_parser::ARCHIVE_SEP);
                        let archive_unchanged = mtime != 0
                            && existing_mtimes
                                .iter()
                                .any(|(k, &old_mt)| k.starts_with(&prefix) && old_mt == mtime);

                        if archive_unchanged {
                            let mut seen = seen_paths.lock().unwrap();
                            for k in existing_mtimes.keys() {
                                if k.starts_with(&prefix) {
                                    seen.insert(k.clone());
                                }
                            }
                            progress.done.fetch_add(1, Ordering::Relaxed);
                            return;
                        }

                        // Удаляем старые записи этого архива, если он обновился
                        for k in existing_mtimes.keys() {
                            if k.starts_with(&prefix) {
                                writer
                                    .delete_term(tantivy::Term::from_field_text(idx.path_field, k));
                            }
                        }

                        let entries = archive_parser::extract_archive_entries(
                            &file_path,
                            &extensions,
                            all_files_mode,
                            skip_binaries,
                        );
                        let mut seen = seen_paths.lock().unwrap();
                        for (vpath, content) in entries {
                            seen.insert(vpath.clone());
                            let _ = writer.add_document(doc!(
                                idx.content_field => content,
                                idx.path_field => vpath,
                                idx.mtime_field => mtime,
                            ));
                        }
                        progress.done.fetch_add(1, Ordering::Relaxed);
                        return;
                    }

                    // 2. Ветка для обычных файлов, PDF и Office
                    seen_paths.lock().unwrap().insert(path_str.clone());

                    if let Some(&old_mtime) = existing_mtimes.get(&path_str) {
                        if old_mtime == mtime && mtime != 0 {
                            progress.done.fetch_add(1, Ordering::Relaxed);
                            return;
                        }
                        writer
                            .delete_term(tantivy::Term::from_field_text(idx.path_field, &path_str));
                    }

                    let ext = file_path
                        .extension()
                        .and_then(|e| e.to_str())
                        .unwrap_or("")
                        .to_ascii_lowercase();

                    let extracted_text = if pdf_parser::is_pdf_ext(&ext) {
                        pdf_parser::extract_pdf_from_path(&file_path)
                    } else if office_parser::is_office_ext(&ext) {
                        office_parser::extract_office_from_path(&file_path)
                    } else {
                        if skip_binaries && is_likely_binary_file(&file_path) {
                            progress.done.fetch_add(1, Ordering::Relaxed);
                            return;
                        }
                        std::fs::read(&file_path).ok().and_then(|bytes| {
                            let s = String::from_utf8_lossy(&bytes).into_owned();
                            if s.trim().is_empty() { None } else { Some(s) }
                        })
                    };

                    if let Some(content) = extracted_text {
                        let _ = writer.add_document(doc!(
                            idx.content_field => content,
                            idx.path_field => path_str,
                            idx.mtime_field => mtime,
                        ));
                    }
                    progress.done.fetch_add(1, Ordering::Relaxed);
                });

                // NOTE: 1 ☝️
                let _ = walker_handle.join();

                if !stop.load(Ordering::Relaxed) && !existing_mtimes.is_empty() {
                    let seen = seen_paths.into_inner().unwrap();
                    for old_path in existing_mtimes.keys() {
                        if !seen.contains(old_path) {
                            writer.delete_term(tantivy::Term::from_field_text(
                                idx.path_field,
                                old_path,
                            ));
                        }
                    }
                }

                if let Err(e) = writer.commit() {
                    *progress.error.lock().unwrap() = Some(e.to_string());
                    break;
                }
            }

            progress.finished.store(true, Ordering::Release);
        });
    }

    fn merge_active_profiles(&mut self) {
        let active_profiles: Vec<IndexProfile> =
            self.profiles.iter().filter(|p| p.active).cloned().collect();
        if active_profiles.len() < 2 {
            self.status = "Отметьте галочками минимум 2 индекса для объединения.".to_string();
            return;
        }

        let merged_name = active_profiles
            .iter()
            .map(|p| p.name.as_str())
            .collect::<Vec<&str>>()
            .join("_");

        let mut merged_folders = BTreeSet::new();
        let mut merged_exts = BTreeSet::new();
        let mut any_all_mode = false;
        let mut skip_binaries = true;

        for p in &active_profiles {
            for f in &p.folders {
                merged_folders.insert(f.clone());
            }
            let (exts, all_mode) = parse_extensions(&p.extensions);
            if all_mode {
                any_all_mode = true;
            } else {
                for e in exts {
                    merged_exts.insert(e);
                }
            }
            if !p.skip_binaries {
                skip_binaries = false;
            }
        }

        let mut merged_profile = IndexProfile::new(merged_name.clone());
        merged_profile.folders = merged_folders.into_iter().collect();
        merged_profile.extensions = if any_all_mode {
            String::new()
        } else {
            merged_exts.into_iter().collect::<Vec<String>>().join(", ")
        };
        merged_profile.skip_binaries = skip_binaries;
        merged_profile.active = true;
        merged_profile.save_meta();

        let source_names: Vec<String> = active_profiles
            .iter()
            .filter(|p| p.name != merged_name)
            .map(|p| p.name.clone())
            .collect();

        for p in &mut self.profiles {
            if source_names.contains(&p.name) {
                p.active = false;
            }
        }

        if let Some(pos) = self.profiles.iter().position(|p| p.name == merged_name) {
            self.profiles[pos] = merged_profile.clone();
            self.selected_profile_idx = pos;
        } else {
            self.profiles.push(merged_profile.clone());
            self.selected_profile_idx = self.profiles.len() - 1;
        }

        self.pending_delete_after_merge = Some((merged_name, source_names));
        self.run_indexing_profiles(vec![merged_profile], false);
    }

    fn run_search(&mut self) {
        if self.is_searching {
            return;
        }
        let active_paths: Vec<PathBuf> = self
            .profiles
            .iter()
            .filter(|p| p.active)
            .map(|p| p.dir_path())
            .collect();

        if active_paths.is_empty() {
            self.status = "Не выбран ни один активный индекс (отметьте галочкой).".to_string();
            return;
        }

        let re = match build_highlight_regex(&self.query, self.search_opts) {
            Ok(r) => r,
            Err(err_msg) => {
                self.status = err_msg;
                return;
            }
        };

        let query = self.query.clone();
        let opts = self.search_opts;
        let excluded = extract_excluded_words(&query, opts);
        let use_direct_scan =
            opts.use_regex || opts.case_sensitive || query.contains('*') || query.contains('?');

        self.add_to_history(query.clone());
        self.is_searching = true;
        self.status = "Поиск по активным индексам…".to_string();

        let (tx, rx) = std::sync::mpsc::channel();
        self.search_rx = Some(rx);
        let lazy_lines = self.lazy_lines && !use_direct_scan && excluded.is_empty();

        thread::spawn(move || {
            let mut unique_candidates = BTreeSet::new();
            let mut opened_any = false;

            for idx_path in &active_paths {
                let indexer = match SearchIndex::open(idx_path) {
                    Ok(i) => {
                        opened_any = true;
                        i
                    }
                    Err(_) => continue,
                };

                let found = if use_direct_scan {
                    indexer.all_indexed_paths()
                } else {
                    indexer.search_candidates(&query)
                };

                match found {
                    Ok(paths) => {
                        for p in paths {
                            unique_candidates.insert(p);
                        }
                    }
                    Err(e) => {
                        let _ = tx.send(SearchResultData {
                            results: BTreeMap::new(),
                            status: format!("Ошибка синтаксиса запроса: {}", e),
                            regex: re,
                        });
                        return;
                    }
                }
            }

            if !opened_any {
                let _ = tx.send(SearchResultData {
                    results: BTreeMap::new(),
                    status: "Активные индексы ещё не построены. Нажмите «Обновить активные»."
                        .to_string(),
                    regex: re,
                });
                return;
            }

            let mut res = BTreeMap::new();
            let mut total_matches = 0;

            if lazy_lines {
                for path in unique_candidates {
                    res.insert(path, Vec::new());
                }
                let status = format!(
                    "Найдено файлов: {} (кликните по файлу для просмотра строк)",
                    res.len()
                );
                let _ = tx.send(SearchResultData {
                    results: res,
                    status,
                    regex: re,
                });
                return;
            }

            let candidate_vec: Vec<String> = unique_candidates.into_iter().collect();
            let matched_files: Vec<(String, Vec<(u64, String)>)> = candidate_vec
                .into_par_iter()
                .filter_map(|path| {
                    let content = load_any_text_by_virtual_path(&path)?;

                    if !excluded.is_empty() {
                        let hay = if opts.case_sensitive {
                            content.to_string()
                        } else {
                            content.to_lowercase()
                        };
                        if excluded.iter().any(|ex| hay.contains(ex)) {
                            return None;
                        }
                    }

                    let mut lines = Vec::new();
                    for (li, line) in content.lines().enumerate() {
                        if !find_line_spans(line, &re).is_empty() {
                            lines.push((li as u64, line.to_string()));
                        }
                    }

                    if lines.is_empty() {
                        if use_direct_scan || opts.whole_word {
                            return None;
                        }
                        lines.push((0, "(совпадение в файле)".to_string()));
                    }
                    Some((path, lines))
                })
                .collect();

            for (path, lines) in matched_files {
                total_matches += lines.len();
                res.insert(path, lines);
            }

            let status = format!("Файлов: {} | Совпадений: {}", res.len(), total_matches);
            let _ = tx.send(SearchResultData {
                results: res,
                status,
                regex: re,
            });
        });
    }

    fn load_file_preview(&mut self, path: &str, matched: &[(u64, String)], target_line: u64) {
        self.selected_file = Some(path.to_string());
        if let Some(text) = load_any_text_by_virtual_path(path) {
            self.file_content = text;
            self.matched_lines = matched.iter().map(|(n, _)| *n).collect();
            self.target_scroll_line = Some(target_line);
        } else {
            self.file_content = "Не удалось прочитать файл или извлечь текст".to_string();
            self.matched_lines.clear();
            self.target_scroll_line = None;
        }
    }

}

impl eframe::App for FileSearcherApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        if let Some(rx) = &self.search_rx {
            if let Ok(data) = rx.try_recv() {
                self.results = data.results;
                self.status = data.status;
                self.compiled_regex = data.regex;
                self.expanded_files.clear();
                self.rebuild_rows();
                self.is_searching = false;
                self.search_rx = None;
            } else {
                ctx.request_repaint();
            }
        }

        if self.cancel_confirm && ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            self.cancel_confirm = false;
        }

        if self.is_indexing {
            let done = self.progress.done.load(Ordering::Relaxed);
            let total = self.progress.total.load(Ordering::Relaxed);
            let phase = *self.progress.phase.lock().unwrap();
            let cur_name = self.progress.current_name.lock().unwrap().clone();
            let finished = self.progress.finished.load(Ordering::Acquire);
            let err = self.progress.error.lock().unwrap().clone();
            let stopped = self.stop.load(Ordering::Relaxed);

            egui::TopBottomPanel::top("index_bar").show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.spinner();
                    let bar_width = (ui.available_width() - 110.0).max(120.0);
                    match phase {
                        Some(Phase::Indexing) => {
                            let frac = if total > 0 {
                                (done as f32 / total as f32).min(1.0)
                            } else {
                                0.0
                            };
                            let text = if total > 0 && done >= total {
                                format!("[{}] Финализация индекса на диске ({})…", cur_name, done)
                            } else {
                                format!("[{}] Обработано: {} из найденных {}", cur_name, done, total)
                            };
                            ui.add(
                                egui::ProgressBar::new(frac)
                                    .desired_width(bar_width)
                                    .animate(true)
                                    .text(text),
                            );
                        }
                        None => {
                            ui.label("Подготовка…");
                        }
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if !self.cancel_confirm {
                            if ui.button("Прервать").clicked() {
                                self.cancel_confirm = true;
                            }
                        } else {
                            ui.visuals_mut().override_text_color = Some(egui::Color32::WHITE);
                            let btn = egui::Button::new("Прервать?")
                                .fill(egui::Color32::from_rgb(180, 40, 40));
                            if ui.add(btn).clicked() {
                                self.stop.store(true, Ordering::Relaxed);
                                self.cancel_confirm = false;
                            }
                            ui.visuals_mut().override_text_color = None;
                        }
                    });
                });
            });


            if finished {
                self.is_indexing = false;
                self.status = match err {
                    Some(e) => format!("Ошибка индексации: {}", e),
                    None if stopped => format!("Индексация прервана. Обработано: {}", done),
                    None => format!("Готово! Обработано файлов: {}", done),
                };
            } else {
                ctx.request_repaint();
            }
        }

        if !self.is_indexing {
            if let Some((merged_name, sources)) = self.pending_delete_after_merge.clone() {
                if !sources.is_empty() {
                    egui::TopBottomPanel::top("merge_confirm_bar").show(ctx, |ui| {
                        ui.horizontal(|ui| {
                            ui.label(format!(
                                "Индекс «{}» создан. Удалить исходные ({})?",
                                merged_name,
                                sources.join(", ")
                            ));
                            if ui.button("Да, удалить").clicked() {
                                for name in &sources {
                                    let _ = std::fs::remove_dir_all(
                                        PathBuf::from(BASE_INDEX_DIR).join(name),
                                    );
                                }
                                self.profiles.retain(|p| !sources.contains(&p.name));
                                if self.selected_profile_idx >= self.profiles.len() {
                                    self.selected_profile_idx =
                                        self.profiles.len().saturating_sub(1);
                                }
                                self.save_global_config();
                                self.pending_delete_after_merge = None;
                                self.status = "Исходные индексы удалены.".to_string();
                            }
                            if ui.button("Нет, оставить").clicked() {
                                self.pending_delete_after_merge = None;
                            }
                        });
                    });
                } else {
                    self.pending_delete_after_merge = None;
                }
            }
        }

        egui::SidePanel::left("left_panel")
            .default_width(410.0)
            .show(ctx, |ui| {
                ui.heading("FileSearcher");
                ui.separator();

                ui.heading("Индексы (.search_index)");
                let mut delete_idx: Option<usize> = None;
                let mut active_changed = false;

                egui::Frame::group(ui.style()).show(ui, |ui| {
                    for i in 0..self.profiles.len() {
                        ui.horizontal(|ui| {
                            if ui.checkbox(&mut self.profiles[i].active, "").changed() {
                                active_changed = true;
                            }
                            let is_selected = self.selected_profile_idx == i;
                            let title = format!(
                                "{} ({} пап.)",
                                self.profiles[i].name,
                                self.profiles[i].folders.len()
                            );
                            if ui.selectable_label(is_selected, title).clicked() {
                                self.selected_profile_idx = i;
                            }
                            if self.profiles.len() > 1 {
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        if ui
                                            .small_button("🗑")
                                            .on_hover_text("Удалить этот индекс с диска")
                                            .clicked()
                                        {
                                            delete_idx = Some(i);
                                        }
                                    },
                                );
                            }
                        });
                    }

                    ui.horizontal(|ui| {
                        ui.add_sized(
                            [250.0, 20.0],
                            egui::TextEdit::singleline(&mut self.new_index_name)
                                .hint_text("Имя нового индекса..."),
                        );
                        if ui.button("+ Создать").clicked() {
                            let clean_name: String = self
                                .new_index_name
                                .trim()
                                .chars()
                                .map(|c| {
                                    if c.is_alphanumeric() || c == '_' || c == '-' {
                                        c
                                    } else {
                                        '_'
                                    }
                                })
                                .collect();
                            if !clean_name.is_empty()
                                && !self.profiles.iter().any(|p| p.name == clean_name)
                            {
                                let prof = IndexProfile::new(clean_name);
                                prof.save_meta();
                                self.profiles.push(prof);
                                self.selected_profile_idx = self.profiles.len() - 1;
                                self.new_index_name.clear();
                                self.save_global_config();
                            }
                        }
                    });

                    let active_count = self.profiles.iter().filter(|p| p.active).count();
                    if ui
                        .add_enabled(
                            active_count >= 2 && !self.is_indexing,
                            egui::Button::new(format!(
                                "Объединить активные индексы ({})",
                                active_count
                            )),
                        )
                        .on_hover_text(
                            "Создаст индекс имя1_имя2 по всем путям и расширениям отмеченных индексов",
                        )
                        .clicked()
                    {
                        self.merge_active_profiles();
                    }
                });

                if active_changed {
                    self.save_global_config();
                }

                if let Some(idx) = delete_idx {
                    let removed = self.profiles.remove(idx);
                    let _ = std::fs::remove_dir_all(removed.dir_path());
                    if self.selected_profile_idx >= self.profiles.len() {
                        self.selected_profile_idx = self.profiles.len().saturating_sub(1);
                    }
                    self.save_global_config();
                }

                if self.selected_profile_idx < self.profiles.len() {
                    let sel_idx = self.selected_profile_idx;
                    ui.add_space(4.0);
                    ui.label(
                        egui::RichText::new(format!(
                            "Настройки индекса «{}»:",
                            self.profiles[sel_idx].name
                        ))
                        .strong(),
                    );

                    let mut meta_dirty = false;
                    let folders_clone = self.profiles[sel_idx].folders.clone();

                    if !folders_clone.is_empty() {
                        egui::Frame::group(ui.style()).show(ui, |ui| {
                            egui::ScrollArea::vertical()
                                .id_salt("selected_folders_scroll")
                                .max_height(88.0)
                                .auto_shrink([false, true])
                                .show(ui, |ui| {
                                    for folder in folders_clone {
                                        ui.horizontal(|ui| {
                                            let short = folder
                                                .file_name()
                                                .map(|n| n.to_string_lossy().to_string())
                                                .unwrap_or_else(|| {
                                                    folder.to_string_lossy().to_string()
                                                });
                                            ui.label(format!("📁 {}", short))
                                                .on_hover_text(folder.to_string_lossy().to_string());
                                            ui.with_layout(
                                                egui::Layout::right_to_left(egui::Align::Center),

                                                |ui| {
                                                    if ui.small_button("✖").clicked() {
                                                        self.profiles[sel_idx]
                                                            .folders
                                                            .retain(|f| f != &folder);
                                                        meta_dirty = true;
                                                    }
                                                },
                                            );
                                        });
                                    }
                                });
                        });
                    }

                    if ui.button("Выбрать папки в дереве...").clicked() {
                        self.folder_tree_dialog
                            .open_with(&self.profiles[sel_idx].folders);
                    }

                    

                    ui.label("Расширения (пусто или * = все файлы):");
                    if ui
                        .text_edit_singleline(&mut self.profiles[sel_idx].extensions)
                        .changed()
                    {
                        meta_dirty = true;
                    }

                    if ui
                        .checkbox(
                            &mut self.profiles[sel_idx].skip_binaries,
                            "Не индексировать бинарные файлы (при пустой маске / *)",
                        )
                        .on_hover_text("Автоматически пропускает .exe, .dll, картинки, базы данных и любые файлы с нулевыми байтами")
                        .changed()
                    {
                        meta_dirty = true;
                    }

                    if meta_dirty {
                        self.profiles[sel_idx].save_meta();
                    }
                }

                ui.add_space(4.0);
                if ui
                    .checkbox(
                        &mut self.lazy_lines,
                        "Мгновенный поиск (подгружать строки по клику)",
                    )
                    .changed()
                {
                    self.save_global_config();
                }

                let active_targets: Vec<IndexProfile> = self
                    .profiles
                    .iter()
                    .filter(|p| p.active && !p.folders.is_empty())
                    .cloned()
                    .collect();
                let can_index = !self.is_indexing && !active_targets.is_empty();

                ui.horizontal(|ui| {
                    if ui
                        .add_enabled(can_index, egui::Button::new("Обновить активные"))
                        .on_hover_text("Инкрементально обновить все индексы, отмеченные галочкой")
                        .clicked()
                    {
                        self.run_indexing_profiles(active_targets.clone(), false);
                    }
                    if ui
                        .add_enabled(can_index, egui::Button::new("Пересобрать активные"))
                        .on_hover_text("Пересобрать с нуля все индексы, отмеченные галочкой")
                        .clicked()
                    {
                        self.run_indexing_profiles(active_targets, true);
                    }
                });

                ui.separator();
                ui.heading("Поиск");
                ui.horizontal(|ui| {
                    let response = ui.add_sized(
                        [260.0, 22.0],
                        egui::TextEdit::singleline(&mut self.query).hint_text("Введите запрос..."),
                    );
                    if response.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                        if !self.query.is_empty() {
                            self.run_search();
                        }
                    }
                    if ui.button("🕐").on_hover_text("История поиска").clicked() {
                        self.show_history = !self.show_history;
                    }
                    if ui
                        .add_enabled(!self.is_searching, egui::Button::new("Найти"))
                        .clicked()
                        && !self.query.is_empty()
                    {
                        self.run_search();
                    }
                });

                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    let mut opts_changed = false;
                    opts_changed |= ui
                        .toggle_value(&mut self.search_opts.case_sensitive, "Aa")
                        .on_hover_text("Учитывать регистр")
                        .changed();
                    opts_changed |= ui
                        .toggle_value(&mut self.search_opts.whole_word, "W")
                        .on_hover_text("Только слово целиком")
                        .changed();
                    opts_changed |= ui
                        .toggle_value(&mut self.search_opts.use_regex, ".*")
                        .on_hover_text("Регулярное выражение (Regex)")
                        .changed();
                    if ui.button("?").on_hover_text("Справка по операторам").clicked() {
                        self.show_help = !self.show_help;
                    }
                    if opts_changed && !self.query.is_empty() {
                        self.run_search();
                    }
                });

                if self.show_help {
                    egui::Frame::group(ui.style()).show(ui, |ui| {
                        ui.label(egui::RichText::new("Операторы поиска:").strong());
                        ui.label("• \"точная фраза\" — поиск фразы целиком");
                        ui.label("• слово1 слово2 — оба слова в файле (AND)");
                        ui.label("• слово1 OR слово2 — любое из слов");
                        ui.label("• -слово или NOT слово — исключить слово");
                        ui.label("• префикс* — маска (в обычном режиме)");
                        ui.label("• [Aa] — строгий регистр, [W] — целое слово");
                        ui.label("• [.*] — регулярные выражения (Regex)");
                    });
                }

                if self.show_history && !self.search_history.is_empty() {
                    egui::Frame::popup(&ctx.style()).show(ui, |ui| {
                        ui.set_max_width(280.0);
                        let mut clicked_hist: Option<String> = None;
                        let mut clear_clicked = false;
                        for (idx, hist) in self.search_history.iter().enumerate() {
                            ui.push_id(idx, |ui| {
                                if ui.button(hist).clicked() {
                                    clicked_hist = Some(hist.clone());
                                }
                            });
                            if idx < 5 {
                                ui.separator();
                            }
                        }
                        if ui.button("Очистить историю").clicked() {
                            clear_clicked = true;
                        }
                        if let Some(q) = clicked_hist {
                            self.query = q;
                            self.show_history = false;
                            self.run_search();
                        }
                        if clear_clicked {
                            self.search_history.clear();
                            self.show_history = false;
                            self.save_global_config();
                        }
                    });
                }

                ui.add_space(6.0);
                ui.label(&self.status);
                ui.horizontal(|ui| {
                    ui.label("Фильтр:");
                    let filter_resp = ui.add_sized(
                        [240.0, 20.0],
                        egui::TextEdit::singleline(&mut self.result_filter)
                            .hint_text("*.cpp, *test*, !*.bak..."),
                    );
                    if filter_resp.changed() {
                        self.rebuild_rows();
                    }
                    if !self.result_filter.is_empty() && ui.small_button("✖").clicked() {
                        self.result_filter.clear();
                        self.rebuild_rows();
                    }
                });
                ui.separator();

                let mut clicked: Option<(String, u64)> = None;
                let mut toggle_path: Option<String> = None;
                let row_height = 20.0;

                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show_rows(ui, row_height, self.cached_rows.len(), |ui, row_range| {
                        ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Truncate);
                        for idx in row_range {
                            match &self.cached_rows[idx] {
                                ResultRow::FileHeader {
                                    path,
                                    name,
                                    count,
                                    expanded,
                                } => {
                                    let arrow = if *expanded { "▼" } else { "▶" };
                                    let label = if *count == 0 && !*expanded {
                                        format!("{} {}", arrow, name)
                                    } else {
                                        format!("{} {} ({})", arrow, name, count)
                                    };
                                    if ui
                                        .selectable_label(*expanded, label)
                                        .on_hover_text(path)
                                        .clicked()
                                    {
                                        toggle_path = Some(path.clone());
                                    }
                                }
                                ResultRow::FilePath(path) => {
                                    ui.label(
                                        egui::RichText::new(format!("    {}", path))
                                            .small()
                                            .color(egui::Color32::GRAY),
                                    )
                                    .on_hover_text(path);
                                }
                                ResultRow::MatchLine { path, ln, content } => {
                                    let t = format!("    {:>4}: {}", ln + 1, content.trim_end());
                                    if ui.button(&t).on_hover_text(content.trim()).clicked() {
                                        clicked = Some((path.clone(), *ln));
                                    }
                                }
                            }
                        }
                    });

                if let Some(p) = toggle_path {
                    if !self.expanded_files.remove(&p) {
                        if let Some(lines) = self.results.get_mut(&p) {
                            if lines.is_empty() {
                                if let Some(lines) = self.results.get_mut(&p) {
                                    if lines.is_empty() {
                                        if let Some(content) = load_any_text_by_virtual_path(&p) {
                                            for (li, line) in content.lines().enumerate() {
                                                if !find_line_spans(line, &self.compiled_regex).is_empty() {
                                                    lines.push((li as u64, line.to_string()));
                                                }
                                            }
                                            if lines.is_empty() {
                                                lines.push((0, "(совпадение в файле)".to_string()));
                                            }
                                        }
                                    }
                                }
           
                            }
                        }
                        self.expanded_files.insert(p);
                    }
                    self.rebuild_rows();
                }

                if let Some((path, target_ln)) = clicked {
                    if let Some(lines) = self.results.get(&path).cloned() {
                        self.load_file_preview(&path, &lines, target_ln);
                    }
                }
            });

        egui::CentralPanel::default().show(ctx, |ui| {
            if let Some(ref path) = self.selected_file {
                ui.horizontal(|ui| {
                    ui.label("Файл:");
                    ui.label(path.as_str());
                });
                ui.separator();
                egui::ScrollArea::vertical()
                    .auto_shrink(false)
                    .show(ui, |ui| {
                        let mut target_y = None;
                        for (i, line) in self.file_content.lines().enumerate() {
                            let line_num = i as u64;
                            let is_match = self.matched_lines.contains(&line_num);
                            let y_top = ui.cursor().min.y;
                            if self.target_scroll_line == Some(line_num) {
                                target_y = Some(y_top);
                            }
                            let filtered = if is_match {
                                find_line_spans(line, &self.compiled_regex)
                            } else {
                                Vec::new()
                            };
                            if !filtered.is_empty() {
                                ui.add_space(4.0);
                                ui.horizontal(|ui| {
                                    ui.label(
                                        egui::RichText::new(format!("{:>4}: ", i + 1))
                                            .color(egui::Color32::from_rgb(150, 150, 150)),
                                    );
                                    let mut cursor = 0;
                                    for (s, e) in &filtered {
                                        if *s > cursor {
                                            ui.label(&line[cursor..*s]);
                                        }
                                        ui.colored_label(
                                            egui::Color32::BLACK,
                                            egui::RichText::new(&line[*s..*e])
                                                .strong()
                                                .size(14.0)
                                                .background_color(egui::Color32::from_rgb(
                                                    255, 255, 150,
                                                )),
                                        );
                                        cursor = *e;
                                    }
                                    if cursor < line.len() {
                                        ui.label(&line[cursor..]);
                                    }
                                });
                                ui.add_space(4.0);
                            } else {
                                ui.label(format!("{:>4}: {}", i + 1, line));
                            }
                        }
                        if let Some(y) = target_y {
                            ui.scroll_to_rect(
                                egui::Rect::from_min_max(
                                    egui::pos2(0.0, y),
                                    egui::pos2(ui.available_width(), y + 20.0),
                                ),
                                Some(egui::Align::Center),
                            );
                            self.target_scroll_line = None;
                        }
                    });
            } else {
                ui.centered_and_justified(|ui| {
                    ui.label("Выберите файл из результатов поиска");
                });
            }
        });

        if let Some(chosen_folders) = self.folder_tree_dialog.show(ctx) {
            if self.selected_profile_idx < self.profiles.len() {
                self.profiles[self.selected_profile_idx].folders = chosen_folders;
                self.profiles[self.selected_profile_idx].save_meta();
            }
        }
        
    }
}

fn main() -> eframe::Result {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([1400.0, 900.0])
            .with_title("FileSearcher"),
        ..Default::default()
    };
    eframe::run_native(
        "FileSearcher",
        options,
        Box::new(|_cc| Ok(Box::new(FileSearcherApp::default()))),
    )
}
