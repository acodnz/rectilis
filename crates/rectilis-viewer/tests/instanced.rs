// SPDX-License-Identifier: MIT OR Apache-2.0
//! Repeated shapes drawn instanced (Task 19).
mod common;

use std::fs;
use std::sync::Arc;

use common::gpu;
use rectilis_fixtures::{instancing_case, oasis_bytes};
use rectilis_geom::Point;
use rectilis_index::model::{Control, LayerKey};
use rectilis_index::qcache::QueryCache;
use rectilis_index::query::{QueryEvent, RepOffsets, RepeatedShape, ShapeBatch};
use rectilis_index::{IndexOptions, open_or_build};
use rectilis_viewer::camera::Camera;
use rectilis_viewer::gpu::{
    LayoutRenderer, Overlay, StyleSheet, TARGET_FORMAT, TileDraw, UPLOAD_BYTES_PER_FRAME,
    scene_gpu_size,
};
use rectilis_viewer::scene::{
    InstanceRun, MAX_SCENE_INSTANCES, MAX_SCENE_RUNS, MIN_RUN_INSTANCES, RunOffsets, SceneBuilder,
    SlotTable, TileScene, scene_digest,
};
use rectilis_viewer::scheduler::QueryShape;
use rectilis_viewer::source::{DataSource, KEEP_REPETITIONS};
use rectilis_viewer::still::{render_still_keeping, still_scenes_keeping};
use rectilis_viewer::style::LayerStyles;
use rectilis_viewer::tilekey::TileKey;
use xxhash_rust::xxh3::Xxh3;

struct Layout {
    _dir: tempfile::TempDir,
    source: DataSource,
}

impl Layout {
    fn new(tile_all: bool) -> Layout {
        let dir = tempfile::tempdir().expect("a temporary directory");
        let case = instancing_case();
        let path = dir.path().join("instancing.oas");
        fs::write(&path, oasis_bytes(&case).expect("OASIS bytes")).unwrap();
        let idx = dir.path().join("instancing.rctidx");
        let opts = IndexOptions {
            tile_all,
            ..IndexOptions::default()
        };
        let (index, _) = open_or_build(&path, Some(&idx), &opts, &mut |_| {}).expect("an index");
        Layout {
            _dir: dir,
            source: DataSource::Indexed {
                index: Arc::new(index),
                cache: Arc::new(QueryCache::new(32 << 20)),
                generation: 1,
            },
        }
    }

    fn shape(&self) -> QueryShape {
        QueryShape {
            top: self.source.cell_by_name("TOP").expect("the top cell"),
            depth: u32::MAX,
            texts: false,
            filter: 0,
            pass: None,
        }
    }
}

/// A camera centred on `(x, y)` dbu plus `frac`/65,536, at `scale` dbu a pixel.
fn cam(x: i64, y: i64, frac: i128, scale: f64) -> Camera {
    Camera::new(
        ((i128::from(x) << 16) + frac, (i128::from(y) << 16) - frac),
        scale,
        [300, 200],
    )
}

/// Views of every placement of the fixture, at levels from -1 to 8, two of them off the pixel
/// grid.
fn views() -> Vec<(&'static str, Camera)> {
    vec![
        ("grid at level 1", cam(1500, 1500, 0, 2.0)),
        ("grid off phase", cam(1500, 1500, 12_345, 2.0)),
        ("lower rows at level 3", cam(2500, 4000, 0, 8.0)),
        ("lower rows at level 4", cam(2500, 4000, 0, 16.0)),
        ("corner at level -1", cam(600, 300, 0, 0.5)),
        ("beside the turned placement", cam(21_500, 2500, 0, 4.0)),
        ("turned 270 at twice the size", cam(36_000, 26_000, 0, 16.0)),
        ("turned 30", cam(61_000, 3000, 0, 8.0)),
        ("one and a half times", cam(2000, -17_000, 0, 8.0)),
        ("skewed array of placements", cam(77_000, 3000, 0, 8.0)),
        ("mirrored", cam(-2000, 26_000, 0, 4.0)),
        ("three times", cam(-37_000, 3000, 31_000, 12.0)),
        ("top's own grid", cam(-3500, -3500, 0, 8.0)),
        ("whole", cam(20_000, 10_000, 0, 256.0)),
        // Views after the first `PINNED_VIEWS` were added after the off-path digest was taken.
        ("turned 90", cam(18_500, 2500, 0, 4.0)),
    ]
}

/// The views the off-path digest was taken over.
const PINNED_VIEWS: usize = 14;

/// With repeated shapes off, the scenes are what they were before they existed: the digest of
/// every scene of every view was taken on main 6bdb7df. It was re-taken once since, at M3 Task 10b,
/// when a tile part drawn from its stored coverage grid began to arrive as one `CoverageGrid`
/// instead of a `Density` per covered cell: only the `whole` view with `tile_all` changed, in its
/// four tiles. Their geometry, coverage blocks and slots stayed the same; one tile's coverage cells
/// moved (by 1 of 255, from rounding a pooled cell to a byte) and the other three now also count
/// that grid, which misses their pixels, in their stats.
/// Re-taken a second time for the encoding alone, when a coverage block's slot began to be hashed
/// as four bytes where it was eight and each outline gained the byte that says it is a depth cut:
/// hashed with the old encoding these same scenes still gave 10_054_206_502_131_461_986.
#[test]
fn off_path_scenes_are_unchanged() {
    let mut h = Xxh3::new();
    let mut polygons = 0;
    for tile_all in [false, true] {
        let layout = Layout::new(tile_all);
        for (name, c) in views().into_iter().take(PINNED_VIEWS) {
            let scenes = still_scenes_keeping(&layout.source, &layout.shape(), &c, 0).expect(name);
            for s in &scenes {
                assert!(s.runs.is_empty());
                polygons += s.stats.polygons;
                h.update(&scene_digest(s).to_le_bytes());
            }
        }
    }
    assert!(polygons > 10_000, "only {polygons} polygons drawn");
    assert_eq!(
        h.digest(),
        13_034_025_565_284_812_116,
        "the scenes with repeated shapes off changed"
    );
}

// ---------------------------------------------------------------------------------------
// The fixture through the viewer, instanced and expanded.
// ---------------------------------------------------------------------------------------

/// The viewer keeps repetitions; with it the picture of every view is the expanded picture,
/// byte for byte, on the GPU, and the scenes are instanced where they can be.
#[test]
fn instanced_scene_draws_like_expanded() {
    const { assert!(KEEP_REPETITIONS > 0, "the viewer keeps repetitions") };
    let Some(g) = gpu() else { return };
    let mut runs = 0;
    for tile_all in [false, true] {
        let layout = Layout::new(tile_all);
        let styles = LayerStyles::new(layout.source.layers().len());
        for (name, c) in views() {
            let picture = |keep: u64| {
                render_still_keeping(
                    &g.device,
                    &g.queue,
                    &g.sink,
                    &layout.source,
                    &layout.shape(),
                    &c,
                    &styles,
                    [0, 0, 0],
                    keep,
                )
                .expect(name)
            };
            let (off, on) = (picture(0), picture(KEEP_REPETITIONS));
            assert_eq!(off.len(), 300 * 200 * 4);
            let blank = off.chunks(4).all(|p| p[..3] == [0, 0, 0]);
            assert_eq!(blank, name.starts_with("beside"), "{name}: blank or not");
            if let Some(at) = off.iter().zip(&on).position(|(a, b)| a != b) {
                let px = at / 4;
                panic!(
                    "{name} (tile_all {tile_all}): pixel ({}, {}) is {:?} instanced and {:?} expanded",
                    px % 300,
                    px / 300,
                    &on[px * 4..px * 4 + 4],
                    &off[px * 4..px * 4 + 4]
                );
            }
            let scenes =
                still_scenes_keeping(&layout.source, &layout.shape(), &c, KEEP_REPETITIONS)
                    .expect(name);
            let here: usize = scenes.iter().map(|s| s.runs.len()).sum();
            if name == "turned 30" || name == "one and a half times" {
                assert_eq!(here, 0, "{name}: nothing is kept under that placement");
            }
            runs += here;
        }
    }
    assert!(runs > 100, "only {runs} instanced runs over all views");
}

/// Where the copies are drawn instanced, the scenes take much less memory, on the CPU and on the
/// GPU, than the expanded ones.
#[test]
fn instanced_scene_is_smaller() {
    let layout = Layout::new(false);
    for (name, c) in views().into_iter().filter(|(n, _)| {
        matches!(
            *n,
            "grid at level 1" | "corner at level -1" | "turned 90" | "mirrored"
        )
    }) {
        let sum = |keep: u64| {
            let scenes =
                still_scenes_keeping(&layout.source, &layout.shape(), &c, keep).expect(name);
            let cpu: u64 = scenes.iter().map(|s| s.bytes()).sum();
            let gpu: u64 = scenes.iter().map(|s| scene_gpu_size(s)).sum();
            let runs: usize = scenes.iter().map(|s| s.runs.len()).sum();
            (cpu, gpu, runs)
        };
        let (off_cpu, off_gpu, _) = sum(0);
        let (on_cpu, on_gpu, runs) = sum(KEEP_REPETITIONS);
        assert!(runs > 0, "{name}: nothing instanced");
        assert!(
            on_cpu * 2 < off_cpu && on_gpu * 2 < off_gpu,
            "{name}: instanced {on_cpu} / {on_gpu} bytes against {off_cpu} / {off_gpu}"
        );
    }
}

/// The instanced scenes are a function of the events: built twice they are the same, and their
/// digest is pinned (it moves when the scene format or the tessellator changes). Re-taken at M3
/// Task 10b for the same reason as `off_path_scenes_are_unchanged`'s: the `whole` view with
/// `tile_all` receives one `CoverageGrid` where it had a `Density` per covered cell, with the same
/// geometry, coverage blocks and slots. Re-taken again for the slot and outline encoding, which
/// `off_path_scenes_are_unchanged` records; hashed the old way the scenes were unchanged.
#[test]
fn instanced_scenes_are_deterministic() {
    let digest = || {
        let mut h = Xxh3::new();
        for tile_all in [false, true] {
            let layout = Layout::new(tile_all);
            for (name, c) in views() {
                for s in still_scenes_keeping(&layout.source, &layout.shape(), &c, KEEP_REPETITIONS)
                    .expect(name)
                {
                    h.update(&scene_digest(&s).to_le_bytes());
                }
            }
        }
        h.digest()
    };
    let a = digest();
    assert_eq!(a, digest());
    assert_eq!(
        a, 11_870_675_121_814_896_867,
        "pinned digest of the instanced scenes: update it when the scene format changes"
    );
}

// ---------------------------------------------------------------------------------------
// Scenes from repeated shapes made by hand.
// ---------------------------------------------------------------------------------------

fn key(layer: u64) -> LayerKey {
    LayerKey { layer, datatype: 0 }
}

fn pts(v: &[(i64, i64)]) -> Vec<Point> {
    v.iter().map(|&(x, y)| Point::new(x, y)).collect()
}

fn grid(
    layer: u64,
    points: &[(i64, i64)],
    cols: u64,
    rows: u64,
    col: (i64, i64),
    row: (i64, i64),
) -> RepeatedShape {
    RepeatedShape {
        key: key(layer),
        points: pts(points),
        offsets: RepOffsets::Grid {
            cols: 0..cols,
            rows: 0..rows,
            col_step: Point::new(col.0, col.1),
            row_step: Point::new(row.0, row.1),
            origin: Point::new(0, 0),
        },
    }
}

fn list(layer: u64, points: &[(i64, i64)], offsets: &[(i64, i64)]) -> RepeatedShape {
    RepeatedShape {
        key: key(layer),
        points: pts(points),
        offsets: RepOffsets::List(pts(offsets)),
    }
}

fn build_with(k: TileKey, events: &[QueryEvent], charge: &dyn Fn(u64) -> bool) -> TileScene {
    let table = SlotTable::new((0..4).map(key).collect());
    let mut b = SceneBuilder::new(k, 3, &table, charge);
    for e in events {
        if b.event(e) == Control::Stop {
            break;
        }
    }
    b.finish()
}

fn build(k: TileKey, events: &[QueryEvent]) -> TileScene {
    build_with(k, events, &|_| true)
}

/// The events with every repeated shape replaced by its copies.
fn expanded(events: &[QueryEvent]) -> Vec<QueryEvent> {
    events
        .iter()
        .map(|e| match e {
            QueryEvent::Repeated(r) => QueryEvent::Shapes(r.to_batch()),
            QueryEvent::Shapes(b) => QueryEvent::Shapes(b.clone()),
            other => panic!("only shapes here, not {other:?}"),
        })
        .collect()
}

fn tile(level: i8, ix: i64, iy: i64) -> TileKey {
    TileKey { level, ix, iy }
}

const SQUARE: &[(i64, i64)] = &[(0, 0), (6, 0), (6, 4), (0, 4)];
const ELL: &[(i64, i64)] = &[(0, 0), (8, 0), (8, 3), (3, 3), (3, 9), (0, 9)];
const SLANT: &[(i64, i64)] = &[(0, 0), (8, 0), (5, 6)];

/// A grid of rectangles and a list of L shapes are one run each, drawn after the polygons sent
/// before them; the vertex buffer holds no copy.
#[test]
fn repeated_shapes_become_runs_in_order() {
    let before = QueryEvent::Shapes(ShapeBatch {
        key: key(2),
        starts: vec![0, 4],
        points: pts(&[(1, 1), (50, 1), (50, 50), (1, 50)]),
    });
    let events = [
        before,
        QueryEvent::Repeated(grid(1, SQUARE, 20, 10, (10, 0), (0, 8))),
        QueryEvent::Repeated(list(3, ELL, &[(0, 0), (40, 4), (100, 100), (-4, 200)])),
    ];
    let s = build(tile(0, 0, 0), &events);
    assert_eq!(s.runs.len(), 2);
    assert_eq!(
        s.vertices.len(),
        4,
        "only the polygon sent alone is in the vertex buffer"
    );
    assert_eq!((s.runs[0].at, s.runs[1].at), (6, 6));
    assert_eq!((s.runs[0].instances, s.runs[1].instances), (200, 4));
    assert!(matches!(
        s.runs[0].offsets,
        RunOffsets::Grid {
            rows: 10,
            col: [80, 0],
            row: [0, 64]
        }
    ));
    assert!(matches!(s.runs[1].offsets, RunOffsets::List { first: 0 }));
    assert_eq!(s.run_offsets, [[0, 0], [320, 32], [800, 800], [-32, 1600]]);
    assert_eq!((s.stats.runs, s.stats.instances), (2, 204));
}

/// Where copy `k` of run `r` is from its first copy, in tile pixels.
fn run_offset(s: &TileScene, r: &InstanceRun, k: u32) -> [f32; 2] {
    let eighths = match r.offsets {
        RunOffsets::Grid { rows, col, row } => {
            let (c, w) = ((k / rows) as i32, (k % rows) as i32);
            [c * col[0] + w * row[0], c * col[1] + w * row[1]]
        }
        RunOffsets::List { first } => s.run_offsets[(first + k) as usize],
    };
    eighths.map(|v| v as f32 / 8.0)
}

/// The copies of a shape on an outlined layer are drawn instanced, outline and all, as `rectilis
/// render` outlines every copy: the run keeps its first copy's edges once, and those edges moved
/// by each copy's offset, copy by copy, are the edges the expanded copies record one by one.
#[test]
fn copies_on_an_outlined_layer_are_instanced_with_their_outline() {
    let table = SlotTable::new((0..4).map(key).collect()).with_frames(vec![0, 1]);
    let scene = |events: &[QueryEvent]| {
        let mut b = SceneBuilder::new(tile(0, 0, 0), 3, &table, &|_| true);
        for e in events {
            assert_eq!(b.event(e), Control::Continue);
        }
        b.finish()
    };
    let events = [
        QueryEvent::Repeated(grid(1, SQUARE, 20, 10, (10, 0), (0, 8))),
        QueryEvent::Repeated(list(1, ELL, &[(0, 0), (40, 4), (100, 100), (4, 200)])),
    ];
    let runs = scene(&events);
    let copies = scene(&expanded(&events));
    assert_eq!(runs.runs.len(), 2, "both drawn instanced");
    assert!(
        runs.frames.is_empty(),
        "no copy's edges are kept one by one"
    );
    assert_eq!(
        runs.run_frames.len(),
        4 + 6,
        "the first copy's edges, once a run"
    );
    assert_eq!(
        copies.frames.len(),
        200 * 4 + 4 * 6,
        "every edge of every copy"
    );
    let mut moved = Vec::new();
    for (i, r) in runs.runs.iter().enumerate() {
        let f = r.frame.expect("an outlined run");
        assert_eq!(f.at, 0, "drawn where its copies' edges would have been");
        let edges = &runs.run_frames[f.first as usize..][..f.count as usize];
        for k in 0..r.instances {
            let [dx, dy] = run_offset(&runs, r, k);
            for e in edges {
                assert_eq!(e.run as usize, i);
                moved.push((
                    [e.a[0] + dx, e.a[1] + dy],
                    [e.b[0] + dx, e.b[1] + dy],
                    e.slot,
                ));
            }
        }
    }
    let own: Vec<_> = copies.frames.iter().map(|e| (e.a, e.b, e.slot)).collect();
    assert_eq!(moved, own);
}

/// Copies under four pixels across keep no outline at any zoom their tile is drawn at, instanced
/// or one by one, as `rectilis render` outlines none of them; a layer without an outline keeps
/// none whatever the size.
#[test]
fn copies_too_small_for_an_outline_keep_none() {
    let table = SlotTable::new((0..4).map(key).collect()).with_frames(vec![0, 1]);
    let scene = |events: &[QueryEvent]| {
        let mut b = SceneBuilder::new(tile(0, 0, 0), 3, &table, &|_| true);
        for e in events {
            assert_eq!(b.event(e), Control::Continue);
        }
        b.finish()
    };
    let small: &[(i64, i64)] = &[(0, 0), (3, 0), (3, 3), (0, 3)];
    let events = [
        QueryEvent::Repeated(grid(1, small, 20, 10, (10, 0), (0, 8))),
        QueryEvent::Repeated(grid(2, SQUARE, 20, 10, (10, 0), (0, 8))),
    ];
    let runs = scene(&events);
    assert_eq!(runs.runs.len(), 2);
    assert!(
        runs.runs.iter().all(|r| r.frame.is_none()),
        "{:?}",
        runs.runs
    );
    assert!(runs.run_frames.is_empty() && runs.frames.is_empty());
    assert!(scene(&expanded(&events)).frames.is_empty());
}

/// A repeated shape that cannot be drawn exactly instanced is drawn as its copies, and the scene is
/// the one its expanded copies make: a slanted edge (a cut copy would round differently), offsets
/// that are not a whole number of eighths of a pixel, copies that go to coverage, copies bigger
/// than a tile, too few copies.
#[test]
fn what_cannot_be_instanced_is_the_expanded_scene() {
    let big = [(0, 0), (3000, 0), (3000, 10), (0, 10)];
    let few: Vec<(i64, i64)> = (0..MIN_RUN_INSTANCES as i64 - 1)
        .map(|i| (i * 10, 0))
        .collect();
    let cases: Vec<(&str, TileKey, QueryEvent)> = vec![
        (
            "slanted",
            tile(0, 0, 0),
            QueryEvent::Repeated(grid(1, SLANT, 10, 10, (12, 0), (0, 12))),
        ),
        // At level 5 a pixel is 32 units and an eighth 4: a step of 50 is no whole eighth.
        (
            "off the lattice",
            tile(5, 0, 0),
            QueryEvent::Repeated(grid(
                1,
                &[(0, 0), (200, 0), (200, 100), (0, 100)],
                10,
                10,
                (250, 0),
                (0, 50),
            )),
        ),
        (
            "tiny",
            tile(3, 0, 0),
            QueryEvent::Repeated(grid(1, SQUARE, 30, 30, (16, 0), (0, 16))),
        ),
        (
            "bigger than a tile",
            tile(0, 0, 0),
            QueryEvent::Repeated(grid(1, &big, 2, 10, (0, 20), (5, 0))),
        ),
        (
            "too few",
            tile(0, 0, 0),
            QueryEvent::Repeated(list(1, SQUARE, &few)),
        ),
    ];
    for (name, k, e) in cases {
        let events = [e];
        let s = build(k, &events);
        assert!(s.runs.is_empty(), "{name}: instanced");
        let x = build(k, &expanded(&events));
        assert_eq!(
            scene_digest(&s),
            scene_digest(&x),
            "{name}: not the expanded scene"
        );
        assert!(s.stats.polygons > 0, "{name}: nothing drawn");
    }
}

/// A run is charged before it is made: refused, the scene is empty and over budget, and it never
/// took more than it was given.
#[test]
fn runs_are_charged_before_they_are_made() {
    let events = [QueryEvent::Repeated(list(
        1,
        SQUARE,
        &(0..5000)
            .map(|i| (i % 200 * 7, i / 200 * 9))
            .collect::<Vec<_>>(),
    ))];
    let roomy = build(tile(0, 0, 0), &events);
    assert_eq!(roomy.runs.len(), 1);
    let cap = roomy.bytes() / 2;
    let granted = std::cell::Cell::new(0u64);
    let charge = |n: u64| {
        let ok = granted.get() + n <= cap;
        if ok {
            granted.set(granted.get() + n);
        }
        ok
    };
    let s = build_with(tile(0, 0, 0), &events, &charge);
    assert!(s.over_budget);
    assert!(s.runs.is_empty() && s.run_offsets.is_empty() && s.inst_vertices.is_empty());
    assert!(granted.get() <= cap);
}

/// Past the scene's limits on runs and instances, copies are drawn one by one, so a tile with
/// countless repeated shapes cannot ask the GPU for countless draws.
#[test]
fn runs_and_instances_are_capped() {
    let block = [(0, 0), (40, 0), (40, 24), (0, 24)];
    let many: Vec<QueryEvent> = (0..MAX_SCENE_RUNS as i64 + 3)
        .map(|i| QueryEvent::Repeated(grid(1, &block, 2, 2, (8, 0), (0, 8))).clone_with_origin(i))
        .collect();
    let s = build(tile(2, 0, 0), &many);
    assert_eq!(s.runs.len(), MAX_SCENE_RUNS);
    let x = build(tile(2, 0, 0), &expanded(&many[MAX_SCENE_RUNS..]));
    assert_eq!(s.vertices, x.vertices, "the runs past the cap are expanded");
    let side = (MAX_SCENE_INSTANCES as f64).sqrt() as u64 + 2;
    let huge = [QueryEvent::Repeated(grid(
        1,
        SQUARE,
        side,
        side,
        (8, 0),
        (0, 8),
    ))];
    let s = build(tile(0, 0, 0), &huge);
    assert!(s.runs.is_empty(), "{} instances in one scene", side * side);
}

trait WithOrigin {
    fn clone_with_origin(self, i: i64) -> QueryEvent;
}

impl WithOrigin for QueryEvent {
    /// The same grid moved by `(i mod 64) * 16, (i / 64) * 16`, so that each is a run of its own.
    fn clone_with_origin(self, i: i64) -> QueryEvent {
        match self {
            QueryEvent::Repeated(mut r) => {
                if let RepOffsets::Grid { origin, .. } = &mut r.offsets {
                    *origin = Point::new(i % 64 * 16, i / 64 * 16);
                }
                QueryEvent::Repeated(r)
            }
            other => other,
        }
    }
}

// ---------------------------------------------------------------------------------------
// On the GPU.
// ---------------------------------------------------------------------------------------

/// An instanced scene's buffers are counted in the GPU share like any other's.
#[test]
fn instance_buffers_are_charged_on_the_gpu() {
    let Some(g) = gpu() else { return };
    let events = [
        QueryEvent::Repeated(grid(1, SQUARE, 20, 10, (10, 0), (0, 8))),
        QueryEvent::Repeated(list(3, ELL, &[(0, 0), (40, 4), (100, 100), (-4, 200)])),
    ];
    let s = Arc::new(build(tile(0, 0, 0), &events));
    let size = scene_gpu_size(&s);
    let bare = TileScene {
        frames: Vec::new(),
        inst_vertices: Vec::new(),
        inst_indices: Vec::new(),
        runs: Vec::new(),
        run_offsets: Vec::new(),
        ..(*s).clone()
    };
    assert!(size > scene_gpu_size(&bare) + 4 * 8 + 2 * 32, "{size}");
    let mut r = LayoutRenderer::with_sink(&g.device, 1 << 30, TARGET_FORMAT, 1, g.sink.clone());
    assert!(r.upload(&g.device, &s));
    assert_eq!(r.scene_gpu_bytes(), size);
    assert!(r.errors().is_empty(), "{:?}", r.errors());
}

/// A scene over the frame's upload allowance because of its instance offsets still lands, alone.
#[test]
fn an_oversized_instanced_scene_still_lands() {
    let Some(g) = gpu() else { return };
    let n = (UPLOAD_BYTES_PER_FRAME / 8) as i64 + 1000;
    let offsets: Vec<(i64, i64)> = (0..n).map(|i| (i % 1000 * 8, i / 1000 * 8)).collect();
    let big = Arc::new(build(
        tile(0, 0, 0),
        &[QueryEvent::Repeated(list(1, SQUARE, &offsets))],
    ));
    assert_eq!(big.runs.len(), 1);
    assert!(scene_gpu_size(&big) > UPLOAD_BYTES_PER_FRAME);
    let small = Arc::new(build(
        tile(0, 1, 0),
        &[QueryEvent::Repeated(grid(1, SQUARE, 4, 4, (10, 0), (0, 8)))],
    ));
    let mut r = LayoutRenderer::with_sink(&g.device, 1 << 30, TARGET_FORMAT, 1, g.sink.clone());
    let layers = Arc::new((0..4).map(key).collect::<Vec<_>>());
    let list = layers.clone();
    let layers_of = move |_: u64| Some(list.clone());
    let styles = LayerStyles::new(4);
    let sheet = StyleSheet {
        styles: &styles,
        current: layers.as_slice(),
        layers_of: &layers_of,
    };
    let c = Camera::new((256 << 16, 128 << 16), 1.0, [512, 256]);
    let frame = |r: &mut LayoutRenderer, tiles: &[TileDraw]| {
        let mut enc = g.device.create_command_encoder(&Default::default());
        r.prepare(
            &g.device,
            &g.queue,
            &mut enc,
            &c,
            tiles,
            &sheet,
            [0, 0, 0],
            &Overlay::default(),
        );
        g.queue.submit([enc.finish()]);
        r.last_frame()
    };
    let tiles = [TileDraw::new(small.clone()), TileDraw::new(big.clone())];
    let first = frame(&mut r, &tiles);
    assert_eq!((first.drawn, first.deferred), (1, 1));
    let second = frame(&mut r, &tiles);
    assert_eq!((second.drawn, second.deferred), (2, 0));
    assert!(r.is_resident(&big));
    assert!(r.errors().is_empty(), "{:?}", r.errors());
}

/// Runs are drawn where their copies would have been among the scene's own triangles: a layer's
/// rectangle sent before a repeated shape of another layer is under its copies, one sent after is
/// over them, exactly as with the copies drawn one by one. Also across a tile edge, where each
/// tile draws only its own pixels.
#[test]
fn runs_are_drawn_in_order_among_triangles() {
    let Some(g) = gpu() else { return };
    let rect = |layer: u64, x0: i64, y0: i64, x1: i64, y1: i64| {
        QueryEvent::Shapes(ShapeBatch {
            key: key(layer),
            starts: vec![0, 4],
            points: pts(&[(x0, y0), (x1, y0), (x1, y1), (x0, y1)]),
        })
    };
    let events = [
        rect(0, 20, 20, 300, 120),
        QueryEvent::Repeated(grid(
            1,
            &[(0, 0), (30, 0), (30, 50), (0, 50)],
            12,
            3,
            (40, 0),
            (0, 70),
        )),
        rect(2, 100, 60, 400, 200),
        QueryEvent::Repeated(list(
            3,
            ELL,
            &[(0, 0), (240, 30), (250, 40), (500, 10), (130, 130)],
        )),
    ];
    let layers = Arc::new((0..4).map(key).collect::<Vec<_>>());
    let list_of = layers.clone();
    let layers_of = move |_: u64| Some(list_of.clone());
    let styles = LayerStyles::new(4);
    let sheet = StyleSheet {
        styles: &styles,
        current: layers.as_slice(),
        layers_of: &layers_of,
    };
    // Two tiles of level 0 side by side, the copies running over the edge at x = 256, seen a
    // little off the pixel grid.
    let c = Camera::new(((256 << 16) + 9_000, (128 << 16) - 5_000), 1.0, [512, 256]);
    let picture = |events: &[QueryEvent]| {
        let tiles: Vec<TileDraw> = [tile(0, 0, 0), tile(0, 1, 0)]
            .into_iter()
            .map(|k| TileDraw::new(Arc::new(build(k, events))))
            .collect();
        let mut r = LayoutRenderer::with_sink(&g.device, 1 << 30, TARGET_FORMAT, 1, g.sink.clone());
        rectilis_viewer::gpu::offscreen::render_to_rgba(
            &mut r,
            &g.device,
            &g.queue,
            &c,
            &tiles,
            &sheet,
            [0, 0, 0],
            &Overlay::default(),
        )
        .expect("a picture")
    };
    let instanced = build(tile(0, 0, 0), &events);
    assert_eq!(instanced.runs.len(), 2);
    assert_eq!(instanced.runs[0].at, 6);
    assert_eq!(instanced.runs[1].at, 12);
    let (on, off) = (picture(&events), picture(&expanded(&events)));
    assert!(off.chunks(4).any(|p| p[..3] != [0, 0, 0]));
    assert!(
        on == off,
        "the instanced picture differs from the expanded one"
    );
}

/// Prints, for each view of the fixture, the runs and copies drawn instanced and what the scenes
/// take with and without them. `cargo test --release -p rectilis-viewer --test instanced --
/// --ignored instancing_figures --nocapture`
#[test]
#[ignore = "prints figures for the report"]
fn instancing_figures() {
    let layout = Layout::new(false);
    for (name, c) in views() {
        let scenes = |keep: u64| {
            still_scenes_keeping(&layout.source, &layout.shape(), &c, keep).expect(name)
        };
        let (off, on) = (scenes(0), scenes(KEEP_REPETITIONS));
        let sum = |v: &[Arc<TileScene>], f: &dyn Fn(&TileScene) -> u64| -> u64 {
            v.iter().map(|s| f(s)).sum()
        };
        println!(
            "{name:32} tiles {:3} runs {:5} copies {:7} polygons {:7} -> {:7} cpu {:9} -> {:9} gpu {:9} -> {:9}",
            on.len(),
            sum(&on, &|s| s.stats.runs),
            sum(&on, &|s| s.stats.instances),
            sum(&off, &|s| s.stats.polygons),
            sum(&on, &|s| s.stats.polygons),
            sum(&off, &|s| s.bytes()),
            sum(&on, &|s| s.bytes()),
            sum(&off, &|s| scene_gpu_size(s)),
            sum(&on, &|s| scene_gpu_size(s)),
        );
    }
}
