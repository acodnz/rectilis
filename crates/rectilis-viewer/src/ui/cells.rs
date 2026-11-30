// SPDX-License-Identifier: MIT OR Apache-2.0
//! The cells panel: the choice of top cell, the levels shown, the tree under the top, and the
//! cell and placement searches ([`SearchPanel`]).
//!
//! **Top.** The selector lists the source's top cells, the largest first, up to [`MAX_TOPS`];
//! any other cell can be made the top from the tree or from a search ("Show as top"). The window
//! keeps the choice by name across the swap from the preview to the index.
//!
//! **Levels shown.** 0 to [`MAX_LEVELS`], or all: the depth of the tiles' queries. 0 is the
//! top's own shapes, with outlines of what it places.
//!
//! **Tree.** The top's distinct children with the copies of each, from the stored child counts
//! (a preview knows them only for the cells it has decoded, and marks the others as not read
//! yet). A node is opened only when asked, and shows at most [`MAX_CHILDREN`] children and then
//! how many more there are. The rows are laid out from an explicit stack, never by recursion,
//! and only the rows on screen are drawn. When the source changes under the same top, the nodes
//! that were open (by their path of names) are opened again.
//!
//! **Cell list.** Every cell under the top, one row each with its placements under the top and
//! its own shapes, sorted by name, box area, placements or shapes: the core's rows
//! ([`cell_rows`]), made once per source and top, on a thread of its own and only from the index.
//! A row hides or shows its cell; the hidden ones are listed above the rows.
//!
//! The panel never changes the view itself: it returns [`CellAction`]s, which the window applies
//! through the scheduler's [`QueryShape`](crate::scheduler::QueryShape) and its view.
use std::collections::{HashSet, VecDeque};
use std::sync::mpsc::{Receiver, RecvTimeoutError, TryRecvError, channel};
use std::thread;
use std::time::Duration;

use eframe::egui;
use rectilis_geom::Rect;
use rectilis_index::model::{CancelFlag, CellId};
use rectilis_index::placements::{CellOrder, CellRow, cell_rows, sort_rows};

use crate::budget::ViewerBudget;
use crate::source::DataSource;
use crate::ui::search::SearchPanel;
use crate::ui::status::grouped;

/// The most children of one node the tree shows.
pub const MAX_CHILDREN: usize = 1_000;

/// The most top cells the selector lists.
pub const MAX_TOPS: usize = 1_000;

/// The most levels that can be chosen short of all of them.
pub const MAX_LEVELS: u32 = 64;

/// The width the panel opens at, in points.
pub const PANEL_WIDTH: f32 = 260.0;

/// The width, in points, the canvas keeps beside the panel when the window shows it on its own;
/// a narrower window hides it until the user asks for it.
pub const MIN_CANVAS: f32 = 400.0;

/// The height of the tree, in points.
const TREE_HEIGHT: f32 = 260.0;

/// Points of indent for each level of the tree.
const INDENT: f32 = 12.0;

/// What the user asked of the window from the panel.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CellAction {
    /// Make this cell the top.
    ShowAsTop(CellId),
    /// Show this many levels below the top (`u32::MAX` for all).
    Depth(u32),
    /// Fit the view to the top.
    Fit,
    /// Fit the view to a placement found by the placement search, and outline it.
    FitPlacement(Rect),
    /// Hide the cell of this row of the cell list.
    Hide(CellId),
    /// Show the cell of this row again.
    Unhide(CellId),
}

/// A depth key (see `docs/adr/0003-depth-and-zoom-are-separate-axes.md`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DepthStep {
    /// `=` or `+`: one level more.
    Deeper,
    /// `-`: one level less.
    Shallower,
    /// `0`-`9`: this many levels.
    To(u32),
    /// `*`: every level.
    All,
}

/// Whether `depth` shows every level of a top `bottom` levels deep.
fn at_bottom(depth: u32, bottom: Option<u32>) -> bool {
    depth == u32::MAX || bottom.is_some_and(|b| depth >= b)
}

/// The depth after `step` from `depth` (`u32::MAX` for every level), for a top `bottom` levels deep
/// (`None` while a preview does not know). A depth at or past the bottom, or past
/// [`MAX_LEVELS`], is every level, so a key never leaves the screen unchanged without the status
/// saying so: deeper stops at the bottom, and shallower from every level goes one up from it.
/// Without the bottom, shallower from every level stays.
pub fn step_depth(depth: u32, bottom: Option<u32>, step: DepthStep) -> u32 {
    let level = |d: u32| {
        if d > MAX_LEVELS || at_bottom(d, bottom) {
            u32::MAX
        } else {
            d
        }
    };
    match step {
        DepthStep::Deeper if at_bottom(depth, bottom) => u32::MAX,
        DepthStep::Deeper => level(depth + 1),
        DepthStep::Shallower if at_bottom(depth, bottom) => bottom
            .and_then(|b| b.checked_sub(1))
            .map_or(u32::MAX, level),
        DepthStep::Shallower => depth.saturating_sub(1),
        DepthStep::To(n) => level(n),
        DepthStep::All => u32::MAX,
    }
}

/// The status bar's depth: `Levels 3 / 7`, `Levels all (7)`, or with `?` and no count while the
/// bottom is not known.
pub fn levels_text(depth: u32, bottom: Option<u32>) -> String {
    match bottom {
        _ if !at_bottom(depth, bottom) => {
            let b = bottom.map_or_else(|| "?".to_string(), |b| b.to_string());
            format!("Levels {depth} / {b}")
        }
        Some(b) => format!("Levels all ({b})"),
        None => "Levels all".to_string(),
    }
}

struct Node {
    cell: CellId,
    name: String,
    copies: u64,
    decoded: bool,
    can_open: bool,
    open: bool,
    /// The children shown, once the node has been opened, and how many more there are.
    kids: Option<(Vec<usize>, u64)>,
}

/// One row of the tree as it is laid out.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TreeRow {
    /// The node the row shows (for a "… n more" row, the node whose children it counts).
    pub node: usize,
    /// How deep the row sits in the tree.
    pub level: usize,
    /// `None` for a "… n more" row.
    pub cell: Option<CellId>,
    /// The cell's name, or the text of a "… n more" row.
    pub name: String,
    /// The copies of the cell its parent places (1 for the top).
    pub copies: u64,
    /// A preview has read the cell (always so in an index).
    pub decoded: bool,
    /// It has children to show.
    pub can_open: bool,
    /// Whether its children are shown.
    pub open: bool,
    /// For a "… n more" row, the children not shown.
    pub more: u64,
}

impl TreeRow {
    /// The row's text: the name, marked when a preview has not read the cell yet.
    pub fn label(&self) -> String {
        if self.cell.is_some() && !self.decoded {
            format!("{} (not read yet)", self.name)
        } else {
            self.name.clone()
        }
    }
}

/// The cells panel of one open document.
pub struct CellsPanel {
    nodes: Vec<Node>,
    generation: Option<u64>,
    top: Option<CellId>,
    depth: u32,
    /// The level count the control shows when not every level is.
    levels: u32,
    tops: Vec<(CellId, String)>,
    more_tops: usize,
    search: SearchPanel,
    /// The cell list of the top, sorted by `order`; empty before the index is ready and while
    /// it is being made.
    rows: Vec<CellRow>,
    order: CellOrder,
    /// The cell list being made on a thread of its own, and what cancels it.
    listing: Option<(Receiver<Vec<CellRow>>, CancelFlag)>,
}

impl CellsPanel {
    /// A panel with nothing opened, held to what the budget allows.
    pub fn new(budget: &ViewerBudget) -> CellsPanel {
        CellsPanel {
            nodes: Vec::new(),
            generation: None,
            top: None,
            depth: u32::MAX,
            levels: MAX_LEVELS,
            tops: Vec::new(),
            more_tops: 0,
            search: SearchPanel::new(budget),
            rows: Vec::new(),
            order: CellOrder::default(),
            listing: None,
        }
    }

    /// The source in use is now `src`, drawn from `top` (`None` when it has none) down `depth`
    /// levels. The tree is made again for a new source or top, with the nodes that were open
    /// under the same top opened again; the searches drop what belongs to another source or top.
    pub fn set_source(&mut self, src: &DataSource, top: Option<CellId>, depth: u32) {
        self.depth = depth;
        if depth != u32::MAX {
            self.levels = depth.min(MAX_LEVELS);
        }
        let generation = Some(src.generation());
        if self.generation != generation {
            let tops = src.top_cells();
            self.more_tops = tops.len().saturating_sub(MAX_TOPS);
            self.tops = tops
                .into_iter()
                .take(MAX_TOPS)
                .map(|c| (c, name_of(src, c)))
                .collect();
        }
        if self.generation != generation || self.top != top {
            let reopen = if self.top.is_some()
                && top.is_some()
                && self.top_name() == top.map(|t| name_of(src, t))
            {
                self.open_paths()
            } else {
                HashSet::new()
            };
            self.generation = generation;
            self.top = top;
            self.rebuild(src, &reopen);
            self.list_cells(src, top);
        }
        self.search.set_source(src, top);
    }

    /// The depth shown (`u32::MAX` for every level).
    pub fn depth(&self) -> u32 {
        self.depth
    }

    /// The top cells the selector lists, the largest first.
    pub fn tops(&self) -> &[(CellId, String)] {
        &self.tops
    }

    /// Top cells past those listed.
    pub fn more_tops(&self) -> usize {
        self.more_tops
    }

    /// The search below the tree.
    pub fn search(&self) -> &SearchPanel {
        &self.search
    }

    /// The search below the tree, to change.
    pub fn search_mut(&mut self) -> &mut SearchPanel {
        &mut self.search
    }

    /// Stops the searches and lets go of the source; see [`SearchPanel::release`].
    pub fn release(&mut self, limit: Duration) -> bool {
        self.generation = None;
        self.search.release(limit)
    }

    fn top_name(&self) -> Option<String> {
        self.nodes.first().map(|n| n.name.clone())
    }

    /// The rows of the tree, top first, each open node followed by its children.
    pub fn tree_rows(&self) -> Vec<TreeRow> {
        enum Item {
            Node(usize, usize),
            More(usize, usize, u64),
        }
        let mut out = Vec::new();
        if self.nodes.is_empty() {
            return out;
        }
        let mut stack = vec![Item::Node(0, 0)];
        while let Some(item) = stack.pop() {
            match item {
                Item::Node(i, level) => {
                    let n = &self.nodes[i];
                    out.push(TreeRow {
                        node: i,
                        level,
                        cell: Some(n.cell),
                        name: n.name.clone(),
                        copies: n.copies,
                        decoded: n.decoded,
                        can_open: n.can_open,
                        open: n.open,
                        more: 0,
                    });
                    if let (true, Some((kids, more))) = (n.open, &n.kids) {
                        if *more > 0 {
                            stack.push(Item::More(i, level + 1, *more));
                        }
                        stack.extend(kids.iter().rev().map(|&k| Item::Node(k, level + 1)));
                    }
                }
                Item::More(i, level, more) => out.push(TreeRow {
                    node: i,
                    level,
                    cell: None,
                    name: format!("… {} more", grouped(more)),
                    copies: 0,
                    decoded: true,
                    can_open: false,
                    open: false,
                    more,
                }),
            }
        }
        out
    }

    /// Opens a closed node (reading its children the first time) or closes an open one.
    pub fn toggle(&mut self, src: &DataSource, node: usize) {
        let Some(n) = self.nodes.get(node) else {
            return;
        };
        if !n.can_open {
            return;
        }
        if n.kids.is_none() {
            self.read_children(src, node);
        }
        let n = &mut self.nodes[node];
        n.open = !n.open;
    }

    fn read_children(&mut self, src: &DataSource, node: usize) {
        let children = src.children(self.nodes[node].cell);
        let more = children.len().saturating_sub(MAX_CHILDREN) as u64;
        let mut kids = Vec::with_capacity(children.len().min(MAX_CHILDREN));
        for &(c, copies) in children.iter().take(MAX_CHILDREN) {
            kids.push(self.nodes.len());
            self.nodes.push(new_node(src, c, copies));
        }
        self.nodes[node].kids = Some((kids, more));
    }

    /// The tree of the current top, with the nodes whose path of names is in `reopen` open.
    fn rebuild(&mut self, src: &DataSource, reopen: &HashSet<Vec<String>>) {
        self.nodes.clear();
        let Some(top) = self.top else { return };
        self.nodes.push(new_node(src, top, 1));
        let mut queue = VecDeque::from([(0usize, vec![self.nodes[0].name.clone()])]);
        while let Some((i, path)) = queue.pop_front() {
            let want = i == 0 || reopen.contains(&path);
            if !(want && self.nodes[i].can_open) {
                continue;
            }
            self.read_children(src, i);
            self.nodes[i].open = true;
            if let Some((kids, _)) = &self.nodes[i].kids {
                for &k in kids {
                    let mut p = path.clone();
                    p.push(self.nodes[k].name.clone());
                    if reopen.contains(&p) {
                        queue.push_back((k, p));
                    }
                }
            }
        }
    }

    /// The paths of names of the open nodes.
    fn open_paths(&self) -> HashSet<Vec<String>> {
        let mut out = HashSet::new();
        let Some(root) = self.nodes.first() else {
            return out;
        };
        let mut stack = vec![(0usize, vec![root.name.clone()])];
        while let Some((i, path)) = stack.pop() {
            let n = &self.nodes[i];
            if !n.open {
                continue;
            }
            if let Some((kids, _)) = &n.kids {
                for &k in kids {
                    let mut p = path.clone();
                    p.push(self.nodes[k].name.clone());
                    stack.push((k, p));
                }
            }
            out.insert(path);
        }
        out
    }

    /// Makes the cell list of `top` on a thread, from the index only: it walks every cell under
    /// the top, which on a file of a million cells is far longer than a frame. The list made
    /// before is dropped, and its thread cancelled.
    fn list_cells(&mut self, src: &DataSource, top: Option<CellId>) {
        if let Some((_, cancel)) = self.listing.take() {
            cancel.cancel();
        }
        self.rows = Vec::new();
        let (DataSource::Indexed { index, .. }, Some(top)) = (src, top) else {
            return;
        };
        let (index, order, cancel) = (index.clone(), self.order, CancelFlag::new());
        let (tx, rx) = channel();
        let flag = cancel.clone();
        let spawned = thread::Builder::new()
            .name("rectilis-cell-list".to_string())
            .spawn(move || {
                let rows = cell_rows(&index, top, order, Some(&flag)).unwrap_or_default();
                let _ = tx.send(rows);
            });
        if spawned.is_ok() {
            self.listing = Some((rx, cancel));
        }
    }

    /// Takes the cell list once its thread has made it; whether it came.
    pub fn poll_rows(&mut self) -> bool {
        let Some((rx, _)) = &self.listing else {
            return false;
        };
        match rx.try_recv() {
            Ok(rows) => self.take_rows(rows),
            Err(TryRecvError::Empty) => false,
            Err(TryRecvError::Disconnected) => {
                self.listing = None;
                false
            }
        }
    }

    /// Waits up to `timeout` for the cell list being made; whether it came.
    pub fn wait_rows(&mut self, timeout: Duration) -> bool {
        let Some((rx, _)) = &self.listing else {
            return false;
        };
        match rx.recv_timeout(timeout) {
            Ok(rows) => self.take_rows(rows),
            Err(RecvTimeoutError::Timeout) => false,
            Err(RecvTimeoutError::Disconnected) => {
                self.listing = None;
                false
            }
        }
    }

    fn take_rows(&mut self, mut rows: Vec<CellRow>) -> bool {
        // Sorted again: the order may have changed while it was being made.
        sort_rows(&mut rows, self.order);
        self.rows = rows;
        self.listing = None;
        true
    }

    /// Whether the cell list is still being made.
    pub fn listing(&self) -> bool {
        self.listing.is_some()
    }

    /// The cell list, in the order chosen; empty until it has been made.
    pub fn rows(&self) -> &[CellRow] {
        &self.rows
    }

    /// Sorts the cell list by `order`.
    pub fn set_order(&mut self, order: CellOrder) {
        self.order = order;
        sort_rows(&mut self.rows, order);
    }

    /// Lays the panel out in `ui` over `src`; what the user asked of the window comes back.
    pub fn show(&mut self, ui: &mut egui::Ui, src: Option<&DataSource>) -> Vec<CellAction> {
        self.show_with(ui, src, &[])
    }

    /// The panel, with `hidden` the cells the view hides, by name.
    pub fn show_with(
        &mut self,
        ui: &mut egui::Ui,
        src: Option<&DataSource>,
        hidden: &[String],
    ) -> Vec<CellAction> {
        let mut actions = Vec::new();
        // Long names are cut off rather than widening the panel, so the canvas keeps its size.
        ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Truncate);
        ui.heading("Cells");
        let Some(src) = src else {
            ui.weak("No layout to show yet");
            return actions;
        };
        self.top_selector(ui, &mut actions);
        self.levels_control(ui, &mut actions);
        ui.separator();
        self.tree(ui, src, &mut actions);
        ui.separator();
        self.cell_list(ui, hidden, &mut actions);
        ui.separator();
        actions.extend(self.search.show(ui));
        actions
    }

    /// The cell list, folded until it is opened so that it moves nothing else in the panel.
    fn cell_list(&mut self, ui: &mut egui::Ui, hidden: &[String], actions: &mut Vec<CellAction>) {
        let title = if hidden.is_empty() {
            "Cell list".to_string()
        } else {
            format!("Cell list ({} hidden)", hidden.len())
        };
        egui::CollapsingHeader::new(title)
            .id_salt("cell-list-header")
            .default_open(false)
            .show(ui, |ui| self.cell_rows_ui(ui, hidden, actions));
    }

    fn cell_rows_ui(
        &mut self,
        ui: &mut egui::Ui,
        hidden: &[String],
        actions: &mut Vec<CellAction>,
    ) {
        self.poll_rows();
        if self.listing() {
            ui.weak("Listing the cells");
            ui.ctx().request_repaint_after(Duration::from_millis(50));
            return;
        }
        if self.rows.is_empty() {
            ui.weak("Listed once the index is ready");
            return;
        }
        let mut order = self.order;
        egui::ComboBox::from_label("Sorted by")
            .selected_text(order.word())
            .show_ui(ui, |ui| {
                for o in CellOrder::ALL {
                    ui.selectable_value(&mut order, o, o.word());
                }
            });
        if order != self.order {
            self.set_order(order);
        }
        let height = ui.spacing().interact_size.y;
        egui::ScrollArea::vertical()
            .id_salt("cell-list")
            .max_height(TREE_HEIGHT)
            .auto_shrink([false, true])
            .show_rows(ui, height, self.rows.len(), |ui, range| {
                for row in &self.rows[range] {
                    ui.horizontal(|ui| {
                        let is_hidden = hidden.contains(&row.name);
                        let (word, action) = if is_hidden {
                            ("Show", CellAction::Unhide(row.id))
                        } else {
                            ("Hide", CellAction::Hide(row.id))
                        };
                        if row.placements > 1 || is_hidden {
                            let b = ui
                                .small_button(word)
                                .accessible_name(format!("{word} {}", row.name));
                            if b.clicked() {
                                actions.push(action);
                            }
                        }
                        let text = format!(
                            "{} ×{} · {} shapes",
                            row.name,
                            grouped(row.placements),
                            grouped(row.shapes)
                        );
                        if is_hidden {
                            ui.weak(text);
                        } else {
                            ui.label(text);
                        }
                    });
                }
            });
    }

    fn top_selector(&mut self, ui: &mut egui::Ui, actions: &mut Vec<CellAction>) {
        let current = self.top_name().unwrap_or_default();
        egui::ComboBox::from_label("Top cell")
            .selected_text(current)
            .show_ui(ui, |ui| {
                for (cell, name) in &self.tops {
                    if ui
                        .selectable_label(Some(*cell) == self.top, name.as_str())
                        .clicked()
                    {
                        actions.push(CellAction::ShowAsTop(*cell));
                    }
                }
                if self.more_tops > 0 {
                    ui.weak(format!(
                        "… {} more; find them by name below",
                        grouped(self.more_tops as u64)
                    ));
                }
            });
    }

    fn levels_control(&mut self, ui: &mut egui::Ui, actions: &mut Vec<CellAction>) {
        let mut all = self.depth == u32::MAX;
        ui.horizontal(|ui| {
            if ui.checkbox(&mut all, "All levels").changed() {
                self.depth = if all { u32::MAX } else { self.levels };
                actions.push(CellAction::Depth(self.depth));
            }
            if ui.button("Fit").clicked() {
                actions.push(CellAction::Fit);
            }
        });
        ui.horizontal(|ui| {
            let label = ui.label("Levels shown");
            let drag = ui
                .add_enabled(
                    !all,
                    egui::DragValue::new(&mut self.levels).range(0..=MAX_LEVELS),
                )
                .labelled_by(label.id);
            if drag.changed() && !all {
                self.depth = self.levels;
                actions.push(CellAction::Depth(self.depth));
            }
        });
    }

    fn tree(&mut self, ui: &mut egui::Ui, src: &DataSource, actions: &mut Vec<CellAction>) {
        let rows = self.tree_rows();
        let height = ui.spacing().interact_size.y;
        let mut toggle = None;
        egui::ScrollArea::vertical()
            .id_salt("cell-tree")
            .max_height(TREE_HEIGHT)
            .auto_shrink([false, true])
            .show_rows(ui, height, rows.len(), |ui, range| {
                for row in &rows[range] {
                    ui.horizontal(|ui| {
                        ui.add_space(INDENT * row.level as f32);
                        let Some(cell) = row.cell else {
                            ui.weak(row.name.as_str());
                            return;
                        };
                        if row.can_open {
                            let sign = if row.open { "-" } else { "+" };
                            if ui.small_button(format!("{sign} {}", row.label())).clicked() {
                                toggle = Some(row.node);
                            }
                        } else {
                            ui.label(format!("· {}", row.label()));
                        }
                        if row.level > 0 {
                            ui.weak(format!("×{}", grouped(row.copies)));
                            let top = ui
                                .small_button("Top")
                                .accessible_name(format!("Show {} as top", row.name));
                            if top.clicked() {
                                actions.push(CellAction::ShowAsTop(cell));
                            }
                        }
                    });
                }
            });
        if let Some(node) = toggle {
            self.toggle(src, node);
        }
    }

    /// The panel's place in the window: resizable, on the right.
    pub fn frame() -> egui::Panel {
        egui::Panel::right("cells")
            .resizable(true)
            .default_size(PANEL_WIDTH)
            .size_range(PANEL_WIDTH * 0.75..=PANEL_WIDTH * 3.0)
    }
}

fn name_of(src: &DataSource, c: CellId) -> String {
    src.cell_name(c).unwrap_or_else(|| format!("cell {}", c.0))
}

fn new_node(src: &DataSource, cell: CellId, copies: u64) -> Node {
    let decoded = src.is_decoded(cell);
    Node {
        cell,
        name: name_of(src, cell),
        copies,
        decoded,
        can_open: decoded && src.has_children(cell),
        open: false,
        kids: None,
    }
}
