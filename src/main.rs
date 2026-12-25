use eframe::egui;
use rfd::FileDialog;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::thread;
use tantivy::collector::TopDocs;
use tantivy::query::QueryParser;
use tantivy::schema::*;
use tantivy::{doc, Index, IndexWriter, ReloadPolicy};

// ============================================================
// МОДУЛЬ ИНДЕКСАЦИИ
// ============================================================

struct Indexer {
    index: Index,
    content_field: Field,
    path_field: Field,
    line_field: Field,
}

impl Indexer {
    fn new(index_path: &PathBuf) -> tantivy::Result<Self> {
        let mut schema_builder = Schema::builder();
        let content_field = schema_builder.add_text_field("content", TEXT | STORED);
        let path_field = schema_builder.add_string_field("path", STRING | STORED);
        let line_field = schema_builder.add_u64_field("line", STORED);
        let schema = schema_builder.build();

        let index = Index::create_in_dir(index_path, schema)?;
        Ok(Self {
            index,
            content_field,
            path_field,
            line_field,
        })
    }

    fn index_files(
        &self,
        folders: &[PathBuf],
        extensions: &[String],
        progress: Arc<Mutex<IndexProgress>>,
    ) -> tantivy::Result<()> {
        let mut writer: IndexWriter = self.index.writer(50_000_000)?;
        writer.delete_all_documents()?;

        let mut total_files = 0;
        let mut indexed_files = 0;

        // Считаем общее количество файлов для прогресса
        for folder in folders {
            if let Ok(entries) = walk_dir(folder, extensions) {
                total_files += entries.len();
            }
        }

        for folder in folders {
            if let Ok(entries) = walk_dir(folder, extensions) {
                for file_path in entries {
                    if let Ok(content) = std::fs::read_to_string(&file_path) {
                        for (line_idx, line) in content.lines().enumerate() {
                            if !line.trim().is_empty() {
                                writer.add_document(doc!(
                                    self.content_field => line.to_string(),
                                    self.path_field => file_path.to_string_lossy().to_string(),
                                    self.line_field => line_idx as u64,
                                ));
                            }
                        }
                        indexed_files += 1;
                        let mut p = progress.lock().unwrap();
                        p.indexed = indexed_files;
                        p.total = total_files;
                    }
                }
            }
        }

        writer.commit()?;
        Ok(())
    }
}

fn walk_dir(root: &PathBuf, extensions: &[String]) -> std::io::Result<Vec<PathBuf>> {
    let mut files = Vec::new();
    if root.is_dir() {
        for entry in std::fs::read_dir(root)? {
            let entry = entry?;
            let path = entry.path();
            if path.is_dir() {
                files.extend(walk_dir(&path, extensions)?);
            } else if path.is_file() {
                if extensions.is_empty() {
                    files.push(path);
                } else if let Some(ext) = path.extension() {
                    let ext_str = ext.to_string_lossy().to_lowercase();
                    if extensions.iter().any(|e| e.to_lowercase() == ext_str) {
                        files.push(path);
                    }
                }
            }
        }
    }
    Ok(files)
}

#[derive(Clone, Default)]
struct IndexProgress {
    indexed: usize,
    total: usize,
}

// ============================================================
// МОДУЛЬ ПОИСКА
// ============================================================

struct Searcher {
    index: Index,
    content_field: Field,
    path_field: Field,
    line_field: Field,
}

impl Searcher {
    fn new(indexer: &Indexer) -> Self {
        Self {
            index: indexer.index.clone(),
            content_field: indexer.content_field,
            path_field: indexer.path_field,
            line_field: indexer.line_field,
        }
    }

    fn search(&self, query_text: &str) -> tantivy::Result<BTreeMap<String, Vec<(u64, String)>>> {
        let reader = self
            .index
            .reader_builder()
            .reload_policy(ReloadPolicy::OnCommit)
            .try_into()?;
        let searcher = reader.searcher();

        let query_parser =
            QueryParser::for_index(&self.index, vec![self.content_field]);
        let query = query_parser.parse_query(query_text)?;

        let top_docs = searcher.search(&query, &TopDocs::with_limit(500))?;

        let mut results: BTreeMap<String, Vec<(u64, String)>> = BTreeMap::new();

        for (_score, doc_address) in top_docs {
            let doc: tantivy::TantivyDocument = searcher.doc(doc_address)?;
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

            results
                .entry(path)
                .or_default()
                .push((line_num, content));
        }

        Ok(results)
    }
}

// ============================================================
// GUI ПРИЛОЖЕНИЕ
// ============================================================

struct FileSearcherApp {
    folders: Vec<PathBuf>,
    extensions: String,
    index_path: PathBuf,
    query: String,
    results: BTreeMap<String, Vec<(u64, String)>>,
    selected_file: Option<String>,
    file_content: String,
    matched_lines: Vec<u64>,
    progress: IndexProgress,
    is_indexing: bool,
    status: String,
    indexer: Option<Indexer>,
}

impl Default for FileSearcherApp {
    fn default() -> Self {
        Self {
            folders: Vec::new(),
            extensions: String::new(),
            index_path: PathBuf::from("./search_index"),
            query: String::new(),
            results: BTreeMap::new(),
            selected_file: None,
            file_content: String::new(),
            matched_lines: Vec::new(),
            progress: IndexProgress::default(),
            is_indexing: false,
            status: "Готов к работе".to_string(),
            indexer: None,
        }
    }
}

impl eframe::App for FileSearcherApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        egui::TopBottomPanel::top("top_panel").show(ctx, |ui| {
            egui::menu::bar(ui, |ui| {
                ui.heading("FileSearcher");
            });
        });

        egui::SidePanel::left("settings_panel")
            .default_width(300.0)
            .show(ctx, |ui| {
                ui.heading("Настройки");
                ui.separator();

                ui.label("Папки для индексации:");
                for folder in &self.folders {
                    ui.horizontal(|ui| {
                        ui.label(folder.to_string_lossy().to_string());
                        if ui.button("✕").clicked() {
                            self.folders.retain(|f| f != folder);
                        }
                    });
                }
                if ui.button("Добавить папку").clicked() {
                    if let Some(folder) = FileDialog::new().pick_folder() {
                        self.folders.push(folder);
                    }
                }

                ui.add_space(10.0);
                ui.label("Расширения файлов (через запятую, пусто = все):");
                ui.text_edit_singleline(&mut self.extensions);

                ui.add_space(10.0);
                ui.label("Путь к индексу:");
                ui.text_edit_singleline(
                    &mut self.index_path.to_string_lossy().to_string(),
                );

                ui.add_space(10.0);
                if ui
                    .button("Обновить индекс")
                    .clicked()
                    && !self.is_indexing
                    && !self.folders.is_empty()
                {
                    self.start_indexing();
                }

                if self.is_indexing {
                    ui.label(format!(
                        "Индексация: {}/{}",
                        self.progress.indexed, self.progress.total
                    ));
                    ui.spinner();
                }

                ui.separator();
                ui.label(&self.status);
            });

        egui::SidePanel::left("results_panel")
            .default_width(400.0)
            .show(ctx, |ui| {
                ui.heading("Поиск");
                ui.separator();

                ui.horizontal(|ui| {
                    ui.text_edit_singleline(&mut self.query);
                    if ui.button("Найти").clicked() && !self.query.is_empty() {
                        self.run_search();
                    }
                }

                ui.add_space(10.0);
                ui.label(format!("Найдено файлов: {}", self.results.len()));

                ui.separator();

                egui::ScrollArea::vertical().show(ui, |ui| {
                    for (path, lines) in &self.results {
                        let header = ui
                            .collapsing_header(
                                egui::CollapsingHeader::new(
                                    path.rsplit('\\').next().unwrap_or(path),
                                )
                                .default_open(true),
                            )
                            .header_response;

                        if header.clicked() {
                            self.selected_file = Some(path.clone());
                            self.load_file_preview(path, lines);
                        }

                        if header.expanded {
                            for (line_num, content) in lines {
                                ui.horizontal(|ui| {
                                    ui.label(format!("{:>4}", line_num + 1));
                                    ui.label(content.to_string());
                                });
                            }
                        }
                    }
                });
            });

        egui::CentralPanel::default().show(ctx, |ui| {
            ui.heading("Предпросмотр файла");
            ui.separator();

            if let Some(ref path) = self.selected_file {
                ui.label(format!("Файл: {}", path));
                ui.add_space(10.0);

                egui::ScrollArea::vertical()
                    .auto_shrink(false)
                    .show(ui, |ui| {
                        for (i, line) in self.file_content.lines().enumerate() {
                            let is_match = self.matched_lines.contains(&(i as u64));
                            if is_match {
                                ui.colored_label(
                                    egui::Color32::from_rgb(255, 255, 100),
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
    fn start_indexing(&mut self) {
        self.is_indexing = true;
        self.status = "Индексация...".to_string();
        self.results.clear();

        let extensions: Vec<String> = self
            .extensions
            .split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();

        let folders = self.folders.clone();
        let index_path = self.index_path.clone();
        let progress = Arc::new(Mutex::new(IndexProgress::default()));
        let progress_clone = progress.clone();

        // Создаём индекс в фоне
        thread::spawn(move || {
            match Indexer::new(&index_path) {
                Ok(indexer) => {
                    if let Err(e) = indexer.index_files(&folders, &extensions, progress_clone) {
                        eprintln!("Ошибка индексации: {}", e);
                    }
                }
                Err(e) => {
                    eprintln!("Ошибка создания индекса: {}", e);
                }
            }
        });

        // Периодически обновляем прогресс
        let progress = progress.clone();
        let ctx = // нужно передать context
        // Упрощённо: просто ждём завершения
        self.indexer = None; // будет пересоздан при поиске
    }

    fn run_search(&mut self) {
        // Пересоздаём индексатор для чтения
        match Indexer::new(&self.index_path) {
            Ok(indexer) => {
                let searcher = Searcher::new(&indexer);
                match searcher.search(&self.query) {
                    Ok(results) => {
                        self.results = results;
                        self.status = format!("Найдено файлов: {}", self.results.len());
                    }
                    Err(e) => {
                        self.status = format!("Ошибка поиска: {}", e);
                    }
                }
            }
            Err(e) => {
                self.status = format!("Ошибка открытия индекса: {}", e);
            }
        }
    }

    fn load_file_preview(&mut self, path: &str, matched: &[(u64, String)]) {
        if let Ok(content) = std::fs::read_to_string(path) {
            self.file_content = content;
            self.matched_lines = matched.iter().map(|(n, _)| *n).collect();
        }
    }
}

// ============================================================
// ТОЧКА ВХОДА
// ============================================================

fn main() -> eframe::Result {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([1200.0, 800.0])
            .with_title("FileSearcher"),
        ..Default::default()
    };

    eframe::run_native(
        "FileSearcher",
        options,
        Box::new(|_cc| Ok(Box::new(FileSearcherApp::default()))),
    )
}