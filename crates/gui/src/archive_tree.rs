use crate::{
    bytes,
    locale::{self, Language},
};
use arcsafe_core::ArchivePreview;
use eframe::egui;
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

#[derive(Default)]
struct Branch {
    entry: Option<usize>,
    directory: bool,
    size: u64,
    children: BTreeMap<String, Branch>,
}

struct Node {
    name: String,
    parent: Option<usize>,
    depth: usize,
    directory: bool,
    ordinal: Option<usize>,
    size: u64,
    end: usize,
    entries: usize,
    expanded: bool,
}

pub struct Tree {
    preview: Arc<ArchivePreview>,
    nodes: Vec<Node>,
    all: BTreeSet<usize>,
    selected: BTreeSet<usize>,
    checked_before: Vec<usize>,
    query: String,
    visible: Vec<usize>,
}

impl Tree {
    pub fn new(preview: ArchivePreview) -> Self {
        let mut root = Branch::default();
        for entry in preview
            .entries()
            .iter()
            .filter(|entry| !entry.path.is_empty())
        {
            let mut branch = &mut root;
            for name in entry.path.split('/') {
                branch = branch.children.entry(name.to_owned()).or_default();
            }
            branch.entry = Some(entry.ordinal);
            branch.directory = entry.directory;
            branch.size = entry.size;
        }
        let mut nodes = Vec::new();
        flatten(root.children, None, 0, &mut nodes);
        let all: BTreeSet<_> = nodes.iter().filter_map(|node| node.ordinal).collect();
        let mut tree = Self {
            preview: Arc::new(preview),
            nodes,
            selected: all.clone(),
            all,
            checked_before: Vec::new(),
            query: String::new(),
            visible: Vec::new(),
        };
        tree.refresh_counts();
        tree.refresh_visible();
        tree
    }

    pub fn is_empty_selection(&self) -> bool {
        !self.all.is_empty() && self.selected.is_empty()
    }

    #[cfg(windows)]
    pub fn has_selected_entries(&self) -> bool {
        !self.selected.is_empty()
    }

    #[cfg(windows)]
    pub fn encrypted(&self) -> bool {
        self.preview.encrypted()
    }

    pub fn selection(&self) -> Option<(Arc<ArchivePreview>, BTreeSet<usize>)> {
        if self.all.is_empty() {
            return None;
        }
        let ordinals = if self.selected.len() == self.all.len() {
            self.preview
                .entries()
                .iter()
                .map(|entry| entry.ordinal)
                .collect()
        } else {
            self.selected.clone()
        };
        Some((self.preview.clone(), ordinals))
    }

    fn refresh_counts(&mut self) {
        self.checked_before.clear();
        let mut count = 0;
        self.checked_before.push(count);
        for node in &self.nodes {
            count += usize::from(
                node.ordinal
                    .is_some_and(|index| self.selected.contains(&index)),
            );
            self.checked_before.push(count);
        }
    }

    fn refresh_visible(&mut self) {
        let query = self.query.trim().to_lowercase();
        self.visible.clear();
        let mut next = 0;
        if query.is_empty() {
            while let Some(node) = self.nodes.get(next) {
                self.visible.push(next);
                next = if node.expanded { next + 1 } else { node.end };
            }
            return;
        }
        let mut matches = vec![false; self.nodes.len()];
        while let Some(node) = self.nodes.get(next) {
            if node.name.to_lowercase().contains(&query) {
                matches[next..node.end].fill(true);
                let mut parent = node.parent;
                while let Some(index) = parent {
                    if matches[index] {
                        break;
                    }
                    matches[index] = true;
                    parent = self.nodes[index].parent;
                }
                next = node.end;
            } else {
                next += 1;
            }
        }
        self.visible.extend(
            matches
                .into_iter()
                .enumerate()
                .filter_map(|(index, show)| show.then_some(index)),
        );
    }

    pub fn ui(&mut self, ui: &mut egui::Ui, lang: Language) -> bool {
        if crate::text_input::field(
            ui,
            &mut self.query,
            lang.text("Search files and folders", "ابحث عن ملف أو مجلد"),
        )
        .changed()
        {
            self.refresh_visible();
        }
        let mut changed = false;
        ui.horizontal_wrapped(|ui| {
            if ui
                .add_enabled(
                    self.selected.len() < self.all.len(),
                    egui::Button::new(lang.text("Select all", "حدد الكل")),
                )
                .clicked()
            {
                self.selected.clone_from(&self.all);
                changed = true;
            }
            if ui
                .add_enabled(
                    !self.selected.is_empty(),
                    egui::Button::new(lang.text("Clear selection", "ألغ التحديد")),
                )
                .clicked()
            {
                self.selected.clear();
                changed = true;
            }
            ui.label(format!("{} / {}", self.selected.len(), self.all.len()));
        });
        if changed {
            self.refresh_counts();
        }
        if self.visible.is_empty() {
            ui.label(if self.nodes.is_empty() {
                lang.text("The archive is empty", "الأرشيف فارغ")
            } else {
                lang.text("No matching entries", "لا توجد نتائج مطابقة")
            });
            return changed;
        }

        let mut expand = None;
        let mut toggle = None;
        let filtering = !self.query.trim().is_empty();
        egui::ScrollArea::vertical()
            .id_salt("archive_tree")
            .max_height(196.0)
            .show_rows(
                ui,
                ui.spacing().interact_size.y,
                self.visible.len(),
                |ui, rows| {
                    for index in self.visible[rows].iter().copied() {
                        let node = &self.nodes[index];
                        ui.push_id(index, |ui| {
                            ui.horizontal(|ui| {
                                ui.add_space((node.depth as f32 * 12.0).min(72.0));
                                if node.directory && node.end > index + 1 && !filtering {
                                    let arrow = if node.expanded { "-" } else { "+" };
                                    let hint = if node.expanded {
                                        lang.text("Collapse folder", "اطو المجلد")
                                    } else {
                                        lang.text("Expand folder", "وسّع المجلد")
                                    };
                                    if ui
                                        .add_sized([22.0, 18.0], egui::Button::new(arrow).small())
                                        .on_hover_text(hint)
                                        .clicked()
                                    {
                                        expand = Some(index);
                                    }
                                } else {
                                    ui.add_space(22.0);
                                }
                                let count =
                                    self.checked_before[node.end] - self.checked_before[index];
                                let mut checked = count == node.entries;
                                let partial = count > 0 && !checked;
                                let checkbox = ui.add(
                                    egui::Checkbox::without_text(&mut checked)
                                        .indeterminate(partial),
                                );
                                let checkbox = if node.directory {
                                    checkbox.on_hover_text(lang.text(
                                        "Select this folder and its contents",
                                        "حدد المجلد وكل محتوياته",
                                    ))
                                } else {
                                    checkbox
                                };
                                if checkbox.clicked() {
                                    toggle = Some((index, checked));
                                }
                                let name = locale::archive_name(&node.name);
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        ui.label(
                                            egui::RichText::new(bytes(node.size))
                                                .monospace()
                                                .size(12.0),
                                        );
                                        let label = if node.directory {
                                            egui::RichText::new(name).strong()
                                        } else {
                                            egui::RichText::new(name)
                                        };
                                        ui.with_layout(
                                            egui::Layout::left_to_right(egui::Align::Center),
                                            |ui| {
                                                ui.add(egui::Label::new(label).truncate())
                                                    .on_hover_text(&node.name);
                                            },
                                        );
                                    },
                                );
                            });
                        });
                    }
                },
            );
        if let Some(index) = expand {
            self.nodes[index].expanded = !self.nodes[index].expanded;
            self.refresh_visible();
        }
        if let Some((index, checked)) = toggle {
            for ordinal in self.nodes[index..self.nodes[index].end]
                .iter()
                .filter_map(|node| node.ordinal)
            {
                if checked {
                    self.selected.insert(ordinal);
                } else {
                    self.selected.remove(&ordinal);
                }
            }
            self.refresh_counts();
            changed = true;
        }
        changed
    }
}

fn flatten(
    children: BTreeMap<String, Branch>,
    parent: Option<usize>,
    depth: usize,
    nodes: &mut Vec<Node>,
) -> (usize, u64) {
    let mut total_entries = 0;
    let mut total_size: u64 = 0;
    for (name, branch) in children {
        let index = nodes.len();
        nodes.push(Node {
            name,
            parent,
            depth,
            directory: branch.directory || !branch.children.is_empty(),
            ordinal: branch.entry,
            size: branch.size,
            end: 0,
            entries: usize::from(branch.entry.is_some()),
            expanded: false,
        });
        let (children, size) = flatten(branch.children, Some(index), depth + 1, nodes);
        nodes[index].end = nodes.len();
        let node = &mut nodes[index];
        node.entries += children;
        node.size = node.size.saturating_add(size);
        total_entries += node.entries;
        total_size = total_size.saturating_add(node.size);
    }
    (total_entries, total_size)
}
