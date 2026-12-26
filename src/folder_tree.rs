use eframe::egui;
use std::collections::HashSet;
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, PartialEq, Eq)]
enum CheckState {
    Unchecked,
    Indeterminate,
    Checked,
}

struct TreeNode {
    name: String,
    path: PathBuf,
    expanded: bool,
    children_loaded: bool,
    children: Vec<TreeNode>,
}

impl TreeNode {
    fn new_root(name: String, path: PathBuf) -> Self {
        Self {
            name,
            path,
            expanded: false,
            children_loaded: false,
            children: Vec::new(),
        }
    }

    fn ensure_children_loaded(&mut self) {
        if self.children_loaded {
            return;
        }
        self.children_loaded = true;
        let entries = match std::fs::read_dir(&self.path) {
            Ok(e) => e,
            Err(_) => return,
        };
        let mut dirs = Vec::new();
        for entry in entries.flatten() {
            let p = entry.path();
            if entry.file_type().map(|t| t.is_dir()).unwrap_or(false) {
                let name = entry.file_name().to_string_lossy().to_string();
                dirs.push(TreeNode {
                    name,
                    path: p,
                    expanded: false,
                    children_loaded: false,
                    children: Vec::new(),
                });
            }
        }
        dirs.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
        self.children = dirs;
    }

    fn matches_filter(&self, filter_low: &str, depth: usize) -> bool {
        if filter_low.is_empty() || depth == 0 {
            return true;
        }
        if self.name.to_lowercase().contains(filter_low) {
            return true;
        }
        self.children
            .iter()
            .any(|c| c.matches_filter(filter_low, depth + 1))
    }
}

pub struct FolderTreeDialog {
    pub open: bool,
    roots: Vec<TreeNode>,
    /// Верхнеуровневые выбранные папки (все их подпапки считаются выбранными автоматически)
    selected_roots: HashSet<PathBuf>,
    filter: String,
}

impl Default for FolderTreeDialog {
    fn default() -> Self {
        Self {
            open: false,
            roots: Vec::new(),
            selected_roots: HashSet::new(),
            filter: String::new(),
        }
    }
}

impl FolderTreeDialog {
    pub fn open_with(&mut self, current_folders: &[PathBuf]) {
        self.filter.clear();
        self.open = true;
        self.roots = detect_system_roots();
        self.selected_roots.clear();

        // Очищаем дубликаты: если выбраны и родитель, и потомок — оставляем только родителя
        let mut sorted: Vec<PathBuf> = current_folders.to_vec();
        sorted.sort_by_key(|p| p.components().count());
        for p in sorted {
            if !self.is_covered_by_ancestor(&p) {
                self.selected_roots.insert(p.clone());
            }
            self.expand_to_path(&p);
        }
    }

    fn is_covered_by_ancestor(&self, path: &Path) -> bool {
        let mut cur = path.parent();
        while let Some(parent) = cur {
            if self.selected_roots.contains(parent) {
                return true;
            }
            cur = parent.parent();
        }
        false
    }

    fn has_selected_descendant(&self, path: &Path) -> bool {
        self.selected_roots
            .iter()
            .any(|sel| sel != path && sel.starts_with(path))
    }

    fn node_check_state(&self, path: &Path) -> CheckState {
        if self.selected_roots.contains(path) || self.is_covered_by_ancestor(path) {
            CheckState::Checked
        } else if self.has_selected_descendant(path) {
            CheckState::Indeterminate
        } else {
            CheckState::Unchecked
        }
    }

    fn toggle_node(&mut self, path: &Path) {
        let state = self.node_check_state(path);
        match state {
            CheckState::Unchecked | CheckState::Indeterminate => {
                // Удаляем всех потомков этого узла и добавляем сам узел
                self.selected_roots.retain(|sel| !sel.starts_with(path));
                self.selected_roots.insert(path.to_path_buf());
                self.collapse_selected_siblings_upwards(path);
            }
            CheckState::Checked => {
                if self.selected_roots.remove(path) {
                    return;
                }
                // Если узел был выбран через предка — "разворачиваем" выбор на всех братьев по пути вверх
                self.uncheck_inside_ancestor(path);
            }
        }
    }

    /// Если все подпапки родителя оказались отмечены вручную — сворачиваем их в отметку самого родителя
    fn collapse_selected_siblings_upwards(&mut self, path: &Path) {
        let mut cur = path.parent();
        while let Some(parent) = cur {
            let entries = match std::fs::read_dir(parent) {
                Ok(e) => e,
                Err(_) => break,
            };
            let mut subdirs = Vec::new();
            for entry in entries.flatten() {
                if entry.file_type().map(|t| t.is_dir()).unwrap_or(false) {
                    subdirs.push(entry.path());
                }
            }
            if subdirs.is_empty() {
                break;
            }
            if subdirs.iter().all(|d| self.selected_roots.contains(d)) {
                for d in &subdirs {
                    self.selected_roots.remove(d);
                }
                self.selected_roots.insert(parent.to_path_buf());
                cur = parent.parent();
            } else {
                break;
            }
        }
    }

    /// Снимает галочку с конкретного потомка внутри отмеченного предка, оставляя остальных братьев отмеченными
    fn uncheck_inside_ancestor(&mut self, target: &Path) {
        let mut chain = Vec::new();
        let mut cur = Some(target);
        while let Some(p) = cur {
            chain.push(p.to_path_buf());
            if self.selected_roots.contains(p) {
                break;
            }
            cur = p.parent();
        }
        let ancestor = match chain.last() {
            Some(a) if self.selected_roots.contains(a) => a.clone(),
            _ => return,
        };
        self.selected_roots.remove(&ancestor);

        // Идём сверху вниз от предка до target и отмечаем всех "братьев" на каждом уровне
        for window in chain.iter().rev().collect::<Vec<_>>().windows(2) {
            let parent = window[0];
            let child_to_skip = window[1];
            if let Ok(entries) = std::fs::read_dir(parent) {
                for entry in entries.flatten() {
                    if entry.file_type().map(|t| t.is_dir()).unwrap_or(false) {
                        let p = entry.path();
                        if &p != child_to_skip {
                            self.selected_roots.insert(p);
                        }
                    }
                }
            }
        }
    }

    fn expand_to_path(&mut self, target: &Path) {
        for root in &mut self.roots {
            if target.starts_with(&root.path) {
                expand_recursive(root, target);
            }
        }
    }

    /// Отрисовывает модальное окно выбора дерева папок. Возвращает `Some(Vec<PathBuf>)`, если нажата кнопка «Применить».
    pub fn show(&mut self, ctx: &egui::Context) -> Option<Vec<PathBuf>> {
        if !self.open {
            return None;
        }
        let mut result: Option<Vec<PathBuf>> = None;
        let mut is_open = self.open;

        egui::Window::new("Выбор папок для индексации")
            .open(&mut is_open)
            .collapsible(false)
            .resizable(true)
            .default_size([560.0, 520.0])
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.label(format!(
                        "Выбрано корневых папок: {}",
                        self.selected_roots.len()
                    ));
                    if ui.small_button("Снять все").clicked() {
                        self.selected_roots.clear();
                    }
                });
                ui.separator();

                ui.horizontal(|ui| {
                    ui.label("Фильтр:");
                    ui.add_sized(
                        [240.0, 20.0],
                        egui::TextEdit::singleline(&mut self.filter)
                            .hint_text("Поиск по имени папки..."),
                    );
                    if !self.filter.is_empty() && ui.small_button("✖").clicked() {
                        self.filter.clear();
                    }
                });
                ui.separator();

                let mut toggle_target: Option<PathBuf> = None;
                let filter_low = self.filter.trim().to_lowercase();

                egui::ScrollArea::vertical()
                    .max_height(400.0)
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        for root in &mut self.roots {
                            render_node(
                                ui,
                                root,
                                0,
                                &self.selected_roots,
                                &mut toggle_target,
                                &filter_low,
                            );
                        }
                    });

                if let Some(p) = toggle_target {
                    self.toggle_node(&p);
                }

                ui.separator();
                ui.horizontal(|ui| {
                    if ui.button("✔ Применить").clicked() {
                        let mut out: Vec<PathBuf> = self.selected_roots.iter().cloned().collect();
                        out.sort();
                        result = Some(out);
                        self.open = false;
                    }
                    if ui.button("Отмена").clicked() {
                        self.open = false;
                    }
                });
            });

        if result.is_none() {
            self.open = is_open;
        }
        result
    }
}

fn expand_recursive(node: &mut TreeNode, target: &Path) {
    if node.path == target {
        return;
    }
    node.expanded = true;
    node.ensure_children_loaded();
    for child in &mut node.children {
        if target.starts_with(&child.path) {
            expand_recursive(child, target);
            break;
        }
    }
}

fn check_state_for(path: &Path, selected_roots: &HashSet<PathBuf>) -> CheckState {
    if selected_roots.contains(path) {
        return CheckState::Checked;
    }
    let mut cur = path.parent();
    while let Some(parent) = cur {
        if selected_roots.contains(parent) {
            return CheckState::Checked;
        }
        cur = parent.parent();
    }
    if selected_roots
        .iter()
        .any(|sel| sel != path && sel.starts_with(path))
    {
        CheckState::Indeterminate
    } else {
        CheckState::Unchecked
    }
}

fn render_node(
    ui: &mut egui::Ui,
    node: &mut TreeNode,
    depth: usize,
    selected_roots: &HashSet<PathBuf>,
    toggle_target: &mut Option<PathBuf>,
    filter_low: &str,
) {
    if !node.matches_filter(filter_low, depth) {
        return;
    }

    let state = check_state_for(&node.path, selected_roots);
    let mut checked = state == CheckState::Checked;
    let indeterminate = state == CheckState::Indeterminate;

    ui.horizontal(|ui| {
        ui.add_space((depth as f32) * 18.0);

        let arrow = if node.expanded { "▼" } else { "▶" };
        if ui.small_button(arrow).clicked() {
            node.expanded = !node.expanded;
            if node.expanded {
                node.ensure_children_loaded();
            }
        }

        let cb = egui::Checkbox::without_text(&mut checked).indeterminate(indeterminate);
        if ui.add(cb).changed() {
            *toggle_target = Some(node.path.clone());
        }

        let icon = if depth == 0 { "💾" } else { "📁" };
        if ui
            .selectable_label(false, format!("{} {}", icon, node.name))
            .clicked()
        {
            node.expanded = !node.expanded;
            if node.expanded {
                node.ensure_children_loaded();
            }
        }
    });

    if node.expanded {
        node.ensure_children_loaded();
        for child in &mut node.children {
            render_node(
                ui,
                child,
                depth + 1,
                selected_roots,
                toggle_target,
                filter_low,
            );
        }
    }
}

fn detect_system_roots() -> Vec<TreeNode> {
    let mut roots = Vec::new();
    #[cfg(target_os = "windows")]
    {
        for letter in b'A'..=b'Z' {
            let drive = format!("{}:\\", letter as char);
            let p = PathBuf::from(&drive);
            if p.exists() {
                roots.push(TreeNode::new_root(drive, p));
            }
        }
    }
    #[cfg(not(target_os = "windows"))]
    {
        let root = PathBuf::from("/");
        roots.push(TreeNode::new_root("/".to_string(), root));
    }
    roots
}
