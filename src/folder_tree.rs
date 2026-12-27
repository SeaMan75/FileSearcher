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

    fn matches_filter(&self, filter_low: &str, depth: usize, ancestor_matched: bool) -> bool {
        if filter_low.is_empty() || depth == 0 || ancestor_matched {
            return true;
        }
        if self.name.to_lowercase().contains(filter_low) {
            return true;
        }
        self.children
            .iter()
            .any(|c| c.matches_filter(filter_low, depth + 1, false))
    }
}

pub struct FolderTreeDialog {
    pub open: bool,
    roots: Vec<TreeNode>,
    selected_roots: HashSet<PathBuf>,
    filter: String,
    active_path: Option<PathBuf>,
    path_input: String,
    path_error: Option<String>,
}

impl Default for FolderTreeDialog {
    fn default() -> Self {
        Self {
            open: false,
            roots: Vec::new(),
            selected_roots: HashSet::new(),
            filter: String::new(),
            active_path: None,
            path_input: String::new(),
            path_error: None,
        }
    }
}

impl FolderTreeDialog {
    pub fn open_with(&mut self, current_folders: &[PathBuf]) {
        self.filter.clear();
        self.path_error = None;
        self.open = true;
        self.roots = detect_system_roots();
        self.selected_roots.clear();

        let mut sorted: Vec<PathBuf> = current_folders.to_vec();
        sorted.sort_by_key(|p| p.components().count());
        for p in &sorted {
            if !self.is_covered_by_ancestor(p) {
                self.selected_roots.insert(p.clone());
            }
            self.expand_to_path(p);
        }

        if let Some(first) = sorted.first() {
            self.set_active_path(first.clone());
        } else if let Some(first_root) = self.roots.first() {
            let p = first_root.path.clone();
            self.set_active_path(p);
        }
    }

    fn set_active_path(&mut self, path: PathBuf) {
        self.path_input = path.to_string_lossy().to_string();
        self.active_path = Some(path);
        self.path_error = None;
    }

    fn navigate_to_input_path(&mut self, also_check: bool) {
        let trimmed = self.path_input.trim().trim_matches('"');
        if trimmed.is_empty() {
            return;
        }
        let target = PathBuf::from(trimmed);
        if !target.exists() || !target.is_dir() {
            self.path_error = Some("Папка не найдена на диске".to_string());
            return;
        }
        // Канонизируем путь, чтобы регистр букв (f:\ vs F:\) совпадал с узлами дерева
        let canonical = dunce_or_clean_path(&target);
        self.filter.clear();
        self.expand_to_path(&canonical);
        // Раскрываем и саму целевую папку, чтобы сразу видеть её содержимое
        for root in &mut self.roots {
            if canonical.starts_with(&root.path) {
                expand_and_open_target(root, &canonical);
            }
        }
        if also_check && !self.is_covered_by_ancestor(&canonical) {
            self.selected_roots.retain(|sel| !sel.starts_with(&canonical));
            self.selected_roots.insert(canonical.clone());
            self.collapse_selected_siblings_upwards(&canonical);
        }
        self.set_active_path(canonical);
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
                self.selected_roots.retain(|sel| !sel.starts_with(path));
                self.selected_roots.insert(path.to_path_buf());
                self.collapse_selected_siblings_upwards(path);
            }
            CheckState::Checked => {
                if self.selected_roots.remove(path) {
                    return;
                }
                self.uncheck_inside_ancestor(path);
            }
        }
    }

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
            .default_size([620.0, 560.0])
            .show(ctx, |ui| {
                // 1. Хлебные крошки (Breadcrumbs) для быстрого возврата на любой уровень вверх
                if let Some(active) = self.active_path.clone() {
                    let mut ancestors: Vec<PathBuf> = active.ancestors().map(|p| p.to_path_buf()).collect();
                    ancestors.reverse();
                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing.x = 2.0;
                        for (idx, anc) in ancestors.iter().enumerate() {
                            if idx > 0 {
                                ui.label(egui::RichText::new("›").color(egui::Color32::GRAY));
                            }
                            let label = anc
                                .file_name()
                                .map(|n| n.to_string_lossy().to_string())
                                .unwrap_or_else(|| anc.to_string_lossy().to_string());
                            if ui.small_button(label).clicked() {
                                self.set_active_path(anc.clone());
                                self.expand_to_path(anc);
                            }
                        }
                    });
}
// 2. Адресная строка для вставки пути (Ctrl+V)
ui.horizontal(|ui| {
ui.label("Путь:");
let resp = ui.add_sized(
[340.0, 20.0],
egui::TextEdit::singleline(&mut self.path_input)
.hint_text(r"Вставьте путь к папке (например, F:\Projects)..."),
);
if resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
self.navigate_to_input_path(false);
}
if ui.button("Перейти").clicked() {
self.navigate_to_input_path(false);
}
if ui
.button("+ Отметить")
.on_hover_text("Перейти по пути и сразу поставить галочку")
.clicked()
{
self.navigate_to_input_path(true);
}
});
if let Some(err) = &self.path_error {
ui.colored_label(egui::Color32::from_rgb(220, 70, 70), err);
}
ui.separator();
// 3. Счётчик выбранных и фильтр папок
ui.horizontal(|ui| {
ui.label(format!("Выбрано веток: {}", self.selected_roots.len()));
if ui.small_button("Снять все").clicked() {
self.selected_roots.clear();
}
ui.separator();
ui.label("Фильтр:");
ui.add_sized(
[190.0, 20.0],
egui::TextEdit::singleline(&mut self.filter)
.hint_text("Имя папки..."),
);
if !self.filter.is_empty() && ui.small_button("✖").clicked() {
self.filter.clear();
}
});
ui.separator();
let mut toggle_target: Option<PathBuf> = None;
let mut clicked_focus: Option<PathBuf> = None;

let filter_low = self.filter.trim().to_lowercase();
egui::ScrollArea::vertical()
.max_height(390.0)
.auto_shrink([false, false])
.show(ui, |ui| {
for root in &mut self.roots {
render_node(
ui,
root,
0,
&self.selected_roots,
&self.active_path,
&mut toggle_target,
&mut clicked_focus,
&filter_low,
false,
);
}
});
if let Some(p) = toggle_target {
self.toggle_node(&p);
self.set_active_path(p);
}
if let Some(p) = clicked_focus {
self.set_active_path(p);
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
fn dunce_or_clean_path(p: &Path) -> PathBuf {
if let Ok(canon) = std::fs::canonicalize(p) {
let s = canon.to_string_lossy();
if let Some(stripped) = s.strip_prefix(r"\\?\") {
return PathBuf::from(stripped);
}
return canon;
}
p.to_path_buf()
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
fn expand_and_open_target(node: &mut TreeNode, target: &Path) {
if node.path == target {
node.expanded = true;
node.ensure_children_loaded();
return;
}
node.expanded = true;
node.ensure_children_loaded();
for child in &mut node.children {
if target.starts_with(&child.path) {
expand_and_open_target(child, target);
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
#[allow(clippy::too_many_arguments)]
fn render_node(
    ui: &mut egui::Ui,
    node: &mut TreeNode,
    depth: usize,
    selected_roots: &HashSet<PathBuf>,
    active_path: &Option<PathBuf>,
    toggle_target: &mut Option<PathBuf>,
    clicked_focus: &mut Option<PathBuf>,
    filter_low: &str,
    ancestor_matched: bool,
) {

if !node.matches_filter(filter_low, depth, ancestor_matched) {
return;
}
// Если сама папка совпала с фильтром — все её дети получают matched_here = true и не скрываются
let matched_here = ancestor_matched
|| (!filter_low.is_empty() && depth > 0 && node.name.to_lowercase().contains(filter_low));
let state = check_state_for(&node.path, selected_roots);
let mut checked = state == CheckState::Checked;
let indeterminate = state == CheckState::Indeterminate;
let is_focused = active_path.as_ref() == Some(&node.path);
ui.horizontal(|ui| {
ui.add_space((depth as f32) * 18.0);
let arrow = if node.expanded { "▼" } else { "▶" };
if ui.small_button(arrow).clicked() {
node.expanded = !node.expanded;
if node.expanded {
node.ensure_children_loaded();
}
*clicked_focus = Some(node.path.clone());
}
let cb = egui::Checkbox::without_text(&mut checked).indeterminate(indeterminate);
if ui.add(cb).changed() {
*toggle_target = Some(node.path.clone());
}
let icon = if depth == 0 { "💾" } else { "📁" };
if ui
.selectable_label(is_focused, format!("{} {}", icon, node.name))
.clicked()
{
node.expanded = !node.expanded;
if node.expanded {
node.ensure_children_loaded();
}
*clicked_focus = Some(node.path.clone());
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
active_path,
toggle_target,
clicked_focus,
filter_low,
matched_here,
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