// SPDX-License-Identifier: MIT OR Apache-2.0
//! Cell search and placement search.
//!
//! **Cell search.** A case-insensitive substring search over every cell name of the source, on a
//! worker. It keeps the first [`MATCH_LIMIT`] matches by name (a bounded heap, never every
//! match) and counts the rest.
//!
//! **Placement search**: every placement of a target cell under the top, by the engine's
//! [`PlacementSearch`], which says how it is bounded. The window charges a page to the queries
//! share while it runs (a [`Reservation`](crate::scheduler::Reservation) of the memory and the
//! biggest block), so the tile queries' pool is smaller by that much.
//!
//! **The panel** ([`SearchPanel`]) runs both on workers. A search belongs to one source, and a
//! placement search to one source and top: a new one drops what was under way (its worker is
//! cancelled and its answer never read) and what was found. The placement search is disabled in
//! a preview, which has no stored child counts or instance blocks.
use std::cmp::Ordering;
use std::collections::BinaryHeap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering as AtomicOrdering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, TryRecvError, channel};
use std::time::{Duration, Instant};

use eframe::egui;
use rectilis_index::model::{CancelFlag, CellId};
use rectilis_index::placements::{
    FindEnd, FindError, FindLimits, FindPage, Placed, PlacementSearch,
};

use crate::budget::ViewerBudget;
use crate::scheduler::Reserver;
use crate::source::DataSource;
use crate::ui::cells::CellAction;
use crate::ui::status::grouped;

/// The most matches of a cell search kept and listed: the first by name.
pub const MATCH_LIMIT: usize = 1_000;

/// Names between looks at the cancel flag.
const CANCEL_EVERY: u64 = 4_096;

/// How often the panel asks for a frame while a search is under way.
const SEARCH_POLL: Duration = Duration::from_millis(50);

/// The height of the lists of matches and of placements, in points.
const LIST_HEIGHT: f32 = 160.0;

// ---------------------------------------------------------------------------------------
// Cell search.
// ---------------------------------------------------------------------------------------

/// A cell whose name matched.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NameMatch {
    /// The cell that matched.
    pub cell: CellId,
    /// Its name.
    pub name: String,
}

/// What a cell search found: the first matches by name (at most the limit it was given) and how
/// many matched in all.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NameMatches {
    /// The first matches, at most as many as the search was allowed.
    pub matches: Vec<NameMatch>,
    /// How many matched in all.
    pub total: u64,
}

/// A heap entry ordered by name, then cell, so that the last kept is on top.
#[derive(PartialEq, Eq)]
struct Kept(String, u32);

impl Ord for Kept {
    fn cmp(&self, other: &Kept) -> Ordering {
        self.0.cmp(&other.0).then(self.1.cmp(&other.1))
    }
}

impl PartialOrd for Kept {
    fn partial_cmp(&self, other: &Kept) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// Whether `name` holds `needle` (already lower case), ignoring case. ASCII names, the usual
/// case, are compared in place; others are folded first.
fn holds(name: &str, needle: &str) -> bool {
    if name.is_ascii() && needle.is_ascii() {
        let (h, n) = (name.as_bytes(), needle.as_bytes());
        n.is_empty() || h.windows(n.len()).any(|w| w.eq_ignore_ascii_case(n))
    } else {
        name.to_lowercase().contains(needle)
    }
}

/// The cells of `src` whose name holds `needle` (trimmed), ignoring case: the first `limit` by
/// name, and the count of all. `None` when `cancel` ended it. An empty needle matches nothing.
pub fn search_names(
    src: &DataSource,
    needle: &str,
    limit: usize,
    cancel: &CancelFlag,
) -> Option<NameMatches> {
    let needle = needle.trim().to_lowercase();
    let mut total = 0u64;
    if needle.is_empty() {
        return Some(NameMatches::default());
    }
    let mut heap: BinaryHeap<Kept> = BinaryHeap::new();
    let mut take = |name: &str, id: u32| {
        if !holds(name, &needle) {
            return;
        }
        total += 1;
        if heap.len() < limit {
            heap.push(Kept(name.to_string(), id));
        } else if heap
            .peek()
            .is_some_and(|last| (name, id) < (last.0.as_str(), last.1))
        {
            heap.pop();
            heap.push(Kept(name.to_string(), id));
        }
    };
    let count = u32::try_from(src.cell_count()).unwrap_or(u32::MAX);
    for id in 0..count {
        if u64::from(id).is_multiple_of(CANCEL_EVERY) && cancel.is_cancelled() {
            return None;
        }
        match src {
            DataSource::Indexed { index, .. } => {
                if let Ok(c) = index.cell(CellId(id)) {
                    take(c.name, id);
                }
            }
            DataSource::Preview { snapshot, .. } => {
                if let Some(c) = snapshot.cell(CellId(id)) {
                    take(&c.name, id);
                }
            }
        }
    }
    let matches = heap
        .into_sorted_vec()
        .into_iter()
        .map(|Kept(name, id)| NameMatch {
            cell: CellId(id),
            name,
        })
        .collect();
    Some(NameMatches { matches, total })
}

/// What the window gives a placement search: a 16th of the queries share for what it holds
/// (8 MiB at the 1 GiB minimum, room for about 50,000 stack entries), and the file's biggest
/// instance block to decode one at a time. The window reserves both from the queries share while
/// a page runs (see [`SearchPanel::set_reserver`]).
pub fn find_limits(budget: &ViewerBudget) -> FindLimits {
    FindLimits::new(budget.queries / 16)
}

// ---------------------------------------------------------------------------------------
// Workers.
// ---------------------------------------------------------------------------------------

/// A search on a thread of its own. Dropping it cancels it; its answer is then never read.
struct Job<T> {
    cancel: CancelFlag,
    rx: Receiver<T>,
}

impl<T: Send + 'static> Job<T> {
    fn start(
        name: &str,
        work: impl FnOnce(&CancelFlag) -> T + Send + 'static,
    ) -> Result<Job<T>, String> {
        let cancel = CancelFlag::new();
        let (tx, rx) = channel();
        let flag = cancel.clone();
        std::thread::Builder::new()
            .name(name.to_string())
            .spawn(move || {
                // Whatever the work holds of the source is let go of before the answer is sent.
                let answer = work(&flag);
                let _ = tx.send(answer);
            })
            .map_err(|e| format!("cannot start the search: {e}"))?;
        Ok(Job { cancel, rx })
    }
}

impl<T> Job<T> {
    /// The answer if there is one: `Some(None)` when the thread ended without one.
    fn take(&self) -> Option<Option<T>> {
        match self.rx.try_recv() {
            Ok(a) => Some(Some(a)),
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => Some(None),
        }
    }

    /// Cancels and waits up to `limit` for the thread to end; whether it did.
    fn stop(self, limit: Duration) -> bool {
        self.cancel.cancel();
        !matches!(self.rx.recv_timeout(limit), Err(RecvTimeoutError::Timeout))
    }
}

impl<T> Drop for Job<T> {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

/// Waits while `delay` (milliseconds, read again as it goes) has not passed since `from`, unless
/// cancelled: the tests' way to hold a search up.
fn hold(delay: &AtomicU64, from: Instant, cancel: &CancelFlag) {
    loop {
        let ms = delay.load(AtomicOrdering::Acquire);
        if cancel.is_cancelled() || from.elapsed() >= Duration::from_millis(ms) {
            return;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// What makes the answers of two sources the same: an index source is its own (each is another
/// document or a reload), a preview's answers hold while its skeleton has the same cells.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SourceKey {
    Index { generation: u64 },
    Preview { skeleton: usize, cells: usize },
}

fn key_of(src: &DataSource) -> SourceKey {
    match src {
        DataSource::Indexed { generation, .. } => SourceKey::Index {
            generation: *generation,
        },
        DataSource::Preview { skeleton, .. } => SourceKey::Preview {
            skeleton: Arc::as_ptr(skeleton) as usize,
            cells: src.cell_count(),
        },
    }
}

type NameAnswer = (u64, Option<NameMatches>);
type FindAnswer = Result<(PlacementSearch, FindPage), FindError>;

// ---------------------------------------------------------------------------------------
// The panel.
// ---------------------------------------------------------------------------------------

/// The search part of the cells panel: the cell search and the placement search of one source.
pub struct SearchPanel {
    limits: FindLimits,
    delay: Arc<AtomicU64>,
    reserver: Option<Reserver>,
    source: Option<DataSource>,
    key: Option<SourceKey>,
    top: Option<CellId>,
    /// The text in the field.
    field: String,
    /// What the matches, or the search under way, are for.
    needle: String,
    names: Option<Job<NameAnswer>>,
    matches: Option<NameMatches>,
    matches_generation: Option<u64>,
    error: Option<String>,
    /// The placement search: of which cell, under which source and top.
    target: Option<(CellId, String)>,
    find_key: Option<(u64, CellId)>,
    find: Option<Job<FindAnswer>>,
    state: Option<PlacementSearch>,
    placements: Vec<Placed>,
    end: Option<FindEnd>,
    visited: u64,
    outside: u64,
    find_error: Option<String>,
    selected: Option<usize>,
}

impl SearchPanel {
    /// A panel with nothing searched, held to what the budget allows.
    pub fn new(budget: &ViewerBudget) -> SearchPanel {
        SearchPanel {
            limits: find_limits(budget),
            delay: Arc::new(AtomicU64::new(0)),
            reserver: None,
            source: None,
            key: None,
            top: None,
            field: String::new(),
            needle: String::new(),
            names: None,
            matches: None,
            matches_generation: None,
            error: None,
            target: None,
            find_key: None,
            find: None,
            state: None,
            placements: Vec::new(),
            end: None,
            visited: 0,
            outside: 0,
            find_error: None,
            selected: None,
        }
    }

    /// The source in use is now `src`, drawn from `top`. Matches of another source are dropped
    /// (and the search run again for this one); placements of another source or top are dropped.
    pub fn set_source(&mut self, src: &DataSource, top: Option<CellId>) {
        let key = key_of(src);
        self.source = Some(src.clone());
        self.top = top;
        if self.key != Some(key) {
            self.key = Some(key);
            self.restart_names();
        } else if self.matches.is_some() {
            // The same cells: the answer holds for this source too.
            self.matches_generation = Some(src.generation());
        }
        let find_key = top
            .filter(|_| src.is_indexed())
            .map(|t| (src.generation(), t));
        if self.find_key != find_key {
            self.find_key = find_key;
            self.clear_find();
        }
    }

    /// Searches for `needle`, dropping the search under way.
    pub fn search(&mut self, needle: &str) {
        self.field = needle.to_string();
        self.restart_names();
    }

    fn restart_names(&mut self) {
        self.names = None;
        self.matches = None;
        self.matches_generation = None;
        self.error = None;
        self.needle = self.field.trim().to_string();
        let Some(src) = self.source.clone() else {
            return;
        };
        if self.needle.is_empty() {
            return;
        }
        let needle = self.needle.clone();
        let delay = self.delay.clone();
        let started = Instant::now();
        match Job::start("rectilis-cell-search", move |cancel| {
            hold(&delay, started, cancel);
            let found = search_names(&src, &needle, MATCH_LIMIT, cancel);
            let generation = src.generation();
            drop(src);
            (generation, found)
        }) {
            Ok(job) => self.names = Some(job),
            Err(e) => self.error = Some(e),
        }
    }

    fn clear_find(&mut self) {
        self.find = None;
        self.state = None;
        self.target = None;
        self.placements.clear();
        self.end = None;
        self.visited = 0;
        self.outside = 0;
        self.find_error = None;
        self.selected = None;
    }

    /// Makes the cell search and each placement page wait this long before they start,
    /// cancellably; it can be shortened
    /// while a search waits.
    #[doc(hidden)]
    pub fn set_delay(&mut self, delay: Duration) {
        let ms = u64::try_from(delay.as_millis()).unwrap_or(u64::MAX);
        self.delay.store(ms, AtomicOrdering::Release);
    }

    /// Charges each placement page to the queries share through `reserver` (the tile
    /// scheduler's): its [`FindLimits::memory`] and the file's biggest instance block are
    /// reserved while the page's worker runs.
    pub fn set_reserver(&mut self, reserver: Reserver) {
        self.reserver = Some(reserver);
    }

    /// The limits of the placement searches started from now on.
    pub fn set_limits(&mut self, limits: FindLimits) {
        self.limits = limits;
    }

    /// What a search started here would be held to.
    pub fn limits(&self) -> FindLimits {
        self.limits
    }

    /// The text searched for.
    pub fn needle(&self) -> &str {
        &self.needle
    }

    /// Whether a cell search is under way.
    pub fn searching(&self) -> bool {
        self.names.is_some()
    }

    /// The matches of the last search, once it has ended.
    pub fn matches(&self) -> Option<&NameMatches> {
        self.matches.as_ref()
    }

    /// The generation of the source the matches hold for.
    pub fn matches_generation(&self) -> Option<u64> {
        self.matches_generation
    }

    /// Whether placements can be searched for: only in an index.
    pub fn find_allowed(&self) -> bool {
        self.source.as_ref().is_some_and(DataSource::is_indexed) && self.top.is_some()
    }

    /// Whether a placement search is under way.
    pub fn finding(&self) -> bool {
        self.find.is_some()
    }

    /// The cell whose placements are being found or were found last.
    pub fn target(&self) -> Option<CellId> {
        self.target.as_ref().map(|(id, _)| *id)
    }

    /// The placements found so far, of every page.
    pub fn placements(&self) -> &[Placed] {
        &self.placements
    }

    /// The placement last shown, if any.
    pub fn selected(&self) -> Option<usize> {
        self.selected
    }

    /// Whether "More" can go on: a page ended full and nothing is under way.
    pub fn can_find_more(&self) -> bool {
        self.find.is_none() && self.state.is_some() && self.end == Some(FindEnd::Page)
    }

    /// Starts a placement search for `target` under the top, dropping the one under way.
    pub fn find(&mut self, target: CellId) {
        self.clear_find();
        if !self.find_allowed() {
            return;
        }
        let name = self
            .source
            .as_ref()
            .and_then(|s| s.cell_name(target))
            .unwrap_or_else(|| format!("cell {}", target.0));
        self.target = Some((target, name));
        self.run_find(None);
    }

    /// The next page of the placement search.
    pub fn more(&mut self) {
        if self.can_find_more() {
            let state = self.state.take();
            self.run_find(state);
        }
    }

    fn run_find(&mut self, state: Option<PlacementSearch>) {
        let (Some(DataSource::Indexed { index, .. }), Some(top), Some((target, _))) =
            (self.source.as_ref(), self.top, self.target.as_ref())
        else {
            return;
        };
        let (index, target, limits) = (index.clone(), *target, self.limits);
        // The page's memory and its one block at a time are charged to the queries share for as
        // long as the worker runs: the reservation goes with it and is let go of when it ends.
        let held = self
            .reserver
            .as_ref()
            .map(|r| r.reserve(limits.memory.saturating_add(limits.decode_in(&index))));
        let delay = self.delay.clone();
        let started = Instant::now();
        match Job::start("rectilis-placement-search", move |cancel| {
            hold(&delay, started, cancel);
            let answer = (|| {
                let mut search = match state {
                    Some(s) => s,
                    None => PlacementSearch::new(&index, top, target, limits, cancel)?,
                };
                let page = search.next_page(&index, cancel)?;
                Ok((search, page))
            })();
            drop(index);
            drop(held);
            answer
        }) {
            Ok(job) => self.find = Some(job),
            Err(e) => self.find_error = Some(e),
        }
    }

    /// Takes what the workers have found. Returns whether something is still under way.
    pub fn poll(&mut self) -> bool {
        if let Some(job) = &self.names
            && let Some(answer) = job.take()
        {
            self.names = None;
            match answer {
                Some((generation, Some(found))) => {
                    self.matches = Some(found);
                    self.matches_generation = Some(generation);
                }
                Some((_, None)) => {}
                None => self.error = Some("the search stopped".to_string()),
            }
        }
        if let Some(job) = &self.find
            && let Some(answer) = job.take()
        {
            self.find = None;
            match answer {
                Some(Ok((state, page))) => {
                    self.visited = state.instances();
                    self.outside = state.outside();
                    self.placements.extend(page.found);
                    self.end = Some(page.end);
                    self.state = (page.end != FindEnd::Cancelled).then_some(state);
                }
                Some(Err(e)) => self.find_error = Some(e.to_string()),
                None => self.find_error = Some("the placement search stopped".to_string()),
            }
        }
        self.names.is_some() || self.find.is_some()
    }

    /// Stops both searches and waits up to `limit` for their threads to let go of the source (a
    /// reload must, before a new index is renamed over the old file on Windows). Everything found
    /// is forgotten. Returns whether no thread of the panel still holds the source.
    pub fn release(&mut self, limit: Duration) -> bool {
        self.source = None;
        self.key = None;
        self.find_key = None;
        self.matches = None;
        self.matches_generation = None;
        let names = self.names.take();
        let find = self.find.take();
        self.clear_find();
        // Both are told first, then waited for within the one limit.
        for flag in names
            .iter()
            .map(|j| &j.cancel)
            .chain(find.iter().map(|j| &j.cancel))
        {
            flag.cancel();
        }
        let deadline = Instant::now() + limit;
        let left = || deadline.saturating_duration_since(Instant::now());
        let mut gone = true;
        if let Some(job) = names {
            gone &= job.stop(left());
        }
        if let Some(job) = find {
            gone &= job.stop(left());
        }
        gone
    }

    /// The placement `i` of those found.
    pub fn placement(&self, i: usize) -> Option<Placed> {
        self.placements.get(i).copied()
    }

    /// Marks placement `i` as the one shown.
    pub fn select(&mut self, i: usize) {
        if i < self.placements.len() {
            self.selected = Some(i);
        }
    }

    /// What the cell search says about itself.
    pub fn search_text(&self) -> String {
        if let Some(e) = &self.error {
            return e.clone();
        }
        if self.names.is_some() {
            return "Searching…".to_string();
        }
        match &self.matches {
            None => "Type part of a cell name; case is ignored".to_string(),
            Some(m) if m.total == 0 => "No cell name holds it".to_string(),
            Some(m) if m.total as usize > m.matches.len() => format!(
                "{} cells match; the first {} by name are listed",
                grouped(m.total),
                grouped(m.matches.len() as u64)
            ),
            Some(m) if m.total == 1 => "1 cell matches".to_string(),
            Some(m) => format!("{} cells match", grouped(m.total)),
        }
    }

    /// What the placement search says about itself.
    pub fn find_text(&self) -> String {
        let limit = grouped(self.limits.instances);
        if !self.find_allowed() {
            return "Placements can be searched once the index is built".to_string();
        }
        if let Some(e) = &self.find_error {
            return e.clone();
        }
        let Some((_, name)) = &self.target else {
            return format!(
                "Find placements of a cell from its search result (the search stops after \
                 {limit} instances visited)"
            );
        };
        let n = grouped(self.placements.len() as u64);
        let visited = grouped(self.visited);
        let outside = if self.outside > 0 {
            format!("; {} outside the coordinate range", grouped(self.outside))
        } else {
            String::new()
        };
        if self.find.is_some() {
            return format!("Finding placements of {name}… ({n} so far)");
        }
        match self.end {
            Some(FindEnd::Page) => format!(
                "{n} placements of {name} so far, {visited} instances visited{outside}; More \
                 finds the next {}",
                self.limits.page
            ),
            Some(FindEnd::Done) => {
                format!("{n} placements of {name}, {visited} instances visited{outside}")
            }
            Some(FindEnd::InstanceLimit) => format!(
                "{n} placements of {name}; stopped after {limit} instances visited, the \
                 limit{outside}"
            ),
            Some(FindEnd::Cancelled) | None => format!("Finding placements of {name}…"),
        }
    }

    /// Lays the search out in `ui`; what the user asked of the window comes back.
    pub fn show(&mut self, ui: &mut egui::Ui) -> Vec<CellAction> {
        if self.poll() {
            ui.ctx().request_repaint_after(SEARCH_POLL);
        }
        let mut actions = Vec::new();
        ui.horizontal(|ui| {
            let label = ui.label("Find cell");
            let field = ui
                .add(egui::TextEdit::singleline(&mut self.field).desired_width(f32::INFINITY))
                .labelled_by(label.id);
            if field.changed() {
                self.restart_names();
            }
        });
        ui.weak(self.search_text());
        let mut find = None;
        if let Some(m) = &self.matches
            && !m.matches.is_empty()
        {
            let allowed = self.find_allowed();
            let height = ui.spacing().interact_size.y;
            egui::ScrollArea::vertical()
                .id_salt("cell-matches")
                .max_height(LIST_HEIGHT)
                .auto_shrink([false, true])
                .show_rows(ui, height, m.matches.len(), |ui, range| {
                    for hit in &m.matches[range] {
                        ui.horizontal(|ui| {
                            let top = ui
                                .small_button("Top")
                                .accessible_name(format!("Show {} as top", hit.name));
                            if top.clicked() {
                                actions.push(CellAction::ShowAsTop(hit.cell));
                            }
                            let button = ui
                                .add_enabled(allowed, egui::Button::new("Find").small())
                                .accessible_name(format!("Find placements of {}", hit.name))
                                .on_disabled_hover_text(
                                    "Placements can be searched once the index is built",
                                );
                            if button.clicked() {
                                find = Some(hit.cell);
                            }
                            ui.label(hit.name.as_str());
                        });
                    }
                });
        }
        if let Some(cell) = find {
            self.find(cell);
        }
        ui.separator();
        ui.horizontal(|ui| {
            ui.strong("Placements");
            if ui
                .add_enabled(self.can_find_more(), egui::Button::new("More").small())
                .clicked()
            {
                self.more();
            }
        });
        ui.weak(self.find_text());
        if !self.placements.is_empty() {
            let height = ui.spacing().interact_size.y;
            let mut picked = None;
            egui::ScrollArea::vertical()
                .id_salt("placements")
                .max_height(LIST_HEIGHT)
                .auto_shrink([false, true])
                .show_rows(ui, height, self.placements.len(), |ui, range| {
                    for i in range {
                        let p = self.placements[i];
                        ui.horizontal(|ui| {
                            let chosen = self.selected == Some(i);
                            let label = format!("Placement {}", i + 1);
                            if ui.selectable_label(chosen, label).clicked() {
                                picked = Some(i);
                            }
                            ui.weak(placement_text(&p));
                        });
                    }
                });
            if let Some(i) = picked {
                self.selected = Some(i);
                if let Some(b) = self.placements[i].bbox {
                    actions.push(CellAction::FitPlacement(b));
                }
            }
        }
        actions
    }
}

/// Where a placement is: its box, or its origin when it has no box.
fn placement_text(p: &Placed) -> String {
    match p.bbox {
        Some(b) => format!("({}, {}) to ({}, {})", b.min.x, b.min.y, b.max.x, b.max.y),
        None => format!("at ({}, {}), no box", p.transform.dx, p.transform.dy),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_compared_ignoring_case() {
        assert!(holds("MuxCell_000100", "mux"));
        assert!(holds("ÄBC", "äb"));
        assert!(!holds("Block", "mux"));
    }
}
