// SPDX-License-Identifier: MIT OR Apache-2.0
//! The cell panel: the top cell, the tree under it, the levels shown, the cell search and the
//! placement search, and the budget notices of the status bar.
//!
//! The tree, the searches and the placement search are checked on their own first (no GPU), with
//! their answers compared with flat queries of the index; then in the window, under
//! `egui_kittest`, with the harness `tests/app.rs` uses (one device for the binary, taken in
//! turns). Waits are until-style with a ceiling.
use std::collections::BTreeSet;
use std::fs;
use std::panic::catch_unwind;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use eframe::egui;
use eframe::egui_wgpu::{self, RenderState};
use egui_kittest::Harness;
use egui_kittest::kittest::{NodeT, Queryable};
use egui_kittest::wgpu::{WgpuTestRenderer, create_render_state, default_wgpu_setup};
use rectilis_fixtures::{
    LONG_EXPLICIT, cases, cell_chain_oasis, flat_placements_oasis, library_bytes, many_cells_oasis,
    named_layers_oasis, placements_oasis, transforms_oasis,
};
use rectilis_geom::Rect;
use rectilis_index::model::{CancelFlag, CellId, Control, LayerKey};
use rectilis_index::placements::{
    FindEnd, FindLimits, INSTANCE_LIMIT, PAGE_SIZE, Placed, PlacementSearch,
};
use rectilis_index::qcache::QueryCache;
use rectilis_index::query::{LayerFilter, MAX_WALK_DEPTH, Query, QueryEvent, QueryOptions};
use rectilis_index::skeleton::{Skeleton, SkeletonOptions};
use rectilis_index::store::IndexLock;
use rectilis_index::{ErrorCode, Index, IndexError, IndexOptions, open_or_build};
use rectilis_viewer::app::{BACKGROUND, FIT_MARGIN, ViewerApp, ViewerArgs};
use rectilis_viewer::budget::ViewerBudget;
use rectilis_viewer::camera::Camera;
use rectilis_viewer::document::{DocState, explain_error};
use rectilis_viewer::scheduler::TileScheduler;
use rectilis_viewer::source::DataSource;
use rectilis_viewer::still::render_still_with;
use rectilis_viewer::ui::cells::{
    CellsPanel, DepthStep, MAX_CHILDREN, MAX_LEVELS, TreeRow, levels_text, step_depth,
};
use rectilis_viewer::ui::commands::Command;
use rectilis_viewer::ui::search::{MATCH_LIMIT, SearchPanel, search_names};
use rectilis_viewer::ui::status::{
    budget_notice, never_fits_notice, tile_failure_text, window_notice,
};

const WAIT: Duration = Duration::from_secs(120);
const BUDGET: u64 = 1 << 30;

// ---------------------------------------------------------------------------------------
// Files and indexes.
// ---------------------------------------------------------------------------------------

fn scratch() -> tempfile::TempDir {
    tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap()
}

fn write(dir: &Path, name: &str, bytes: &[u8]) -> PathBuf {
    let path = dir.join(name);
    fs::write(&path, bytes).unwrap();
    path
}

fn gds_case(dir: &Path, name: &str) -> PathBuf {
    let case = cases()
        .into_iter()
        .find(|c| c.name == name)
        .expect("a fixture case");
    write(
        dir,
        &format!("{name}.gds"),
        &library_bytes(&case.library).unwrap(),
    )
}

fn index_of(path: &Path) -> Arc<Index> {
    let idx = path.with_extension("rctidx");
    let (index, _) =
        open_or_build(path, Some(&idx), &IndexOptions::default(), &mut |_| {}).expect("an index");
    Arc::new(index)
}

fn indexed(index: &Arc<Index>, generation: u64) -> DataSource {
    DataSource::Indexed {
        index: index.clone(),
        cache: Arc::new(QueryCache::new(16 << 20)),
        generation,
    }
}

fn cell(index: &Index, name: &str) -> CellId {
    index.cell_by_name(name).expect("a cell of that name")
}

fn limits() -> FindLimits {
    FindLimits::new(ViewerBudget::split(BUDGET).unwrap().queries)
}

/// The boxes of the shapes of `key` under `top`, every level down: the oracle for the placements
/// of a cell whose only shape is the one shape on `key`.
fn shape_boxes(index: &Index, top: CellId, key: LayerKey, max_depth: u32) -> Vec<Rect> {
    let q = Query {
        layers: LayerFilter::Only(vec![key]),
        texts: false,
        ..Query::flat(top)
    };
    let opts = QueryOptions {
        max_depth,
        ..QueryOptions::default()
    };
    let mut boxes = Vec::new();
    index
        .query(&q, &opts, &mut |e: QueryEvent| {
            if let QueryEvent::Shapes(b) = e {
                for k in 0..b.starts.len() {
                    let end = b.starts.get(k + 1).map_or(b.points.len(), |&e| e as usize);
                    let Some(pts) = b
                        .points
                        .get(b.starts[k] as usize..end)
                        .filter(|p| !p.is_empty())
                    else {
                        continue;
                    };
                    let mut r = Rect {
                        min: pts[0],
                        max: pts[0],
                    };
                    for p in pts {
                        r = r.union(&Rect { min: *p, max: *p });
                    }
                    boxes.push(r);
                }
            }
            Control::Continue
        })
        .expect("a query");
    boxes
}

fn sorted(boxes: impl IntoIterator<Item = Rect>) -> Vec<(i64, i64, i64, i64)> {
    let mut v: Vec<_> = boxes
        .into_iter()
        .map(|r| (r.min.x, r.min.y, r.max.x, r.max.y))
        .collect();
    v.sort_unstable();
    v
}

/// Every page of a placement search, with the end of each.
fn all_pages(
    index: &Index,
    top: CellId,
    target: CellId,
    limits: FindLimits,
) -> (Vec<Vec<Placed>>, Vec<FindEnd>, PlacementSearch) {
    let cancel = CancelFlag::new();
    let mut search = PlacementSearch::new(index, top, target, limits, &cancel).expect("a search");
    let (mut pages, mut ends) = (Vec::new(), Vec::new());
    loop {
        let page = search.next_page(index, &cancel).expect("a page");
        pages.push(page.found);
        ends.push(page.end);
        if page.end != FindEnd::Page {
            return (pages, ends, search);
        }
        assert!(pages.len() < 10_000, "the search does not end");
    }
}

// ---------------------------------------------------------------------------------------
// The device and the windows (as tests/app.rs and tests/layers.rs).
// ---------------------------------------------------------------------------------------

static TURN: Mutex<()> = Mutex::new(());
static BASE: OnceLock<Option<RenderState>> = OnceLock::new();

fn require(found: bool) {
    if !found {
        assert!(
            std::env::var("RECTILIS_REQUIRE_GPU").as_deref() != Ok("1"),
            "RECTILIS_REQUIRE_GPU=1 and no GPU adapter was found"
        );
        eprintln!("skipped: no GPU adapter");
    }
}

fn make_state() -> Option<RenderState> {
    catch_unwind(|| {
        create_render_state(
            default_wgpu_setup(),
            egui_wgpu::RendererOptions::PREDICTABLE,
        )
    })
    .ok()
}

fn shared_state() -> Option<(RenderState, MutexGuard<'static, ()>)> {
    let turn = TURN.lock().unwrap_or_else(PoisonError::into_inner);
    let base = BASE.get_or_init(make_state);
    require(base.is_some());
    let base = base.as_ref()?;
    let renderer = egui_wgpu::Renderer::new(
        &base.device,
        base.target_format,
        egui_wgpu::RendererOptions::PREDICTABLE,
    );
    let state = RenderState {
        renderer: Arc::new(egui::mutex::RwLock::new(renderer)),
        ..base.clone()
    };
    Some((state, turn))
}

struct Window {
    h: Harness<'static, ViewerApp>,
    rs: RenderState,
    _turn: MutexGuard<'static, ()>,
}

fn window(file: PathBuf, index: PathBuf) -> Option<Window> {
    window_sized(file, index, egui::vec2(1000.0, 700.0))
}

fn window_sized(file: PathBuf, index: PathBuf, size: egui::Vec2) -> Option<Window> {
    let (rs, turn) = shared_state()?;
    let args = ViewerArgs {
        file: Some(file),
        index: Some(index),
        budget: ViewerBudget::split(BUDGET).expect("the minimum budget"),
        threads: 2,
        lyp: None,
        view: None,
        views: None,
        findings: None,
        against: None,
    };
    let app = ViewerApp::with_render_state(args, &rs);
    let h = Harness::builder()
        .renderer(WgpuTestRenderer::from_render_state(rs.clone()))
        .with_size(size)
        .with_pixels_per_point(1.0)
        .with_render_every_step(true)
        .with_render_cursor(false)
        .build_ui_state(|ui, app: &mut ViewerApp| app.show(ui), app);
    Some(Window { h, rs, _turn: turn })
}

impl Window {
    fn app(&self) -> &ViewerApp {
        self.h.state()
    }

    fn app_mut(&mut self) -> &mut ViewerApp {
        self.h.state_mut()
    }

    fn until(&mut self, what: &str, done: impl Fn(&mut Harness<'static, ViewerApp>) -> bool) {
        let started = Instant::now();
        loop {
            self.h.step();
            if done(&mut self.h) {
                return;
            }
            assert!(
                started.elapsed() < WAIT,
                "gave up waiting for {what}; state {:?}, status {:?}",
                self.app().document_state(),
                self.app().status()
            );
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    /// Until the index is in use and every visible tile is drawn exactly.
    fn settle(&mut self) {
        self.until("a settled view", |h| {
            let app = h.state();
            matches!(app.document_state(), Some(DocState::Ready)) && app.settled()
        });
    }

    /// The canvas's RGB bytes.
    fn canvas(&mut self) -> Vec<u8> {
        let [left, top, width, height] = self.app().canvas_pixels().expect("a canvas");
        let image = self.h.render().expect("a picture");
        let mut out = Vec::new();
        for y in top..top + height {
            for x in left..left + width {
                out.extend_from_slice(&image.get_pixel(x, y).0[..3]);
            }
        }
        out
    }

    /// The still of the window's camera, source, shape and styles: what the canvas must show.
    fn still(&self) -> Vec<u8> {
        let app = self.app();
        let still = render_still_with(
            &self.rs.device,
            &self.rs.queue,
            app.error_sink(),
            app.source().unwrap(),
            &app.shape().unwrap(),
            app.camera(),
            app.styles(),
            BACKGROUND,
        )
        .expect("a still");
        still.chunks(4).flat_map(|p| p[..3].to_vec()).collect()
    }

    fn index(&self) -> Arc<Index> {
        match self.app().source() {
            Some(DataSource::Indexed { index, .. }) => index.clone(),
            other => panic!("not indexed: {other:?}"),
        }
    }

    fn panel(&self) -> &CellsPanel {
        self.app().cells_panel().expect("a cells panel")
    }
}

fn row_named<'a>(rows: &'a [TreeRow], name: &str) -> &'a TreeRow {
    rows.iter()
        .find(|r| r.name == name)
        .unwrap_or_else(|| panic!("no row {name} in {rows:?}"))
}

// ---------------------------------------------------------------------------------------
// The tree.
// ---------------------------------------------------------------------------------------

/// The tree lists each node's distinct children with their copies, opens a node only when asked
/// (from the stored child counts), shows at most `MAX_CHILDREN` children of a node and then how
/// many more there are; in the panel the rows are labelled so, and a click opens one.
#[test]
fn tree_lists_children_with_counts() {
    let dir = scratch();
    let index = index_of(&write(
        dir.path(),
        "named.oas",
        &named_layers_oasis().unwrap(),
    ));
    let src = indexed(&index, 1);
    let top = cell(&index, "TOP");
    let mut panel = CellsPanel::new(&ViewerBudget::split(BUDGET).unwrap());
    panel.set_source(&src, Some(top), u32::MAX);

    let rows = panel.tree_rows();
    assert_eq!(rows.len(), 2, "{rows:?}");
    assert_eq!(
        (rows[0].name.as_str(), rows[0].level, rows[0].open),
        ("TOP", 0, true)
    );
    let mid = row_named(&rows, "MID");
    assert_eq!(
        (mid.level, mid.copies, mid.open, mid.can_open),
        (1, 2, false, true)
    );
    assert_eq!(
        index.child_counts(top).unwrap(),
        vec![(cell(&index, "MID"), 2)]
    );

    panel.toggle(&src, mid.node);
    let rows = panel.tree_rows();
    let leaf = row_named(&rows, "LEAF");
    assert_eq!((leaf.level, leaf.copies, leaf.can_open), (2, 6, false));
    panel.toggle(&src, row_named(&rows, "MID").node);
    assert!(panel.tree_rows().iter().all(|r| r.name != "LEAF"));

    // More children than a node shows.
    let n = MAX_CHILDREN + 234;
    let many = index_of(&write(
        dir.path(),
        "many.oas",
        &many_cells_oasis(n).unwrap(),
    ));
    let src = indexed(&many, 1);
    panel.set_source(&src, Some(cell(&many, "TOP")), u32::MAX);
    let rows = panel.tree_rows();
    assert_eq!(rows.len(), 1 + MAX_CHILDREN + 1);
    assert!(
        rows[1..=MAX_CHILDREN]
            .iter()
            .all(|r| r.copies == 1 && r.level == 1)
    );
    let last = rows.last().unwrap();
    assert_eq!((last.more, last.cell), (234, None));
    assert_eq!(last.name, "… 234 more");

    // In the panel: labelled rows, and a click on a closed row opens it.
    let src = indexed(&index, 2);
    let mut panel = CellsPanel::new(&ViewerBudget::split(BUDGET).unwrap());
    panel.set_source(&src, Some(top), u32::MAX);
    let mut h = Harness::builder()
        .with_size(egui::vec2(400.0, 600.0))
        .build_ui_state(
            move |ui, p: &mut CellsPanel| {
                let _ = p.show(ui, Some(&src));
            },
            panel,
        );
    h.run();
    h.get_by_label("+ MID");
    h.get_by_label("×2");
    h.get_by_label("+ MID").click();
    h.run();
    h.get_by_label("- MID");
    h.get_by_label("· LEAF");
    h.get_by_label("×6");
}

/// A preview knows the children of the cells it has decoded only: the others are marked as not
/// read yet and cannot be opened, and the placement search waits for the index.
#[test]
fn preview_marks_undecoded_cells() {
    let dir = scratch();
    let path = write(dir.path(), "named.oas", &named_layers_oasis().unwrap());
    let skeleton =
        Arc::new(Skeleton::open(&path, &SkeletonOptions::default()).expect("a skeleton"));
    let preview = |generation| DataSource::Preview {
        snapshot: skeleton.snapshot(),
        skeleton: skeleton.clone(),
        generation,
    };
    let src = preview(1);
    let top = src.cell_by_name("TOP").unwrap();
    let mut panel = CellsPanel::new(&ViewerBudget::split(BUDGET).unwrap());
    panel.set_source(&src, Some(top), u32::MAX);
    let rows = panel.tree_rows();
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert!(!rows[0].decoded && !rows[0].can_open, "{rows:?}");
    assert_eq!(rows[0].label(), "TOP (not read yet)");
    assert!(!panel.search().find_allowed());
    // Before anything is decoded every cell is a top, and the selector lists them all.
    assert_eq!(panel.tops().len(), 3);

    skeleton
        .prepass(&CancelFlag::new(), &mut |_| {})
        .expect("a prepass");
    let src = preview(2);
    panel.set_source(&src, Some(top), u32::MAX);
    let rows = panel.tree_rows();
    assert!(rows[0].decoded && rows[0].open);
    let mid = row_named(&rows, "MID");
    assert!(mid.decoded && mid.can_open);
    assert_eq!(mid.label(), "MID");
    panel.toggle(&src, mid.node);
    let rows = panel.tree_rows();
    assert_eq!(row_named(&rows, "LEAF").copies, 6);
    assert!(!panel.search().find_allowed());
    assert!(panel.search().find_text().contains("index"));

    // The panel shows the mark and disables the placement search.
    let mut h = Harness::builder()
        .with_size(egui::vec2(400.0, 600.0))
        .build_ui_state(
            move |ui, p: &mut CellsPanel| {
                let _ = p.show(ui, Some(&src));
            },
            panel,
        );
    h.run();
    h.get_by_label("- TOP");
}

// ---------------------------------------------------------------------------------------
// The cell search.
// ---------------------------------------------------------------------------------------

/// The search finds every cell whose name holds the text, ignoring case, in an index and in a
/// preview; it shows the first `MATCH_LIMIT` by name and says how many there are in all.
#[test]
fn search_finds_substring_case_insensitively() {
    let dir = scratch();
    let n = 1_500;
    let path = write(dir.path(), "many.oas", &many_cells_oasis(n).unwrap());
    let index = index_of(&path);
    let skeleton = Arc::new(Skeleton::open(&path, &SkeletonOptions::default()).unwrap());
    let preview = DataSource::Preview {
        snapshot: skeleton.snapshot(),
        skeleton: skeleton.clone(),
        generation: 1,
    };
    let cancel = CancelFlag::new();
    for src in [indexed(&index, 1), preview] {
        let mux = search_names(&src, "mUX", MATCH_LIMIT, &cancel).expect("not cancelled");
        let want: Vec<String> = (0..n)
            .step_by(100)
            .map(|i| format!("MuxCell_{i:06}"))
            .collect();
        assert_eq!(mux.total, want.len() as u64);
        let names: Vec<&str> = mux.matches.iter().map(|m| m.name.as_str()).collect();
        assert_eq!(names, want.iter().map(String::as_str).collect::<Vec<_>>());
        for m in &mux.matches {
            assert_eq!(src.cell_name(m.cell).as_deref(), Some(m.name.as_str()));
        }

        let some = search_names(&src, "block_00012", MATCH_LIMIT, &cancel).unwrap();
        let names: Vec<&str> = some.matches.iter().map(|m| m.name.as_str()).collect();
        let want: Vec<String> = (120..130).map(|i| format!("Block_{i:06}")).collect();
        assert_eq!(names, want.iter().map(String::as_str).collect::<Vec<_>>());

        // Over the limit: the first by name, and the whole count.
        let blocks = search_names(&src, "BLOCK", MATCH_LIMIT, &cancel).unwrap();
        assert_eq!(blocks.total, (n - n.div_ceil(100)) as u64);
        assert_eq!(blocks.matches.len(), MATCH_LIMIT);
        let mut all: Vec<String> = (0..n)
            .filter(|i| !i.is_multiple_of(100))
            .map(|i| format!("Block_{i:06}"))
            .collect();
        all.sort();
        all.truncate(MATCH_LIMIT);
        let names: Vec<&str> = blocks.matches.iter().map(|m| m.name.as_str()).collect();
        assert_eq!(names, all.iter().map(String::as_str).collect::<Vec<_>>());

        assert_eq!(
            search_names(&src, "nothing", MATCH_LIMIT, &cancel)
                .unwrap()
                .total,
            0
        );
    }
    assert_eq!(MATCH_LIMIT, 1_000);
    let cancelled = CancelFlag::new();
    cancelled.cancel();
    assert!(search_names(&indexed(&index, 1), "mux", MATCH_LIMIT, &cancelled).is_none());
}

/// A search, and the results of one, belong to one source: a new source drops what was under
/// way and what was found (the next search is of the new source), and a new top drops the
/// placements found under the old one. Nothing of before is shown.
#[test]
fn stale_results_are_never_shown() {
    let dir = scratch();
    let index = index_of(&write(
        dir.path(),
        "places.oas",
        &placements_oasis().unwrap(),
    ));
    let budget = ViewerBudget::split(BUDGET).unwrap();
    let mut search = SearchPanel::new(&budget);
    let top = cell(&index, "TOP");
    search.set_source(&indexed(&index, 1), Some(top));
    search.set_delay(Duration::from_secs(30));
    search.search("leaf");
    assert!(search.searching());
    // A new source while the search waits: it is dropped, and the search runs again for the new.
    search.set_delay(Duration::ZERO);
    search.set_source(&indexed(&index, 2), Some(top));
    let started = Instant::now();
    while search.searching() {
        search.poll();
        assert!(started.elapsed() < WAIT);
        std::thread::sleep(Duration::from_millis(2));
    }
    let found = search.matches().expect("results");
    assert_eq!(search.matches_generation(), Some(2));
    assert_eq!(found.matches.len(), 1);

    // Placements under one top are dropped with a new top.
    search.find(cell(&index, "LEAF"));
    let started = Instant::now();
    while search.finding() {
        search.poll();
        assert!(started.elapsed() < WAIT);
        std::thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(search.placements().len(), PAGE_SIZE);
    search.set_source(&indexed(&index, 2), Some(cell(&index, "MID")));
    assert!(search.placements().is_empty());
    assert!(!search.finding());
    // And with a new source.
    search.find(cell(&index, "LEAF"));
    search.set_source(&indexed(&index, 3), Some(cell(&index, "MID")));
    assert!(!search.finding());
    assert!(search.placements().is_empty());
}

/// The search runs on a worker: with many cells, and with the search held up on purpose, the
/// window's frames keep coming and stay short; the first `MATCH_LIMIT` matches are then listed
/// without slowing the frames either.
#[test]
fn search_on_many_cells_stays_responsive() {
    let dir = scratch();
    let n = 100_000;
    let path = write(dir.path(), "many.oas", &many_cells_oasis(n).unwrap());
    let Some(mut w) = window(path, dir.path().join("many.rctidx")) else {
        return;
    };
    w.settle();
    // What the search costs when it is run where the frame is: the frames must not pay it.
    let cancel = CancelFlag::new();
    let src = w.app().source().unwrap().clone();
    let t = Instant::now();
    let direct = search_names(&src, "mux", MATCH_LIMIT, &cancel).unwrap();
    let direct_time = t.elapsed();
    assert_eq!(direct.total, (n / 100) as u64);
    drop(src);

    let hold = Duration::from_millis(600);
    w.app_mut().search_panel_mut().unwrap().set_delay(hold);
    w.h.get_by_label("Find cell").click();
    w.h.step();
    w.h.get_by_label("Find cell").type_text("mux");
    let started = Instant::now();
    let mut frames = Vec::new();
    loop {
        let t = Instant::now();
        w.h.step();
        frames.push(t.elapsed());
        let panel = w.app().cells_panel().unwrap();
        if panel.search().matches().is_some_and(|m| m.total > 0) && !panel.search().searching() {
            break;
        }
        assert!(started.elapsed() < WAIT, "the search did not end");
    }
    let waited = started.elapsed();
    let worst = frames.iter().max().copied().unwrap_or_default();
    eprintln!(
        "search of {n} names: {direct_time:?} on its own; {} frames in {waited:?}, worst {worst:?}",
        frames.len()
    );
    assert!(waited >= hold, "the results came before the hold ended");
    assert!(frames.len() >= 5, "the frames stopped while the search ran");
    let frame_limit = Duration::from_millis(if cfg!(debug_assertions) { 400 } else { 150 });
    assert!(worst < frame_limit, "a frame took {worst:?}");
    assert!(worst < hold, "a frame waited for the search");

    let found = w.panel().search().matches().unwrap().clone();
    assert_eq!(found, direct);
    assert_eq!(found.matches.len(), MATCH_LIMIT.min(n / 100));
    // Listing them costs the frames nothing much.
    let mut after = Duration::ZERO;
    for _ in 0..10 {
        let t = Instant::now();
        w.h.step();
        after = after.max(t.elapsed());
    }
    assert!(
        after < frame_limit,
        "a frame with the results took {after:?}"
    );
    w.h.get_by_label("MuxCell_000000");
}

// ---------------------------------------------------------------------------------------
// The placement search.
// ---------------------------------------------------------------------------------------

/// In `deep_hierarchy` (a chain of 40), every cell is found at its one placement under `L00`,
/// with the box the flat query draws its rectangle at; `L03`, three levels down, is the brief's
/// case. In `placements_oasis`, `LEAF` is found at all its 421 placements, through a grid of
/// `MID` and turned and mirrored copies, at the boxes a flat query gives its rectangles.
#[test]
fn find_placements_reaches_deep_cells() {
    let dir = scratch();
    let index = index_of(&gds_case(dir.path(), "deep_hierarchy"));
    let top = cell(&index, "L00");
    for level in 1..40u64 {
        let target = cell(&index, &format!("L{level:02}"));
        let (pages, ends, search) = all_pages(&index, top, target, limits());
        assert_eq!(ends, vec![FindEnd::Done]);
        let found: Vec<Placed> = pages.concat();
        assert_eq!(found.len(), 1, "L{level:02}");
        // The cell's own rectangle is (0, 0)-(20, 10) on layer `level`, its only one there.
        let own = Rect {
            min: rectilis_geom::Point::new(0, 0),
            max: rectilis_geom::Point::new(20, 10),
        };
        let want = shape_boxes(
            &index,
            top,
            LayerKey {
                layer: level,
                datatype: 0,
            },
            64,
        );
        assert_eq!(want.len(), 1);
        assert_eq!(
            found[0].transform.apply_rect(&own),
            Some(want[0]),
            "L{level:02}"
        );
        let bbox = index.cell(target).unwrap().bbox.unwrap();
        assert_eq!(found[0].bbox, found[0].transform.apply_rect(&bbox));
        assert_eq!(search.found(), 1);
        assert!(search.instances() >= level);
    }

    let index = index_of(&write(
        dir.path(),
        "places.oas",
        &placements_oasis().unwrap(),
    ));
    let top = cell(&index, "TOP");
    let (pages, _, search) = all_pages(&index, top, cell(&index, "LEAF"), limits());
    let found: Vec<Placed> = pages.concat();
    let want = shape_boxes(
        &index,
        top,
        LayerKey {
            layer: 9,
            datatype: 0,
        },
        64,
    );
    assert_eq!(want.len(), 421);
    assert_eq!(sorted(found.iter().map(|p| p.bbox.unwrap())), sorted(want));
    assert_eq!(search.found(), 421);
    // MID's 60 offsets and LEAF's 421; the 2,500 copies of OTHER, which holds no LEAF, are
    // never walked.
    assert_eq!(search.instances(), 60 + 421);
    // The top itself is found once, where it is.
    let (pages, _, _) = all_pages(&index, top, top, limits());
    assert_eq!(pages.concat().len(), 1);
    assert_eq!(pages[0][0].bbox, index.cell(top).unwrap().bbox);
    // A cell not under the top is found nowhere.
    let (pages, ends, _) = all_pages(&index, top, cell(&index, "SPARE"), limits());
    assert!(pages.concat().is_empty());
    assert_eq!(ends, vec![FindEnd::Done]);
}

/// Pages hold `PAGE_SIZE` results and the next resumes where the last stopped: no placement is
/// given twice or left out, and the last page says the search is done.
#[test]
fn find_placements_pages() {
    let dir = scratch();
    let index = index_of(&write(
        dir.path(),
        "places.oas",
        &placements_oasis().unwrap(),
    ));
    let top = cell(&index, "TOP");
    let (pages, ends, search) = all_pages(&index, top, cell(&index, "LEAF"), limits());
    assert_eq!(PAGE_SIZE, 100);
    let sizes: Vec<usize> = pages.iter().map(Vec::len).collect();
    assert_eq!(sizes, vec![100, 100, 100, 100, 21]);
    assert_eq!(
        ends,
        vec![
            FindEnd::Page,
            FindEnd::Page,
            FindEnd::Page,
            FindEnd::Page,
            FindEnd::Done
        ]
    );
    let all: Vec<Rect> = pages.concat().iter().map(|p| p.bbox.unwrap()).collect();
    let distinct: BTreeSet<_> = sorted(all.clone()).into_iter().collect();
    assert_eq!(distinct.len(), 421, "a placement was given twice");
    assert!(search.is_finished());
    // A smaller page and a tight memory allowance (the bitsets and room for a handful of stack
    // entries, so that a cell entry takes one or two instances at a time) give the same
    // placements in the same order.
    let bits = 2 * u64::from(index.cell_count()).div_ceil(64) * 8;
    let tight = FindLimits {
        page: 7,
        memory: bits + 1_000,
        ..limits()
    };
    let (small, _, _) = all_pages(&index, top, cell(&index, "LEAF"), tight);
    let again: Vec<Rect> = small.concat().iter().map(|p| p.bbox.unwrap()).collect();
    assert_eq!(again, all);
    assert!(small.iter().all(|p| p.len() <= 7));
}

/// The descent stops after the limit of instances visited and says so, whatever page it is on;
/// the window's limit is 10 million and the panel says it.
#[test]
fn find_placements_respects_instance_limit() {
    let dir = scratch();
    let index = index_of(&write(
        dir.path(),
        "places.oas",
        &placements_oasis().unwrap(),
    ));
    let top = cell(&index, "TOP");
    let small = FindLimits {
        instances: 150,
        ..limits()
    };
    let (pages, ends, search) = all_pages(&index, top, cell(&index, "LEAF"), small);
    assert_eq!(ends.last(), Some(&FindEnd::InstanceLimit));
    assert_eq!(search.instances(), 150);
    let found = pages.concat().len() as u64;
    assert!(found > 0 && found < 150, "{found}");
    assert!(search.is_finished());
    assert_eq!(INSTANCE_LIMIT, 10_000_000);
    assert_eq!(limits().instances, INSTANCE_LIMIT);

    let mut panel = SearchPanel::new(&ViewerBudget::split(BUDGET).unwrap());
    panel.set_source(&indexed(&index, 1), Some(top));
    assert!(
        panel.find_text().contains("10,000,000"),
        "{}",
        panel.find_text()
    );
    panel.set_limits(small);
    panel.find(cell(&index, "LEAF"));
    let started = Instant::now();
    loop {
        panel.poll();
        if !panel.finding() {
            if panel.can_find_more() {
                panel.more();
            } else {
                break;
            }
        }
        assert!(started.elapsed() < WAIT);
        std::thread::sleep(Duration::from_millis(2));
    }
    assert!(
        panel.find_text().contains("stopped after 150 instances"),
        "{}",
        panel.find_text()
    );
    assert_eq!(panel.placements().len() as u64, found);
}

/// The descent is iterative: on a 2 MiB thread, in debug and release, it reaches the bottom of
/// the 40-level fixture and of a chain at `MAX_WALK_DEPTH`.
#[test]
fn find_placements_fits_2_mib() {
    let dir = scratch();
    let deep = index_of(&gds_case(dir.path(), "deep_hierarchy"));
    let levels = MAX_WALK_DEPTH as usize;
    let chain = index_of(&write(
        dir.path(),
        "chain.oas",
        &cell_chain_oasis(levels).unwrap(),
    ));
    let want = shape_boxes(
        &chain,
        cell(&chain, "C0"),
        LayerKey {
            layer: 2,
            datatype: 0,
        },
        MAX_WALK_DEPTH,
    );
    assert_eq!(want.len(), 1);
    let found = std::thread::Builder::new()
        .stack_size(2 << 20)
        .spawn(move || {
            let a = all_pages(&deep, cell(&deep, "L00"), cell(&deep, "L39"), limits()).0;
            let last = format!("C{}", levels - 1);
            let b = all_pages(&chain, cell(&chain, "C0"), cell(&chain, &last), limits()).0;
            let own = Rect {
                min: rectilis_geom::Point::new(0, 0),
                max: rectilis_geom::Point::new(20, 10),
            };
            let b: Vec<Option<Rect>> = b
                .concat()
                .iter()
                .map(|p| p.transform.apply_rect(&own))
                .collect();
            (a.concat().len(), b)
        })
        .unwrap()
        .join()
        .expect("no stack overflow");
    assert_eq!(found.0, 1);
    assert_eq!(found.1, vec![Some(want[0])]);
}

// ---------------------------------------------------------------------------------------
// The window.
// ---------------------------------------------------------------------------------------

/// "Show as top" makes a cell the top: the tiles are asked for again with it, the view fits it,
/// the layer counts are of it, and the user's colours stay.
#[test]
fn show_as_top_changes_view() {
    let dir = scratch();
    let path = write(dir.path(), "places.oas", &placements_oasis().unwrap());
    let Some(mut w) = window(path, dir.path().join("places.rctidx")) else {
        return;
    };
    w.settle();
    let index = w.index();
    let (top, mid) = (cell(&index, "TOP"), cell(&index, "MID"));
    assert_eq!(w.app().shape().unwrap().top, top);
    let leaf_key = LayerKey {
        layer: 9,
        datatype: 0,
    };
    w.app_mut().set_layer_colour(leaf_key, [255, 255, 255]);
    // A .lyp names and colours OTHER's layer; that holds across the top change too.
    let lyp = dir.path().join("other.lyp");
    fs::write(
        &lyp,
        "<layer-properties><properties><fill-color>#123456</fill-color>\
         <name>OTHERS</name><source>1/0</source></properties></layer-properties>",
    )
    .unwrap();
    w.app_mut().load_lyp(&lyp);
    assert_eq!(w.app().lyp_error(), None);
    let other_key = LayerKey {
        layer: 1,
        datatype: 0,
    };
    let requested = w.app().scheduler_stats().requested;

    w.h.get_by_label("Show MID as top").click();
    w.settle();
    let shape = w.app().shape().unwrap();
    assert_eq!((shape.top, shape.depth), (mid, u32::MAX));
    assert!(w.app().scheduler_stats().requested > requested);
    let mut fitted = Camera::new((0, 0), 1.0, w.app().camera().size());
    fitted.fit(index.cell(mid).unwrap().bbox.unwrap(), FIT_MARGIN);
    assert_eq!(w.app().camera(), &fitted);
    let slot = w
        .app()
        .layer_panel()
        .unwrap()
        .rows()
        .iter()
        .position(|r| r.key == leaf_key)
        .unwrap();
    assert_eq!(w.app().styles().colour(slot), [255, 255, 255]);
    let other = w
        .app()
        .layer_panel()
        .unwrap()
        .rows()
        .iter()
        .position(|r| r.key == other_key)
        .unwrap();
    let style = w.app().styles().get(other).unwrap();
    assert_eq!(
        (style.colour, style.name.as_deref()),
        ([0x12, 0x34, 0x56], Some("OTHERS"))
    );
    w.until("the counts of MID", |h| {
        h.state().layer_panel().unwrap().rows()[slot].count
            == rectilis_viewer::ui::layers::LayerCount::Known(7)
    });
    w.settle();
    assert_eq!(w.canvas(), w.still());
    assert_eq!(w.panel().tree_rows()[0].name, "MID");

    // The selector puts the largest top back.
    w.app_mut().show_as_top(top);
    w.settle();
    assert_eq!(w.app().shape().unwrap().top, top);
    assert_eq!(w.canvas(), w.still());
}

/// "Levels shown" 0 draws the top's own shapes and outlines of what it places, nothing of the
/// cells below; every level draws them too.
#[test]
fn depth_zero_draws_only_top_shapes() {
    let dir = scratch();
    let path = write(dir.path(), "named.oas", &named_layers_oasis().unwrap());
    let Some(mut w) = window(path, dir.path().join("named.rctidx")) else {
        return;
    };
    w.settle();
    let key = |layer| LayerKey { layer, datatype: 0 };
    // 2/0 is drawn only by LEAF, two levels down; 3/0 only by TOP itself.
    let only = |w: &mut Window, keep: Option<u64>| {
        for l in [1, 2, 3] {
            w.app_mut().set_layer_visible(key(l), Some(l) == keep);
        }
        w.h.step();
        w.settle();
        w.canvas()
    };
    let all_none = only(&mut w, None);
    let all_two = only(&mut w, Some(2));
    assert_ne!(all_two, all_none, "LEAF's layer is drawn at every level");

    w.h.get_by_label("All levels").click();
    w.h.step();
    w.app_mut().set_depth(0);
    w.settle();
    assert_eq!(w.app().shape().unwrap().depth, 0);
    let zero_none = only(&mut w, None);
    let zero_two = only(&mut w, Some(2));
    let zero_three = only(&mut w, Some(3));
    assert_eq!(
        zero_two, zero_none,
        "a shape below the top was drawn at depth 0"
    );
    assert_ne!(zero_three, zero_none, "the top's own shape was not drawn");
    // The MIDs are depth-cut boxes, named over the canvas where they are large enough; a still
    // draws no text, so the two are compared where the boxes are too small for their names.
    let names: Vec<&str> = w.app().labels().iter().map(|l| l.text.as_str()).collect();
    assert_eq!(names, ["MID", "MID"]);
    for _ in 0..5 {
        w.app_mut().run(Command::ZoomOut);
    }
    w.settle();
    assert!(w.app().labels().is_empty(), "{:?}", w.app().labels());
    assert_eq!(w.canvas(), w.still());
    // The depth stays with the top when the user picks another one.
    let mid = w.index().cell_by_name("MID").unwrap();
    w.app_mut().show_as_top(mid);
    w.settle();
    assert_eq!(w.app().shape().unwrap().depth, 0);
}

/// With several tops the selector lists every one, the largest first, and picking one shows it.
#[test]
fn multi_top_selector_lists_all() {
    let dir = scratch();
    let path = gds_case(dir.path(), "multi_top_unused");
    let Some(mut w) = window(path, dir.path().join("multi.rctidx")) else {
        return;
    };
    w.settle();
    let index = w.index();
    let names: Vec<String> = w.panel().tops().iter().map(|(_, n)| n.clone()).collect();
    // Every top the index stores, the biggest box first, then by name.
    let mut want: Vec<(std::cmp::Reverse<u128>, String)> = index
        .top_cells()
        .into_iter()
        .map(|c| {
            let info = index.cell(c).unwrap();
            let area = info.bbox.map_or(0, |b| b.area());
            (std::cmp::Reverse(area), info.name.to_string())
        })
        .collect();
    want.sort();
    let want: Vec<String> = want.into_iter().map(|(_, n)| n).collect();
    assert_eq!(names, want);
    assert!(want.len() >= 3, "{want:?}");
    assert_eq!(w.app().shape().unwrap().top, cell(&index, &want[0]));

    w.h.get_by_label("Top cell").click();
    w.h.step();
    w.h.step();
    for n in &want {
        assert!(
            w.h.query_all_by_label(n).next().is_some(),
            "{n} is not listed: {:#?}",
            w.h.root()
        );
    }
    w.h.get_by_label("TOP_B").click();
    w.settle();
    assert_eq!(w.app().shape().unwrap().top, cell(&index, "TOP_B"));
    assert_eq!(w.canvas(), w.still());
}

/// Find placements in the window: from a search result, paged with "More", and a click on a
/// placement fits the view to it and outlines it. In a preview the button is disabled.
#[test]
fn placement_click_fits_and_outlines() {
    let dir = scratch();
    let path = write(dir.path(), "places.oas", &placements_oasis().unwrap());
    let idx = dir.path().join("places.rctidx");
    // The preview first: the build waits for the lock.
    let lock = IndexLock::acquire(&idx, || {}).expect("the lock");
    let Some(mut w) = window(path, idx.clone()) else {
        return;
    };
    w.until("a preview", |h| {
        matches!(h.state().source(), Some(DataSource::Preview { .. }))
    });
    w.app_mut().search_cells("leaf");
    w.until("a match", |h| {
        h.state()
            .cells_panel()
            .is_some_and(|p| p.search().matches().is_some_and(|m| m.total == 1))
    });
    assert!(!w.panel().search().find_allowed());
    assert!(
        w.h.get_by_label("Find placements of LEAF")
            .accesskit_node()
            .is_disabled()
    );
    drop(lock);
    w.settle();
    // The search is run again for the index.
    w.until("a match in the index", |h| {
        h.state().cells_panel().is_some_and(|p| {
            p.search().matches_generation() == h.state().source().map(DataSource::generation)
                && p.search().matches().is_some_and(|m| m.total == 1)
        })
    });
    w.h.get_by_label("Find placements of LEAF").click();
    w.until("a page of placements", |h| {
        h.state()
            .cells_panel()
            .is_some_and(|p| p.search().placements().len() == PAGE_SIZE)
    });
    w.h.get_by_label("More").click();
    w.until("a second page", |h| {
        h.state()
            .cells_panel()
            .is_some_and(|p| p.search().placements().len() == 2 * PAGE_SIZE)
    });
    // A click on the first in the list (the list draws only the rows on screen).
    let first = w.panel().search().placements()[0];
    w.h.get_by_label("Placement 1").click();
    w.h.step();
    w.settle();
    let fitted = |w: &Window, b: Rect| {
        let mut c = Camera::new((0, 0), 1.0, w.app().camera().size());
        c.fit(b, FIT_MARGIN);
        c
    };
    assert_eq!(w.app().camera(), &fitted(&w, first.bbox.unwrap()));
    assert_eq!(w.app().outline(), first.bbox);
    assert_eq!(w.panel().search().selected(), Some(0));
    // And one further down, as a click on it does.
    let target = w.panel().search().placements()[150];
    w.app_mut().show_placement(150);
    w.h.step();
    w.settle();
    assert_eq!(w.app().camera(), &fitted(&w, target.bbox.unwrap()));
    assert_eq!(w.app().outline(), target.bbox);
    assert_eq!(w.panel().search().selected(), Some(150));
    // The outline is drawn: the canvas differs from the same view without it.
    assert_ne!(w.canvas(), w.still());
    // A new placement search drops the outline of the last.
    let leaf = w.index().cell_by_name("LEAF").unwrap();
    w.app_mut().find_placements(leaf);
    w.h.step();
    assert_eq!(w.app().outline(), None);
    w.settle();
    assert_eq!(w.canvas(), w.still());
}

// ---------------------------------------------------------------------------------------
// The budget notices.
// ---------------------------------------------------------------------------------------

/// The status bar's budget notices say what to raise `--memory-budget` to, in viewer terms.
#[test]
fn budget_notices_name_the_flag() {
    // The queries share is an eighth: a file that needs 300 MiB for one query needs a budget of
    // about 2.4 GiB.
    let text = budget_notice(300 << 20);
    assert!(
        text.starts_with("budget too small for this file: needs about"),
        "{text}"
    );
    assert!(text.contains("--memory-budget"), "{text}");
    assert!(text.contains(&(300u64 << 23).to_string()), "{text}");
    let text = window_notice(200 << 20);
    assert!(
        text.starts_with("window is large for --memory-budget; raise it to about"),
        "{text}"
    );
    let text = never_fits_notice(3);
    assert!(
        text.contains("3 tiles") && text.contains("--memory-budget"),
        "{text}"
    );

    // The scheduler says when one query and its scene cannot fit the queries share.
    let dir = scratch();
    let index = index_of(&write(
        dir.path(),
        "named.oas",
        &named_layers_oasis().unwrap(),
    ));
    let src = indexed(&index, 1);
    let top = cell(&index, "TOP");
    let sizing = src.sizing(top, BUDGET).unwrap();
    let mut tight = TileScheduler::new(64 << 20, sizing.per_query_bytes / 2, 1);
    tight.set_source(src.clone(), sizing);
    let short = tight.memory_short().expect("a shortfall");
    assert!(short > sizing.per_query_bytes, "{short}");
    let mut roomy = TileScheduler::new(64 << 20, 128 << 20, 1);
    roomy.set_source(src, sizing);
    assert_eq!(roomy.memory_short(), None);

    // The build's errors in viewer terms: the build has half the budget, and its held-block
    // ceiling is a 16th of that, a 32nd of the whole.
    let held = IndexError::HeldOverBudget {
        need: 100 << 20,
        ceiling: 64 << 20,
    };
    let text = explain_error(&held, 1 << 30, 2 << 30);
    assert!(text.contains("a 32nd"), "{text}");
    assert!(
        text.contains(&format!(
            "--memory-budget of at least {}",
            (100u64 << 20) * 32
        )),
        "{text}"
    );
    let over = IndexError::HeldOverBudget {
        need: 600 << 20,
        ceiling: 512 << 20,
    };
    assert!(explain_error(&over, 1 << 30, 2 << 30).contains("no --memory-budget"));
    // A tile query that fails for the budget reaches the status text in viewer terms too.
    let viewer = ViewerBudget::split(BUDGET).unwrap();
    let src = indexed(&index, 2);
    let mut starved = src.sizing(top, BUDGET).unwrap();
    starved.options.block_bytes = 1;
    starved.options.held_bytes = 1;
    starved.options.cell_cache_bytes = 1;
    let mut failing = TileScheduler::new(viewer.scenes, viewer.queries, 1);
    failing.set_source(src.clone(), starved);
    let mut cam = Camera::new((0, 0), 1.0, [512, 512]);
    cam.fit(src.cell_bbox(top).unwrap(), 0.0);
    let shape = rectilis_viewer::scheduler::QueryShape {
        top,
        depth: u32::MAX,
        texts: false,
        filter: 0,
        pass: None,
    };
    failing.set_view(&cam, shape);
    let started = Instant::now();
    while failing.stats().failed == 0 {
        drop(failing.poll());
        assert!(
            started.elapsed() < WAIT,
            "no tile failed: {:?}",
            failing.stats()
        );
        std::thread::sleep(Duration::from_millis(2));
    }
    assert!(matches!(
        failing.last_error().as_deref(),
        Some(IndexError::BudgetExceeded { .. })
    ));
    let text = tile_failure_text(&failing, &viewer).expect("a failure text");
    assert!(text.contains("--memory-budget"), "{text}");
    assert!(!text.starts_with("budget exceeded"), "{text}");

    let budget = IndexError::BudgetExceeded {
        what: "instance blocks",
    };
    let text = explain_error(&budget, 1 << 30, 2 << 30);
    assert!(
        text.contains("instance blocks") && text.contains("--memory-budget"),
        "{text}"
    );
}

/// A window too narrow for the canvas beside both panels leaves the cells panel out until the
/// "Cells" toggle asks for it, and the toggle hides it again.
#[test]
fn cells_panel_steps_aside_in_a_narrow_window() {
    let dir = scratch();
    let path = write(dir.path(), "named.oas", &named_layers_oasis().unwrap());
    let Some(mut w) = window_sized(
        path,
        dir.path().join("named.rctidx"),
        egui::vec2(640.0, 480.0),
    ) else {
        return;
    };
    w.settle();
    let narrow = w.app().canvas_pixels().unwrap()[2];
    assert!(w.h.query_by_label("Find cell").is_none());
    w.h.get_by_label("Show the cells panel").click();
    w.h.step();
    w.h.step();
    assert!(w.h.query_by_label("Find cell").is_some());
    assert!(w.app().canvas_pixels().unwrap()[2] < narrow);
    w.h.get_by_label("Show the cells panel").click();
    w.h.step();
    w.h.step();
    assert!(w.h.query_by_label("Find cell").is_none());
    assert_eq!(w.app().canvas_pixels().unwrap()[2], narrow);
}

// ---------------------------------------------------------------------------------------
// Fix round 1.
// ---------------------------------------------------------------------------------------

/// A placement page is charged to the queries share: while it runs the scheduler's pool is
/// smaller by the search's memory and the file's biggest block, and afterwards it is whole again.
#[test]
fn placement_search_is_charged_to_the_queries_share() {
    let dir = scratch();
    let index = index_of(&write(
        dir.path(),
        "places.oas",
        &placements_oasis().unwrap(),
    ));
    let budget = ViewerBudget::split(BUDGET).unwrap();
    let src = indexed(&index, 1);
    let top = cell(&index, "TOP");
    let mut scheduler = TileScheduler::new(budget.scenes, budget.queries, 1);
    scheduler.set_source(src.clone(), src.sizing(top, BUDGET).unwrap());
    let whole = scheduler.pool_bytes();
    assert!(whole > 0);
    assert_eq!(scheduler.reserved(), 0);
    let mut panel = SearchPanel::new(&budget);
    panel.set_reserver(scheduler.reserver());
    panel.set_source(&src, Some(top));
    assert_eq!(panel.limits().memory, budget.queries / 16);
    let want = panel.limits().memory + index.decode_needs().max_block_footprint;
    panel.set_delay(Duration::from_secs(30));
    panel.find(cell(&index, "LEAF"));
    assert!(panel.finding());
    assert_eq!(scheduler.reserved(), want);
    assert_eq!(scheduler.pool_bytes(), whole - want);
    panel.set_delay(Duration::ZERO);
    let started = Instant::now();
    while panel.finding() {
        panel.poll();
        assert!(started.elapsed() < WAIT);
        std::thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(panel.placements().len(), PAGE_SIZE);
    assert_eq!(scheduler.reserved(), 0);
    assert_eq!(scheduler.pool_bytes(), whole);
    // A page dropped half way gives the bytes back too.
    panel.set_delay(Duration::from_secs(30));
    panel.more();
    assert_eq!(scheduler.reserved(), want);
    assert!(panel.release(Duration::from_secs(5)));
    assert_eq!(scheduler.reserved(), 0);
}

/// A block bigger than the search may decode is refused before it is inflated, and an explicit
/// repetition bigger than the memory left is refused; both say to raise the memory budget.
#[test]
fn oversized_blocks_and_repetitions_are_refused() {
    let dir = scratch();
    let index = index_of(&write(
        dir.path(),
        "places.oas",
        &placements_oasis().unwrap(),
    ));
    let top = cell(&index, "TOP");
    let cancel = CancelFlag::new();
    let small = FindLimits {
        decode: 64,
        ..limits()
    };
    let mut search =
        PlacementSearch::new(&index, top, cell(&index, "LEAF"), small, &cancel).expect("a search");
    let e = search.next_page(&index, &cancel).expect_err("a refusal");
    assert_eq!(e.code(), ErrorCode::BudgetExceeded);
    let e = e.to_string();
    assert!(e.contains("raise the memory budget"), "{e}");
    assert!(e.contains("64"), "{e}");

    let index = index_of(&write(
        dir.path(),
        "turns.oas",
        &transforms_oasis().unwrap(),
    ));
    let top = cell(&index, "TOP");
    let n = u64::from(index.cell_count());
    // Room for the bitsets, the walk to the ancestors and a few frames, but not for the
    // offsets of the long explicit repetition.
    let tight = FindLimits {
        memory: 2 * n.div_ceil(64) * 8 + 4_096,
        page: usize::MAX,
        ..limits()
    };
    let mut search =
        PlacementSearch::new(&index, top, cell(&index, "LEAF"), tight, &cancel).expect("a search");
    let e = loop {
        match search.next_page(&index, &cancel) {
            Err(e) => break e.to_string(),
            Ok(p) => assert_eq!(p.end, FindEnd::Page, "the repetition was taken"),
        }
    };
    assert!(
        e.contains("raise the memory budget") && e.contains("repetition"),
        "{e}"
    );
}

/// A cell entry resumes at the block it stopped in: a search through one cell with many
/// instance blocks reads each block about once, however many times it stops and resumes.
#[test]
fn a_resume_reads_one_block() {
    let dir = scratch();
    let n = 20_000;
    let index = index_of(&write(
        dir.path(),
        "flat.oas",
        &flat_placements_oasis(n).unwrap(),
    ));
    let top = cell(&index, "TOP");
    let blocks = u64::from(index.instance_block_count(top).unwrap());
    let (pages, ends, search) = all_pages(&index, top, cell(&index, "LEAF"), limits());
    assert_eq!(ends.last(), Some(&FindEnd::Done));
    assert_eq!(pages.concat().len(), n);
    // The cell entry stops every 4,096 copies taken; each stop reads its block once more.
    let stops = (n as u64).div_ceil(4_096);
    assert!(
        search.blocks_read() <= blocks + stops,
        "{} blocks read for {blocks} blocks",
        search.blocks_read()
    );
    let want = shape_boxes(
        &index,
        top,
        LayerKey {
            layer: 9,
            datatype: 0,
        },
        64,
    );
    assert_eq!(
        sorted(pages.concat().iter().map(|p| p.bbox.unwrap())),
        sorted(want)
    );
}

/// Every kind of placement gives the box the index draws: magnification, angles that are not
/// right angles (also through a cell that is itself turned), a mirror, a skewed grid, an OASIS
/// explicit repetition, and one the build cut into pieces. Each single placement's box is also
/// the box the query gives the cell where the depth limit stops it.
#[test]
fn find_placements_follows_every_transform() {
    let dir = scratch();
    let index = index_of(&write(
        dir.path(),
        "turns.oas",
        &transforms_oasis().unwrap(),
    ));
    let top = cell(&index, "TOP");
    let leaf = cell(&index, "LEAF");
    let all = FindLimits {
        page: usize::MAX,
        ..limits()
    };
    let (pages, ends, search) = all_pages(&index, top, leaf, all);
    assert_eq!(ends, vec![FindEnd::Done]);
    let found = pages.concat();
    // 3 single, 6 in the skewed grid, 5 explicit, 1 through MID, and the long explicit one.
    assert_eq!(found.len(), 3 + 6 + 5 + 1 + LONG_EXPLICIT);
    assert_eq!(search.outside(), 0);
    let want = shape_boxes(
        &index,
        top,
        LayerKey {
            layer: 9,
            datatype: 0,
        },
        64,
    );
    assert_eq!(sorted(found.iter().map(|p| p.bbox.unwrap())), sorted(want));
    // The query's own box for each single placement of LEAF in TOP, at the depth limit.
    let q = Query {
        depth: 0,
        texts: false,
        ..Query::flat(top)
    };
    let mut singles = Vec::new();
    index
        .query(&q, &QueryOptions::default(), &mut |e: QueryEvent| {
            if let QueryEvent::CellBoxes(v) = e {
                singles.extend(v.into_iter().filter(|b| b.cell == leaf && b.count == 1));
            }
            Control::Continue
        })
        .unwrap();
    assert_eq!(singles.len(), 3);
    let mine: Vec<Rect> = found.iter().map(|p| p.bbox.unwrap()).collect();
    for b in singles {
        assert!(
            mine.contains(&b.bbox),
            "{:?} is not among the placements",
            b.bbox
        );
    }
}

/// The selector's order is the box's, then the name's, where the two differ (`TOP` is bigger
/// than `SPARE`, which comes first by name), in the index and in a preview.
#[test]
fn tops_are_listed_by_box_then_name() {
    let dir = scratch();
    let path = write(dir.path(), "places.oas", &placements_oasis().unwrap());
    let index = index_of(&path);
    let names = |src: &DataSource| -> Vec<String> {
        src.top_cells()
            .into_iter()
            .map(|c| src.cell_name(c).unwrap())
            .collect()
    };
    let mut by_name: Vec<String> = index
        .top_cells()
        .into_iter()
        .map(|c| index.cell(c).unwrap().name.to_string())
        .collect();
    by_name.sort();
    assert_eq!(by_name, vec!["SPARE", "TOP"]);
    assert_eq!(names(&indexed(&index, 1)), vec!["TOP", "SPARE"]);
    let skeleton = Arc::new(Skeleton::open(&path, &SkeletonOptions::default()).unwrap());
    skeleton.prepass(&CancelFlag::new(), &mut |_| {}).unwrap();
    let preview = DataSource::Preview {
        snapshot: skeleton.snapshot(),
        skeleton: skeleton.clone(),
        generation: 1,
    };
    assert_eq!(names(&preview), vec!["TOP", "SPARE"]);
    let mut panel = CellsPanel::new(&ViewerBudget::split(BUDGET).unwrap());
    panel.set_source(&indexed(&index, 2), Some(cell(&index, "TOP")), u32::MAX);
    let listed: Vec<&str> = panel.tops().iter().map(|(_, n)| n.as_str()).collect();
    assert_eq!(listed, vec!["TOP", "SPARE"]);
}

// ---------------------------------------------------------------------------------------
// Depth keys.
// ---------------------------------------------------------------------------------------

#[test]
fn depth_steps_stay_within_the_hierarchy() {
    use DepthStep::*;
    const ALL: u32 = u32::MAX;
    let b = Some(7);
    // Deeper stops at the bottom, which is every level.
    assert_eq!(step_depth(3, b, Deeper), 4);
    assert_eq!(step_depth(6, b, Deeper), ALL);
    assert_eq!(step_depth(ALL, b, Deeper), ALL);
    // Shallower from every level goes one up from the bottom, then down to the top.
    assert_eq!(step_depth(ALL, b, Shallower), 6);
    assert_eq!(step_depth(9, b, Shallower), 6);
    assert_eq!(step_depth(1, b, Shallower), 0);
    assert_eq!(step_depth(0, b, Shallower), 0);
    // A number at or past the bottom is every level.
    assert_eq!(step_depth(ALL, b, To(0)), 0);
    assert_eq!(step_depth(0, b, To(6)), 6);
    assert_eq!(step_depth(0, b, To(7)), ALL);
    assert_eq!(step_depth(0, b, To(9)), ALL);
    assert_eq!(step_depth(2, b, All), ALL);
    // A leaf top has nothing to open: every depth is all of it.
    assert_eq!(step_depth(ALL, Some(0), Shallower), ALL);
    assert_eq!(step_depth(ALL, Some(0), To(0)), ALL);
    // Not known yet (a preview): steps go by the number alone, and up from all needs the bottom.
    assert_eq!(step_depth(3, None, Deeper), 4);
    assert_eq!(step_depth(ALL, None, Shallower), ALL);
    assert_eq!(step_depth(0, None, To(9)), 9);
    assert_eq!(step_depth(MAX_LEVELS, None, Deeper), ALL);
}

#[test]
fn levels_text_says_where_the_depth_is() {
    assert_eq!(levels_text(3, Some(7)), "Levels 3 / 7");
    assert_eq!(levels_text(u32::MAX, Some(7)), "Levels all (7)");
    assert_eq!(levels_text(7, Some(7)), "Levels all (7)");
    assert_eq!(levels_text(3, None), "Levels 3 / ?");
    assert_eq!(levels_text(u32::MAX, None), "Levels all");
}

/// The depth keys change the depth and never the camera; Cmd `=` and `-` zoom and never change
/// the depth, nor egui's own scale.
#[test]
fn depth_keys_and_zoom_keys_are_apart() {
    let dir = scratch();
    let path = write(dir.path(), "named.oas", &named_layers_oasis().unwrap());
    let Some(mut w) = window(path, dir.path().join("named.rctidx")) else {
        return;
    };
    w.settle();
    let depth = |w: &Window| w.app().shape().unwrap().depth;
    let levels = |w: &Window| w.app().status().levels;
    // TOP places MID, which places LEAF: two levels below the top.
    assert_eq!(levels(&w), Some("Levels all (2)".to_string()));
    let camera = *w.app().camera();
    let ppp = w.h.ctx.pixels_per_point();
    let press = |w: &mut Window, key| {
        w.h.key_press(key);
        w.h.step();
    };
    press(&mut w, egui::Key::Minus);
    assert_eq!(
        (depth(&w), levels(&w)),
        (1, Some("Levels 1 / 2".to_string()))
    );
    press(&mut w, egui::Key::Minus);
    press(&mut w, egui::Key::Minus);
    assert_eq!(depth(&w), 0, "the top is as shallow as it goes");
    press(&mut w, egui::Key::Equals);
    assert_eq!(depth(&w), 1);
    press(&mut w, egui::Key::Plus);
    assert_eq!(depth(&w), u32::MAX, "the bottom is every level");
    press(&mut w, egui::Key::Num0);
    assert_eq!(depth(&w), 0);
    w.h.event(egui::Event::Text("*".into()));
    w.h.step();
    assert_eq!(depth(&w), u32::MAX);
    press(&mut w, egui::Key::Num1);
    assert_eq!(depth(&w), 1);
    press(&mut w, egui::Key::Num9);
    assert_eq!(depth(&w), u32::MAX);
    assert_eq!(*w.app().camera(), camera, "a depth key moved the view");

    w.h.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::Equals);
    w.h.step();
    let cam = *w.app().camera();
    assert!((cam.scale() - camera.scale() / 2.0).abs() <= camera.scale() * 1e-9);
    w.h.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::Minus);
    w.h.step();
    assert!((w.app().camera().scale() - camera.scale()).abs() <= camera.scale() * 1e-9);
    assert_eq!(depth(&w), u32::MAX, "a zoom key changed the depth");
    assert_eq!(
        w.h.ctx.pixels_per_point(),
        ppp,
        "egui zoomed its own interface"
    );
}

/// Each depth menu item does what its key does.
#[test]
fn depth_menu_items_match_their_keys() {
    use rectilis_viewer::ui::commands::Command;
    let dir = scratch();
    let path = write(dir.path(), "named.oas", &named_layers_oasis().unwrap());
    let Some(mut w) = window(path, dir.path().join("named.rctidx")) else {
        return;
    };
    w.settle();
    let depth = |w: &Window| w.app().shape().unwrap().depth;
    for (cmd, key, text) in [
        (Command::DepthTop, Some(egui::Key::Num0), None),
        (Command::DepthDeeper, Some(egui::Key::Equals), None),
        (Command::DepthShallower, Some(egui::Key::Minus), None),
        (Command::DepthAll, None, Some("*")),
    ] {
        w.app_mut().set_depth(1);
        w.h.step();
        match (key, text) {
            (Some(k), _) => w.h.key_press(k),
            (_, Some(t)) => w.h.event(egui::Event::Text(t.into())),
            _ => unreachable!(),
        }
        w.h.step();
        let by_key = depth(&w);
        w.app_mut().set_depth(1);
        w.h.step();
        w.app_mut().run(cmd);
        w.h.step();
        assert_eq!(depth(&w), by_key, "{cmd:?}");
    }
}

/// The cell list walks every cell under the top, so it is made on a thread: the panel does not
/// wait for it when the source comes, and it is the core's rows once it has come.
#[test]
fn the_cell_list_is_made_off_the_window_thread() {
    use rectilis_index::placements::{CellOrder, cell_rows};

    let dir = scratch();
    let path = write(dir.path(), "many.oas", &many_cells_oasis(20_000).unwrap());
    let index = index_of(&path);
    let top = cell(&index, "TOP");
    let mut panel = CellsPanel::new(&ViewerBudget::split(BUDGET).unwrap());
    panel.set_source(&indexed(&index, 1), Some(top), u32::MAX);
    assert!(panel.listing() && panel.rows().is_empty());
    assert!(panel.wait_rows(Duration::from_secs(120)));
    assert!(!panel.listing());
    let want = cell_rows(&index, top, CellOrder::Name, None).unwrap();
    assert_eq!(panel.rows(), want.as_slice());
}
