// SPDX-License-Identifier: MIT OR Apache-2.0
//! Go to: the status bar's field, which takes a place as `rectilis view --at` does
//! ([`rectilis_index::locate`]): a point, a box, a cell's name or a text label.
//!
//! A point or a box is answered at once, in a preview too. A name is answered on a thread of its
//! own by [`locate`], with the tile queries' options and shared cache, charged to the queries
//! share while it runs, and a new go-to cancels the one before it. One place is gone to straight
//! away; several are listed under the field, a click on one going there; none says so. The window
//! frames a place with [`Found::window`], as the command line does.
use std::sync::Arc;
use std::sync::mpsc::{Receiver, RecvTimeoutError, TryRecvError, channel};
use std::thread;
use std::time::Duration;

use eframe::egui;
use rectilis_geom::Rect;
use rectilis_index::QuerySizing;
use rectilis_index::locate::{Found, LocateLimits, Located, MATCH_LIMIT, Target, locate};
use rectilis_index::model::{CancelFlag, CellId};
use rectilis_index::placements::FindLimits;
use rectilis_index::query::{HiddenCells, QueryContext};

use crate::scheduler::Reserver;
use crate::source::DataSource;

/// The height of the list of places, in points.
const LIST_HEIGHT: f32 = 120.0;

/// What the field asks the window to do.
#[derive(Clone, Debug, PartialEq)]
pub enum GoToAction {
    /// Go to what is typed.
    Go(String),
    /// Go to place `i` of those listed.
    Choose(usize),
}

struct Running {
    cancel: CancelFlag,
    answer: Receiver<Result<Located, String>>,
    typed: String,
}

/// The field, the go-to under way and the places of the last one.
#[derive(Default)]
pub struct GoTo {
    /// The text in the field.
    pub field: String,
    /// The field takes the keyboard next frame.
    pub focus: bool,
    running: Option<Running>,
    /// The places of the last go-to that named several, and what was typed.
    listed: Option<(String, Located)>,
    notice: Option<String>,
    /// The place last gone to, outlined until the next go-to.
    gone: Option<Rect>,
}

impl GoTo {
    /// Goes to `typed` on `source` under `top`: `Some` with the place when it is a point or a
    /// box, `None` when a name is to be looked for (the answer comes to [`poll`](Self::poll)) or
    /// cannot be. A name is looked for with the `hidden` cells left out, as the view leaves them
    /// out. Cancels the go-to under way and drops the list. Never waits.
    #[allow(clippy::too_many_arguments)]
    pub fn start(
        &mut self,
        typed: &str,
        source: &DataSource,
        top: CellId,
        sizing: &QuerySizing,
        find: FindLimits,
        reserver: Option<Reserver>,
        hidden: Option<Arc<HiddenCells>>,
    ) -> Option<Found> {
        self.clear();
        self.field = typed.to_string();
        let target = Target::parse(typed);
        match target.place(source.meters_per_dbu()) {
            Ok(Some(place)) => return Some(place),
            Ok(None) => {}
            Err(e) => {
                self.notice = Some(e.to_string());
                return None;
            }
        }
        if matches!(&target, Target::Name(n) if n.is_empty()) {
            return None;
        }
        self.look_for(
            target,
            typed.trim(),
            source,
            top,
            sizing,
            find,
            reserver,
            hidden,
        );
        None
    }

    /// Looks for `target` on `source` under `top` on a thread of its own, as a name typed is
    /// looked for: its answer comes to [`poll`](Self::poll), or whole to
    /// [`poll_answer`](Self::poll_answer). `typed` is what a notice calls it; the `hidden` cells
    /// are left out. Cancels the look under way. Never waits.
    #[allow(clippy::too_many_arguments)]
    pub fn look_for(
        &mut self,
        target: Target,
        typed: &str,
        source: &DataSource,
        top: CellId,
        sizing: &QuerySizing,
        find: FindLimits,
        reserver: Option<Reserver>,
        hidden: Option<Arc<HiddenCells>>,
    ) {
        if let Some(r) = self.running.take() {
            r.cancel.cancel();
        }
        let DataSource::Indexed { index, cache, .. } = source else {
            self.notice = Some(
                "A cell or a label can be gone to once the index is built; it is on its way."
                    .into(),
            );
            return;
        };
        let (index, cache) = (index.clone(), cache.clone());
        let (opts, bytes) = (sizing.options, sizing.per_query_bytes);
        let limits = LocateLimits {
            matches: MATCH_LIMIT,
            find,
        };
        let held = bytes
            .saturating_add(find.memory)
            .saturating_add(find.decode_in(&index));
        let cancel = CancelFlag::new();
        let (tx, answer) = channel();
        self.running = Some(Running {
            cancel: cancel.clone(),
            answer,
            typed: typed.to_string(),
        });
        let spawned = thread::Builder::new()
            .name("rectilis-go-to".to_string())
            .spawn(move || {
                let reserved = reserver.map(|r| r.reserve(held));
                let ctx = QueryContext {
                    cache: Some(&cache),
                    cancel: Some(&cancel),
                    hidden: hidden.as_deref(),
                    context: None,
                };
                let result =
                    locate(&index, top, &target, &limits, &opts, ctx).map_err(|e| e.to_string());
                drop((index, reserved));
                let _ = tx.send(result);
            });
        if let Err(e) = spawned {
            self.running = None;
            self.notice = Some(format!("cannot go to it: {e}"));
        }
    }

    /// Takes the answer of the look under way as it came, once it has: every place found, or why
    /// none could be looked for. Lists nothing and says nothing.
    pub fn poll_answer(&mut self) -> Option<Result<Located, String>> {
        let r = self.running.as_ref()?;
        let answer = match r.answer.try_recv() {
            Ok(answer) => answer,
            Err(TryRecvError::Empty) => return None,
            Err(TryRecvError::Disconnected) => Err("the go-to ended without an answer".into()),
        };
        self.running = None;
        Some(answer)
    }

    /// Takes the answer of the go-to under way, once it has come: the place to go to when it
    /// named one. Several are listed, none is a notice.
    pub fn poll(&mut self) -> Option<Found> {
        let typed = self.running.as_ref()?.typed.clone();
        let answer = self.poll_answer()?;
        match answer {
            Ok(located) if located.only().is_some() => return located.found.into_iter().next(),
            Ok(located) if located.found.is_empty() && located.truncated => {
                self.notice = Some(format!(
                    "Nothing called {typed:?} was found before the search reached its limit; it \
                     may be placed further in."
                ))
            }
            Ok(located) if located.found.is_empty() => {
                self.notice = Some(format!(
                    "Nothing is called {typed:?} here: no cell of that name is placed under the \
                     top and no text label reads so."
                ))
            }
            Ok(located) => self.listed = Some((typed, located)),
            Err(e) => self.notice = Some(e),
        }
        None
    }

    /// Marks `place` as the one gone to, which the window outlines.
    pub fn went(&mut self, place: &Found) {
        self.gone = Some(place.bbox());
    }

    /// The place last gone to: a box, or a point as a box with no area.
    pub fn gone(&self) -> Option<Rect> {
        self.gone
    }

    /// Whether a go-to is under way.
    pub fn going(&self) -> bool {
        self.running.is_some()
    }

    /// The places of the last go-to that named several, and whether there were more.
    pub fn listed(&self) -> Option<&Located> {
        self.listed.as_ref().map(|(_, l)| l)
    }

    /// Place `i` of those listed.
    pub fn place(&self, i: usize) -> Option<&Found> {
        self.listed()?.found.get(i)
    }

    /// Why the last go-to went nowhere, if it did.
    pub fn notice(&self) -> Option<&str> {
        self.notice.as_deref()
    }

    /// Drops the list, the notice and the place gone to and cancels the go-to under way. Never
    /// waits.
    pub fn clear(&mut self) {
        if let Some(r) = self.running.take() {
            r.cancel.cancel();
        }
        self.listed = None;
        self.notice = None;
        self.gone = None;
    }

    /// Drops everything and waits up to `limit` for a go-to under way to let go of its source.
    /// Whether it did.
    pub fn release(&mut self, limit: Duration) -> bool {
        self.listed = None;
        self.notice = None;
        self.gone = None;
        let Some(r) = self.running.take() else {
            return true;
        };
        r.cancel.cancel();
        !matches!(r.answer.recv_timeout(limit), Err(RecvTimeoutError::Timeout))
    }

    /// The field, and under it the places when several were named or why none was. What the
    /// user asked for, if anything.
    pub fn show(&mut self, ui: &mut egui::Ui) -> Option<GoToAction> {
        let mut action = None;
        ui.horizontal(|ui| {
            let label = ui.label("Go to");
            let field = ui
                .add(
                    egui::TextEdit::singleline(&mut self.field)
                        .desired_width(260.0)
                        .hint_text("x,y   x1,y1,x2,y2   cell   label or prefix*"),
                )
                .labelled_by(label.id);
            if std::mem::take(&mut self.focus) {
                field.request_focus();
            }
            let entered = field.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            if ui.button("Go").clicked() || entered {
                action = Some(GoToAction::Go(self.field.clone()));
            }
            if self.going() {
                ui.spinner();
            }
            if let Some(n) = &self.notice {
                ui.colored_label(ui.visuals().warn_fg_color, n);
            }
            if let Some((typed, l)) = &self.listed {
                let more = if l.truncated {
                    " (and more not listed)"
                } else {
                    ""
                };
                let n = l.found.len();
                let places = if n == 1 { "place" } else { "places" };
                ui.label(format!("{typed:?} names {n} {places}{more}; choose one"));
            }
        });
        if let Some((_, l)) = &self.listed {
            egui::ScrollArea::vertical()
                .id_salt("go-to places")
                .max_height(LIST_HEIGHT)
                .show(ui, |ui| {
                    for (i, f) in l.found.iter().enumerate() {
                        if ui.selectable_label(false, f.to_string()).clicked() {
                            action = Some(GoToAction::Choose(i));
                        }
                    }
                });
        }
        action
    }
}
