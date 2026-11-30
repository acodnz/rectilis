// SPDX-License-Identifier: MIT OR Apache-2.0
//! The tile scheduler: turns a camera into tile queries, runs them on a few workers, and keeps the
//! scenes they make in a cache bounded in bytes.
//!
//! - **Requests.** A tile is a flat query of its region (grown by one pixel) at
//!   [`min_feature`] of its level, with the sizing's options, fed to a
//!   [`SceneBuilder`] in the order the source delivers its events.
//!   A scene is a function of the source, its generation, the shape and the key, whichever worker
//!   builds it and whenever.
//! - **Order.** Visible tiles come before the one-tile margin. Inside each ring a tile that has no
//!   scene at all comes before one that has only an older generation's, and then the tile nearest
//!   the centre of the view goes first. A tile whose result is still on its way from an older
//!   generation is not asked for again until that result lands: it may be reusable.
//! - **Cancellation.** A request that leaves the view and its margin, or whose shape is no longer
//!   the view's, is cancelled; the query notices at its next check. A request of an older
//!   generation is never cancelled by a newer one: it lands and is kept as a stand-in. A swap to
//!   the finished index cancels the preview's requests, because they hold the skeleton's memory.
//! - **Generations.** A cached scene of a preview whose `deps` are `unchanged` in the next preview
//!   moves to the new generation without a query, provided the layers it was made with are still
//!   the first layers of the new list (its slots are then the same). A swap to the index retains
//!   nothing. A new document (see [`TileScheduler::set_source`]) or a [`TileScheduler::reload`]
//!   drops every scene and forgets every request. The layer list of each live generation is
//!   kept ([`TileScheduler::layers_of`]): a scene's slot numbers are those of its own generation.
//! - **Memory.** Cached scenes are charged at their size against `scene_bytes`; a scene that alone
//!   is bigger than that is a failed tile, not a cached one. The scene builders of all workers
//!   charge one pool: `query_bytes`, less the sizing's exclusive bytes and one query's bytes for
//!   each worker. A scene refused by the pool is tried again alone (no other request running),
//!   once; if it is refused then it is a failed tile. The pool is only positive when the budget
//!   is big enough (the viewer's minimum, 1 GiB, is chosen so that it is). The worker count and
//!   the pool are fixed when a request starts, so for the length of one job after the worker
//!   target shrinks, or after a reload, a cancelled query can still run beside a new one.
//! - **Faults.** A job runs under `catch_unwind`; an error or a panic makes the tile failed for
//!   its generation (it is not asked for again until the next one) and the rest go on. A panic
//!   anywhere else in a worker is caught by a guard that clears the job's bookkeeping, counts it
//!   failed, and frees the worker's slot for a new thread.
//! - **Cache misses.** A scene the cache has no room for is not a failure: it is `skipped` (counted
//!   in the stats) and not asked for again until the view moves.
//!
//! The workers have 8 MiB stacks. Dropping the scheduler cancels every request, forgets the source
//! and the cache (so only a running job's own handle on its source remains) and waits up to two
//! seconds for the workers; any that has not stopped by then is left to finish alone.
//! [`TileScheduler::running_jobs`] and [`TileScheduler::wait_quiescent`] say when no query still
//! holds a source: the owner of a document waits for that before it reloads (a mapped index
//! cannot be
//! renamed over on Windows).

use std::collections::{HashMap, HashSet, VecDeque};
use std::panic::{self, AssertUnwindSafe};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use rectilis_geom::{Point, Rect, Transform};
use rectilis_index::model::{CancelFlag, CellId, Control, LayerKey};
use rectilis_index::pick::PathStep;
use rectilis_index::query::{
    HiddenCells, LayerFilter, Query, QueryEvent, QueryOptions, ResultForm, Side, ViewPass,
};
use rectilis_index::{IndexError, QuerySizing};

use crate::camera::Camera;
use crate::scene::{SceneBuilder, SlotTable, TileScene};
use crate::source::DataSource;
use crate::tilekey::{
    TileKey, children, level_for_scale, min_feature, parent, tile_rect, tiles_covering,
};
use crate::ui::measure::text_level;

/// What every tile of a view asks: the cell, how deep, and whether texts come too. Texts come
/// only for the tiles of the text level or finer ([`tile_shape`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct QueryShape {
    /// The cell being drawn.
    pub top: CellId,
    /// How deep the view goes.
    pub depth: u32,
    /// Whether text labels come too.
    pub texts: bool,
    /// Which [`ViewFilter`] the tiles leave cells out by, by its `id`: 0 for none.
    pub filter: u64,
    /// Which pass of a view looking into a placement the tiles draw; `None` for a view that
    /// looks into nothing.
    pub pass: Option<ViewPass>,
}

impl QueryShape {
    /// A shape of `top` to `depth`, with texts, leaving nothing out.
    pub fn of(top: CellId, depth: u32) -> QueryShape {
        QueryShape {
            top,
            depth,
            texts: true,
            filter: 0,
            pass: None,
        }
    }
}

/// What a view leaves out of its tiles, and the placement it looks into: the hidden cells and the
/// chain of placements of a view document (`rectilis_index::view`), found in the index. Shared by
/// every tile of the view; a tile's shape names it by `id`, so a tile drawn with one filter is
/// never taken for one drawn with another.
#[derive(Clone, Debug, Default)]
pub struct ViewFilter {
    /// Names the filter in [`QueryShape::filter`]; 0 is the filter that leaves nothing out.
    pub id: u64,
    /// The cells hidden.
    pub hidden: Option<Arc<HiddenCells>>,
    /// The placements looked into, from the top down.
    pub path: Vec<PathStep>,
}

impl ViewFilter {
    /// What a tile of `shape` leaves out and which side of the context it answers with: nothing
    /// and none unless the shape names this filter.
    pub fn of_shape(
        &self,
        shape: &QueryShape,
    ) -> (Option<&HiddenCells>, Option<(&[PathStep], Side)>) {
        if shape.filter != self.id || self.id == 0 {
            return (None, None);
        }
        (
            self.hidden.as_deref(),
            shape.pass.and_then(|p| p.context(&self.path)),
        )
    }
}

/// The shape tile `key` is asked for and cached under: `shape` with texts only when the tile is
/// at `text_level` or finer (see [`text_level`]), so the tiles
/// above it are the same scenes, with the same digests and cache keys, as with texts off.
pub fn tile_shape(shape: QueryShape, key: TileKey, text_level: Option<i8>) -> QueryShape {
    QueryShape {
        texts: shape.texts && text_level.is_some_and(|l| key.level <= l),
        ..shape
    }
}

/// What the scheduler has done, for the status line and the benchmark.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SchedStats {
    /// Queries handed to a worker.
    pub requested: u64,
    /// Scenes a worker made and the cache took.
    pub completed: u64,
    /// Queries that ended early because their tile was no longer wanted.
    pub cancelled: u64,
    /// Tiles whose query failed or panicked, whose scene was refused by the memory pool even
    /// alone, or whose scene is bigger than the whole cache.
    pub failed: u64,
    /// Scenes moved to a newer preview generation without a query.
    pub retained: u64,
    /// Scenes the cache had no room for, which are asked for again when the view moves.
    pub skipped: u64,
    /// What the cached scenes take.
    pub cache_bytes: u64,
    /// Queries running now, cancelled ones that have not stopped yet included.
    pub in_flight: usize,
    /// The mean time of the last 32 queries that ended with a scene, in milliseconds.
    pub latency_ms: f64,
}

/// What to draw for a tile.
#[derive(Clone, Debug)]
pub enum DrawTile {
    /// The scene of this tile, of the current generation.
    Exact(Arc<TileScene>),
    /// Something to show until the exact scene lands: the scene's `key` and `generation` say what
    /// it is. A stand-in covers the area of the tile it stands for and possibly more (a coarser
    /// tile), so the renderer clips it to the missing tile's rectangle. It is in the slot
    /// numbering of its own generation.
    Stand(Arc<TileScene>),
}

/// How many levels up a stand-in is looked for.
const STAND_LEVELS: usize = 4;
/// The most tiles of the view itself that are requested.
const MAX_VISIBLE: usize = 1024;
/// The most tiles of the margin that are requested.
const MAX_MARGIN: usize = 2048;
/// The most tiles looked at when a view is so large (a huge window) that it would take long.
const MAX_SCAN: usize = 1 << 16;
/// What a scene is taken to charge before one has been seen, for the worker count.
const INITIAL_WORST_SCENE: u64 = 16 << 20;
/// A worker's stack.
const STACK: usize = 8 << 20;
/// How long a drop waits for the workers.
const STOP_WITHIN: Duration = Duration::from_secs(2);
/// Queries whose time the latency is the mean of.
const LATENCY_WINDOW: usize = 32;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct CacheKey {
    generation: u64,
    shape: QueryShape,
    key: TileKey,
}

struct Entry {
    scene: Arc<TileScene>,
    /// The layer list the scene's slots are numbered by.
    made_with: Arc<Vec<LayerKey>>,
    bytes: u64,
    used: u64,
}

struct View {
    /// The shapes drawn, in the order they are drawn: one, or the two passes of a view looking
    /// into a placement.
    shapes: Vec<QueryShape>,
    /// What the shapes leave out.
    filter: Arc<ViewFilter>,
    /// The visible tiles, then the margin, each nearest the centre first.
    wanted: Vec<TileKey>,
    visible: usize,
}

struct State {
    // Settings.
    scene_bytes: u64,
    query_bytes: u64,
    max_workers: usize,
    // The source in use.
    epoch: u64,
    source: Option<Arc<DataSource>>,
    layers: Arc<Vec<LayerKey>>,
    /// The layer list of every generation that still has a scene or a request.
    layer_lists: HashMap<u64, Arc<Vec<LayerKey>>>,
    slots: Arc<SlotTable>,
    /// The layers whose polygons keep their edges for an outline, with the outline's width,
    /// sorted by layer.
    framed: Vec<(LayerKey, u32)>,
    sizing: Option<QuerySizing>,
    view: Option<View>,
    // The work.
    cache: HashMap<CacheKey, Entry>,
    cache_bytes: u64,
    tick: u64,
    inflight: HashMap<CacheKey, CancelFlag>,
    failed: HashSet<CacheKey>,
    /// Tiles whose scene the pool refused: they run alone.
    deferred: HashSet<CacheKey>,
    /// Tiles whose scene the cache had no room for, until the view moves.
    skipped: HashSet<CacheKey>,
    completed: Vec<Arc<TileScene>>,
    solo: bool,
    // The workers.
    worker_target: usize,
    running: Vec<bool>,
    worst_charge: u64,
    shutdown: bool,
    // Reports.
    stats: SchedStats,
    latencies: VecDeque<f64>,
    last_failure: Option<String>,
    /// The error of the last failure, when it was a query's.
    last_error: Option<Arc<IndexError>>,
    /// Bytes held by [`Reservation`]s: work outside the tiles charged to the queries share.
    reserved: u64,
    /// The coarsest level whose tiles come with texts, from the source's unit.
    text_level: Option<i8>,
    /// What the queries share would need to hold one query and its scene alone, when it cannot.
    short: Option<u64>,
    // Test hooks.
    fault: HashSet<TileKey>,
}

struct Shared {
    state: Mutex<State>,
    cv: Condvar,
    /// Bytes the scene builders have been granted and not yet given back.
    pool_used: AtomicU64,
    /// A pause at the start of every query, for tests; read again while it lasts.
    delay_ms: AtomicU64,
    /// Queries that have been handed to a worker and not yet let go of their source.
    running_jobs: AtomicUsize,
}

fn lock(m: &Mutex<State>) -> MutexGuard<'_, State> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Whether `new` is the next source of the document `cur` belongs to, as far as identity shows.
fn same_document(cur: &DataSource, new: &DataSource) -> bool {
    match (cur, new) {
        (DataSource::Preview { skeleton: a, .. }, DataSource::Preview { skeleton: b, .. }) => {
            Arc::ptr_eq(a, b)
        }
        (DataSource::Indexed { index: a, .. }, DataSource::Indexed { index: b, .. }) => {
            Arc::ptr_eq(a, b)
        }
        (DataSource::Preview { .. }, DataSource::Indexed { .. }) => true,
        (DataSource::Indexed { .. }, DataSource::Preview { .. }) => false,
    }
}

/// Charges work outside the tiles (a placement search) to the queries share: the scene pool is
/// smaller by what is reserved for as long as the [`Reservation`] is held, as it is by a preview
/// build's exclusive bytes. Queries already running keep the pool they started with.
#[derive(Clone)]
pub struct Reserver {
    shared: Arc<Shared>,
}

impl Reserver {
    /// Reserves `bytes` until the returned value is dropped.
    pub fn reserve(&self, bytes: u64) -> Reservation {
        lock(&self.shared.state).reserved += bytes;
        Reservation {
            shared: self.shared.clone(),
            bytes,
        }
    }
}

/// Bytes taken from the queries share; given back when dropped.
pub struct Reservation {
    shared: Arc<Shared>,
    bytes: u64,
}

impl Reservation {
    /// How many bytes are held.
    pub fn bytes(&self) -> u64 {
        self.bytes
    }
}

impl Drop for Reservation {
    fn drop(&mut self) {
        let mut st = lock(&self.shared.state);
        st.reserved = st.reserved.saturating_sub(self.bytes);
        drop(st);
        self.shared.cv.notify_all();
    }
}

/// Schedules the tile queries of one view.
pub struct TileScheduler {
    shared: Arc<Shared>,
    handles: Vec<Option<JoinHandle<()>>>,
}

impl TileScheduler {
    /// `scene_bytes` bounds the cached scenes (the budget's scenes share) and `query_bytes` the
    /// queries in flight with the scenes they build (its queries share). At most `max_workers`
    /// threads run queries.
    pub fn new(scene_bytes: u64, query_bytes: u64, max_workers: usize) -> TileScheduler {
        let state = State {
            scene_bytes,
            query_bytes,
            max_workers: max_workers.max(1),
            epoch: 0,
            source: None,
            layers: Arc::new(Vec::new()),
            layer_lists: HashMap::new(),
            slots: Arc::new(SlotTable::default()),
            framed: Vec::new(),
            sizing: None,
            view: None,
            cache: HashMap::new(),
            cache_bytes: 0,
            tick: 0,
            inflight: HashMap::new(),
            failed: HashSet::new(),
            deferred: HashSet::new(),
            skipped: HashSet::new(),
            completed: Vec::new(),
            solo: false,
            worker_target: 0,
            running: Vec::new(),
            worst_charge: INITIAL_WORST_SCENE,
            shutdown: false,
            stats: SchedStats::default(),
            latencies: VecDeque::new(),
            last_failure: None,
            last_error: None,
            reserved: 0,
            text_level: None,
            short: None,
            fault: HashSet::new(),
        };
        TileScheduler {
            shared: Arc::new(Shared {
                state: Mutex::new(state),
                cv: Condvar::new(),
                pool_used: AtomicU64::new(0),
                delay_ms: AtomicU64::new(0),
                running_jobs: AtomicUsize::new(0),
            }),
            handles: Vec::new(),
        }
    }

    /// Draws from `src` from now on, sized by `sizing`, and starts as many workers as the memory
    /// allows: `min(max_workers, cores - 1, (query_bytes - exclusive) / (per query + the worst
    /// scene charge seen))`, at least one.
    ///
    /// A source of another document drops everything of the old one. It is another document's
    /// when its generation is no greater than the current one, when a preview does not share the
    /// current preview's skeleton, when an index is not the current index, and when a preview
    /// follows an index (a document never goes back to a preview). A preview followed by an
    /// index is taken as the swap; if that is in fact a reload that found a warm index, the
    /// owner says so with [`TileScheduler::reload`], as it must for every reload anyway.
    ///
    /// Otherwise, for a preview after a preview, the cached scenes whose `deps` still hold, and
    /// whose layers the new list starts with, move to the new generation. A swap to the index
    /// cancels the preview's queries and retains nothing; the old scenes stay as stand-ins until
    /// they are replaced.
    pub fn set_source(&mut self, src: DataSource, sizing: QuerySizing) {
        let src = Arc::new(src);
        let layers = src.layers();
        {
            let mut st = lock(&self.shared.state);
            let generation = src.generation();
            if st
                .source
                .as_ref()
                .is_some_and(|cur| generation <= cur.generation() || !same_document(cur, &src))
            {
                st.reset();
            }
            if src.is_indexed() {
                for flag in st.inflight.values() {
                    flag.cancel();
                }
            } else {
                st.retain_unchanged(&src, &layers);
            }
            st.failed.clear();
            st.deferred.clear();
            st.skipped.clear();
            st.layers = Arc::new(layers.clone());
            let list = st.layers.clone();
            st.layer_lists.insert(generation, list);
            let framed = layers.iter().map(|k| frame_width(&st.framed, *k)).collect();
            st.slots = Arc::new(SlotTable::new(layers).with_frames(framed));
            st.sizing = Some(sizing);
            st.text_level = text_level(src.meters_per_dbu());
            st.source = Some(src);
            st.worker_target = st.target_workers();
            // A new sizing: what was short under the last one says nothing of this one.
            st.short = None;
            if st.pool_limit(true) == 0 {
                let worst = st.worst_charge;
                st.note_short(worst);
            }
            st.prune_layer_lists();
        }
        self.ensure_workers();
        self.shared.cv.notify_all();
    }

    /// The layers whose polygons are outlined (a layer properties file's frames), each with its
    /// outline's width. Scenes record the edges of those layers' polygons and no others, and take
    /// in as much past their tile as the widest outline reaches, so a change starts every tile of
    /// the current source again, from nothing: `true` when it did, and the owner then points the
    /// scheduler at its view again.
    pub fn set_framed(&mut self, mut framed: Vec<(LayerKey, u32)>) -> bool {
        framed.sort_unstable();
        framed.dedup_by_key(|(k, _)| *k);
        let again = {
            let mut st = lock(&self.shared.state);
            if st.framed == framed {
                return false;
            }
            st.framed = framed;
            match (st.source.clone(), st.sizing) {
                (Some(src), Some(sizing)) => {
                    st.reset();
                    Some((src, sizing))
                }
                _ => None,
            }
        };
        if let Some((src, sizing)) = again {
            self.set_source((*src).clone(), sizing);
        }
        true
    }

    /// The document is being reloaded: drops every scene, cancels every query and forgets the
    /// source. Nothing of before is drawn again. The next `set_source` starts afresh. Queries
    /// that were running stop at their next check; [`TileScheduler::wait_quiescent`] says when
    /// the last has let go of its source.
    pub fn reload(&mut self) {
        lock(&self.shared.state).reset();
        self.shared.cv.notify_all();
    }

    /// The queries that have not yet let go of their source: those running, cancelled ones that
    /// have not noticed yet included.
    pub fn running_jobs(&self) -> usize {
        self.shared.running_jobs.load(Ordering::Acquire)
    }

    /// Whether no query holds a source.
    pub fn quiescent(&self) -> bool {
        self.running_jobs() == 0
    }

    /// Waits up to `limit` for [`TileScheduler::quiescent`]; whether it came about.
    pub fn wait_quiescent(&self, limit: Duration) -> bool {
        let deadline = Instant::now() + limit;
        while !self.quiescent() {
            if Instant::now() >= deadline {
                return false;
            }
            thread::sleep(Duration::from_millis(2));
        }
        true
    }

    /// The layer list a generation's scenes are numbered by (a scene's `slot` is a position in
    /// it), for as long as a scene or a request of that generation is held. A scene moved to a
    /// newer generation keeps its slots, which are the same positions in the newer list.
    pub fn layers_of(&self, generation: u64) -> Option<Arc<Vec<LayerKey>>> {
        let st = lock(&self.shared.state);
        st.layer_in_use(generation)
            .then(|| st.layer_lists.get(&generation).cloned())
            .flatten()
    }

    /// Points the scheduler at what the camera shows: requests the visible tiles and the margin,
    /// cancels the queries of tiles that left both.
    pub fn set_view(&mut self, cam: &Camera, shape: QueryShape) {
        self.set_views(cam, &[shape], Arc::new(ViewFilter::default()));
    }

    /// [`set_view`](Self::set_view) for every shape of `shapes` at once, drawn in that order, with
    /// what `filter` leaves out: each shape's `filter` is `filter.id`.
    pub fn set_views(&mut self, cam: &Camera, shapes: &[QueryShape], filter: Arc<ViewFilter>) {
        let tiles = view_tiles(cam);
        {
            let mut st = lock(&self.shared.state);
            let mut wanted = tiles.visible;
            let visible = wanted.len();
            wanted.extend(tiles.margin);
            let keep: HashSet<TileKey> = wanted.iter().copied().collect();
            let text_level = st.text_level;
            for (ck, flag) in &st.inflight {
                let shaped = shapes
                    .iter()
                    .any(|&s| ck.shape == tile_shape(s, ck.key, text_level));
                if !shaped || !keep.contains(&ck.key) {
                    flag.cancel();
                }
            }
            if st
                .view
                .as_ref()
                .is_none_or(|v| v.shapes != shapes || v.wanted != wanted)
            {
                st.skipped.clear();
            }
            st.view = Some(View {
                shapes: shapes.to_vec(),
                filter,
                wanted,
                visible,
            });
        }
        self.ensure_workers();
        self.shared.cv.notify_all();
    }

    /// The scenes that landed since the last call, in the order they landed: the renderer
    /// uploads them. A scene moved to a newer generation comes again, as the new generation's.
    pub fn poll(&mut self) -> Vec<Arc<TileScene>> {
        std::mem::take(&mut lock(&self.shared.state).completed)
    }

    /// What to draw for each tile the camera shows. Stand-ins (coarsest first) come before exact
    /// scenes, so that a scene drawn later covers what an earlier one made of its tile. A tile
    /// with nothing to show is left out.
    ///
    /// A missing tile is shown, in turn, by: the nearest cached ancestor up to four levels up;
    /// its cached children; the same tile of an older generation.
    pub fn draw_list(&self, cam: &Camera) -> Vec<DrawTile> {
        self.draw_lists(cam)
            .into_iter()
            .flat_map(|(_, list)| list)
            .collect()
    }

    /// [`draw_list`](Self::draw_list) for each shape of the view, in the order the shapes are
    /// drawn, each with its shape.
    pub fn draw_lists(&self, cam: &Camera) -> Vec<(QueryShape, Vec<DrawTile>)> {
        let mut st = lock(&self.shared.state);
        let (Some(generation), Some(shapes)) = (
            st.source.as_ref().map(|s| s.generation()),
            st.view.as_ref().map(|v| v.shapes.clone()),
        ) else {
            return Vec::new();
        };
        let tiles = view_tiles(cam);
        let text_level = st.text_level;
        let mut lists = Vec::with_capacity(shapes.len());
        for shape in shapes {
            let mut exact = Vec::new();
            let mut stands: Vec<Arc<TileScene>> = Vec::new();
            let mut seen: HashSet<(TileKey, u64)> = HashSet::new();
            let at = |key: TileKey| CacheKey {
                generation,
                shape: tile_shape(shape, key, text_level),
                key,
            };
            for &key in &tiles.visible {
                let ck = at(key);
                if let Some(scene) = st.touch(&ck) {
                    exact.push(DrawTile::Exact(scene));
                    continue;
                }
                let mut found: Vec<Arc<TileScene>> = Vec::new();
                let mut up = key;
                for _ in 0..STAND_LEVELS {
                    let Some(p) = parent(up) else { break };
                    up = p;
                    if let Some(s) = st.touch(&at(p)) {
                        found.push(s);
                        break;
                    }
                }
                if found.is_empty()
                    && let Some(kids) = children(key)
                {
                    found.extend(kids.iter().filter_map(|&k| st.touch(&at(k))));
                }
                if found.is_empty() {
                    found.extend(st.newest_older(&ck));
                }
                for s in found {
                    if seen.insert((s.key, s.generation)) {
                        stands.push(s);
                    }
                }
            }
            stands.sort_by_key(|s| (std::cmp::Reverse(s.key.level), s.key, s.generation));
            let mut out: Vec<DrawTile> = stands.into_iter().map(DrawTile::Stand).collect();
            out.extend(exact);
            lists.push((shape, out));
        }
        lists
    }

    /// Whether nothing is running and nothing wanted is still to be asked for.
    pub fn idle(&self) -> bool {
        let st = lock(&self.shared.state);
        st.inflight.is_empty() && st.pick().is_none()
    }

    /// What the scheduler has done and what it is holding.
    pub fn stats(&self) -> SchedStats {
        let st = lock(&self.shared.state);
        let mut s = st.stats.clone();
        s.cache_bytes = st.cache_bytes;
        s.in_flight = st.inflight.len();
        s.latency_ms = if st.latencies.is_empty() {
            0.0
        } else {
            st.latencies.iter().sum::<f64>() / st.latencies.len() as f64
        };
        s
    }

    /// The number of workers asked for now (see [`TileScheduler::set_source`]).
    pub fn workers(&self) -> usize {
        lock(&self.shared.state).worker_target
    }

    /// When the queries share cannot hold one query and the scene it builds even alone: the
    /// share that would (the sizing's exclusive bytes, one query's bytes and the largest scene
    /// charge seen, or the first guess at one while the pool is zero). Every non-empty tile of
    /// such a source fails; the window turns this into a notice naming `--memory-budget`.
    /// Cleared with the source.
    pub fn memory_short(&self) -> Option<u64> {
        lock(&self.shared.state).short
    }

    /// The error of the last failure, when it was the query's own (not a panic or a refusal):
    /// the window says it in terms of `--memory-budget`.
    pub fn last_error(&self) -> Option<Arc<IndexError>> {
        lock(&self.shared.state).last_error.clone()
    }

    /// What the scene builders of the running queries may hold in all now: the queries share,
    /// less the sizing's exclusive bytes, what is [`reserved`](Self::reserved), and one query's
    /// bytes for each worker. A query takes the figure when it starts.
    pub fn pool_bytes(&self) -> u64 {
        lock(&self.shared.state).pool_limit(false)
    }

    /// The bytes held by [`Reservation`]s now.
    pub fn reserved(&self) -> u64 {
        lock(&self.shared.state).reserved
    }

    /// A handle that charges other work to the queries share (see [`Reserver::reserve`]).
    pub fn reserver(&self) -> Reserver {
        Reserver {
            shared: self.shared.clone(),
        }
    }

    /// The last failure's message: an error of the query, or a panic.
    pub fn last_failure(&self) -> Option<String> {
        lock(&self.shared.state).last_failure.clone()
    }

    /// Makes the job of `key` panic, whatever its generation.
    #[doc(hidden)]
    pub fn set_fault(&mut self, key: TileKey) {
        lock(&self.shared.state).fault.insert(key);
    }

    /// Makes every query wait this long before it starts, cancellably. It can be shortened or
    /// cleared while queries wait.
    #[doc(hidden)]
    pub fn set_delay(&mut self, delay: Duration) {
        let ms = u64::try_from(delay.as_millis()).unwrap_or(u64::MAX);
        self.shared.delay_ms.store(ms, Ordering::Release);
    }

    /// Starts a worker for every id below the target that is not running.
    fn ensure_workers(&mut self) {
        let mut st = lock(&self.shared.state);
        let target = st.worker_target;
        if st.running.len() < target {
            st.running.resize(target, false);
        }
        if self.handles.len() < target {
            self.handles.resize_with(target, || None);
        }
        for id in 0..target {
            if st.running[id] || st.shutdown {
                continue;
            }
            if let Some(old) = self.handles[id].take() {
                let _ = old.join();
            }
            let shared = self.shared.clone();
            let spawned = thread::Builder::new()
                .name(format!("rectilis-tile-{id}"))
                .stack_size(STACK)
                .spawn(move || worker(shared, id));
            if let Ok(h) = spawned {
                st.running[id] = true;
                self.handles[id] = Some(h);
            }
        }
    }
}

impl Drop for TileScheduler {
    fn drop(&mut self) {
        {
            let mut st = lock(&self.shared.state);
            st.shutdown = true;
            // Cancels the queries and lets go of the source and the scenes.
            st.reset();
        }
        self.shared.cv.notify_all();
        let deadline = Instant::now() + STOP_WITHIN;
        for h in self.handles.drain(..).flatten() {
            while !h.is_finished() && Instant::now() < deadline {
                thread::sleep(Duration::from_millis(2));
            }
            if h.is_finished() {
                let _ = h.join();
            }
            // A worker still busy is detached: it holds its own handle on the shared state.
        }
    }
}

// ---------------------------------------------------------------------------------------
// The view.
// ---------------------------------------------------------------------------------------

struct ViewTiles {
    visible: Vec<TileKey>,
    margin: Vec<TileKey>,
}

/// `rect` grown by `by` on each side, saturating.
/// The outline width `framed` gives `key`, 0 for none.
fn frame_width(framed: &[(LayerKey, u32)], key: LayerKey) -> u32 {
    framed
        .binary_search_by_key(&key, |&(k, _)| k)
        .map_or(0, |i| framed[i].1.max(1))
}

fn grown(rect: Rect, by: i64) -> Rect {
    Rect {
        min: Point::new(rect.min.x.saturating_sub(by), rect.min.y.saturating_sub(by)),
        max: Point::new(rect.max.x.saturating_add(by), rect.max.y.saturating_add(by)),
    }
}

/// The tiles the camera shows and a one-tile margin around them, each nearest the centre first.
fn view_tiles(cam: &Camera) -> ViewTiles {
    let [w, h] = cam.size();
    if w == 0 || h == 0 {
        return ViewTiles {
            visible: Vec::new(),
            margin: Vec::new(),
        };
    }
    let level = level_for_scale(cam.scale());
    let span_exp = i32::from(level) + 8;
    let span = if span_exp >= 63 {
        i64::MAX
    } else {
        1i64 << span_exp.max(0)
    };
    let (cx, cy) = cam.centre();
    // The centre in tiles; an f64 is plenty to order tiles by.
    let tile_px = 2f64.powi(span_exp) * 65_536.0;
    let (cx, cy) = (cx as f64 / tile_px, cy as f64 / tile_px);
    let order = |keys: &mut Vec<TileKey>, limit: usize| {
        let dist = |k: &TileKey| {
            let (dx, dy) = (k.ix as f64 + 0.5 - cx, k.iy as f64 + 0.5 - cy);
            dx * dx + dy * dy
        };
        keys.sort_by(|a, b| dist(a).total_cmp(&dist(b)).then(a.cmp(b)));
        keys.truncate(limit);
    };
    let rect = cam.visible();
    let mut visible: Vec<TileKey> = tiles_covering(rect, level).take(MAX_SCAN).collect();
    let in_view: HashSet<TileKey> = visible.iter().copied().collect();
    let mut margin: Vec<TileKey> = tiles_covering(grown(rect, span), level)
        .take(MAX_SCAN)
        .filter(|k| !in_view.contains(k))
        .collect();
    order(&mut visible, MAX_VISIBLE);
    order(&mut margin, MAX_MARGIN);
    ViewTiles { visible, margin }
}

// ---------------------------------------------------------------------------------------
// The state.
// ---------------------------------------------------------------------------------------

impl State {
    /// Forgets everything of the document in use, the view included (its top cell is the old
    /// document's): the owner sets the view again after the next source.
    fn reset(&mut self) {
        self.epoch += 1;
        for flag in self.inflight.values() {
            flag.cancel();
        }
        self.inflight.clear();
        self.cache.clear();
        self.cache_bytes = 0;
        self.completed.clear();
        self.failed.clear();
        self.deferred.clear();
        self.skipped.clear();
        self.solo = false;
        self.source = None;
        self.sizing = None;
        self.layers = Arc::new(Vec::new());
        self.layer_lists.clear();
        self.slots = Arc::new(SlotTable::default());
        self.view = None;
        self.short = None;
    }

    /// Notes that the queries share needs `scene` more than one query's bytes and the sizing's
    /// exclusive bytes to build a scene.
    fn note_short(&mut self, scene: u64) {
        let Some(sizing) = &self.sizing else { return };
        let need = sizing
            .exclusive_bytes
            .saturating_add(sizing.per_query_bytes)
            .saturating_add(scene);
        self.short = Some(self.short.map_or(need, |s| s.max(need)));
    }

    /// Whether a scene or a request of `generation` is held, or it is the current one.
    fn layer_in_use(&self, generation: u64) -> bool {
        self.source
            .as_ref()
            .is_some_and(|s| s.generation() == generation)
            || self.cache.keys().any(|k| k.generation == generation)
            || self.inflight.keys().any(|k| k.generation == generation)
    }

    /// Forgets the layer lists nothing uses.
    fn prune_layer_lists(&mut self) {
        let live: HashSet<u64> = self
            .layer_lists
            .keys()
            .copied()
            .filter(|&g| self.layer_in_use(g))
            .collect();
        self.layer_lists.retain(|g, _| live.contains(g));
    }

    fn target_workers(&self) -> usize {
        let Some(sizing) = &self.sizing else { return 0 };
        let cores = thread::available_parallelism().map_or(1, usize::from);
        let room = self.query_bytes.saturating_sub(sizing.exclusive_bytes);
        let each = sizing
            .per_query_bytes
            .saturating_add(self.worst_charge)
            .max(1);
        let by_memory = usize::try_from(room / each).unwrap_or(usize::MAX);
        self.max_workers
            .min(cores.saturating_sub(1))
            .min(by_memory)
            .max(1)
    }

    /// What the scene builders of the running queries may hold in all.
    fn pool_limit(&self, solo: bool) -> u64 {
        let Some(sizing) = &self.sizing else { return 0 };
        let queries = if solo { 1 } else { self.worker_target as u64 };
        self.query_bytes
            .saturating_sub(sizing.exclusive_bytes)
            .saturating_sub(self.reserved)
            .saturating_sub(queries.saturating_mul(sizing.per_query_bytes))
    }

    /// The scene at `ck`, marked as used.
    fn touch(&mut self, ck: &CacheKey) -> Option<Arc<TileScene>> {
        self.tick += 1;
        let tick = self.tick;
        let e = self.cache.get_mut(ck)?;
        e.used = tick;
        Some(e.scene.clone())
    }

    /// The scene of the same tile and shape from the newest older generation, marked as used.
    fn newest_older(&mut self, ck: &CacheKey) -> Option<Arc<TileScene>> {
        let older = self
            .cache
            .keys()
            .filter(|k| k.shape == ck.shape && k.key == ck.key && k.generation < ck.generation)
            .max_by_key(|k| k.generation)
            .copied()?;
        self.touch(&older)
    }

    /// Moves every cached scene whose `deps` hold in `src` to its generation, when `layers` (the
    /// list of `src`) starts with the list the scene was made with, which keeps its slots.
    fn retain_unchanged(&mut self, src: &DataSource, layers: &[LayerKey]) {
        let generation = src.generation();
        let mut moving: Vec<CacheKey> = self
            .cache
            .iter()
            .filter(|(k, e)| {
                k.generation < generation
                    && layers.starts_with(&e.made_with)
                    && e.scene.deps.as_deref().is_some_and(|d| src.unchanged(d))
            })
            .map(|(k, _)| *k)
            .collect();
        moving.sort_by_key(|k| k.generation);
        for old in moving {
            let Some(mut entry) = self.cache.remove(&old) else {
                continue;
            };
            self.cache_bytes -= entry.bytes;
            self.completed.retain(|s| !Arc::ptr_eq(s, &entry.scene));
            Arc::make_mut(&mut entry.scene).generation = generation;
            let new = CacheKey { generation, ..old };
            self.completed.push(entry.scene.clone());
            self.cache_bytes += entry.bytes;
            if let Some(prev) = self.cache.insert(new, entry) {
                self.cache_bytes -= prev.bytes;
            }
            self.stats.retained += 1;
        }
    }

    /// How much a scene is worth keeping: 4 for a tile of the view, 3 for one of the margin (both
    /// of the current generation and shape), 2 for another tile of those, 1 for an older
    /// generation's, 0 for another shape's.
    fn rank(&self, k: &CacheKey) -> u8 {
        let Some(view) = &self.view else { return 0 };
        let generation = self.source.as_ref().map_or(0, |s| s.generation());
        if !view
            .shapes
            .iter()
            .any(|&s| k.shape == tile_shape(s, k.key, self.text_level))
        {
            0
        } else if k.generation < generation {
            1
        } else {
            match view.wanted.iter().position(|w| *w == k.key) {
                Some(i) if i < view.visible => 4,
                Some(_) => 3,
                None => 2,
            }
        }
    }

    /// Frees cached scenes of lower rank than `rank`, least valuable and then least recently
    /// used first, until `extra` more bytes fit; `false` when they would not even then. Scenes of
    /// the same rank are never evicted for each other, so a view bigger than the cache fills it
    /// once and stops, instead of taking its own tiles from one another for ever.
    fn make_room(&mut self, extra: u64, rank: u8) -> bool {
        if self.cache_bytes.saturating_add(extra) <= self.scene_bytes {
            return true;
        }
        let (visible, margin): (HashSet<TileKey>, HashSet<TileKey>) =
            self.view.as_ref().map_or_else(Default::default, |v| {
                let (a, b) = v.wanted.split_at(v.visible);
                (a.iter().copied().collect(), b.iter().copied().collect())
            });
        let generation = self.source.as_ref().map_or(0, |s| s.generation());
        let shapes = self
            .view
            .as_ref()
            .map_or_else(Vec::new, |v| v.shapes.clone());
        let text_level = self.text_level;
        let rank_of = |k: &CacheKey| -> u8 {
            if !shapes
                .iter()
                .any(|&s| k.shape == tile_shape(s, k.key, text_level))
            {
                0
            } else if k.generation < generation {
                1
            } else if visible.contains(&k.key) {
                4
            } else if margin.contains(&k.key) {
                3
            } else {
                2
            }
        };
        let mut order: Vec<(u8, u64, CacheKey)> = self
            .cache
            .iter()
            .map(|(k, e)| (rank_of(k), e.used, *k))
            .filter(|&(r, ..)| r < rank)
            .collect();
        order.sort_by_key(|&(r, used, _)| (r, used));
        for (_, _, k) in order {
            if self.cache_bytes.saturating_add(extra) <= self.scene_bytes {
                break;
            }
            if let Some(e) = self.cache.remove(&k) {
                self.cache_bytes -= e.bytes;
                self.completed.retain(|s| !Arc::ptr_eq(s, &e.scene));
            }
        }
        self.cache_bytes.saturating_add(extra) <= self.scene_bytes
    }

    /// The next tile to ask for, and whether it must run alone.
    fn pick(&self) -> Option<(CacheKey, bool)> {
        if self.shutdown || self.solo || self.inflight.len() >= self.worker_target {
            return None;
        }
        let (src, view) = (self.source.as_ref()?, self.view.as_ref()?);
        self.sizing.as_ref()?;
        let generation = src.generation();
        let mut alone = None;
        let (visible, margin) = view.wanted.split_at(view.visible);
        for ring in [visible, margin] {
            for stale in [false, true] {
                for &shape in &view.shapes {
                    let shaped = |key: TileKey| tile_shape(shape, key, self.text_level);
                    let have: HashSet<TileKey> = self
                        .cache
                        .keys()
                        .filter(|k| k.shape == shaped(k.key))
                        .map(|k| k.key)
                        .collect();
                    // A tile whose older answer is still being worked out waits for it: it may
                    // be reusable.
                    let busy: HashSet<TileKey> = self
                        .inflight
                        .keys()
                        .filter(|k| k.shape == shaped(k.key) && k.generation < generation)
                        .map(|k| k.key)
                        .collect();
                    for &key in ring {
                        if have.contains(&key) != stale || busy.contains(&key) {
                            continue;
                        }
                        let ck = CacheKey {
                            generation,
                            shape: shaped(key),
                            key,
                        };
                        if self.cache.contains_key(&ck)
                            || self.inflight.contains_key(&ck)
                            || self.failed.contains(&ck)
                            || self.skipped.contains(&ck)
                        {
                            continue;
                        }
                        if self.deferred.contains(&ck) {
                            alone.get_or_insert(ck);
                            continue;
                        }
                        return Some((ck, false));
                    }
                }
            }
        }
        alone
            .filter(|_| self.inflight.is_empty())
            .map(|ck| (ck, true))
    }
}

// ---------------------------------------------------------------------------------------
// The workers.
// ---------------------------------------------------------------------------------------

struct Job {
    key: CacheKey,
    epoch: u64,
    source: Arc<DataSource>,
    /// What the tile leaves out, when its shape names a filter.
    filter: Arc<ViewFilter>,
    slots: Arc<SlotTable>,
    layers: Arc<Vec<LayerKey>>,
    options: QueryOptions,
    cancel: CancelFlag,
    fault: bool,
    solo: bool,
    pool_limit: u64,
}

enum Outcome {
    Scene(Box<TileScene>),
    Cancelled,
    Failed(String),
    /// The query's own error, kept so that the window can say it in terms of the budget.
    Error(IndexError),
}

/// Frees a worker's slot however the worker ends, so that `ensure_workers` can start another.
struct WorkerExit {
    shared: Arc<Shared>,
    id: usize,
}

impl Drop for WorkerExit {
    fn drop(&mut self) {
        let mut st = lock(&self.shared.state);
        if let Some(r) = st.running.get_mut(self.id) {
            *r = false;
        }
    }
}

/// A job a worker has taken. However the worker leaves it, the job's bookkeeping is cleared: if
/// `settled` was not set (a panic outside the job's own `catch_unwind`), the tile counts as
/// failed. The job is dropped, and with it its handle on the source, before it stops counting
/// as running.
struct Running {
    shared: Arc<Shared>,
    job: Option<Job>,
    settled: bool,
}

impl Running {
    fn job(&self) -> &Job {
        self.job.as_ref().expect("a running job has its job")
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        if let (false, Some(job)) = (self.settled, &self.job) {
            let mut st = lock(&self.shared.state);
            if job.epoch == st.epoch {
                st.inflight.remove(&job.key);
                if job.solo {
                    st.solo = false;
                }
                st.fail(job.key, "a tile job stopped unexpectedly".to_string());
            }
        }
        drop(self.job.take());
        self.shared.running_jobs.fetch_sub(1, Ordering::AcqRel);
        self.shared.cv.notify_all();
    }
}

fn worker(shared: Arc<Shared>, id: usize) {
    let _exit = WorkerExit {
        shared: shared.clone(),
        id,
    };
    loop {
        let mut running = {
            let mut st = lock(&shared.state);
            loop {
                if st.shutdown || id >= st.worker_target {
                    return;
                }
                if let Some(job) = take_job(&mut st) {
                    shared.running_jobs.fetch_add(1, Ordering::AcqRel);
                    break Running {
                        shared: shared.clone(),
                        job: Some(job),
                        settled: false,
                    };
                }
                st = shared.cv.wait(st).unwrap_or_else(PoisonError::into_inner);
            }
        };
        let granted = AtomicU64::new(0);
        let started = Instant::now();
        let outcome = panic::catch_unwind(AssertUnwindSafe(|| {
            build_scene(&shared, running.job(), &granted)
        }))
        .unwrap_or_else(|p| Outcome::Failed(panic_message(&*p)));
        let granted = granted.load(Ordering::Acquire);
        shared.pool_used.fetch_sub(granted, Ordering::AcqRel);
        finish(&shared, running.job(), outcome, granted, started.elapsed());
        running.settled = true;
    }
}

fn take_job(st: &mut State) -> Option<Job> {
    let (ck, solo) = st.pick()?;
    let source = st.source.clone()?;
    let options = st.sizing?.options;
    let cancel = CancelFlag::new();
    st.inflight.insert(ck, cancel.clone());
    st.solo = solo;
    st.stats.requested += 1;
    let filter = st
        .view
        .as_ref()
        .map_or_else(Arc::default, |v| v.filter.clone());
    Some(Job {
        key: ck,
        epoch: st.epoch,
        source,
        filter,
        slots: st.slots.clone(),
        layers: st.layers.clone(),
        options,
        cancel,
        fault: st.fault.contains(&ck.key),
        solo,
        pool_limit: st.pool_limit(solo),
    })
}

fn panic_message(p: &(dyn std::any::Any + Send)) -> String {
    p.downcast_ref::<&str>()
        .map(|s| (*s).to_string())
        .or_else(|| p.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "a tile job panicked".to_string())
}

/// The query of one tile: the tile and `reach` pixels around it (the scene's
/// [`SlotTable::reach`]: one, or as far as the widest outline reaches), flat, at the tile's level
/// of detail, asking for what `shape` asks. `None` for a tile wholly outside the coordinate range.
pub(crate) fn tile_query(shape: QueryShape, key: TileKey, reach: u32) -> Option<Query> {
    let rect = tile_rect(key)?;
    let pixel = i64::try_from(min_feature(key.level)).unwrap_or(i64::MAX);
    Some(Query {
        top: shape.top,
        transform: Transform::IDENTITY,
        region: Some(grown(rect, pixel.saturating_mul(i64::from(reach.max(1))))),
        layers: LayerFilter::All,
        depth: shape.depth,
        min_feature: min_feature(key.level),
        form: ResultForm::Flat,
        texts: shape.texts,
    })
}

fn build_scene(shared: &Shared, job: &Job, granted: &AtomicU64) -> Outcome {
    let started = Instant::now();
    loop {
        let delay = Duration::from_millis(shared.delay_ms.load(Ordering::Acquire));
        if started.elapsed() >= delay {
            break;
        }
        if job.cancel.is_cancelled() {
            return Outcome::Cancelled;
        }
        thread::sleep(Duration::from_millis(2));
    }
    if job.cancel.is_cancelled() {
        return Outcome::Cancelled;
    }
    assert!(!job.fault, "fault injected into tile {:?}", job.key.key);

    let charge = |n: u64| {
        let mut cur = shared.pool_used.load(Ordering::Acquire);
        loop {
            if cur.saturating_add(n) > job.pool_limit {
                return false;
            }
            match shared.pool_used.compare_exchange_weak(
                cur,
                cur + n,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => {
                    granted.fetch_add(n, Ordering::AcqRel);
                    return true;
                }
                Err(now) => cur = now,
            }
        }
    };
    let names = |cell: CellId| job.source.cell_name(cell);
    let mut builder = SceneBuilder::new(job.key.key, job.key.generation, &job.slots, &charge);
    builder.set_names(&names);
    let Some(q) = tile_query(job.key.shape, job.key.key, job.slots.reach()) else {
        // A tile wholly outside the coordinate range holds nothing.
        return Outcome::Scene(Box::new(builder.finish()));
    };
    let result = {
        let mut sink = |e: QueryEvent| {
            if job.cancel.is_cancelled() {
                Control::Stop
            } else {
                builder.event(&e)
            }
        };
        let (hidden, context) = job.filter.of_shape(&job.key.shape);
        job.source
            .query_in(&q, &job.options, &job.cancel, hidden, context, &mut sink)
    };
    match result {
        Err(e) => Outcome::Error(e),
        Ok(stats) => {
            if job.cancel.is_cancelled() || stats.stats.cancelled {
                return Outcome::Cancelled;
            }
            builder.set_deps(stats.deps);
            Outcome::Scene(Box::new(builder.finish()))
        }
    }
}

fn finish(shared: &Shared, job: &Job, outcome: Outcome, charged: u64, took: Duration) {
    let mut st = lock(&shared.state);
    if job.epoch != st.epoch {
        // Another document's: nothing of it is kept, and its bookkeeping is gone with it.
        return;
    }
    st.inflight.remove(&job.key);
    if job.solo {
        st.solo = false;
    }
    match outcome {
        Outcome::Cancelled => st.stats.cancelled += 1,
        Outcome::Failed(message) => st.fail(job.key, message),
        Outcome::Error(e) => {
            st.fail(job.key, e.to_string());
            st.last_error = Some(Arc::new(e));
        }
        Outcome::Scene(scene) => {
            if charged > st.worst_charge {
                st.worst_charge = charged;
                st.worker_target = st.target_workers().min(st.worker_target).max(1);
            }
            if scene.over_budget {
                if job.solo {
                    st.note_short(charged);
                    st.fail(
                        job.key,
                        "the scene does not fit the memory for queries even alone".to_string(),
                    );
                } else {
                    st.deferred.insert(job.key);
                }
            } else {
                st.latencies.push_back(took.as_secs_f64() * 1000.0);
                if st.latencies.len() > LATENCY_WINDOW {
                    st.latencies.pop_front();
                }
                st.store(job.key, *scene, &job.layers);
            }
        }
    }
    st.prune_layer_lists();
}

impl State {
    fn fail(&mut self, ck: CacheKey, message: String) {
        self.stats.failed += 1;
        self.failed.insert(ck);
        self.last_failure = Some(message);
        self.last_error = None;
    }

    /// Puts a finished scene in the cache. A scene of an older generation whose `deps` still
    /// hold in the current preview, and whose layers the current ones extend, moves to the
    /// current generation at once.
    fn store(&mut self, mut ck: CacheKey, scene: TileScene, made_with: &Arc<Vec<LayerKey>>) {
        let mut scene = Arc::new(scene);
        let current = self.source.clone();
        let mut retained = false;
        if let Some(src) = current.as_ref().filter(|s| ck.generation < s.generation())
            && !src.is_indexed()
            && self.layers.starts_with(made_with)
            && scene.deps.as_deref().is_some_and(|d| src.unchanged(d))
        {
            Arc::make_mut(&mut scene).generation = src.generation();
            ck.generation = src.generation();
            retained = true;
        }
        let bytes = scene.bytes();
        if bytes > self.scene_bytes {
            self.fail(
                ck,
                format!("a scene of {bytes} bytes does not fit the cache"),
            );
            return;
        }
        // A newer or equal scene of the same tile makes this one useless.
        let newer = self
            .cache
            .keys()
            .any(|k| k.shape == ck.shape && k.key == ck.key && k.generation >= ck.generation);
        if newer {
            return;
        }
        let stale: Vec<CacheKey> = self
            .cache
            .keys()
            .filter(|k| k.shape == ck.shape && k.key == ck.key && k.generation < ck.generation)
            .copied()
            .collect();
        for k in stale {
            if let Some(e) = self.cache.remove(&k) {
                self.cache_bytes -= e.bytes;
                self.completed.retain(|s| !Arc::ptr_eq(s, &e.scene));
            }
        }
        let rank = self.rank(&ck);
        if !self.make_room(bytes, rank) {
            // Not a fault of the tile: it is asked for again when the view moves.
            self.stats.skipped += 1;
            self.skipped.insert(ck);
            return;
        }
        if retained {
            self.stats.retained += 1;
        } else {
            self.stats.completed += 1;
        }
        self.tick += 1;
        self.cache_bytes += bytes;
        self.completed.push(scene.clone());
        self.cache.insert(
            ck,
            Entry {
                scene,
                made_with: made_with.clone(),
                bytes,
                used: self.tick,
            },
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tile_query_keeps_the_shape_it_is_given() {
        let shape = QueryShape {
            top: CellId(3),
            depth: 7,
            texts: false,
            filter: 0,
            pass: None,
        };
        let key = TileKey {
            level: 0,
            ix: 0,
            iy: 0,
        };
        let q = tile_query(shape, key, 1).unwrap();
        let px = i64::try_from(min_feature(key.level)).unwrap();
        let r = tile_rect(key).unwrap();
        assert_eq!(
            q.region,
            Some(Rect {
                min: Point::new(r.min.x - px, r.min.y - px),
                max: Point::new(r.max.x + px, r.max.y + px),
            })
        );
        assert_eq!(
            (q.top, q.depth, q.texts, q.min_feature),
            (CellId(3), 7, false, min_feature(key.level))
        );
        assert!(matches!(q.form, ResultForm::Flat) && matches!(q.layers, LayerFilter::All));
        assert_eq!(q.transform, Transform::IDENTITY);
        // The same key asked for texts still gets them.
        let with = QueryShape {
            texts: true,
            ..shape
        };
        assert!(tile_query(with, key, 1).unwrap().texts);
        // An outline reaching further takes in as many pixels more.
        let wide = tile_query(shape, key, 9).unwrap();
        assert_eq!(
            wide.region,
            Some(Rect {
                min: Point::new(r.min.x - 9 * px, r.min.y - 9 * px),
                max: Point::new(r.max.x + 9 * px, r.max.y + 9 * px),
            })
        );
    }
}
