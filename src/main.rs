use eframe::egui;
use rayon::prelude::*;
use regex::{Regex, RegexBuilder};
use rfd::FileDialog;
use std::collections::{BTreeMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use tantivy::collector::DocSetCollector;
// use tantivy::collector::TopDocs;
use tantivy::query::QueryParser;
use tantivy::schema::*;
use tantivy::{Index, TantivyDocument, doc};

const MAX_DEPTH: usize = 30;
const CONFIG_FILE: &str = "./filesearcher.cfg";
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
    phase: Mutex<Option<Phase>>,
    finished: AtomicBool,
    error: Mutex<Option<String>>,
}

struct SearchIndex {
    index: Index,
    content_field: Field,
    path_field: Field,
    mtime_field: Field,
}

impl SearchIndex {
    fn new(index_path: &PathBuf) -> tantivy::Result<Self> {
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

    fn open(index_path: &PathBuf) -> tantivy::Result<Self> {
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

    /// Загружает карту (путь -> mtime_secs) из существующего индекса для инкрементального обновления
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

    /// Быстрый поиск всех кандидатов через индекс Tantivy без ограничения в 1000 файлов
    fn search_candidates(&self, q: &str) -> tantivy::Result<Vec<String>> {
        let reader = self.index.reader()?;
        let searcher = reader.searcher();
        let mut qp = QueryParser::for_index(&self.index, vec![self.content_field]);
        // По умолчанию пробел означает AND (все слова должны быть в файле), если не указано OR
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

    /// Получение всех проиндексированных путей (для прямого Regex/Case-sensitive поиска)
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

/// Строит скомпилированный Regex для подсветки и точной фильтрации строк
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
        // Точная фраза в кавычках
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
        // Разбираем слова и операторы (+слово, -исключение, AND, OR, NOT)
        let mut positive_parts = Vec::new();
        let mut skip_next = false;

        let tokens: Vec<&str> = q.split_whitespace().collect();
        for (i, &tok) in tokens.iter().enumerate() {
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
                // Исключающие слова (-слово) не подсвечиваем
                continue;
            }
            let clean = tok.trim_start_matches('+').trim_matches('"');
            if clean.is_empty() {
                continue;
            }
            // Поддержка wildcard * и ? в обычном режиме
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
            let _ = i;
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

/// Извлекает список исключаемых слов (-слово или NOT слово)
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

fn get_file_mtime(path: &std::path::Path) -> u64 {
    std::fs::metadata(path)
        .and_then(|m| m.modified())
        .and_then(|t| {
            t.duration_since(std::time::UNIX_EPOCH)
                .map_err(|e| std::io::Error::new(std::io::ErrorKind::Other, e))
        })
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn copy_dir_all(src: &std::path::Path, dst: &std::path::Path) -> std::io::Result<usize> {
    std::fs::create_dir_all(dst)?;
    let mut count = 0;
    for entry in std::fs::read_dir(src)? {
        let entry = entry?;
        let ty = entry.file_type()?;
        let target = dst.join(entry.file_name());
        if ty.is_dir() {
            count += copy_dir_all(&entry.path(), &target)?;
        } else {
            std::fs::copy(entry.path(), &target)?;
            count += 1;
        }
    }
    Ok(count)
}


fn stream_files(
    root: &PathBuf,
    exts: &[String],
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
            stream_files(&path, exts, depth + 1, stop, tx, found_counter);
        } else if ft.is_file() {
            let ok = if exts.is_empty() {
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
    folders: Vec<PathBuf>,
    extensions: String,
    index_path: String,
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
}

impl Default for FileSearcherApp {
    fn default() -> Self {
        let mut app = Self {
            folders: Vec::new(),
            extensions: String::new(),
            index_path: "./search_index".to_string(),
            query: String::new(),
            search_opts: SearchOptions::default(),
            compiled_regex: None,
            show_help: false,
            results: BTreeMap::new(),
            selected_file: None,
            file_content: String::new(),
            matched_lines: Vec::new(),
            status: "Готов к работе".to_string(),
            expanded_files: HashSet::new(),
            is_searching: false,
            search_rx: None,
            cached_rows: Vec::new(),
            lazy_lines: true,

            is_indexing: false,
            progress: Arc::new(IndexProgress::default()),
            stop: Arc::new(AtomicBool::new(false)),
            cancel_confirm: false,
            search_history: Vec::new(),
            show_history: false,
            target_scroll_line: None,
        };
        if let Ok(data) = std::fs::read_to_string(CONFIG_FILE) {
            let all_lines: Vec<&str> = data.lines().collect();
            let mut idx = 0;
            if idx < all_lines.len() && !all_lines[idx].is_empty() {
                app.index_path = all_lines[idx].to_string();
            }
            idx += 1;
            if idx < all_lines.len() {
                app.extensions = all_lines[idx].to_string();
            }
            
            idx += 1;
            if idx < all_lines.len() && (all_lines[idx] == "0" || all_lines[idx] == "1") {
                app.lazy_lines = all_lines[idx] == "1";
                idx += 1;
            }
            
            while idx < all_lines.len() && !all_lines[idx].is_empty() {
                app.folders.push(PathBuf::from(all_lines[idx]));
                idx += 1;
            }
            while idx < all_lines.len() && all_lines[idx].is_empty() {
                idx += 1;
            }
            while idx < all_lines.len() {
                app.search_history.push(all_lines[idx].to_string());
                idx += 1;
            }
        }
        app
    }
}
impl FileSearcherApp {
    fn rebuild_rows(&mut self) {
        
        self.cached_rows.clear();
        for (path, lines) in &self.results {
            let name = path
                .rsplit('\\')
                .next()
                .or_else(|| path.rsplit('/').next())
                .unwrap_or(path)
                .to_string();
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

    fn save_config(&self) {
        let mut s = String::new();
        s.push_str(&self.index_path);
        s.push('\n');
        s.push_str(&self.extensions);
        s.push('\n');
        s.push_str(if self.lazy_lines { "1\n" } else { "0\n" });

        for f in &self.folders {
            s.push_str(&f.to_string_lossy());
            s.push('\n');
        }
        s.push('\n');
        for h in &self.search_history {
            s.push_str(h);
            s.push('\n');
        }
        let _ = std::fs::write(CONFIG_FILE, s);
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
        self.save_config();
    }
    fn run_indexing(&mut self, full_rebuild: bool) {
        let extensions: Vec<String> = self
            .extensions
            .split(',')
            .map(|s| {
                s.trim()
                    .trim_start_matches('*')
                    .trim_start_matches('.')
                    .to_lowercase()
            })
            .filter(|s| !s.is_empty())
            .collect();
        self.save_config();
        let folders = self.folders.clone();
        let index_path = PathBuf::from(&self.index_path);
        let progress = Arc::new(IndexProgress::default());
        *progress.phase.lock().unwrap() = Some(Phase::Indexing);
        self.progress = progress.clone();
        let stop = Arc::new(AtomicBool::new(false));
        self.stop = stop.clone();
        self.is_indexing = true;
        self.cancel_confirm = false;
        self.status = if full_rebuild {
            "Полная пересборка индекса…".to_string()
        } else {
            "Инкрементальное обновление индекса…".to_string()
        };
        self.results.clear();
        self.cached_rows.clear();

        thread::spawn(move || {
            // 1. Открываем существующий индекс (если не нажата полная пересборка) или создаём новый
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

            let mut writer = match idx.index.writer(150_000_000) {
                Ok(w) => w,
                Err(e) => {
                    *progress.error.lock().unwrap() = Some(e.to_string());
                    progress.finished.store(true, Ordering::Release);
                    return;
                }
            };

            // Канал для потоковой передачи файлов прямо во время обхода папок
            let (tx, rx) = std::sync::mpsc::sync_channel::<PathBuf>(2048);
            let stop_walker = stop.clone();
            let progress_walker = progress.clone();

            let walker_handle = thread::spawn(move || {
                for f in &folders {
                    if stop_walker.load(Ordering::Relaxed) {
                        break;
                    }
                    stream_files(f, &extensions, 0, &stop_walker, &tx, &progress_walker.total);
                }
            });

            // Множество путей, которые реально есть на диске (чтобы потом удалить из индекса удалённые файлы)
            let seen_paths = Mutex::new(HashSet::with_capacity(existing_mtimes.len()));

            // Параллельная индексация потока файлов по мере их поступления из канала
            rx.into_iter().par_bridge().for_each(|file_path| {
                if stop.load(Ordering::Relaxed) {
                    return;
                }
                let path_str = file_path.to_string_lossy().to_string();
                let mtime = get_file_mtime(&file_path);
                seen_paths.lock().unwrap().insert(path_str.clone());

                // Проверяем, не совпадает ли дата изменения с уже проиндексированной версией
                if let Some(&old_mtime) = existing_mtimes.get(&path_str) {
                    if old_mtime == mtime && mtime != 0 {
                        progress.done.fetch_add(1, Ordering::Relaxed);
                        return;
                    }
                    // Файл изменился — удаляем старую версию документа из Tantivy
                    writer.delete_term(tantivy::Term::from_field_text(idx.path_field, &path_str));
                }

                if let Ok(bytes) = std::fs::read(&file_path) {
                    let content = String::from_utf8_lossy(&bytes).into_owned();
                    if !content.trim().is_empty() {
                        let _ = writer.add_document(doc!(
                            idx.content_field => content,
                            idx.path_field => path_str,
                            idx.mtime_field => mtime,
                        ));
                    }
                }
                progress.done.fetch_add(1, Ordering::Relaxed);
            });

            let _ = walker_handle.join();

            // Если обход не прерывали — удаляем из индекса файлы, которые больше не существуют на диске
            if !stop.load(Ordering::Relaxed) && !existing_mtimes.is_empty() {
                let seen = seen_paths.into_inner().unwrap();
                for old_path in existing_mtimes.keys() {
                    if !seen.contains(old_path) {
                        writer.delete_term(tantivy::Term::from_field_text(idx.path_field, old_path));
                    }
                }
            }

            if let Err(e) = writer.commit() {
                *progress.error.lock().unwrap() = Some(e.to_string());
            }
            progress.finished.store(true, Ordering::Release);
        });
    }

       
    fn run_search(&mut self) {
        if self.is_searching {
            return;
        }
        self.save_config();
        let index_path = PathBuf::from(&self.index_path);
        let indexer = match SearchIndex::open(&index_path) {
            Ok(i) => i,
            Err(_) => {
                self.status = "Индекс ещё не создан. Нажмите «Обновить индекс».".to_string();
                return;
            }
        };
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
        self.status = "Поиск…".to_string();

        let (tx, rx) = std::sync::mpsc::channel();
        self.search_rx = Some(rx);
        let lazy_lines = self.lazy_lines && !use_direct_scan && excluded.is_empty();

        thread::spawn(move || {
            let candidate_paths = if use_direct_scan {
                match indexer.all_indexed_paths() {
                    Ok(p) => p,
                    Err(e) => {
                        let _ = tx.send(SearchResultData {
                            results: BTreeMap::new(),
                            status: format!("Ошибка чтения индекса: {}", e),
                            regex: re,
                        });
                        return;
                    }
                }
            } else {
                match indexer.search_candidates(&query) {
                    Ok(p) => p,
                    Err(e) => {
                        let _ = tx.send(SearchResultData {
                            results: BTreeMap::new(),
                            status: format!("Ошибка синтаксиса запроса: {}", e),
                            regex: re,
                        });
                        return;
                    }
                }
            };
          
            let mut res = BTreeMap::new();
            let mut total_matches = 0;

            if lazy_lines {
                // Мгновенный режим: не читаем файлы с диска, отдаём только пути из индекса
                for path in candidate_paths {
                    res.insert(path, Vec::new());
                }
                let status = format!("Найдено файлов: {} (кликните по файлу для просмотра строк)", res.len());
                let _ = tx.send(SearchResultData {
                    results: res,
                    status,
                    regex: re,
                });
                return;
            }

            // Полный режим: параллельно читаем файлы и ищем строки
            let matched_files: Vec<(String, Vec<(u64, String)>)> = candidate_paths
                .into_par_iter()
                .filter_map(|path| {
                    let bytes = std::fs::read(&path).ok()?;
                    let content = String::from_utf8_lossy(&bytes);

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
        if let Ok(bytes) = std::fs::read(path) {
            self.file_content = String::from_utf8_lossy(&bytes).into_owned();
            self.matched_lines = matched.iter().map(|(n, _)| *n).collect();
            self.target_scroll_line = Some(target_line);
        } else {
            self.file_content = "Не удалось прочитать файл".to_string();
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
                self.rebuild_rows(); // <-- пересобираем 1 раз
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
            let finished = self.progress.finished.load(Ordering::Acquire);
            let err = self.progress.error.lock().unwrap().clone();
            let stopped = self.stop.load(Ordering::Relaxed);
            egui::TopBottomPanel::top("index_bar").show(ctx, |ui| {
                ui.horizontal(|ui| {
                    match phase {
                        Some(Phase::Indexing) => {
                            let frac = if total > 0 {
                                (done as f32 / total as f32).min(1.0)
                            } else {
                                0.0
                            };
                            ui.add(
                                egui::ProgressBar::new(frac)
                                    .text(format!("Обработано: {} из найденных {}", done, total)),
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
                    None if stopped => format!("Индексация прервана. Файлов: {}", done),
                    None => format!("Проиндексировано файлов: {}", done),
                };
            } else {
                ctx.request_repaint();
            }
        }
        egui::SidePanel::left("left_panel")
            .default_width(390.0)
            .show(ctx, |ui| {
                ui.heading("FileSearcher");
                ui.separator();
                ui.heading("Настройки");
                ui.label("Папки для индексации:");
                for folder in self.folders.clone() {
                    ui.horizontal(|ui| {
                        let short = folder
                            .file_name()
                            .map(|n| n.to_string_lossy().to_string())
                            .unwrap_or_else(|| folder.to_string_lossy().to_string());
                        ui.label(short);
                        if ui.small_button("x").clicked() {
                            self.folders.retain(|f| f != &folder);
                            self.save_config();
                        }
                    });
                }
                if ui.button("+ Добавить папку").clicked() {
                    if let Some(folder) = FileDialog::new().pick_folder() {
                        if !self.folders.contains(&folder) {
                            self.folders.push(folder);
                            self.save_config();
                        }
                    }
                }
                ui.add_space(6.0);
                ui.label("Расширения (через запятую, пусто = все):");
                ui.text_edit_singleline(&mut self.extensions);
                ui.add_space(6.0);
               
                ui.label("Путь к индексу:");
                ui.horizontal(|ui| {
                    ui.add_sized([220.0, 20.0], egui::TextEdit::singleline(&mut self.index_path));
                    if ui
                        .button("📂")
                        .on_hover_text("Загрузить / выбрать сохранённый индекс")
                        .clicked()
                    {
                        if let Some(dir) = FileDialog::new().pick_folder() {
                            self.index_path = dir.to_string_lossy().to_string();
                            self.save_config();
                            self.status = format!("Подключён индекс: {}", self.index_path);
                        }
                    }
                    if ui
                        .button("💾")
                        .on_hover_text("Сохранить резервную копию индекса в другую папку")
                        .clicked()
                    {
                        if let Some(dest) = FileDialog::new().pick_folder() {
                            match copy_dir_all(std::path::Path::new(&self.index_path), &dest) {
                                Ok(n) => {
                                    self.status =
                                        format!("Индекс сохранён ({} файлов) в {:?}", n, dest)
                                }
                                Err(e) => self.status = format!("Ошибка сохранения: {}", e),
                            }
                        }
                    }
                });

                ui.add_space(4.0);
                if ui
                    .checkbox(&mut self.lazy_lines, "Мгновенный поиск (подгружать строки по клику)")
                    .on_hover_text("Вкл: список файлов появляется за 10 мс, строки читаются при раскрытии файла.\nВыкл: сразу сканирует строки во всех файлах (медленнее на больших объёмах).")
                    .changed()
                {
                    self.save_config();
                }

                ui.add_space(6.0);
                let can_index = !self.is_indexing && !self.folders.is_empty();
                ui.horizontal(|ui| {
                    if ui
                        .add_enabled(can_index, egui::Button::new("Обновить индекс"))
                        .on_hover_text("Инкрементально: читает только новые и изменённые файлы")
                        .clicked()
                    {
                        self.run_indexing(false);
                    }
                    if ui
                        .add_enabled(can_index, egui::Button::new("Пересобрать с нуля"))
                        .on_hover_text("Удалить старый индекс и проиндексировать все файлы заново")
                        .clicked()
                    {
                        self.run_indexing(true);
                    }
                });



                ui.separator();
                ui.heading("Поиск");
                ui.horizontal(|ui| {
                    let response = ui.add_sized(
                        [245.0, 22.0],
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
                    if ui.button("Найти").clicked() && !self.query.is_empty() {
                        self.run_search();
                    }
                });
                // Панель режимов поиска
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    let mut opts_changed = false;
                    opts_changed |= ui
                        .toggle_value(&mut self.search_opts.case_sensitive, "Aa")
                        .on_hover_text("Учитывать регистр (большие/маленькие буквы)")
                        .changed();
                    opts_changed |= ui
                        .toggle_value(&mut self.search_opts.whole_word, "W")
                        .on_hover_text("Только слово целиком")
                        .changed();
                    opts_changed |= ui
                        .toggle_value(&mut self.search_opts.use_regex, ".*")
                        .on_hover_text("Регулярное выражение (Regex)")
                        .changed();
                    if ui
                        .button("?")
                        .on_hover_text("Справка по операторам")
                        .clicked()
                    {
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
                            self.save_config();
                        }
                    });
                }
                ui.add_space(6.0);
                ui.label(&self.status);
                ui.separator();
                let mut clicked: Option<(String, u64)> = None;
                let mut toggle_path: Option<String> = None;
                let row_height = 20.0;

                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show_rows(ui, row_height, self.cached_rows.len(), |ui, row_range| {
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
                                    if ui.selectable_label(*expanded, label).clicked() {
                                        toggle_path = Some(path.clone());
                                    }
                                }

                                ResultRow::FilePath(path) => {
                                    ui.label(
                                        egui::RichText::new(format!("    {}", path))
                                            .small()
                                            .color(egui::Color32::GRAY),
                                    );
                                }
                                ResultRow::MatchLine { path, ln, content } => {
                                    let t = format!("    {:>4}: {}", ln + 1, content.trim_end());
                                    if ui.button(t).clicked() {
                                        clicked = Some((path.clone(), *ln));
                                    }
                                }
                            }
                        }
                    });

                    if let Some(p) = toggle_path {
                        if !self.expanded_files.remove(&p) {
                            // Если строки для этого файла ещё не загружены (быстрый режим) — читаем только этот один файл
                            if let Some(lines) = self.results.get_mut(&p) {
                                if lines.is_empty() {
                                    if let Ok(bytes) = std::fs::read(&p) {
                                        let content = String::from_utf8_lossy(&bytes);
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
