// SPDX-License-Identifier: MIT OR Apache-2.0
//! Selecting and inspecting: a click on the canvas picks what is under the pointer.
//!
//! The [`Inspector`] runs [`Index::pick`](rectilis_index::Index::pick) for the view's top, depth
//! and shown layers, within [`PICK_PX`] pixels of the pointer, on a thread of its own with the
//! tile queries' options and shared cache, charged to the queries share while it runs. A new
//! click cancels the pick before it. The answer is a [`Selection`]: every hit under the pointer,
//! nearest first, with the first chosen. The window outlines the chosen hit and the placements
//! the placement search finds of its cell, and the inspect panel ([`show`]) says what it is.
//! A preview has no stored instances to pick through, so a click there says the index is still
//! being built.
use std::sync::Arc;
use std::sync::mpsc::{Receiver, RecvTimeoutError, TryRecvError, channel};
use std::thread;
use std::time::Duration;

use eframe::egui;
use rectilis_geom::{Point, Rect};
use rectilis_index::QuerySizing;
use rectilis_index::model::{CancelFlag, CellId};
use rectilis_index::pick::{Pick, PickHit, Picked, RepCopy, Target};
use rectilis_index::query::{HiddenCells, QueryContext};
use rectilis_index::units;

use crate::scheduler::Reserver;
use crate::source::DataSource;
use crate::ui::status::grouped;

/// How far from the pointer a click picks, in pixels.
pub const PICK_PX: f64 = 3.0;

/// What a click picked.
#[derive(Clone, Debug, PartialEq)]
pub struct Selection {
    /// The cell the pick started from.
    pub top: CellId,
    /// Where the click was, in database units.
    pub at: Point,
    /// What was under it.
    pub picked: Picked,
    /// Which of the hits is chosen.
    pub chosen: usize,
}

impl Selection {
    /// The hit chosen.
    pub fn hit(&self) -> &PickHit {
        &self.picked.hits[self.chosen]
    }

    /// The cell that holds the chosen hit, or the cell it places.
    pub fn cell(&self) -> CellId {
        self.hit().cell(self.top)
    }
}

struct Running {
    cancel: CancelFlag,
    answer: Receiver<Result<Picked, String>>,
    top: CellId,
    at: Point,
}

/// Picks on a thread, the newest click only, and keeps what the last one found.
#[derive(Default)]
pub struct Inspector {
    running: Option<Running>,
    selection: Option<Selection>,
    notice: Option<String>,
}

impl Inspector {
    /// Picks `pick` on `source` with `sizing`'s options, charged to `reserver` while it runs,
    /// leaving out the `hidden` cells as the view does. Drops what was selected and cancels the
    /// pick under way. Never waits.
    pub fn pick(
        &mut self,
        pick: Pick,
        source: &DataSource,
        sizing: &QuerySizing,
        reserver: Option<Reserver>,
        hidden: Option<Arc<HiddenCells>>,
    ) {
        self.clear();
        let DataSource::Indexed { index, cache, .. } = source else {
            self.notice =
                Some("Nothing can be picked until the index is built; it is on its way.".into());
            return;
        };
        let (index, cache) = (index.clone(), cache.clone());
        let (opts, bytes) = (sizing.options, sizing.per_query_bytes);
        let cancel = CancelFlag::new();
        let (tx, answer) = channel();
        self.running = Some(Running {
            cancel: cancel.clone(),
            answer,
            top: pick.top,
            at: pick.at,
        });
        let spawned = thread::Builder::new()
            .name("rectilis-pick".to_string())
            .spawn(move || {
                let held = reserver.map(|r| r.reserve(bytes));
                let ctx = QueryContext {
                    cache: Some(&cache),
                    cancel: Some(&cancel),
                    hidden: hidden.as_deref(),
                    context: None,
                };
                let result = index.pick(&pick, &opts, ctx).map_err(|e| e.to_string());
                drop((index, held));
                let _ = tx.send(result);
            });
        if let Err(e) = spawned {
            self.running = None;
            self.notice = Some(format!("cannot pick: {e}"));
        }
    }

    /// Takes the answer of the pick under way, once it has come. Whether a new selection came.
    pub fn poll(&mut self) -> bool {
        let Some(r) = &self.running else { return false };
        let answer = match r.answer.try_recv() {
            Ok(answer) => answer,
            Err(TryRecvError::Empty) => return false,
            Err(TryRecvError::Disconnected) => Err("the pick ended without an answer".into()),
        };
        let Some(r) = self.running.take() else {
            return false;
        };
        match answer {
            Ok(picked) if picked.cancelled => {}
            Ok(picked) if picked.hits.is_empty() => {}
            Ok(picked) => {
                self.selection = Some(Selection {
                    top: r.top,
                    at: r.at,
                    picked,
                    chosen: 0,
                });
                return true;
            }
            Err(e) => self.notice = Some(format!("cannot pick: {e}")),
        }
        false
    }

    /// Whether a pick is under way.
    pub fn picking(&self) -> bool {
        self.running.is_some()
    }

    /// What is selected.
    pub fn selection(&self) -> Option<&Selection> {
        self.selection.as_ref()
    }

    /// Why the last click selected nothing it could have, if it did not.
    pub fn notice(&self) -> Option<&str> {
        self.notice.as_deref()
    }

    /// Chooses hit `i` of the selection.
    pub fn choose(&mut self, i: usize) {
        if let Some(s) = self.selection.as_mut()
            && i < s.picked.hits.len()
        {
            s.chosen = i;
        }
    }

    /// Drops the selection and cancels the pick under way. Never waits.
    pub fn clear(&mut self) {
        if let Some(r) = self.running.take() {
            r.cancel.cancel();
        }
        self.selection = None;
        self.notice = None;
    }

    /// Drops everything and waits up to `limit` for a pick under way to let go of its source.
    /// Whether it did.
    pub fn release(&mut self, limit: Duration) -> bool {
        self.selection = None;
        self.notice = None;
        let Some(r) = self.running.take() else {
            return true;
        };
        r.cancel.cancel();
        !matches!(r.answer.recv_timeout(limit), Err(RecvTimeoutError::Timeout))
    }
}

pub(crate) fn box_text(b: &Rect, metres_per_dbu: f64) -> String {
    let um = |v: u64| units::um(v as f64, metres_per_dbu);
    format!(
        "({}, {}) to ({}, {}), {:.3} × {:.3} µm",
        b.min.x,
        b.min.y,
        b.max.x,
        b.max.y,
        um(b.width()),
        um(b.height())
    )
}

/// The rows the inspect panel shows for the chosen hit: what, then the words for it.
pub fn rows(sel: &Selection, src: &DataSource) -> Vec<(&'static str, String)> {
    let hit = sel.hit();
    let m = src.meters_per_dbu();
    let name = |id: CellId| {
        src.cell_name(id)
            .unwrap_or_else(|| format!("cell {}", id.0))
    };
    let mut out = Vec::new();
    match &hit.target {
        Target::Shape { key, polygon } => {
            let layer = match src.layer_name(*key, false) {
                Some(n) => format!("{}/{} {n}", key.layer, key.datatype),
                None => format!("{}/{}", key.layer, key.datatype),
            };
            out.push(("Layer", layer));
            out.push(("Shape", format!("{} vertices", polygon.points.len())));
        }
        Target::Placement => out.push(("Placement", "a copy of the cell, as its box".into())),
    }
    out.push(("Cell", name(sel.cell())));
    let mut path = vec![name(sel.top)];
    for step in &hit.path {
        let t = &step.transform;
        let copy = match step.copy {
            RepCopy::Single => String::new(),
            RepCopy::Grid { col, row } => format!(" [{col}, {row}]"),
            RepCopy::Listed(o) => format!(" [at {}, {}]", o.x, o.y),
        };
        let turn = if t.rotation_deg == 0.0 {
            String::new()
        } else {
            format!(" R{}", t.rotation_deg)
        };
        let mirror = if t.mirror_x { " M" } else { "" };
        let mag = if t.magnification == 1.0 {
            String::new()
        } else {
            format!(" ×{}", t.magnification)
        };
        path.push(format!(
            "{}{copy} at ({}, {}){turn}{mirror}{mag}",
            name(step.cell),
            t.dx,
            t.dy
        ));
    }
    out.push(("Path", path.join(" › ")));
    out.push(("Box", box_text(&hit.bbox, m)));
    out.push((
        "Area",
        format!(
            "{} dbu², {}",
            grouped(hit.area() as u64),
            units::um2_text(hit.area(), m)
        ),
    ));
    out.push((
        "Properties",
        "not kept by the index, so not shown".to_string(),
    ));
    out
}

/// What the inspect panel asked for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InspectAction {
    /// Choose hit `i` of the selection.
    Choose(usize),
    /// Drop the selection.
    Clear,
}

/// The inspect panel, while something is selected or a click could not be answered.
pub fn show(
    ctx: &egui::Context,
    inspector: &Inspector,
    src: Option<&DataSource>,
) -> Option<InspectAction> {
    let sel = inspector.selection();
    let notice = inspector.notice();
    if sel.is_none() && notice.is_none() {
        return None;
    }
    let mut open = true;
    let mut action = None;
    // Long cell paths wrap and a long list of hits scrolls, so the panel never takes more than
    // part of the window from the layout.
    let screen = ctx.content_rect();
    let width = (screen.width() * 0.45).min(480.0);
    let room = (screen.height() - 120.0).max(80.0);
    egui::Window::new("Inspect")
        .open(&mut open)
        .resizable(false)
        .collapsible(false)
        .max_width(width)
        .pivot(egui::Align2::RIGHT_TOP)
        .default_pos(screen.right_top() + egui::vec2(-8.0, 48.0))
        .show(ctx, |ui| {
            egui::ScrollArea::vertical()
                .max_height(room)
                .show(ui, |ui| {
                    if let Some(n) = notice {
                        ui.label(n);
                    }
                    let (Some(sel), Some(src)) = (sel, src) else {
                        return;
                    };
                    egui::Grid::new("inspect rows")
                        .num_columns(2)
                        .show(ui, |ui| {
                            for (what, text) in rows(sel, src) {
                                ui.strong(what);
                                ui.add(egui::Label::new(text).wrap());
                                ui.end_row();
                            }
                        });
                    let hits = &sel.picked.hits;
                    if hits.len() > 1 || sel.picked.truncated {
                        ui.separator();
                        let more = if sel.picked.truncated { " or more" } else { "" };
                        ui.weak(format!("{}{more} under the pointer", hits.len()));
                        for (i, h) in hits.iter().enumerate().take(12) {
                            let what = match &h.target {
                                Target::Shape { key, .. } => {
                                    format!("{}/{}", key.layer, key.datatype)
                                }
                                Target::Placement => "placement".to_string(),
                            };
                            let cell = src.cell_name(h.cell(sel.top)).unwrap_or_default();
                            if ui
                                .selectable_label(i == sel.chosen, format!("{what} in {cell}"))
                                .clicked()
                            {
                                action = Some(InspectAction::Choose(i));
                            }
                        }
                    }
                });
        });
    if !open {
        action = Some(InspectAction::Clear);
    }
    action
}
