// SPDX-License-Identifier: MIT OR Apache-2.0
//! The ruler, snapping and text labels (Task 18).
//!
//! The snap search, the ruler's text and the choice of labels are checked on their own first (no
//! GPU); then in the window, under `egui_kittest`, with the harness `tests/app.rs` uses (one
//! device for the binary, taken in turns). Waits are until-style with a ceiling: nothing sleeps
//! on the hope that something has happened.
use std::fs;
use std::panic::catch_unwind;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use eframe::egui;
use eframe::egui_wgpu::{self, RenderState};
use egui_kittest::Harness;
use egui_kittest::wgpu::{WgpuTestRenderer, create_render_state, default_wgpu_setup};
use rectilis_fixtures::named_layers_oasis;
use rectilis_geom::Point;
use rectilis_index::model::LayerKey;
use rectilis_index::qcache::QueryCache;
use rectilis_index::view::Measure as ViewMeasure;
use rectilis_index::{Index, IndexOptions, open_or_build};
use rectilis_viewer::app::{ViewerApp, ViewerArgs};
use rectilis_viewer::budget::ViewerBudget;
use rectilis_viewer::camera::Camera;
use rectilis_viewer::document::DocState;
use rectilis_viewer::gpu::OverlayLine;
use rectilis_viewer::scene::scene_digest;
use rectilis_viewer::scheduler::{QueryShape, TileScheduler, tile_shape};
use rectilis_viewer::source::DataSource;
use rectilis_viewer::still::still_scenes;
use rectilis_viewer::tilekey::TileKey;
use rectilis_viewer::ui::measure::{
    Label, LabelRef, MAX_LABELS, MAX_RULERS, Measure, Placed, RULER_COLOUR, Ruler, SnapKind,
    SnapRequest, Snapped, Snapper, pick_labels, place_labels, select_labels, text_level,
};

const WAIT: Duration = Duration::from_secs(120);
const BUDGET: u64 = 1 << 30;

/// One dbu of the fixtures, in metres (OASIS unit 1000 per micron).
const NM: f64 = 1e-9;

// ---------------------------------------------------------------------------------------
// Files and indexes.
// ---------------------------------------------------------------------------------------

fn scratch() -> tempfile::TempDir {
    tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap()
}

/// The `named_layers` fixture: TOP has a rectangle (-200, -200)..(-160, -170) on 1/0, one at
/// (-300, -300)..(-260, -270) on 3/0, a text `label` at the origin on 1/0, and two copies of MID,
/// whose leaf rectangles start at (0, 0), (50, 0) and (0, 40) on a 100 dbu grid.
fn named(dir: &Path) -> PathBuf {
    let path = dir.join("named.oas");
    fs::write(&path, named_layers_oasis().unwrap()).unwrap();
    path
}

fn index_of(path: &Path) -> Arc<Index> {
    let idx = path.with_extension("rctidx");
    let (index, _) =
        open_or_build(path, Some(&idx), &IndexOptions::default(), &mut |_| {}).expect("an index");
    Arc::new(index)
}

fn indexed(index: &Arc<Index>) -> DataSource {
    DataSource::Indexed {
        index: index.clone(),
        cache: Arc::new(QueryCache::new(16 << 20)),
        generation: 1,
    }
}

fn until(what: &str, mut done: impl FnMut() -> bool) {
    let started = Instant::now();
    while !done() {
        assert!(started.elapsed() < WAIT, "gave up waiting for {what}");
        std::thread::sleep(Duration::from_millis(2));
    }
}

// ---------------------------------------------------------------------------------------
// The ruler and the snap search on their own.
// ---------------------------------------------------------------------------------------

/// The ruler's text gives dx, dy and the length in dbu and in µm to three decimals, in the
/// status bar's style; and the window's ruler, drawn with Shift held so it does not snap, goes
/// from the dbu under the press to the dbu under the release, and the status bar says so.
#[test]
fn ruler_reports_length_in_microns() {
    let r = Ruler {
        from: Point::new(-1000, 2000),
        to: Point::new(2000, 6000),
    };
    assert_eq!((r.dx(), r.dy()), (3000, 4000));
    assert_eq!(r.length_dbu(), 5000.0);
    assert_eq!(
        r.text(NM),
        "dx 3000 dbu = 3.000 µm   dy 4000 dbu = 4.000 µm   length 5000 dbu = 5.000 µm"
    );
    let skew = Ruler {
        from: Point::new(0, 0),
        to: Point::new(1, -1),
    };
    assert_eq!(
        skew.text(NM),
        "dx 1 dbu = 0.001 µm   dy -1 dbu = -0.001 µm   length 1.414 dbu = 0.001 µm"
    );
    // The far corners of the coordinate range: no overflow, no panic.
    let huge = Ruler {
        from: Point::new(i64::MIN, i64::MIN),
        to: Point::new(i64::MAX, i64::MAX),
    };
    assert_eq!(huge.dx(), (1i128 << 64) - 1);
    assert!(huge.length_dbu().is_finite());
    assert!(huge.text(NM).starts_with("dx 18446744073709551615 dbu"));

    let dir = scratch();
    let Some(mut w) = window(&dir) else { return };
    w.settle();
    w.app_mut().look_at(Point::new(0, 0), 2.0);
    w.settle();
    w.h.key_press(egui::Key::R);
    w.h.step();
    assert!(w.app().measuring(), "R starts measuring");
    let start = w.canvas_centre() + egui::vec2(-100.0, 60.0);
    let end = w.canvas_centre() + egui::vec2(140.0, -90.0);
    w.shift(true);
    w.drag(start, end, |_| true);
    w.shift(false);
    let rulers = w.app().rulers().to_vec();
    assert_eq!(rulers.len(), 1);
    let want = Ruler {
        from: w.nearest(start),
        to: w.nearest(end),
    };
    assert_eq!(rulers[0], want);
    assert_eq!((want.dx(), want.dy()), (480, 300));
    assert_eq!(
        w.app().status().ruler.as_deref(),
        Some(want.text(NM).as_str())
    );
    // Drawn as an overlay line in world coordinates, in the ruler's colour.
    assert!(w.app().overlay().lines.contains(&OverlayLine {
        from: want.from,
        to: want.to,
        colour: RULER_COLOUR,
    }));
    // At most MAX_RULERS are kept, the oldest going first; Esc clears them all.
    w.shift(true);
    for i in 0..MAX_RULERS {
        let dy = egui::vec2(0.0, 4.0 * (i as f32 + 1.0));
        w.drag(start + dy, end + dy, |_| true);
    }
    w.shift(false);
    assert_eq!(w.app().rulers().len(), MAX_RULERS);
    assert_ne!(w.app().rulers()[0], want, "the first ruler went first");
    w.h.key_press(egui::Key::Escape);
    w.h.step();
    assert!(w.app().rulers().is_empty());
    assert!(!w.app().measuring());
}

fn request(index: &Arc<Index>, pointer: Point, radius: f64) -> SnapRequest {
    SnapRequest {
        pointer,
        radius,
        top: index.cell_by_name("TOP").unwrap(),
        depth: u32::MAX,
        visible: None,
        hidden: None,
        generation: 1,
    }
}

/// A snap query runs on its own thread: a request made while one runs cancels it, its answer is
/// never given, and the new request's is. Each query is charged to the queries share while it
/// runs and gives the charge back when it ends. The charge is in place by the time the query
/// counts as started, so a caller that reads the share after `started` rises never reads short.
/// A view's measures of every kind come back in their order, held to one cap: a box before a
/// distance stays before it, and past [`MAX_RULERS`] the oldest go whatever their kind.
#[test]
fn a_views_mixed_measures_round_trip_in_order() {
    let rect = rectilis_geom::Rect::from_points(Point::new(0, 0), Point::new(10, 20));
    let boxed = ViewMeasure::Box { rect };
    let distance = ViewMeasure::Distance {
        a: Point::new(1, 2),
        b: Point::new(30, 2),
    };
    let mut m = Measure::default();
    m.set_view_rulers(&[boxed.clone(), distance.clone()]);
    assert_eq!(m.view_rulers(), vec![boxed.clone(), distance.clone()]);
    assert_eq!(
        m.rulers(),
        vec![Ruler {
            from: Point::new(1, 2),
            to: Point::new(30, 2)
        }]
    );

    // One cap over every kind, the oldest going first.
    let many: Vec<ViewMeasure> = (0..MAX_RULERS as i64 + 4)
        .map(|i| {
            if i % 2 == 0 {
                ViewMeasure::Box { rect }
            } else {
                ViewMeasure::Distance {
                    a: Point::new(i, 0),
                    b: Point::new(i, 5),
                }
            }
        })
        .collect();
    m.set_view_rulers(&many);
    assert_eq!(m.view_rulers(), many[4..].to_vec());
    // A ruler drawn here goes after them, and the oldest measure goes for it.
    m.toggle();
    m.start(Point::new(100, 100));
    m.finish(Point::new(200, 100));
    let kept = m.view_rulers();
    assert_eq!(kept.len(), MAX_RULERS);
    assert_eq!(kept[..MAX_RULERS - 1], many[5..]);
    assert_eq!(
        kept.last(),
        Some(&ViewMeasure::Distance {
            a: Point::new(100, 100),
            b: Point::new(200, 100)
        })
    );
}

#[test]
fn snap_query_is_cancelled_on_move() {
    let dir = scratch();
    let index = index_of(&named(dir.path()));
    let src = indexed(&index);
    let top = index.cell_by_name("TOP").unwrap();
    let sizing = src.sizing(top, BUDGET).unwrap();
    let scheduler = TileScheduler::new(64 << 20, 128 << 20, 1);
    let mut snapper = Snapper::new();
    snapper.set_reserver(scheduler.reserver());
    snapper.set_delay(Duration::from_secs(600));

    let a = request(&index, Point::new(-163, -168), 10.0);
    snapper.want(Some(a.clone()), Some(&src), &sizing);
    until("the first snap query to start", || {
        snapper.stats().started == 1
    });
    assert!(sizing.per_query_bytes > 0);
    assert_eq!(scheduler.reserved(), sizing.per_query_bytes);
    assert_eq!(snapper.snapped(), None, "no answer while it runs");
    // The same request again changes nothing.
    snapper.want(Some(a), Some(&src), &sizing);
    assert_eq!(snapper.stats().cancelled, 0);

    // The pointer moves: the first is cancelled while it is still held up.
    let b = request(&index, Point::new(-296, -268), 10.0);
    snapper.want(Some(b), Some(&src), &sizing);
    until("the first snap query to stop", || {
        snapper.stats().cancelled == 1
    });
    until("the second snap query to start", || {
        snapper.stats().started == 2
    });
    assert_eq!(snapper.snapped(), None);
    snapper.set_delay(Duration::ZERO);
    let mut got = None;
    until("the second answer", || {
        got = snapper.snapped();
        got.is_some()
    });
    assert_eq!(
        got,
        Some(Snapped {
            at: Point::new(-300, -270),
            kind: SnapKind::Vertex
        })
    );
    until("the charge to be given back", || scheduler.reserved() == 0);
    let stats = snapper.stats();
    assert_eq!((stats.started, stats.cancelled, stats.answered), (2, 1, 1));

    // No request: a running query is cancelled and no answer is kept.
    snapper.want(None, Some(&src), &sizing);
    assert_eq!(snapper.snapped(), None);
    assert!(
        snapper.release(Duration::from_secs(5)),
        "the thread let go of the source"
    );
}

// ---------------------------------------------------------------------------------------
// Text labels on their own.
// ---------------------------------------------------------------------------------------

/// TEXT_LEVEL: the coarsest level whose tiles are 64 µm or less; texts are asked for only by
/// tiles at or below it, so the coarser tiles keep the shape (and the cache identity) they have
/// with texts off.
#[test]
fn texts_only_for_fine_tiles() {
    // A tile spans 2^(level + 8) dbu: at 1 nm, level 7 is 32.768 µm and level 8 is 65.536 µm.
    assert_eq!(text_level(NM), Some(7));
    // At 1 µm a dbu, 64 dbu: level -2.
    assert_eq!(text_level(1e-6), Some(-2));
    assert_eq!(text_level(0.0), None);
    assert_eq!(text_level(f64::NAN), None);
    let shape = QueryShape {
        top: rectilis_index::model::CellId(0),
        depth: 3,
        texts: true,
        filter: 0,
        pass: None,
    };
    let key = |level| TileKey {
        level,
        ix: 5,
        iy: -2,
    };
    assert!(tile_shape(shape, key(7), Some(7)).texts);
    assert!(tile_shape(shape, key(-10), Some(7)).texts);
    let coarse = tile_shape(shape, key(8), Some(7));
    assert_eq!(
        coarse,
        QueryShape {
            texts: false,
            ..shape
        }
    );
    assert!(!tile_shape(shape, key(0), None).texts);
    let off = QueryShape {
        texts: false,
        ..shape
    };
    assert_eq!(tile_shape(off, key(0), Some(7)), off);

    // A coarse view's scenes are the same with texts asked for as without; a fine one's have
    // the text.
    let dir = scratch();
    let index = index_of(&named(dir.path()));
    let src = indexed(&index);
    let top = index.cell_by_name("TOP").unwrap();
    let with = QueryShape {
        top,
        depth: u32::MAX,
        texts: true,
        filter: 0,
        pass: None,
    };
    let without = QueryShape {
        texts: false,
        ..with
    };
    let digests = |shape: &QueryShape, cam: &Camera| -> Vec<u64> {
        still_scenes(&src, shape, cam)
            .unwrap()
            .iter()
            .map(|s| scene_digest(s))
            .collect()
    };
    let coarse = Camera::new((0, 0), 1024.0, [300, 200]);
    assert_eq!(digests(&with, &coarse), digests(&without, &coarse));
    let fine = Camera::new((0, 0), 1.0, [300, 200]);
    let texts: Vec<String> = still_scenes(&src, &with, &fine)
        .unwrap()
        .iter()
        .flat_map(|s| s.texts.iter().map(|t| t.string.clone()))
        .collect();
    assert!(texts.iter().any(|t| t == "label"), "{texts:?}");
    assert_ne!(digests(&with, &fine), digests(&without, &fine));
}

fn label(text: &str, x: f32, y: f32) -> Label {
    Label {
        text: text.to_string(),
        px: [x, y],
        colour: [1, 2, 3],
    }
}

/// At most MAX_LABELS labels, nearest the centre first, in the same order whatever order they
/// came in.
#[test]
fn labels_nearest_centre_first() {
    let centre = [500.0, 400.0];
    let mut all = Vec::new();
    for i in 0..(MAX_LABELS + 500) {
        let r = i as f32 * 0.25;
        all.push(label(&format!("t{i}"), 500.0 + r, 400.0 - r));
    }
    // Two at the same distance: ordered by position, then text.
    all.push(label("same-b", 500.0, 400.25));
    all.push(label("same-a", 500.0, 400.25));
    let picked = select_labels(all.clone(), centre, MAX_LABELS);
    assert_eq!(picked.len(), MAX_LABELS);
    assert_eq!(picked[0].text, "t0");
    assert_eq!(picked[1].text, "same-a");
    assert_eq!(picked[2].text, "same-b");
    assert_eq!(picked.last().unwrap().text, format!("t{}", MAX_LABELS - 3));
    all.reverse();
    assert_eq!(select_labels(all, centre, MAX_LABELS), picked);
}

/// A text `text` at `px`, or a cell's name with `room` when it has one.
fn text_at<'a>(text: &'a str, px: [f32; 2], room: Option<[f32; 2]>) -> LabelRef<'a> {
    LabelRef {
        text,
        px,
        colour: [1, 2, 3],
        room,
    }
}

/// Every text eight pixels wide per character and ten high.
fn placed(cands: Vec<LabelRef<'_>>) -> Placed {
    place_labels(cands, |l| [8.0 * l.text.len() as f32, 10.0])
}

fn texts(p: &Placed) -> Vec<(&str, [f32; 2])> {
    p.labels.iter().map(|l| (l.text.as_str(), l.px)).collect()
}

/// Two texts at the same place draw one, and the other is counted as hidden for room.
#[test]
fn two_texts_at_one_place_draw_one() {
    let p = placed(vec![
        text_at("VPWR", [100.0, 100.0], None),
        text_at("VGND", [100.0, 100.0], None),
    ]);
    assert_eq!(texts(&p), [("VGND", [100.0, 100.0])]);
    assert_eq!(p.hidden, 1);
    // One that only grazes the first, up to its edge, is no overlap.
    let p = placed(vec![
        text_at("VPWR", [100.0, 100.0], None),
        text_at("VGND", [132.0, 100.0], None),
        text_at("VDD", [100.0, 90.0], None),
    ]);
    assert_eq!(p.labels.len(), 3, "{:?}", texts(&p));
}

/// Texts apart from each other are all drawn, however many there are.
#[test]
fn texts_apart_are_all_drawn() {
    let words: Vec<String> = (0..400).map(|i| format!("n{i:03}")).collect();
    let cands = words
        .iter()
        .enumerate()
        .map(|(i, w)| {
            text_at(
                w,
                [(i % 20) as f32 * 40.0, (i / 20) as f32 * 12.0 + 10.0],
                None,
            )
        })
        .collect();
    let p = placed(cands);
    assert_eq!((p.labels.len(), p.hidden), (400, 0));
}

/// A text label goes before a cell's name, and the name of a larger box before a smaller's; a
/// name too large for its box is left out and is not counted as hidden.
#[test]
fn labels_go_before_names_and_larger_boxes_first() {
    let p = placed(vec![
        text_at("SMALL", [100.0, 100.0], Some([60.0, 20.0])),
        text_at("LARGE", [102.0, 100.0], Some([400.0, 300.0])),
        text_at("VDD", [104.0, 100.0], None),
        text_at("TOOLONG", [300.0, 300.0], Some([50.0, 20.0])),
    ]);
    assert_eq!(texts(&p), [("VDD", [104.0, 100.0])]);
    assert_eq!(p.hidden, 2);
    let p = placed(vec![
        text_at("SMALL", [100.0, 100.0], Some([60.0, 20.0])),
        text_at("LARGE", [102.0, 100.0], Some([400.0, 300.0])),
    ]);
    assert_eq!(texts(&p), [("LARGE", [102.0, 100.0])]);
}

/// A row of texts that run into each other, as a label repeated along a rail does, keeps the
/// same ones when the view is panned a little and the nearest the centre change: which is drawn
/// does not follow where the view is.
#[test]
fn the_texts_drawn_stay_the_same_as_the_view_pans() {
    let words = ["VPWR", "VGND", "decap_12", "VPWR", "VGND", "VPWR"];
    let drawn = |dx: f32, dy: f32| {
        let mut cands: Vec<LabelRef<'_>> = Vec::new();
        for row in 0..4 {
            for (i, w) in words.iter().enumerate() {
                let px = [100.0 + i as f32 * 20.0 + dx, 50.0 + row as f32 * 6.0 + dy];
                let room = (i == 2).then_some([200.0, 40.0]);
                cands.push(text_at(w, px, room));
            }
        }
        let picked = pick_labels(cands, [135.0, 60.0], MAX_LABELS);
        let p = place_labels(picked, |l| [8.0 * l.text.len() as f32, 10.0]);
        let mut at: Vec<(String, [f32; 2])> = p
            .labels
            .iter()
            .map(|l| (l.text.clone(), [l.px[0] - dx, l.px[1] - dy]))
            .collect();
        at.sort_by(|a, b| a.partial_cmp(b).unwrap());
        (at, p.hidden)
    };
    let still = drawn(0.0, 0.0);
    assert!(still.1 > 0, "{still:?}");
    for (dx, dy) in [(20.0, 0.0), (-20.0, 0.0), (7.0, -3.0), (0.0, 12.0)] {
        assert_eq!(drawn(dx, dy), still, "panned by ({dx}, {dy})");
    }
}

// ---------------------------------------------------------------------------------------
// The device and the windows (as tests/app.rs and tests/cells.rs).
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
    _turn: MutexGuard<'static, ()>,
}

/// A window on the `named_layers` fixture, its index in `dir`.
fn window(dir: &tempfile::TempDir) -> Option<Window> {
    let (rs, turn) = shared_state()?;
    let file = named(dir.path());
    let args = ViewerArgs {
        index: Some(file.with_extension("rctidx")),
        file: Some(file),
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
        .with_size(egui::vec2(1000.0, 700.0))
        .with_pixels_per_point(1.0)
        .with_render_every_step(true)
        .with_render_cursor(false)
        .build_ui_state(|ui, app: &mut ViewerApp| app.show(ui), app);
    Some(Window { h, _turn: turn })
}

impl Window {
    fn app(&self) -> &ViewerApp {
        self.h.state()
    }

    fn app_mut(&mut self) -> &mut ViewerApp {
        self.h.state_mut()
    }

    fn until(&mut self, what: &str, done: impl Fn(&ViewerApp) -> bool) {
        let started = Instant::now();
        loop {
            self.h.step();
            if done(self.h.state()) {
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

    fn settle(&mut self) {
        self.until("a settled view", |app| {
            matches!(app.document_state(), Some(DocState::Ready)) && app.settled()
        });
    }

    fn px(&self, pos: egui::Pos2) -> [f32; 2] {
        let [left, top, _, _] = self.app().canvas_pixels().expect("a canvas");
        [pos.x - left as f32, pos.y - top as f32]
    }

    /// The dbu nearest the point `pos` of the window (points; one pixel a point).
    fn nearest(&self, pos: egui::Pos2) -> Point {
        rectilis_viewer::ui::measure::nearest_dbu(self.app().camera(), self.px(pos))
    }

    /// The point of the window over the world point `p`.
    fn pos_of(&self, p: Point) -> egui::Pos2 {
        let [left, top, _, _] = self.app().canvas_pixels().expect("a canvas");
        let [x, y] = self.app().camera().world_to_screen(p);
        egui::pos2(left as f32 + x as f32, top as f32 + y as f32)
    }

    fn canvas_centre(&self) -> egui::Pos2 {
        let [left, top, w, h] = self.app().canvas_pixels().expect("a canvas");
        egui::pos2(left as f32 + w as f32 / 2.0, top as f32 + h as f32 / 2.0)
    }

    fn shift(&mut self, held: bool) {
        let m = if held {
            egui::Modifiers::SHIFT
        } else {
            egui::Modifiers::NONE
        };
        self.h.event(egui::Event::ModifiersChanged(m));
        self.h.step();
    }

    /// Presses at `from`, moves to `to` in steps and, once `ready` holds there, lets go.
    fn drag(&mut self, from: egui::Pos2, to: egui::Pos2, ready: impl Fn(&ViewerApp) -> bool) {
        self.h.hover_at(from);
        self.h.step();
        self.h.drag_at(from);
        self.h.step();
        for i in 1..=6 {
            self.h.hover_at(from + (to - from) * (i as f32 / 6.0));
            self.h.step();
        }
        self.until("the end of the drag to be ready", ready);
        self.h.drop_at(to);
        self.h.step();
        self.h.step();
    }
}

// ---------------------------------------------------------------------------------------
// In the window.
// ---------------------------------------------------------------------------------------

/// With the ruler on, the pointer snaps to the nearest vertex within ten pixels: the snap target
/// is shown while hovering, and both ends of a drag land on the vertices they were let go near.
/// The ruler does not wait for the snap: until the answer comes it ends at the pointer's dbu.
#[test]
fn ruler_snaps_to_vertex() {
    let dir = scratch();
    let Some(mut w) = window(&dir) else { return };
    w.settle();
    w.app_mut().look_at(Point::new(-230, -230), 0.5);
    w.settle();
    w.h.key_press(egui::Key::R);
    w.h.step();
    // Corners of the rectangles of TOP on 1/0 and on 3/0.
    let v1 = Point::new(-160, -170);
    let v2 = Point::new(-260, -270);
    let near1 = w.pos_of(v1) + egui::vec2(-4.0, 3.0);
    let near2 = w.pos_of(v2) + egui::vec2(3.0, -5.0);
    w.h.hover_at(near1);
    w.until("the snap to the first vertex", |app| {
        app.snap_target()
            == Some(Snapped {
                at: v1,
                kind: SnapKind::Vertex,
            })
    });
    // Held up, the snap does not stop the ruler following the pointer.
    w.app_mut().set_snap_delay(Duration::from_secs(600));
    w.h.drag_at(near1);
    w.h.step();
    for i in 1..=6 {
        w.h.hover_at(near1 + (near2 - near1) * (i as f32 / 6.0));
        w.h.step();
    }
    let raw = w.nearest(near2);
    w.until("the ruler to follow the pointer", |app| {
        app.active_ruler() == Some(Ruler { from: v1, to: raw })
    });
    w.app_mut().set_snap_delay(Duration::ZERO);
    w.until("the snap to the second vertex", |app| {
        app.active_ruler() == Some(Ruler { from: v1, to: v2 })
    });
    w.h.drop_at(near2);
    w.h.step();
    w.h.step();
    assert_eq!(w.app().rulers(), &[Ruler { from: v1, to: v2 }]);
    assert_eq!(w.app().active_ruler(), None);
}

/// With Shift held the pointer does not snap: no snap query runs and the ruler ends at the
/// pointer's own dbu, however near a vertex it is.
#[test]
fn shift_disables_snap() {
    let dir = scratch();
    let Some(mut w) = window(&dir) else { return };
    w.settle();
    w.app_mut().look_at(Point::new(-230, -230), 0.5);
    w.settle();
    w.h.key_press(egui::Key::R);
    w.h.step();
    let v1 = Point::new(-160, -170);
    let v2 = Point::new(-260, -270);
    let near1 = w.pos_of(v1) + egui::vec2(-4.0, 3.0);
    let near2 = w.pos_of(v2) + egui::vec2(3.0, -5.0);
    w.shift(true);
    let before = w.app().snap_stats().started;
    w.h.hover_at(near1);
    w.h.step();
    w.h.step();
    assert_eq!(w.app().snap_target(), None);
    w.drag(near1, near2, |_| true);
    assert_eq!(w.app().snap_stats().started, before, "no snap query ran");
    assert_eq!(
        w.app().rulers(),
        &[Ruler {
            from: w.nearest(near1),
            to: w.nearest(near2)
        }]
    );
    assert_ne!(w.app().rulers()[0].from, v1);
    // Let go of Shift and it snaps again.
    w.shift(false);
    w.h.hover_at(near1);
    w.until("the snap to come back", |app| {
        app.snap_target().map(|s| s.at) == Some(v1)
    });
}

/// Zoomed in to tiles of 64 µm or less, the texts of the tiles are drawn as labels in their
/// layer's colour, where they are; zoomed out, and with their layer hidden, they are not.
#[test]
fn texts_shown_when_zoomed_in() {
    let dir = scratch();
    let Some(mut w) = window(&dir) else { return };
    w.settle();
    // Level 10: tiles of 262 µm, past TEXT_LEVEL. The text is in view but not labelled.
    w.app_mut().look_at(Point::new(0, 0), 1024.0);
    w.settle();
    w.h.step();
    assert!(w.app().labels().is_empty(), "{:?}", w.app().labels());

    // Level 0: one dbu a pixel.
    w.app_mut().look_at(Point::new(0, 0), 1.0);
    w.settle();
    w.until("the label", |app| !app.labels().is_empty());
    let labels = w.app().labels().to_vec();
    assert_eq!(labels.len(), 1, "{labels:?}");
    assert_eq!(labels[0].text, "label");
    let at = w.app().camera().world_to_screen(Point::new(0, 0));
    assert!(
        (f64::from(labels[0].px[0]) - at[0]).abs() <= 1.0
            && (f64::from(labels[0].px[1]) - at[1]).abs() <= 1.0,
        "label at {:?}, the text at {at:?}",
        labels[0].px
    );
    let m1 = LayerKey {
        layer: 1,
        datatype: 0,
    };
    let slot = w
        .app()
        .source()
        .unwrap()
        .layers()
        .iter()
        .position(|k| *k == m1)
        .unwrap();
    assert_eq!(labels[0].colour, w.app().styles().colour(slot));
    w.app_mut().set_layer_colour(m1, [10, 200, 30]);
    w.h.step();
    w.h.step();
    assert_eq!(w.app().labels()[0].colour, [10, 200, 30]);

    w.app_mut().set_layer_visible(m1, false);
    w.h.step();
    w.h.step();
    assert!(
        w.app().labels().is_empty(),
        "a hidden layer's text is not labelled"
    );
}
