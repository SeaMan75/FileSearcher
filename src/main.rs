use eframe::egui;
use rfd::FileDialog;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use tantivy::collector::TopDocs;
use tantivy::query::QueryParser;
use tantivy::schema::*;
use tantivy::{Index, TantivyDocument, doc};
const CONFIG_FILE: &str = "./filesearcher.cfg";
const MAX_HISTORY: usize = 50;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    Collecting,
    Indexing,
}

#[derive(Default)]
struct IndexProgress {
    total: usize,
    done: usize,
    phase: Option<Phase>,
    finished: bool,
    error: Option<String>,
}

struct SearchIndex {
    index: Index,
    content_field: Field,
    path_field: Field,
    line_field: Field,
}

impl SearchIndex {
    fn new(index_path: &PathBuf) -> tantivy::Result<Self> {
        let mut sb = Schema::builder();
        let content_field = sb.add_text_field("content", TEXT | STORED);
        let path_field = sb.add_text_field("path", STRING | STORED);
        let line_field = sb.add_u64_field("line", STORED);
        let schema = sb.build();

        std::fs::create_dir_all(index_path)
            .map_err(|e| tantivy::TantivyError::IoError(e.into()))?;

        let index = Index::create_in_dir(index_path, schema)?;
        Ok(Self {
            index,
            content_field,
            path_field,
            line_field,
        })
    }

    fn open(index_path: &PathBuf) -> tantivy::Result<Self> {
        let index = Index::open_in_dir(index_path)?;
        let schema = index.schema();
        Ok(Self {
            index,
            content_field: schema.get_field("content").unwrap(),
            path_field: schema.get_field("path").unwrap(),
            line_field: schema.get_field("line").unwrap(),
        })
    }

    fn search(&self, q: &str) -> tantivy::Result<BTreeMap<String, Vec<(u64, String)>>> {
        let reader = self.index.reader()?;
        let searcher = reader.searcher();
        let qp = QueryParser::for_index(&self.index, vec![self.content_field]);
        let query = qp.parse_query(q)?;
        let top = searcher.search(&query, &TopDocs::with_limit(1000))?;

        let mut res: BTreeMap<String, Vec<(u64, String)>> = BTreeMap::new();
        for (_s, addr) in top {
            let d: TantivyDocument = searcher.doc(addr)?;
            let path = d
                .get_first(self.path_field)
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let ln = d
                .get_first(self.line_field)
                .and_then(|v| v.as_u64())
                .unwrap_or(0);
            let txt = d
                .get_first(self.content_field)
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            res.entry(path).or_default().push((ln, txt));
        }
        Ok(res)
    }
}

use walkdir::WalkDir;

fn collect_files(
    root: &PathBuf,
    exts: &[String],
    depth: usize,
    stop: &AtomicBool,
    out: &mut Vec<PathBuf>,
    progress: &Arc<Mutex<IndexProgress>>,
) {
    for entry in WalkDir::new(root).max_depth(depth).follow_links(false) {
        if stop.load(Ordering::Relaxed) {
            break;
        }
        let entry = match entry {
            Ok(e) => e,
            Err(_) => continue,
        };
        if entry.file_type().is_file() {
            let path = entry.path().to_path_buf();
            let ok = if exts.is_empty() {
                true
            } else {
                path.extension()
                    .and_then(|e| e.to_str())
                    .map(|e| exts.iter().any(|x| x == &e.to_lowercase()))
                    .unwrap_or(false)
            };
            if ok {
                out.push(path);
                if out.len() % 256 == 0 {
                    progress.lock().unwrap().total = out.len();
                }
            }
        }
    }
}

struct FileSearcherApp {
    folders: Vec<PathBuf>,
    extensions: String,
    index_path: String,
    query: String,
    results: BTreeMap<String, Vec<(u64, String)>>,
    selected_file: Option<String>,
    file_content: String,
    matched_lines: Vec<u64>,
    status: String,
    is_indexing: bool,
    progress: Arc<Mutex<IndexProgress>>,
    stop: Arc<AtomicBool>,
    cancel_confirm: bool,
    search_history: Vec<String>,
    show_history: bool,
    scroll_to_first_match: bool,
}

impl Default for FileSearcherApp {
    fn default() -> Self {
        let mut app = Self {
            folders: Vec::new(),
            extensions: String::new(),
            index_path: "./search_index".to_string(),
            query: String::new(),
            results: BTreeMap::new(),
            selected_file: None,
            file_content: String::new(),
            matched_lines: Vec::new(),
            status: "Готов к работе".to_string(),
            is_indexing: false,
            progress: Arc::new(Mutex::new(IndexProgress::default())),
            stop: Arc::new(AtomicBool::new(false)),
            cancel_confirm: false,
            search_history: Vec::new(),
            show_history: false,
            scroll_to_first_match: false,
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
    fn save_config(&self) {
        let mut s = String::new();
        s.push_str(&self.index_path);
        s.push('\n');
        s.push_str(&self.extensions);
        s.push('\n');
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

    fn run_indexing(&mut self) {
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
        let progress = self.progress.clone();
        let stop = Arc::new(AtomicBool::new(false));
        self.stop = stop.clone();
        {
            *progress.lock().unwrap() = IndexProgress {
                phase: Some(Phase::Collecting),
                ..Default::default()
            };
        }
        self.is_indexing = true;
        self.cancel_confirm = false;
        self.status = "Собираю список файлов…".to_string();
        self.results.clear();

        thread::spawn(move || {
            let _ = std::fs::remove_dir_all(&index_path);
            let idx = match SearchIndex::new(&index_path) {
                Ok(i) => i,
                Err(e) => {
                    let mut p = progress.lock().unwrap();
                    p.finished = true;
                    p.error = Some(e.to_string());
                    return;
                }
            };

            let mut files: Vec<PathBuf> = Vec::new();
            if folders.len() == 1 {
                collect_files(&folders[0], &extensions, 0, &stop, &mut files, &progress);
            } else {
                // Параллельный обход папок верхнего уровня
                let (tx, rx) = std::sync::mpsc::channel();
                for folder in folders {
                    let tx = tx.clone();
                    let stop = stop.clone();
                    let progress = progress.clone();
                    let extensions = extensions.clone();
                    thread::spawn(move || {
                        let mut local_files = Vec::new();
                        collect_files(&folder, &extensions, 0, &stop, &mut local_files, &progress);
                        let _ = tx.send(local_files);
                    });
                }

                drop(tx);
                for local_files in rx {
                    files.extend(local_files);
                }
            }

            progress.lock().unwrap().total = files.len();
            if stop.load(Ordering::Relaxed) {
                let mut p = progress.lock().unwrap();
                p.finished = true;
                return;
            }

            progress.lock().unwrap().phase = Some(Phase::Indexing);
            let mut writer = match idx.index.writer(50_000_000) {
                Ok(w) => w,
                Err(e) => {
                    let mut p = progress.lock().unwrap();
                    p.finished = true;
                    p.error = Some(e.to_string());
                    return;
                }
            };
            let _ = writer.delete_all_documents();

            // Параллельное чтение файлов через каналы
            let (tx, rx) = std::sync::mpsc::channel();
            let num_threads = std::thread::available_parallelism()
                .map(|n| n.get())
                .unwrap_or(4)
                .min(8);
            let chunk_size = files.len() / num_threads + 1;

            // Разбиваем на owned chunks
            let mut chunks: Vec<Vec<PathBuf>> = Vec::new();
            let mut current_chunk = Vec::new();
            for file_path in files {
                current_chunk.push(file_path);
                if current_chunk.len() >= chunk_size {
                    chunks.push(current_chunk);
                    current_chunk = Vec::new();
                }
            }
            if !current_chunk.is_empty() {
                chunks.push(current_chunk);
            }

            for chunk in chunks {
                let tx = tx.clone();
                let stop = stop.clone();
                thread::spawn(move || {
                    for file_path in chunk {
                        if stop.load(Ordering::Relaxed) {
                            break;
                        }
                        if let Ok(content) = std::fs::read_to_string(&file_path) {
                            let _ = tx.send((file_path, content));
                        }
                    }
                });
            }

            drop(tx); // Закрываем отправителя, чтобы rx завершился

            // Индексируем результаты в основном потоке
            for (file_path, content) in rx {
                if stop.load(Ordering::Relaxed) {
                    break;
                }
                for (li, line) in content.lines().enumerate() {
                    if !line.trim().is_empty() {
                        let _ = writer.add_document(doc!(
                            idx.content_field => line.to_string(),
                            idx.path_field => file_path.to_string_lossy().to_string(),
                            idx.line_field => li as u64,
                        ));
                    }
                }
                progress.lock().unwrap().done += 1;
            }
            let committed = writer.commit();
            let mut p = progress.lock().unwrap();
            p.finished = true;
            if let Err(e) = committed {
                p.error = Some(e.to_string());
            }
        });
    }

    fn run_search(&mut self) {
        self.save_config();
        let index_path = PathBuf::from(&self.index_path);
        let indexer = match SearchIndex::open(&index_path) {
            Ok(i) => i,
            Err(_) => {
                self.status = "Индекс ещё не создан. Нажмите «Обновить индекс».".to_string();
                return;
            }
        };
        match indexer.search(&self.query) {
            Ok(r) => {
                self.results = r;
                self.status = format!("Найдено файлов: {}", self.results.len());
                self.add_to_history(self.query.clone());
            }
            Err(e) => self.status = format!("Ошибка поиска: {}", e),
        }
    }

    fn load_file_preview(&mut self, path: &str, matched: &[(u64, String)]) {
        self.selected_file = Some(path.to_string());
        if let Ok(c) = std::fs::read_to_string(path) {
            self.file_content = c;
            self.matched_lines = matched.iter().map(|(n, _)| *n).collect();
            self.scroll_to_first_match = true;
        } else {
            self.file_content = "Не удалось прочитать файл".to_string();
            self.matched_lines.clear();
            self.scroll_to_first_match = false;
        }
    }
}

impl eframe::App for FileSearcherApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        if self.cancel_confirm && ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            self.cancel_confirm = false;
        }

        if self.is_indexing {
            let (done, total, phase, finished, err) = {
                let p = self.progress.lock().unwrap();
                (p.done, p.total, p.phase, p.finished, p.error.clone())
            };
            let stopped = self.stop.load(Ordering::Relaxed);

            egui::TopBottomPanel::top("index_bar").show(ctx, |ui| {
                ui.horizontal(|ui| {
                    match phase {
                        Some(Phase::Collecting) => {
                            ui.label(format!("Собираю список файлов: {}", total));
                        }
                        Some(Phase::Indexing) => {
                            let frac = if total > 0 {
                                done as f32 / total as f32
                            } else {
                                0.0
                            };
                            ui.add(
                                egui::ProgressBar::new(frac)
                                    .text(format!("Индексация {}/{}", done, total)),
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
            .default_width(380.0)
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

                ui.add_space(8.0);
                ui.label("Расширения (через запятую, пусто = все):");
                ui.text_edit_singleline(&mut self.extensions);

                ui.add_space(8.0);
                ui.label("Путь к индексу:");
                ui.text_edit_singleline(&mut self.index_path);

                ui.add_space(8.0);
                let can_index = !self.is_indexing && !self.folders.is_empty();
                if ui
                    .add_enabled(can_index, egui::Button::new("Обновить индекс"))
                    .clicked()
                {
                    self.run_indexing();
                }

                ui.separator();
                ui.heading("Поиск");

                ui.horizontal(|ui| {
                    let response = ui.add_sized(
                        [250.0, 20.0],
                        egui::TextEdit::singleline(&mut self.query).hint_text("Введите запрос..."),
                    );
                    if response.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                        if !self.query.is_empty() {
                            self.run_search();
                        }
                    }
                    if ui.button("🕐").clicked() {
                        self.show_history = !self.show_history;
                    }
                    if ui.button("Найти").clicked() && !self.query.is_empty() {
                        self.run_search();
                    }
                });

                if self.show_history && !self.search_history.is_empty() {
                    egui::Frame::popup(&ctx.style()).show(ui, |ui| {
                        ui.set_max_width(280.0);
                        let mut clicked_hist: Option<String> = None;
                        let mut clear_clicked = false;
                        for (idx, hist) in self.search_history.iter().enumerate() {
                            if ui.button(hist).clicked() {
                                clicked_hist = Some(hist.clone());
                            }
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

                ui.add_space(8.0);
                ui.label(&self.status);
                ui.separator();
                ui.label(format!("Найдено файлов: {}", self.results.len()));

                let mut clicked: Option<(String, Vec<(u64, String)>)> = None;
                egui::ScrollArea::vertical().show(ui, |ui| {
                    for (path, lines) in &self.results {
                        let name = path
                            .rsplit('\\')
                            .next()
                            .or_else(|| path.rsplit('/').next())
                            .unwrap_or(path);
                        ui.collapsing(name, |ui| {
                            ui.label(path.as_str());
                            for (ln, content) in lines {
                                let t = format!("{:>4}: {}", ln + 1, content);
                                if ui.button(&t).clicked() {
                                    clicked = Some((path.clone(), lines.clone()));
                                }
                            }
                        });
                    }
                });
                if let Some((path, lines)) = clicked {
                    self.load_file_preview(&path, &lines);
                }
            });

        egui::CentralPanel::default().show(ctx, |ui| {
            if let Some(ref path) = self.selected_file {
                ui.horizontal(|ui| {
                    ui.label("Файл:");
                    ui.label(path.as_str());
                });
                ui.separator();

                // Извлекаем слова из запроса для точечной подсветки
                let highlight_words: Vec<String> = self
                    .query
                    .trim_matches('"')
                    .split_whitespace()
                    .map(|s| s.to_lowercase())
                    .collect();

                egui::ScrollArea::vertical()
                    .auto_shrink(false)
                    .show(ui, |ui| {
                        let mut first_match_y = None;
                        for (i, line) in self.file_content.lines().enumerate() {
                            let is_match = self.matched_lines.contains(&(i as u64));

                            if is_match && !highlight_words.is_empty() {
                                let y_top = ui.cursor().min.y;
                                ui.add_space(4.0);
                                ui.horizontal(|ui| {
                                    ui.label(
                                        egui::RichText::new(format!("{:>4}: ", i + 1))
                                            .color(egui::Color32::from_rgb(150, 150, 150)),
                                    );

                                    let line_lower = line.to_lowercase();
                                    let mut matches: Vec<(usize, usize)> = Vec::new();
                                    for word in &highlight_words {
                                        let mut start = 0;
                                        while let Some(pos) =
                                            line_lower[start..].find(word.as_str())
                                        {
                                            let abs_pos = start + pos;
                                            let left_ok = abs_pos == 0
                                                || !line[..abs_pos]
                                                    .chars()
                                                    .next_back()
                                                    .map_or(false, |c| c.is_alphabetic());
                                            let right_pos = abs_pos + word.len();
                                            let right_ok = right_pos >= line.len()
                                                || !line[right_pos..]
                                                    .chars()
                                                    .next()
                                                    .map_or(false, |c| c.is_alphabetic());
                                            if left_ok && right_ok {
                                                matches.push((abs_pos, right_pos));
                                            }
                                            start = right_pos;
                                        }
                                    }
                                    matches.sort_by_key(|m| m.0);
                                    let mut filtered: Vec<(usize, usize)> = Vec::new();
                                    let mut last_end = 0;
                                    for (s, e) in matches {
                                        if s >= last_end {
                                            filtered.push((s, e));
                                            last_end = e;
                                        }
                                    }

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

                                if first_match_y.is_none() {
                                    first_match_y = Some(y_top);
                                }
                            } else {
                                ui.label(format!("{:>4}: {}", i + 1, line));
                            }
                        }

                        // Автопрокрутка к первому совпадению — внутри closure работает
                        if self.scroll_to_first_match {
                            if let Some(y) = first_match_y {
                                ui.scroll_to_rect(
                                    egui::Rect::from_min_max(
                                        egui::pos2(0.0, y - 100.0),
                                        egui::pos2(ui.available_width(), y + 50.0),
                                    ),
                                    None,
                                );
                            }
                            self.scroll_to_first_match = false;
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
