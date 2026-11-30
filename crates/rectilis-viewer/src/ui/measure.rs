// SPDX-License-Identifier: MIT OR Apache-2.0
//! Measuring, snapping and text labels.
//!
//! **Ruler.** `R` turns the ruler on; a drag on the canvas then draws a ruler instead of moving
//! the view. A ruler says `dx`, `dy` and its length in dbu and in µm ([`Ruler::text`]). Up to
//! [`MAX_RULERS`] measures are kept in one list, rulers and a view's other kinds in the order they
//! came, the oldest going first; `Esc` clears them and turns the ruler off.
//! Rulers are drawn through the renderer's overlay, in world coordinates, so they stay on the
//! layout as the view moves and are cut to the target like any overlay segment.
//!
//! **Snapping.** While the ruler is on, the pointer snaps: the [`Snapper`] runs the core's
//! [`snap_with`] over the source, which asks for the visible layers' polygons within [`SNAP_PX`]
//! pixels of the pointer (an exact query, every copy of a repetition one by one) and picks the
//! nearest vertex within that radius, else the nearest point of an edge within it, else the
//! pointer's own dbu. The search is the core's, so a script snaps the same way. The query runs on a
//! thread of its own, one at a time; a new pointer position cancels the running one, which stops
//! at its next check. It stops after [`SNAP_POLYGONS`] polygons and keeps the best of those. Its
//! memory (one query's, `QuerySizing::per_query_bytes`) is charged to the queries share through a
//! scheduler [`Reservation`] while it runs, taken before the query counts as started so that the
//! share is never read short. The ruler never waits for it: until the answer for the pointer's
//! position comes, a ruler ends at the pointer's dbu. `Shift` turns snapping off (and cancels a
//! running query).
//!
//! **Width and gap.** `W` measures the width or the gap at the pointer (the middle of the canvas
//! when the pointer is off it) on each layer shown, with the [`Measurer`]: the core's
//! [`measure_with`] over the source, the same search `rectilis measure`, Python and C answer
//! with, on a thread of its own, a new measure cancelling the one before. Its memory, one query
//! and the polygons it reads, is charged to the queries share while it runs. The status bar says
//! each layer's width or gap ([`answer_text`], the distance in µm as [`units::um_text`] writes
//! it), and the two facing edges of each are drawn in the ruler's colour; `Esc` clears it.
//!
//! **Text labels.** Tiles of [`text_level`] or finer (a tile of [`TEXT_TILE_UM`] or less) are
//! queried with texts. Each frame the texts of the scenes drawn are placed on the screen, kept
//! only where their tile is drawn (each label once), dropped when their layer is hidden, and of the
//! [`MAX_LABELS`] nearest the centre of the canvas ([`pick_labels`]) those that print over no text
//! placed before them are drawn by egui's painter in their layer's colour ([`place_labels`]).
//!
//! All geometry is in `i128` with checked arithmetic; nothing here panics on file data.
use std::cmp::Ordering as CmpOrdering;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, TryRecvError, channel};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use rectilis_geom::Point;
use rectilis_index::QuerySizing;
use rectilis_index::model::{CancelFlag, CellId, Control, LayerKey};
use rectilis_index::pick::{
    EdgePair, MEASURE_REACH, MeasureAt, Measured, PairKind, Snap, Unmeasured, measure_with,
    snap_with,
};
pub use rectilis_index::pick::{SNAP_POLYGONS, SnapKind, Snapped};
use rectilis_index::query::{HiddenCells, LayerFilter, QueryEvent, QueryOptions};
use rectilis_index::units;
use rectilis_index::view::Measure as ViewMeasure;

use crate::camera::Camera;
use crate::scheduler::{Reservation, Reserver};
use crate::source::DataSource;
use crate::tilekey::{LEVEL_MAX, LEVEL_MIN, TileKey};

/// The most measures kept, rulers and a view's other kinds together.
pub const MAX_RULERS: usize = 16;

/// How far from the pointer a snap looks, in pixels.
pub const SNAP_PX: f64 = 10.0;

/// Texts are shown for tiles this many micrometres across or less.
pub const TEXT_TILE_UM: f64 = 64.0;

/// The most text labels drawn in one frame.
pub const MAX_LABELS: usize = 2_000;

/// The size of the labels' font, in points.
pub const LABEL_FONT_PT: f32 = 12.0;

/// The side of the squares [`place_labels`] files the texts it has placed under, in pixels.
const PLACED_CELL_PX: f32 = 64.0;

/// The colour of rulers.
pub const RULER_COLOUR: [u8; 4] = [0, 255, 255, 255];

/// The colour of the mark on the point the pointer snaps to.
pub const SNAP_COLOUR: [u8; 4] = [255, 128, 0, 255];

/// TEXT_LEVEL for a layout of `metres_per_dbu`: the coarsest level whose tiles (`2^(level + 8)`
/// dbu on a side) are [`TEXT_TILE_UM`] or less, among the levels there are. `None` for a unit
/// that is not a positive number, or when even the finest tile is bigger.
pub fn text_level(metres_per_dbu: f64) -> Option<i8> {
    if !(metres_per_dbu.is_finite() && metres_per_dbu > 0.0) {
        return None;
    }
    let limit = TEXT_TILE_UM * 1e-6;
    (LEVEL_MIN..=LEVEL_MAX)
        .rev()
        .find(|&l| 2f64.powi(i32::from(l) + 8) * metres_per_dbu <= limit)
}

/// The dbu nearest the pixel position `px` (physical pixels from the canvas's top left),
/// saturated to `i64`.
pub fn nearest_dbu(cam: &Camera, px: [f32; 2]) -> Point {
    const FIX: f64 = 65_536.0;
    let [w, h] = cam.size().map(f64::from);
    let (cx, cy) = cam.centre();
    // `as` saturates a float; one that is not a number moves nothing.
    let fixed = |v: f64| if v.is_finite() { v as i128 } else { 0 };
    let fx = (f64::from(px[0]) - w / 2.0) * cam.scale() * FIX;
    let fy = (f64::from(px[1]) - h / 2.0) * cam.scale() * FIX;
    let x = cx.saturating_add(fixed(fx));
    let y = cy.saturating_sub(fixed(fy));
    // Fixed point (16 fractional bits) to the nearest whole dbu.
    let round = |v: i128| v.saturating_add(1 << 15) >> 16;
    Point::new(to_i64(round(x)), to_i64(round(y)))
}

fn to_i64(v: i128) -> i64 {
    v.clamp(i128::from(i64::MIN), i128::from(i64::MAX)) as i64
}

// ---------------------------------------------------------------------------------------
// Rulers.
// ---------------------------------------------------------------------------------------

/// A measurement between two world points.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Ruler {
    /// Where it starts.
    pub from: Point,
    /// Where it ends.
    pub to: Point,
}

impl Ruler {
    /// How far it runs along x, in database units.
    pub fn dx(&self) -> i128 {
        i128::from(self.to.x) - i128::from(self.from.x)
    }

    /// How far it runs along y, in database units.
    pub fn dy(&self) -> i128 {
        i128::from(self.to.y) - i128::from(self.from.y)
    }

    /// The length in dbu.
    pub fn length_dbu(&self) -> f64 {
        (self.dx() as f64).hypot(self.dy() as f64)
    }

    /// The length in whole dbu, when it is one.
    fn whole_length(&self) -> Option<u128> {
        let (dx, dy) = (self.dx().unsigned_abs(), self.dy().unsigned_abs());
        let sq = dx.checked_mul(dx)?.checked_add(dy.checked_mul(dy)?)?;
        let r = sq.isqrt();
        (r * r == sq).then_some(r)
    }

    /// `dx 3000 dbu = 3.000 µm   dy 4000 dbu = 4.000 µm   length 5000 dbu = 5.000 µm`: the
    /// micrometres to three decimals, as the status bar gives the pointer, and a length that is
    /// not a whole number of dbu to three decimals of a dbu.
    pub fn text(&self, metres_per_dbu: f64) -> String {
        let um = |v: f64| units::um_text(v, metres_per_dbu);
        let len = self.length_dbu();
        let len_dbu = match self.whole_length() {
            Some(n) => n.to_string(),
            None => format!("{len:.3}"),
        };
        format!(
            "dx {} dbu = {}   dy {} dbu = {}   length {len_dbu} dbu = {}",
            self.dx(),
            um(self.dx() as f64),
            self.dy(),
            um(self.dy() as f64),
            um(len),
        )
    }
}

/// The measures kept, in the order they came (the rulers drawn here and every kind a view
/// brought), and the ruler being drawn.
#[derive(Clone, Debug, Default)]
pub struct Measure {
    on: bool,
    /// One list, oldest first, of at most [`MAX_RULERS`]: a ruler is a distance, and a view's
    /// chains, angles and boxes are drawn and written back with them, not drawn with the ruler.
    kept: Vec<ViewMeasure>,
    active: Option<Ruler>,
}

impl Measure {
    /// Whether the ruler is on: a drag draws a ruler and the pointer snaps.
    pub fn on(&self) -> bool {
        self.on
    }

    /// Turns the ruler on or off; off drops the ruler being drawn.
    pub fn toggle(&mut self) {
        self.on = !self.on;
        if !self.on {
            self.active = None;
        }
    }

    /// Clears every measure and turns the ruler off.
    pub fn clear(&mut self) {
        self.on = false;
        self.kept.clear();
        self.active = None;
    }

    /// Takes a view's measures, every kind in its order: the last [`MAX_RULERS`] of them.
    pub fn set_view_rulers(&mut self, measures: &[ViewMeasure]) {
        self.active = None;
        let from = measures.len().saturating_sub(MAX_RULERS);
        self.kept = measures[from..].to_vec();
    }

    /// The measures as a view writes them: every kind, in the order they came.
    pub fn view_rulers(&self) -> Vec<ViewMeasure> {
        self.kept.clone()
    }

    /// The segments the measures other than rulers are drawn with: a chain's, an angle's two
    /// rays and a box's four sides.
    pub fn kept_segments(&self) -> impl Iterator<Item = (Point, Point)> + '_ {
        self.kept.iter().flat_map(|m| -> Vec<(Point, Point)> {
            match m {
                ViewMeasure::Distance { .. } => Vec::new(),
                ViewMeasure::Chain { points } => points.windows(2).map(|w| (w[0], w[1])).collect(),
                ViewMeasure::Angle { a, vertex, b } => vec![(*vertex, *a), (*vertex, *b)],
                ViewMeasure::Box { rect } => {
                    let (lo, hi) = (rect.min, rect.max);
                    let (lr, ul) = (Point::new(hi.x, lo.y), Point::new(lo.x, hi.y));
                    vec![(lo, lr), (lr, hi), (hi, ul), (ul, lo)]
                }
            }
        })
    }

    /// Replaces the measures with `rulers` (the last [`MAX_RULERS`] of them).
    pub fn set_rulers(&mut self, rulers: &[Ruler]) {
        let measures: Vec<ViewMeasure> = rulers
            .iter()
            .map(|r| ViewMeasure::Distance { a: r.from, b: r.to })
            .collect();
        self.set_view_rulers(&measures);
    }

    /// Every ruler that has been finished, oldest first.
    pub fn rulers(&self) -> Vec<Ruler> {
        self.finished().collect()
    }

    fn finished(&self) -> impl Iterator<Item = Ruler> + '_ {
        self.kept.iter().filter_map(|m| match m {
            ViewMeasure::Distance { a, b } => Some(Ruler { from: *a, to: *b }),
            _ => None,
        })
    }

    /// The ruler being drawn.
    pub fn active(&self) -> Option<Ruler> {
        self.active
    }

    /// The ruler being drawn, else the last one kept.
    pub fn latest(&self) -> Option<Ruler> {
        self.active.or_else(|| self.finished().last())
    }

    /// Starts a ruler at `at`, when the ruler is on.
    pub fn start(&mut self, at: Point) {
        if self.on {
            self.active = Some(Ruler { from: at, to: at });
        }
    }

    /// Moves the ruler being drawn to `to`.
    pub fn update(&mut self, to: Point) {
        if let Some(r) = self.active.as_mut() {
            r.to = to;
        }
    }

    /// Ends the ruler being drawn at `to` and keeps it; one of no length is dropped. Past
    /// [`MAX_RULERS`] measures the oldest goes, whatever its kind.
    pub fn finish(&mut self, to: Point) {
        let Some(mut r) = self.active.take() else {
            return;
        };
        r.to = to;
        if r.from == r.to {
            return;
        }
        if self.kept.len() >= MAX_RULERS {
            self.kept.remove(0);
        }
        self.kept.push(ViewMeasure::Distance { a: r.from, b: r.to });
    }

    /// Every ruler, the one being drawn last.
    pub fn all(&self) -> impl Iterator<Item = Ruler> + '_ {
        self.finished().chain(self.active)
    }
}

// ---------------------------------------------------------------------------------------
// The width or the gap at a point.
// ---------------------------------------------------------------------------------------

/// What a measure asks for: the point, and what the view shows.
#[derive(Clone, Debug, PartialEq)]
pub struct MeasureRequest {
    /// The point, in database units.
    pub at: Point,
    /// The cell being drawn.
    pub top: CellId,
    /// How deep the view goes.
    pub depth: u32,
    /// The layers shown, `None` for all of them.
    pub visible: Option<Arc<Vec<LayerKey>>>,
    /// The cells the view hides, which a measure does not see.
    pub hidden: Option<Arc<HiddenCells>>,
}

/// What a measure found, and the point it was asked at.
#[derive(Clone, Debug, PartialEq)]
pub struct MeasureAnswer {
    /// The point, in database units.
    pub at: Point,
    /// The core's answer: a pair per layer measured, and the layers it could not measure.
    pub measured: Measured,
}

struct MeasureRunning {
    cancel: CancelFlag,
    answer: Receiver<Result<Measured, String>>,
    at: Point,
}

/// Runs the core's [`measure_with`] over the source on a thread of its own, the newest request
/// only, and keeps what the last one found.
#[derive(Default)]
pub struct Measurer {
    running: Option<MeasureRunning>,
    answer: Option<MeasureAnswer>,
    error: Option<String>,
}

impl Measurer {
    /// Measures `req` on `source`, sized by `sizing`: exact queries of the shown layers, every
    /// copy one by one, with the polygons a look reads held to `sizing`'s memory for one query.
    /// The query and those polygons are charged to `reserver` while it runs. Drops the answer
    /// before and cancels a measure under way. Never waits.
    pub fn measure(
        &mut self,
        req: MeasureRequest,
        source: &DataSource,
        sizing: &QuerySizing,
        reserver: Option<Reserver>,
    ) {
        self.clear();
        let source = source.clone();
        let options = QueryOptions {
            keep_repetitions: 0,
            ..sizing.options
        };
        let bytes = sizing.per_query_bytes;
        let m = MeasureAt {
            top: req.top,
            at: req.at,
            layers: req
                .visible
                .as_ref()
                .map_or(LayerFilter::All, |v| LayerFilter::Only(v.to_vec())),
            depth: req.depth,
            reach: MEASURE_REACH,
            max_bytes: bytes,
        };
        let cancel = CancelFlag::new();
        let (tx, answer) = channel();
        self.running = Some(MeasureRunning {
            cancel: cancel.clone(),
            answer,
            at: req.at,
        });
        let spawned = thread::Builder::new()
            .name("rectilis-measure".to_string())
            .spawn(move || {
                let held = reserver.map(|r| r.reserve(bytes.saturating_mul(2)));
                let hidden = req.hidden.as_deref();
                let result = measure_with(&m, Some(&cancel), &mut |q, sink| {
                    source
                        .query_in(q, &options, &cancel, hidden, None, sink)
                        .map(|s| s.stats)
                })
                .map_err(|e| e.to_string());
                drop((source, held));
                let _ = tx.send(result);
            });
        if let Err(e) = spawned {
            self.running = None;
            self.error = Some(format!("cannot measure: {e}"));
        }
    }

    /// Takes the answer of the measure under way, once it has come. Whether one came.
    pub fn poll(&mut self) -> bool {
        let Some(r) = &self.running else { return false };
        let answer = match r.answer.try_recv() {
            Ok(answer) => answer,
            Err(TryRecvError::Empty) => return false,
            Err(TryRecvError::Disconnected) => Err("the measure ended without an answer".into()),
        };
        let Some(r) = self.running.take() else {
            return false;
        };
        match answer {
            Ok(measured) if measured.cancelled => false,
            Ok(measured) => {
                self.answer = Some(MeasureAnswer { at: r.at, measured });
                true
            }
            Err(e) => {
                self.error = Some(format!("cannot measure: {e}"));
                false
            }
        }
    }

    /// Whether a measure is under way.
    pub fn measuring(&self) -> bool {
        self.running.is_some()
    }

    /// What the last measure found.
    pub fn answer(&self) -> Option<&MeasureAnswer> {
        self.answer.as_ref()
    }

    /// Why the last measure found nothing, when it failed.
    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    /// Drops the answer and cancels the measure under way. Never waits.
    pub fn clear(&mut self) {
        if let Some(r) = self.running.take() {
            r.cancel.cancel();
        }
        self.answer = None;
        self.error = None;
    }

    /// Drops everything and waits up to `limit` for a measure under way to let go of its source.
    /// Whether it did.
    pub fn release(&mut self, limit: Duration) -> bool {
        self.answer = None;
        self.error = None;
        let Some(r) = self.running.take() else {
            return true;
        };
        r.cancel.cancel();
        !matches!(r.answer.recv_timeout(limit), Err(RecvTimeoutError::Timeout))
    }
}

/// `width 1/0 10 dbu = 0.010 µm`: what one pair says, the distance in micrometres as
/// [`units::um_text`] writes it on every surface.
pub fn pair_text(p: &EdgePair, metres_per_dbu: f64) -> String {
    let kind = match p.kind {
        PairKind::Width => "width",
        PairKind::Gap => "gap",
    };
    format!(
        "{kind} {}/{} {} dbu = {}",
        p.layer.layer,
        p.layer.datatype,
        p.distance,
        units::um_text(p.distance as f64, metres_per_dbu)
    )
}

/// What a measure's answer says in the status bar: each pair, then each layer not measured and
/// why, or that nothing was near enough.
pub fn answer_text(a: &MeasureAnswer, metres_per_dbu: f64) -> String {
    let mut parts: Vec<String> = a
        .measured
        .pairs
        .iter()
        .map(|p| pair_text(p, metres_per_dbu))
        .collect();
    parts.extend(a.measured.unmeasured.iter().map(|(k, why)| {
        let why = match why {
            Unmeasured::OffAxis => "a slanted edge near the point",
            Unmeasured::BeyondReach => "wider than the reach",
        };
        format!("{}/{} not measured: {why}", k.layer, k.datatype)
    }));
    if parts.is_empty() {
        return format!("Nothing to measure at ({}, {})", a.at.x, a.at.y);
    }
    parts.join("; ")
}

/// The segments a measure's answer is drawn with: the two facing edges of each pair.
pub fn answer_segments(a: &MeasureAnswer) -> impl Iterator<Item = (Point, Point)> + '_ {
    a.measured
        .pairs
        .iter()
        .flat_map(|p| [(p.first[0], p.first[1]), (p.second[0], p.second[1])])
}

// ---------------------------------------------------------------------------------------
// The snap query.
// ---------------------------------------------------------------------------------------

/// What a snap looks for: the pointer's dbu, the radius in dbu, and what the view shows.
#[derive(Clone, Debug, PartialEq)]
pub struct SnapRequest {
    /// Where the pointer is, in database units.
    pub pointer: Point,
    /// How far from it to look, in database units.
    pub radius: f64,
    /// The cell being drawn.
    pub top: CellId,
    /// How deep the view goes.
    pub depth: u32,
    /// The layers shown, `None` for all of them.
    pub visible: Option<Arc<Vec<LayerKey>>>,
    /// The cells the view hides, which are not snapped to.
    pub hidden: Option<Arc<HiddenCells>>,
    /// The generation of the source the request is for.
    pub generation: u64,
}

/// What the snap thread has done.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SnapStats {
    /// Queries the thread took up.
    pub started: u64,
    /// Queries that ended because they were no longer wanted.
    pub cancelled: u64,
    /// Queries whose answer was handed back.
    pub answered: u64,
    /// Answers that stopped at [`SNAP_POLYGONS`].
    pub truncated: u64,
    /// Queries that failed; the pointer then snaps to its own dbu.
    pub failed: u64,
}

struct Wanted {
    id: u64,
    req: SnapRequest,
    source: DataSource,
    options: QueryOptions,
    bytes: u64,
    reserver: Option<Reserver>,
}

#[derive(Default)]
struct SnapState {
    wanted: Option<Wanted>,
    /// The request being worked on, and its flag.
    running: Option<(u64, CancelFlag)>,
    answer: Option<(u64, Snapped)>,
    stats: SnapStats,
    shutdown: bool,
}

struct SnapShared {
    state: Mutex<SnapState>,
    cv: Condvar,
    /// A pause at the start of every query, for tests; read again while it lasts.
    delay_ms: AtomicU64,
}

fn lock(m: &Mutex<SnapState>) -> MutexGuard<'_, SnapState> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Runs snap queries on a thread of its own, the newest request only. Dropping it cancels what
/// runs; the thread ends at its next look.
pub struct Snapper {
    shared: Arc<SnapShared>,
    started: bool,
    next_id: u64,
    current: Option<(u64, SnapRequest)>,
    reserver: Option<Reserver>,
}

impl Default for Snapper {
    fn default() -> Self {
        Snapper::new()
    }
}

impl Snapper {
    /// A snapper with nothing searched yet.
    pub fn new() -> Snapper {
        Snapper {
            shared: Arc::new(SnapShared {
                state: Mutex::new(SnapState::default()),
                cv: Condvar::new(),
                delay_ms: AtomicU64::new(0),
            }),
            started: false,
            next_id: 0,
            current: None,
            reserver: None,
        }
    }

    /// Charges each query to the queries share through `reserver` while it runs.
    pub fn set_reserver(&mut self, reserver: Reserver) {
        self.reserver = Some(reserver);
    }

    /// Makes every query wait this long before it starts, cancellably. It can be shortened or
    /// cleared while a query waits.
    #[doc(hidden)]
    pub fn set_delay(&self, delay: Duration) {
        let ms = u64::try_from(delay.as_millis()).unwrap_or(u64::MAX);
        self.shared.delay_ms.store(ms, Ordering::Release);
    }

    /// Asks for `req` on `source`, sized by `sizing`. The same request as the last changes
    /// nothing; another cancels the running query and takes the place of one not yet started;
    /// `None` (or no source) cancels and asks for nothing. Never waits.
    pub fn want(
        &mut self,
        req: Option<SnapRequest>,
        source: Option<&DataSource>,
        sizing: &QuerySizing,
    ) {
        let (Some(req), Some(source)) = (req, source) else {
            self.cancel();
            return;
        };
        if self.current.as_ref().map(|(_, r)| r) == Some(&req) {
            return;
        }
        let mut st = lock(&self.shared.state);
        if let Some((_, flag)) = &st.running {
            flag.cancel();
        }
        st.answer = None;
        self.next_id += 1;
        let id = self.next_id;
        self.current = Some((id, req.clone()));
        st.wanted = Some(Wanted {
            id,
            req,
            source: source.clone(),
            options: sizing.options,
            bytes: sizing.per_query_bytes,
            reserver: self.reserver.clone(),
        });
        drop(st);
        self.shared.cv.notify_all();
        if !self.started {
            let shared = self.shared.clone();
            self.started = thread::Builder::new()
                .name("rectilis-snap".to_string())
                .spawn(move || snap_worker(&shared))
                .is_ok();
        }
    }

    /// Asks for nothing: a running query is cancelled. Never waits.
    pub fn cancel(&mut self) {
        if self.current.take().is_none() {
            return;
        }
        let mut st = lock(&self.shared.state);
        if let Some((_, flag)) = &st.running {
            flag.cancel();
        }
        st.wanted = None;
        st.answer = None;
    }

    /// The answer for the current request, once it has come.
    pub fn snapped(&self) -> Option<Snapped> {
        let (id, _) = self.current.as_ref()?;
        let st = lock(&self.shared.state);
        st.answer.filter(|(a, _)| a == id).map(|(_, s)| s)
    }

    /// What the searches so far cost.
    pub fn stats(&self) -> SnapStats {
        lock(&self.shared.state).stats
    }

    /// Cancels what is asked for and running, and waits up to `limit` for the thread to let go
    /// of its source (a reload must, before a new index is renamed over the old file on
    /// Windows). Whether it did.
    pub fn release(&mut self, limit: Duration) -> bool {
        self.current = None;
        let deadline = Instant::now() + limit;
        let mut st = lock(&self.shared.state);
        st.wanted = None;
        st.answer = None;
        if let Some((_, flag)) = &st.running {
            flag.cancel();
        }
        self.shared.cv.notify_all();
        while st.running.is_some() {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return false;
            }
            st = self
                .shared
                .cv
                .wait_timeout(st, left)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
        true
    }
}

impl Drop for Snapper {
    fn drop(&mut self) {
        let mut st = lock(&self.shared.state);
        st.shutdown = true;
        st.wanted = None;
        if let Some((_, flag)) = &st.running {
            flag.cancel();
        }
        drop(st);
        self.shared.cv.notify_all();
    }
}

fn snap_worker(shared: &SnapShared) {
    loop {
        let (job, cancel, held) = {
            let mut st = lock(&shared.state);
            loop {
                if st.shutdown {
                    return;
                }
                if let Some(job) = st.wanted.take() {
                    let cancel = CancelFlag::new();
                    // The charge is taken here and not in `run_snap` so that it is in place
                    // before the query counts as started: `started` is how a caller learns the
                    // query runs, and the share it is charged to would otherwise read short for
                    // as long as it takes this thread to reach the reservation. Taking it here
                    // holds the scheduler's state while this one is held: safe only because the
                    // scheduler is a leaf to this thread - reserving and giving back touch its
                    // state alone, and it never reaches back into the snapper.
                    let held = job.reserver.as_ref().map(|r| r.reserve(job.bytes));
                    st.running = Some((job.id, cancel.clone()));
                    st.stats.started += 1;
                    break (job, cancel, held);
                }
                st = shared.cv.wait(st).unwrap_or_else(PoisonError::into_inner);
            }
        };
        let id = job.id;
        let outcome = run_snap(shared, job, &cancel, held);
        let mut st = lock(&shared.state);
        st.running = None;
        if cancel.is_cancelled() {
            st.stats.cancelled += 1;
        } else {
            let snapped = match outcome {
                Ok((snapped, truncated)) => {
                    st.stats.truncated += u64::from(truncated);
                    snapped
                }
                Err(pointer) => {
                    st.stats.failed += 1;
                    Snapped {
                        at: pointer,
                        kind: SnapKind::Dbu,
                    }
                }
            };
            st.stats.answered += 1;
            st.answer = Some((id, snapped));
        }
        drop(st);
        shared.cv.notify_all();
    }
}

/// Answers one request: the snap and whether it stopped at the limit, or the pointer when the
/// query failed. `held` is the charge the caller took for this query; it and the source are let
/// go of before this returns.
fn run_snap(
    shared: &SnapShared,
    job: Wanted,
    cancel: &CancelFlag,
    held: Option<Reservation>,
) -> Result<(Snapped, bool), Point> {
    let Wanted {
        req,
        source,
        mut options,
        ..
    } = job;
    let started = Instant::now();
    loop {
        let ms = shared.delay_ms.load(Ordering::Acquire);
        if cancel.is_cancelled() || started.elapsed() >= Duration::from_millis(ms) {
            break;
        }
        thread::sleep(Duration::from_millis(2));
    }
    if cancel.is_cancelled() {
        return Ok((
            Snapped {
                at: req.pointer,
                kind: SnapKind::Dbu,
            },
            false,
        ));
    }
    let snap = Snap {
        top: req.top,
        at: req.pointer,
        radius: req.radius,
        layers: req
            .visible
            .as_ref()
            .map_or(LayerFilter::All, |v| LayerFilter::Only(v.to_vec())),
        depth: req.depth,
    };
    // Every copy one by one, each counted against the limit.
    options.keep_repetitions = 0;
    let result = snap_with(&snap, &mut |q, sink| {
        let mut guarded = |e: QueryEvent| {
            if cancel.is_cancelled() {
                return Control::Stop;
            }
            sink.event(e)
        };
        source
            .query_in(
                q,
                &options,
                cancel,
                req.hidden.as_deref(),
                None,
                &mut guarded,
            )
            .map(|s| s.stats)
    });
    drop(source);
    drop(held);
    result.map_err(|_| req.pointer)
}

// ---------------------------------------------------------------------------------------
// Text labels.
// ---------------------------------------------------------------------------------------

/// Where the point `pos` of tile `key` (tile pixels from its bottom left, y up, as scenes keep
/// their texts) falls on `cam`'s target, in physical pixels from the top left; `None` past the
/// coordinate range.
pub fn text_px(cam: &Camera, key: TileKey, pos: [f32; 2]) -> Option<[f64; 2]> {
    const FIX: f64 = 65_536.0;
    let level = i32::from(key.level);
    let unit = 1i128.checked_shl(u32::try_from(level + 8 + 16).ok()?)?;
    let (cx, cy) = cam.centre();
    let ox = i128::from(key.ix).checked_mul(unit)?.checked_sub(cx)?;
    let oy = i128::from(key.iy).checked_mul(unit)?.checked_sub(cy)?;
    let scale = cam.scale();
    // Target pixels per tile pixel.
    let k = 2f64.powi(level) / scale;
    let [w, h] = cam.size().map(f64::from);
    let x = ox as f64 / FIX / scale + f64::from(pos[0]) * k + w / 2.0;
    let y = h / 2.0 - (oy as f64 / FIX / scale + f64::from(pos[1]) * k);
    (x.is_finite() && y.is_finite()).then_some([x, y])
}

/// A text drawn on the canvas.
#[derive(Clone, Debug, PartialEq)]
pub struct Label {
    /// The text itself.
    pub text: String,
    /// Where the text's origin is, in physical pixels from the canvas's top left.
    pub px: [f32; 2],
    /// Its colour, as red, green and blue.
    pub colour: [u8; 3],
}

/// A text that may be drawn, borrowed from its scene.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LabelRef<'a> {
    /// The text itself, borrowed from the scene that holds it.
    pub text: &'a str,
    /// Where the text's origin is, in physical pixels from the canvas's top left.
    pub px: [f32; 2],
    /// Its colour, as red, green and blue.
    pub colour: [u8; 3],
    /// For a cell's name, the room its box gives it on screen, width and height in physical
    /// pixels; `None` for a text label.
    pub room: Option<[f32; 2]>,
}

/// The labels a frame draws, and how many were left out because they would print over another.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Placed {
    /// The labels drawn, in the order they were placed.
    pub labels: Vec<Label>,
    /// The texts left out for room.
    pub hidden: usize,
}

/// Nearest `centre` first; ties by position (y, then x), then text, then colour.
fn label_order(a: &LabelRef<'_>, b: &LabelRef<'_>, centre: [f64; 2]) -> CmpOrdering {
    let d = |l: &LabelRef<'_>| {
        let dx = f64::from(l.px[0]) - centre[0];
        let dy = f64::from(l.px[1]) - centre[1];
        dx * dx + dy * dy
    };
    d(a).total_cmp(&d(b))
        .then(a.px[1].total_cmp(&b.px[1]))
        .then(a.px[0].total_cmp(&b.px[0]))
        .then_with(|| a.text.cmp(b.text))
        .then(a.colour.cmp(&b.colour))
}

/// The `max` texts nearest `centre`, nearest first, the same whatever order they come in.
pub fn pick_labels(
    mut cands: Vec<LabelRef<'_>>,
    centre: [f64; 2],
    max: usize,
) -> Vec<LabelRef<'_>> {
    if max == 0 {
        return Vec::new();
    }
    if cands.len() > max {
        cands.select_nth_unstable_by(max - 1, |a, b| label_order(a, b, centre));
        cands.truncate(max);
    }
    cands.sort_by(|a, b| label_order(a, b, centre));
    cands
}

/// [`pick_labels`] of owned labels.
pub fn select_labels(labels: Vec<Label>, centre: [f64; 2], max: usize) -> Vec<Label> {
    let cands = labels.iter().map(LabelRef::from).collect();
    pick_labels(cands, centre, max)
        .into_iter()
        .map(Label::from)
        .collect()
}

impl<'a> From<&'a Label> for LabelRef<'a> {
    /// The label borrowed, as a text label.
    fn from(l: &'a Label) -> Self {
        LabelRef {
            text: &l.text,
            px: l.px,
            colour: l.colour,
            room: None,
        }
    }
}

impl From<LabelRef<'_>> for Label {
    /// The label copied out of its scene.
    fn from(l: LabelRef<'_>) -> Self {
        Label {
            text: l.text.to_string(),
            px: l.px,
            colour: l.colour,
        }
    }
}

/// Text labels before cells' names, the name of a larger box before one of a smaller, then by
/// position (y, then x), text and colour. Nothing in it moves with the view, so a pan keeps the
/// choice of which of two texts is drawn.
fn place_order(a: &LabelRef<'_>, b: &LabelRef<'_>) -> CmpOrdering {
    let area = |l: &LabelRef<'_>| l.room.map_or(f32::INFINITY, |[w, h]| w * h);
    area(b)
        .total_cmp(&area(a))
        .then(a.px[1].total_cmp(&b.px[1]))
        .then(a.px[0].total_cmp(&b.px[0]))
        .then_with(|| a.text.cmp(b.text))
        .then(a.colour.cmp(&b.colour))
}

/// Places `cands` one by one, each only where it prints over no text placed before it: text
/// labels first, then cells' names, the name of a larger box first, each top to bottom and left to
/// right, an order that does not move with the view.
/// `size` is a text's width and height in physical pixels as the font lays it out, drawn up and
/// right of `px`. A cell's name larger than its room is left out and not counted; a text that
/// would print over another is counted in [`Placed::hidden`]. The texts placed are filed by the
/// squares they cover, so each is checked only against those near it.
pub fn place_labels(
    mut cands: Vec<LabelRef<'_>>,
    mut size: impl FnMut(&LabelRef<'_>) -> [f32; 2],
) -> Placed {
    cands.sort_by(place_order);
    let square = |v: f32| (v / PLACED_CELL_PX).floor() as i32;
    let mut filed: HashMap<(i32, i32), Vec<usize>> = HashMap::new();
    let mut rects: Vec<[f32; 4]> = Vec::new();
    let mut placed = Placed::default();
    for l in cands {
        let [w, h] = size(&l);
        if l.room.is_some_and(|[rw, rh]| w > rw || h > rh) {
            continue;
        }
        let r = [l.px[0], l.px[1] - h, l.px[0] + w, l.px[1]];
        let (xs, ys) = (square(r[0])..=square(r[2]), square(r[1])..=square(r[3]));
        let over = |o: &[f32; 4]| o[0] < r[2] && r[0] < o[2] && o[1] < r[3] && r[1] < o[3];
        let hit = xs.clone().any(|x| {
            ys.clone().any(|y| {
                filed
                    .get(&(x, y))
                    .is_some_and(|near| near.iter().any(|&i| over(&rects[i])))
            })
        });
        if hit {
            placed.hidden += 1;
            continue;
        }
        for x in xs {
            for y in ys.clone() {
                filed.entry((x, y)).or_default().push(rects.len());
            }
        }
        rects.push(r);
        placed.labels.push(l.into());
    }
    placed
}
