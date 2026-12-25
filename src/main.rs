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

const MAX_DEPTH: usize = 30;
const CONFIG_FILE: &str = "./filesearcher.cfg";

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

// Стадия 1: собрать список файлов (только readdir, без чтения контента).
fn collect_files(
    root: &PathBuf,
    exts: &[String],
    depth: usize,
    stop: &AtomicBool,
    out: &mut Vec<PathBuf>,
    progress: &Arc<Mutex<IndexProgress>>,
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
            collect_files(&path, exts, depth + 1, stop, out, progress);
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
        };
        if let Ok(data) = std::fs::read_to_string(CONFIG_FILE) {
            let mut lines = data.lines();
            if let Some(p) = lines.next() {
                if !p.is_empty() {
                    app.index_path = p.to_string();
                }
            }
            if let Some(e) = lines.next() {
                app.extensions = e.to_string();
            }
            app.folders = lines.map(PathBuf::from).collect();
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
        let _ = std::fs::write(CONFIG_FILE, s);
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

            // стадия 1 — список
            let mut files: Vec<PathBuf> = Vec::new();
            for f in &folders {
                if stop.load(Ordering::Relaxed) {
                    break;
                }
                collect_files(f, &extensions, 0, &stop, &mut files, &progress);
            }
            progress.lock().unwrap().total = files.len();
            if stop.load(Ordering::Relaxed) {
                let mut p = progress.lock().unwrap();
                p.finished = true;
                return;
            }

            // стадия 2 — индексация по готовому списку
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
            for file_path in &files {
                if stop.load(Ordering::Relaxed) {
                    break;
                }
                if let Ok(content) = std::fs::read_to_string(file_path) {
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
            }
            Err(e) => self.status = format!("Ошибка поиска: {}", e),
        }
    }

    fn load_file_preview(&mut self, path: &str, matched: &[(u64, String)]) {
        self.selected_file = Some(path.to_string());  // ← добавить эту строку
        if let Ok(c) = std::fs::read_to_string(path) {
            self.file_content = c;
            self.matched_lines = matched.iter().map(|(n, _)| *n).collect();
        } else {
            self.file_content = "Не удалось прочитать файл".to_string();
            self.matched_lines.clear();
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
                    ui.text_edit_singleline(&mut self.query);
                    if ui.button("Найти").clicked() && !self.query.is_empty() {
                        self.run_search();
                    }
                });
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
                egui::ScrollArea::vertical()
                    .auto_shrink(false)
                    .show(ui, |ui| {
                        for (i, line) in self.file_content.lines().enumerate() {
                            if self.matched_lines.contains(&(i as u64)) {
                                ui.colored_label(
                                    egui::Color32::from_rgb(220, 200, 50),
                                    format!("{:>4}: {}", i + 1, line),
                                );
                            } else {
                                ui.label(format!("{:>4}: {}", i + 1, line));
                            }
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
