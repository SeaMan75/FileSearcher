use eframe::egui;
use rfd::FileDialog;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::thread;
use tantivy::collector::TopDocs;
use tantivy::query::QueryParser;
use tantivy::schema::*;
use tantivy::{Index, IndexWriter, TantivyDocument, doc};

// ---------- прогресс индексации (общий для потока и GUI) ----------
#[derive(Default)]
struct IndexProgress {
    total: usize,
    done: usize,
    finished: bool,
    error: Option<String>,
}

// ---------- ИНДЕКС ----------
struct SearchIndex {
    index: Index,
    content_field: Field,
    path_field: Field,
    line_field: Field,
}

impl SearchIndex {
    fn new(index_path: &PathBuf) -> tantivy::Result<Self> {
        let mut schema_builder = Schema::builder();
        let content_field = schema_builder.add_text_field("content", TEXT | STORED);
        let path_field = schema_builder.add_text_field("path", STRING | STORED);
        let line_field = schema_builder.add_u64_field("line", STORED);
        let schema = schema_builder.build();

        // tantivy 0.22 create_in_dir НЕ создаёт папку — открывает существующую.
        // Поэтому гарантируем её наличие сами.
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

    // Индексация готового списка файлов с обновлением прогресса.
    fn index_file_list(
        &self,
        files: &[PathBuf],
        progress: &Arc<Mutex<IndexProgress>>,
    ) -> tantivy::Result<usize> {
        let mut writer: IndexWriter = self.index.writer(50_000_000)?;
        writer.delete_all_documents()?;

        let mut count = 0;
        for file_path in files {
            if let Ok(content) = std::fs::read_to_string(file_path) {
                for (line_idx, line) in content.lines().enumerate() {
                    if !line.trim().is_empty() {
                        let _ = writer.add_document(doc!(
                            self.content_field => line.to_string(),
                            self.path_field => file_path.to_string_lossy().to_string(),
                            self.line_field => line_idx as u64,
                        ));
                    }
                }
                count += 1;
                progress.lock().unwrap().done = count;
            }
        }
        writer.commit()?;
        Ok(count)
    }

    fn search(&self, query_text: &str) -> tantivy::Result<BTreeMap<String, Vec<(u64, String)>>> {
        let reader = self.index.reader()?;
        let searcher = reader.searcher();
        let query_parser = QueryParser::for_index(&self.index, vec![self.content_field]);
        let query = query_parser.parse_query(query_text)?;
        let top_docs = searcher.search(&query, &TopDocs::with_limit(1000))?;

        let mut results: BTreeMap<String, Vec<(u64, String)>> = BTreeMap::new();
        for (_score, doc_address) in top_docs {
            let doc: TantivyDocument = searcher.doc(doc_address)?;
            let path = doc
                .get_first(self.path_field)
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let line_num = doc
                .get_first(self.line_field)
                .and_then(|v| v.as_u64())
                .unwrap_or(0);
            let content = doc
                .get_first(self.content_field)
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            results.entry(path).or_default().push((line_num, content));
        }
        Ok(results)
    }
}

// ---------- обход папок ----------
fn walk_dir(root: &PathBuf, extensions: &[String]) -> Vec<PathBuf> {
    let mut files = Vec::new();
    if !root.is_dir() {
        return files;
    }
    if let Ok(entries) = std::fs::read_dir(root) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                files.extend(walk_dir(&path, extensions));
            } else if path.is_file() {
                let ok = if extensions.is_empty() {
                    true
                } else {
                    path.extension()
                        .and_then(|e| e.to_str())
                        .map(|e| extensions.iter().any(|x| x == &e.to_lowercase()))
                        .unwrap_or(false)
                };
                if ok {
                    files.push(path);
                }
            }
        }
    }
    files
}

fn collect_files(folders: &[PathBuf], extensions: &[String]) -> Vec<PathBuf> {
    let mut all = Vec::new();
    for f in folders {
        all.extend(walk_dir(f, extensions));
    }
    all
}

// ---------- ПРИЛОЖЕНИЕ ----------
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
}

impl Default for FileSearcherApp {
    fn default() -> Self {
        Self {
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
        }
    }
}

impl eframe::App for FileSearcherApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        // Фоновая индексация: обновляем прогресс и просим перерисовку.
        if self.is_indexing {
            let (done, total, finished, err) = {
                let p = self.progress.lock().unwrap();
                (p.done, p.total, p.finished, p.error.clone())
            };
            let frac = if total > 0 {
                done as f32 / total as f32
            } else {
                0.0
            };
            egui::Window::new("Индексация")
                .collapsible(false)
                .resizable(false)
                .show(ctx, |ui| {
                    ui.add(egui::ProgressBar::new(frac).text(format!("{} / {}", done, total)));
                });
            if finished {
                self.is_indexing = false;
                self.status = match err {
                    Some(e) => format!("Ошибка индексации: {}", e),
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
                        }
                    });
                }
                if ui.button("+ Добавить папку").clicked() {
                    if let Some(folder) = FileDialog::new().pick_folder() {
                        if !self.folders.contains(&folder) {
                            self.folders.push(folder);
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
                if self.is_indexing {
                    ui.label("Идёт индексация…");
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

                let mut clicked_file: Option<(String, Vec<(u64, String)>)> = None;
                egui::ScrollArea::vertical().show(ui, |ui| {
                    for (path, lines) in &self.results {
                        let file_name = path
                            .rsplit('\\')
                            .next()
                            .or_else(|| path.rsplit('/').next())
                            .unwrap_or(path);
                        ui.collapsing(file_name, |ui| {
                            ui.label(path.as_str());
                            for (line_num, content) in lines {
                                let text = format!("{:>4}: {}", line_num + 1, content);
                                if ui.button(&text).clicked() {
                                    clicked_file = Some((path.clone(), lines.clone()));
                                }
                            }
                        });
                    }
                });
                if let Some((path, lines)) = clicked_file {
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

impl FileSearcherApp {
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

        let folders = self.folders.clone();
        let index_path = PathBuf::from(&self.index_path);
        let progress = self.progress.clone();
        {
            *progress.lock().unwrap() = IndexProgress::default();
        }
        self.is_indexing = true;
        self.status = "Индексация…".to_string();
        self.results.clear();

        thread::spawn(move || {
            // свежий индекс: сносим старую папку, создаём заново
            let _ = std::fs::remove_dir_all(&index_path);
            match SearchIndex::new(&index_path) {
                Ok(idx) => {
                    let files = collect_files(&folders, &extensions);
                    {
                        progress.lock().unwrap().total = files.len();
                    }
                    match idx.index_file_list(&files, &progress) {
                        Ok(count) => {
                            let mut p = progress.lock().unwrap();
                            p.done = count;
                            p.finished = true;
                            p.error = None;
                        }
                        Err(e) => {
                            let mut p = progress.lock().unwrap();
                            p.finished = true;
                            p.error = Some(e.to_string());
                        }
                    }
                }
                Err(e) => {
                    let mut p = progress.lock().unwrap();
                    p.finished = true;
                    p.error = Some(e.to_string());
                }
            }
        });
    }

    fn run_search(&mut self) {
        let index_path = PathBuf::from(&self.index_path);
        let indexer = match SearchIndex::open(&index_path) {
            Ok(idx) => idx,
            Err(_) => {
                self.status = "Индекс ещё не создан. Нажмите «Обновить индекс».".to_string();
                return;
            }
        };
        match indexer.search(&self.query) {
            Ok(results) => {
                self.results = results;
                self.status = format!("Найдено файлов: {}", self.results.len());
            }
            Err(e) => self.status = format!("Ошибка поиска: {}", e),
        }
    }

    fn load_file_preview(&mut self, path: &str, matched: &[(u64, String)]) {
        if let Ok(content) = std::fs::read_to_string(path) {
            self.file_content = content;
            self.matched_lines = matched.iter().map(|(n, _)| *n).collect();
        } else {
            self.file_content = "Не удалось прочитать файл".to_string();
            self.matched_lines.clear();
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
