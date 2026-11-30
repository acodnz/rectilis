// SPDX-License-Identifier: MIT OR Apache-2.0
//! Geometry from the running build: a skeleton fed by a build's scan shows the density of a huge
//! flat cell while it is still being read, shows a cell exactly once its tiles are written, and
//! lets go of the build's section files before they move. None of it changes the index.
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};

use rectilis_fixtures::{LargeMode, LargeOptions, cases, generate_large, library_bytes};
use rectilis_geom::{Point, Rect};
use rectilis_index::build::IndexOptions;
use rectilis_index::format::{Header, SectionEntry, section};
use rectilis_index::model::{CancelFlag, CellId, Control, LayerKey};
use rectilis_index::observe::{BuildObserver, ScannedCell, WrittenTiles};
use rectilis_index::query::{Cut, Query, QueryEvent, QueryOptions};
use rectilis_index::skeleton::{SCAN_SIDE, ScanCoverage, Skeleton, SkeletonOptions};
use rectilis_index::source::CellName;
use rectilis_index::{IndexError, open_or_build, open_or_build_observed};
use rectilis_oasis::{
    Cell, Element, NameMode, NameRef, OasisLibrary, Rectangle, Repetition, Validation,
    WriteOptions, write_oasis,
};
use zerocopy::FromBytes;

fn scratch() -> tempfile::TempDir {
    tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap()
}

// ---------------------------------------------------------------------------------------
// Files.
// ---------------------------------------------------------------------------------------

/// A strict file of one flat cell `TOP`, `bytes` long, made from a real design's polygons.
/// Built once for the whole test binary and kept between runs: the generator is seeded.
fn flat_file(bytes: u64, fill: bool) -> PathBuf {
    static MADE: OnceLock<Mutex<()>> = OnceLock::new();
    let _only_one = MADE
        .get_or_init(|| Mutex::new(()))
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let out = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!(
        "progressive-flat-{}-{}.oas",
        bytes,
        if fill { "fill" } else { "plain" }
    ));
    if out.exists() {
        return out;
    }
    let dir = scratch();
    let case = cases()
        .into_iter()
        .find(|c| c.name == "deep_hierarchy")
        .expect("deep_hierarchy case");
    let seed = dir.path().join("seed.gds");
    fs::write(&seed, library_bytes(&case.library).unwrap()).unwrap();
    let made = dir.path().join("flat.oas");
    generate_large(
        &seed,
        &made,
        &LargeOptions {
            target_bytes: bytes,
            mode: LargeMode::Flat,
            seed: 3,
            fill,
        },
    )
    .unwrap();
    fs::rename(&made, &out)
        .or_else(|_| fs::copy(&made, &out).map(|_| ()))
        .unwrap();
    out
}

fn oasis_rect(layer: u64, x: i64, y: i64, w: u64, h: u64) -> Element {
    Element::Rectangle(Rectangle {
        layer,
        datatype: 0,
        at: Point::new(x, y),
        width: w,
        height: h,
        repetition: None,
        properties: vec![],
    })
}

fn oasis_place(child: &str, at: Point, repetition: Option<Repetition>) -> Element {
    Element::Placement(rectilis_oasis::Placement {
        cell: NameRef::Name(child.into()),
        at,
        flip: false,
        magnification: 1.0,
        angle_deg: 0.0,
        repetition,
        properties: vec![],
    })
}

fn oasis_bytes(cells: Vec<(String, Vec<Element>)>, names: NameMode, strict: bool) -> Vec<u8> {
    let lib = OasisLibrary {
        version: "1.0".into(),
        unit: 1000.0,
        cells: cells
            .into_iter()
            .map(|(name, elements)| Cell {
                name,
                elements,
                properties: vec![],
                name_properties: vec![],
            })
            .collect(),
        layer_names: vec![],
        properties: vec![],
        name_table_properties: vec![],
        table_offsets: None,
        was_gzipped: false,
    };
    let options = WriteOptions {
        names,
        strict,
        cblocks: false,
        validation: Validation::Crc32,
        table_offsets_in_end: strict,
        use_modal: false,
    };
    let mut bytes = Vec::new();
    write_oasis(&lib, &options, &mut bytes).unwrap();
    bytes
}

/// A chain of `cells` cells, each placing the one below it and a top over them, every one with
/// `shapes + c` shapes in `C{c}` (above the minimum a scan publishes coverage for).
fn chain_specs(cells: i64, shapes: i64) -> Vec<(String, Vec<Element>)> {
    let mut specs: Vec<(String, Vec<Element>)> = (0..cells)
        .map(|c| {
            let mut elements: Vec<Element> = (0..shapes + c)
                .map(|k| {
                    oasis_rect(
                        1 + (k as u64 % 3),
                        (k * 37 + c) % 5_000,
                        (k * 91) % 3_000,
                        5 + (k as u64 % 7),
                        6,
                    )
                })
                .collect();
            if c > 0 {
                elements.push(oasis_place(
                    &format!("C{}", c - 1),
                    Point::new(7_000, 0),
                    None,
                ));
            }
            (format!("C{c}"), elements)
        })
        .collect();
    specs.push((
        "TOP".to_string(),
        vec![oasis_place(
            &format!("C{}", cells - 1),
            Point::new(0, 0),
            None,
        )],
    ));
    specs
}

fn write_source(dir: &Path, name: &str, bytes: &[u8]) -> PathBuf {
    let path = dir.join(name);
    fs::write(&path, bytes).unwrap();
    path
}

fn tiling_opts(threads: usize) -> IndexOptions {
    IndexOptions {
        threads,
        tile_threshold_shapes: 12,
        leaf_target_shapes: 4,
        ..IndexOptions::default()
    }
}

// ---------------------------------------------------------------------------------------
// Querying.
// ---------------------------------------------------------------------------------------

/// Every polygon of an exact flat query, as `(layer, points)`, sorted: the same set of polygons
/// whatever order they came in.
type Canon = Vec<(LayerKey, Vec<Point>)>;

fn canon(events: Vec<QueryEvent>) -> Canon {
    let mut out: Canon = Vec::new();
    for e in events {
        if let QueryEvent::Shapes(b) = e {
            for w in b.starts.windows(2) {
                out.push((b.key, b.points[w[0] as usize..w[1] as usize].to_vec()));
            }
        }
    }
    out.sort();
    out
}

fn exact_query(top: CellId) -> Query {
    Query {
        texts: false,
        ..Query::flat(top)
    }
}

fn exact_options() -> QueryOptions {
    QueryOptions {
        max_depth: u32::MAX,
        max_instances: u64::MAX,
        ..QueryOptions::default()
    }
}

fn preview_events(
    sk: &Skeleton,
    q: &Query,
) -> (Vec<QueryEvent>, rectilis_index::query::QueryStats) {
    let mut events = Vec::new();
    let stats = sk
        .query(q, &exact_options(), None, &mut |e: QueryEvent| {
            events.push(e);
            Control::Continue
        })
        .unwrap();
    (events, stats.stats)
}

// ---------------------------------------------------------------------------------------
// An observer that hands everything to a skeleton and watches.
// ---------------------------------------------------------------------------------------

type Hook<'a> = Box<dyn Fn(&Skeleton) + Sync + 'a>;
type VersionHook<'a> = Box<dyn Fn(&Skeleton, usize) + Sync + 'a>;
type PublishHook<'a> = Box<dyn Fn(&Skeleton, &dyn Fn()) + Sync + 'a>;

struct Tap<'a> {
    sk: &'a Skeleton,
    /// The cell whose coverage version is sampled.
    top: &'a str,
    /// Make the skeleton put what it has in the snapshot after every call that brings coverage
    /// (a build does that at most every 100 ms).
    eager: bool,
    versions: Mutex<Vec<u32>>,
    scan_over: AtomicBool,
    boxes_calls: AtomicUsize,
    tiles_calls: AtomicUsize,
    publishing_calls: AtomicUsize,
    /// Run when the build says it is publishing, before the skeleton is told.
    on_publishing: Option<Hook<'a>>,
    /// Run after the skeleton has been told of a cell's tiles.
    on_tiles: Option<Hook<'a>>,
    /// Run on the first and the second version of the cell's coverage that are seen.
    on_version: Option<VersionHook<'a>>,
    /// Run in place of telling the skeleton it is publishing; the second argument does that.
    around_publishing: Option<PublishHook<'a>>,
    /// The last offset reached in each cell, and whether one went back or passed the file.
    reached: Mutex<BTreeMap<String, u64>>,
    reached_wrong: AtomicBool,
    file_len: u64,
}

impl<'a> Tap<'a> {
    fn new(sk: &'a Skeleton, top: &'a str) -> Tap<'a> {
        Tap {
            sk,
            top,
            eager: true,
            versions: Mutex::new(Vec::new()),
            scan_over: AtomicBool::new(false),
            boxes_calls: AtomicUsize::new(0),
            tiles_calls: AtomicUsize::new(0),
            publishing_calls: AtomicUsize::new(0),
            on_publishing: None,
            on_tiles: None,
            on_version: None,
            around_publishing: None,
            reached: Mutex::new(BTreeMap::new()),
            reached_wrong: AtomicBool::new(false),
            file_len: u64::MAX,
        }
    }
}

impl BuildObserver for Tap<'_> {
    fn waiting_for_lock(&self, waiting: bool) {
        self.sk.waiting_for_lock(waiting);
    }

    fn cell(&self, cell: &ScannedCell<'_>) {
        self.sk.cell(cell);
    }

    fn names(&self, cells: &[(String, u64)]) {
        self.sk.names(cells);
        self.scan_over.store(true, Ordering::SeqCst);
    }

    fn wants_progressive(&self) -> bool {
        true
    }

    fn shape_boxes(&self, cell: &CellName, reached: u64, boxes: &[(LayerKey, Rect)]) {
        self.boxes_calls.fetch_add(1, Ordering::SeqCst);
        {
            let name = format!("{cell:?}");
            let mut last = self.reached.lock().unwrap();
            let before = last.insert(name, reached).unwrap_or(0);
            if reached < before || reached > self.file_len || boxes.is_empty() {
                self.reached_wrong.store(true, Ordering::SeqCst);
            }
        }
        self.sk.shape_boxes(cell, reached, boxes);
        if self.eager {
            self.sk.flush_progress();
        }
        if self.scan_over.load(Ordering::SeqCst) {
            return;
        }
        let snap = self.sk.snapshot();
        let Some(id) = snap.cell_by_name(self.top) else {
            return;
        };
        if snap.scan_coverage(id).is_none() {
            return;
        }
        let v = snap.version(id);
        let mut seen = self.versions.lock().unwrap();
        if seen.last() != Some(&v) {
            seen.push(v);
            if let Some(f) = &self.on_version {
                f(self.sk, seen.len());
            }
        }
    }

    fn tiles_written(&self, cell: &str, tiles: &WrittenTiles<'_>) {
        self.tiles_calls.fetch_add(1, Ordering::SeqCst);
        self.sk.tiles_written(cell, tiles);
        if self.eager {
            self.sk.flush_progress();
        }
        if let Some(f) = &self.on_tiles {
            f(self.sk);
        }
    }

    fn publishing(&self) {
        self.publishing_calls.fetch_add(1, Ordering::SeqCst);
        if self.eager {
            self.sk.flush_progress();
        }
        if let Some(f) = &self.on_publishing {
            f(self.sk);
        }
        match &self.around_publishing {
            Some(f) => f(self.sk, &|| self.sk.publishing()),
            None => self.sk.publishing(),
        }
    }
}

// ---------------------------------------------------------------------------------------
// The scan fills a huge cell in while it is read.
// ---------------------------------------------------------------------------------------

fn flat_bytes() -> u64 {
    if cfg!(debug_assertions) {
        32 << 20
    } else {
        256 << 20
    }
}

#[test]
fn flat_cell_shows_density_during_scan() {
    let src = flat_file(flat_bytes(), false);
    let sk = Skeleton::open(&src, &SkeletonOptions::default()).unwrap();
    let top = sk.snapshot().cell_by_name("TOP").expect("TOP");
    let drawn = AtomicUsize::new(0);
    let mut tap = Tap::new(&sk, "TOP");
    tap.file_len = fs::metadata(&src).unwrap().len();
    tap.on_version = Some(Box::new(|sk, nth| {
        // The second look at the cell while it is still being scanned.
        if nth != 2 {
            return;
        }
        let snap = sk.snapshot();
        let bbox = snap.cell(top).unwrap().bbox.expect("strict boxes");
        let q = Query {
            min_feature: (bbox.max_side() / 256).max(1),
            texts: false,
            ..Query::flat(top)
        };
        let (events, _) = {
            let mut events = Vec::new();
            let stats = sk
                .query(&q, &QueryOptions::with_lod(), None, &mut |e: QueryEvent| {
                    events.push(e);
                    Control::Continue
                })
                .unwrap();
            (events, stats)
        };
        let grids: usize = events
            .iter()
            .map(|e| match e {
                QueryEvent::Coverage(v) => v.len(),
                _ => 0,
            })
            .sum();
        drawn.store(grids, Ordering::SeqCst);
        assert!(
            !events.iter().any(|e| matches!(e, QueryEvent::CellBoxes(_))),
            "the cell is drawn from its coverage, not as an outline"
        );
    }));
    let opts = IndexOptions {
        threads: 4,
        ..IndexOptions::default()
    };
    let dir = scratch();
    let out = dir.path().join("a.idx");
    let (_, report) = open_or_build_observed(&src, Some(&out), &opts, &mut |_| {}, &tap).unwrap();
    assert!(report.built);
    assert!(
        !tap.reached_wrong.load(Ordering::SeqCst),
        "the offset reached never goes back or past the file"
    );
    let far = tap
        .reached
        .lock()
        .unwrap()
        .values()
        .copied()
        .max()
        .unwrap_or(0);
    assert!(
        far > tap.file_len / 2,
        "it gets near the end of the file: {far}"
    );
    let seen = tap.versions.lock().unwrap().clone();
    assert!(
        seen.len() >= 3,
        "the cell's version moved {} times during the scan: {seen:?}",
        seen.len()
    );
    assert!(
        drawn.load(Ordering::SeqCst) > 0,
        "a preview query of the top during the scan yields Coverage events"
    );
    let snap = sk.snapshot();
    let cov = snap.scan_coverage(top).expect("coverage at the end");
    assert!(cov.complete, "the last coverage is of the whole cell");
    assert_eq!(cov.side, SCAN_SIDE);
    assert!(cov.layers.len() > 1);
    let counts = sk.read_counts();
    assert_eq!(
        counts.sequential_scans, 0,
        "the skeleton read nothing itself"
    );
    assert_eq!(counts.non_strict_cell_reads, 0);
}

// ---------------------------------------------------------------------------------------
// The scan's coverage is the index's.
// ---------------------------------------------------------------------------------------

/// The share of each cell of a `SCAN_SIDE` squared grid over `bounds` that the boxes cover,
/// as the scan sums them, from the index's own shapes: the truth `ScanCoverage` should match.
fn truth(bounds: &Rect, boxes: &[Rect]) -> Vec<f64> {
    let n = SCAN_SIDE as usize;
    let span = i128::from(bounds.max.x) - i128::from(bounds.min.x);
    let cell = span as f64 / n as f64;
    let mut share = vec![0.0f64; n * n];
    for b in boxes {
        let (x0, x1) = (
            (i128::from(b.min.x) - i128::from(bounds.min.x)) as f64,
            (i128::from(b.max.x) - i128::from(bounds.min.x)) as f64,
        );
        let (y0, y1) = (
            (i128::from(b.min.y) - i128::from(bounds.min.y)) as f64,
            (i128::from(b.max.y) - i128::from(bounds.min.y)) as f64,
        );
        if x1 <= x0 || y1 <= y0 {
            continue;
        }
        let cx0 = ((x0 / cell) as usize).min(n - 1);
        let cx1 = (((x1 - 1e-9) / cell) as usize).min(n - 1);
        let cy0 = ((y0 / cell) as usize).min(n - 1);
        let cy1 = (((y1 - 1e-9) / cell) as usize).min(n - 1);
        for cy in cy0..=cy1 {
            let h = (y1.min((cy + 1) as f64 * cell) - y0.max(cy as f64 * cell)).max(0.0);
            for cx in cx0..=cx1 {
                let w = (x1.min((cx + 1) as f64 * cell) - x0.max(cx as f64 * cell)).max(0.0);
                share[cy * n + cx] += w * h / (cell * cell);
            }
        }
    }
    share
}

fn index_boxes(events: Vec<QueryEvent>) -> BTreeMap<LayerKey, Vec<Rect>> {
    let mut out: BTreeMap<LayerKey, Vec<Rect>> = BTreeMap::new();
    for e in events {
        if let QueryEvent::Shapes(b) = e {
            for w in b.starts.windows(2) {
                let pts = &b.points[w[0] as usize..w[1] as usize];
                if let Some(r) = Rect::bounding(pts.iter().copied()) {
                    out.entry(b.key).or_default().push(r);
                }
            }
        }
    }
    out
}

fn check_scan_matches_index(fill: bool) {
    let bytes: u64 = if cfg!(debug_assertions) {
        8 << 20
    } else {
        32 << 20
    };
    let src = flat_file(bytes, fill);
    let dir = scratch();
    let sk = Skeleton::open(&src, &SkeletonOptions::default()).unwrap();
    let tap = Tap::new(&sk, "TOP");
    let opts = IndexOptions {
        threads: 2,
        ..IndexOptions::default()
    };
    let out = dir.path().join("a.idx");
    let (idx, _) = open_or_build_observed(&src, Some(&out), &opts, &mut |_| {}, &tap).unwrap();
    let snap = sk.snapshot();
    let top = snap.cell_by_name("TOP").unwrap();
    let cov: &ScanCoverage = snap.scan_coverage(top).expect("coverage");
    assert!(cov.complete);
    // The index's exact shapes, boxes of each layer.
    let mut events = Vec::new();
    let itop = idx.cell_by_name("TOP").unwrap();
    idx.query(
        &exact_query(itop),
        &exact_options(),
        &mut |e: QueryEvent| {
            events.push(e);
            Control::Continue
        },
    )
    .unwrap();
    let by_layer = index_boxes(events);
    let mut compared = 0;
    for (key, grid) in &cov.layers {
        let Some(key) = key else { continue };
        let want = truth(&cov.bounds, &by_layer[key]);
        assert_eq!(grid.len(), want.len());
        for (i, (&got, &w)) in grid.iter().zip(&want).enumerate() {
            let expect = if w <= 0.0 {
                0.0
            } else {
                (w.min(1.0) * 255.0).round().max(1.0)
            };
            assert!(
                (f64::from(got) - expect).abs() <= 32.0,
                "fill {fill}, layer {key:?}, cell {i}: scan {got}, index {expect}"
            );
            compared += 1;
        }
    }
    assert!(compared > 0);
    // Every layer the index has is there.
    for key in by_layer.keys() {
        assert!(
            cov.layers.iter().any(|(k, _)| k.as_ref() == Some(key)),
            "layer {key:?}"
        );
    }
}

#[test]
fn scan_coverage_matches_index_coverage() {
    check_scan_matches_index(false);
    // Repetitions of many copies are spread over their extent.
    check_scan_matches_index(true);
}

// ---------------------------------------------------------------------------------------
// Tiles written give exact shapes.
// ---------------------------------------------------------------------------------------

#[test]
fn written_tiles_give_exact_shapes() {
    let bytes: u64 = if cfg!(debug_assertions) {
        8 << 20
    } else {
        32 << 20
    };
    let src = flat_file(bytes, false);
    let dir = scratch();
    let sk = Skeleton::open(&src, &SkeletonOptions::default()).unwrap();
    let top = sk.snapshot().cell_by_name("TOP").unwrap();
    let before: Mutex<Option<(Canon, usize, u64)>> = Mutex::new(None);
    let handles_open: AtomicUsize = AtomicUsize::new(usize::MAX);
    let mut tap = Tap::new(&sk, "TOP");
    tap.on_publishing = Some(Box::new(|sk| {
        let snap = sk.snapshot();
        assert!(snap.has_written_tiles(top), "the cell's tiles are written");
        handles_open.store(sk.open_section_handles(), Ordering::SeqCst);
        let (events, stats) = preview_events(sk, &exact_query(top));
        *before.lock().unwrap() =
            Some((canon(events), stats.tiles_read as usize, stats.cell_boxes));
    }));
    let opts = IndexOptions {
        threads: 4,
        tile_all: true,
        ..IndexOptions::default()
    };
    let out = dir.path().join("a.idx");
    let (idx, _) = open_or_build_observed(&src, Some(&out), &opts, &mut |_| {}, &tap).unwrap();
    let (got, tiles_read, boxes) = before
        .lock()
        .unwrap()
        .take()
        .expect("queried at publishing");
    assert!(tiles_read > 0, "the shapes came from the written tiles");
    assert_eq!(boxes, 0, "no outline stands in for the cell");
    assert!(handles_open.load(Ordering::SeqCst) > 0);
    let counts = sk.read_counts();
    assert_eq!(counts.cells_read, 0, "nothing was decoded to get them");
    let mut events = Vec::new();
    let itop = idx.cell_by_name("TOP").unwrap();
    idx.query(
        &exact_query(itop),
        &exact_options(),
        &mut |e: QueryEvent| {
            events.push(e);
            Control::Continue
        },
    )
    .unwrap();
    let want = canon(events);
    assert!(!want.is_empty());
    assert_eq!(got.len(), want.len());
    assert!(got == want, "the same polygons as the index's");
    // After publishing the cell falls back to its coverage.
    assert_eq!(sk.open_section_handles(), 0);
    assert!(!sk.snapshot().has_written_tiles(top));
}

// ---------------------------------------------------------------------------------------
// Handles.
// ---------------------------------------------------------------------------------------

#[test]
fn publishing_drops_section_handles() {
    let dir = scratch();
    let src = write_source(
        dir.path(),
        "c.oas",
        &oasis_bytes(chain_specs(40, 1_100), NameMode::Inline, true),
    );
    // Without an observer and with one, at one thread: the same disk is held.
    let plain = dir.path().join("plain.idx");
    let (_, plain_report) =
        open_or_build(&src, Some(&plain), &tiling_opts(1), &mut |_| {}).unwrap();
    let sk = Skeleton::open(&src, &SkeletonOptions::default()).unwrap();
    let during = AtomicUsize::new(usize::MAX);
    let mut tap = Tap::new(&sk, "C39");
    tap.on_publishing = Some(Box::new(|sk| {
        during.store(sk.open_section_handles(), Ordering::SeqCst);
    }));
    let watched = dir.path().join("watched.idx");
    let (_, report) =
        open_or_build_observed(&src, Some(&watched), &tiling_opts(1), &mut |_| {}, &tap).unwrap();
    assert_eq!(tap.publishing_calls.load(Ordering::SeqCst), 1);
    assert!(tap.tiles_calls.load(Ordering::SeqCst) > 0);
    assert!(
        during.load(Ordering::SeqCst) > 0,
        "handles are open while tiles are being read"
    );
    assert_eq!(sk.open_section_handles(), 0, "none remain after publishing");
    assert_eq!(report.work_peak_bytes, plain_report.work_peak_bytes);
    assert_eq!(report.publish_extra_bytes, plain_report.publish_extra_bytes);
    assert_eq!(report.tile_bytes, plain_report.tile_bytes);

    // A build that ends in failure lets go of them too: cancelled after the first cell's tiles.
    let flag = CancelFlag::new();
    let (f2, held) = (flag.clone(), AtomicUsize::new(0));
    let sk2 = Skeleton::open(&src, &SkeletonOptions::default()).unwrap();
    let mut tap2 = Tap::new(&sk2, "C39");
    tap2.on_tiles = Some(Box::new(|sk| {
        held.store(sk.open_section_handles(), Ordering::SeqCst);
        f2.cancel();
    }));
    let opts = IndexOptions {
        cancel: Some(flag),
        ..tiling_opts(1)
    };
    let result = open_or_build_observed(
        &src,
        Some(&dir.path().join("x.idx")),
        &opts,
        &mut |_| {},
        &tap2,
    );
    assert!(
        matches!(result, Err(IndexError::Cancelled)),
        "{:?}",
        result.map(|_| ())
    );
    assert!(held.load(Ordering::SeqCst) > 0);
    assert_eq!(
        sk2.open_section_handles(),
        0,
        "a cancelled build releases them"
    );
    assert_eq!(tap2.publishing_calls.load(Ordering::SeqCst), 1);
}

// ---------------------------------------------------------------------------------------
// Off without an observer that wants it.
// ---------------------------------------------------------------------------------------

#[derive(Default)]
struct Counting {
    progressive: bool,
    boxes: AtomicUsize,
    tiles: AtomicUsize,
    publishing: AtomicUsize,
}

impl BuildObserver for Counting {
    fn wants_progressive(&self) -> bool {
        self.progressive
    }

    fn shape_boxes(&self, _cell: &CellName, _reached: u64, boxes: &[(LayerKey, Rect)]) {
        assert!(boxes.len() <= rectilis_index::observe::OBSERVED_BOXES);
        self.boxes.fetch_add(1, Ordering::SeqCst);
    }

    fn tiles_written(&self, _cell: &str, _tiles: &WrittenTiles<'_>) {
        self.tiles.fetch_add(1, Ordering::SeqCst);
    }

    fn publishing(&self) {
        self.publishing.fetch_add(1, Ordering::SeqCst);
    }
}

/// Every section but META, by kind.
fn sections(path: &Path) -> BTreeMap<u32, Vec<u8>> {
    let bytes = fs::read(path).unwrap();
    let (h, _) = Header::read_from_prefix(&bytes).unwrap();
    let at = h.section_table_offset.get() as usize;
    let n = h.section_count.get() as usize;
    let table = &bytes[at..at + n * std::mem::size_of::<SectionEntry>()];
    <[SectionEntry]>::ref_from_bytes(table)
        .unwrap()
        .iter()
        .filter(|e| e.kind.get() != section::META)
        .map(|e| {
            let (o, l) = (e.offset.get() as usize, e.len.get() as usize);
            (e.kind.get(), bytes[o..o + l].to_vec())
        })
        .collect()
}

/// What a report says that does not depend on timing or on where the index is.
fn stable(r: &rectilis_index::build::IndexReport, exact_peaks: bool) -> String {
    let mut s = format!(
        "{} {:?} {} {} {} {} {} {} {} {} {} {} {} {} {} {:?} {:?}",
        r.built,
        r.reason,
        r.source_bytes,
        r.index_bytes,
        r.tile_bytes,
        r.tables_bytes,
        r.instance_bytes,
        r.cells,
        r.instances,
        r.tiled_cells,
        r.tiles,
        r.source_scans,
        r.ghost_count,
        r.cblock,
        r.gzip,
        r.strict,
        r.skipped,
    );
    if exact_peaks {
        s += &format!(
            " {} {} {} {}",
            r.work_peak_bytes, r.publish_extra_bytes, r.table_memory_bytes, r.tiling_peak_bytes
        );
    }
    s
}

#[test]
fn progressive_off_without_observer() {
    for (label, strict, names) in [
        ("strict", true, NameMode::ExplicitNumbers),
        ("non-strict", false, NameMode::Inline),
        ("non-strict numbered", false, NameMode::ExplicitNumbers),
    ] {
        for threads in [1usize, 8] {
            let dir = scratch();
            let src = write_source(
                dir.path(),
                "a.oas",
                &oasis_bytes(chain_specs(40, 1_100), names, strict),
            );
            let plain = dir.path().join("plain.idx");
            let (_, plain_report) =
                open_or_build(&src, Some(&plain), &tiling_opts(threads), &mut |_| {}).unwrap();

            // An observer that does not ask is not called.
            let quiet = Counting::default();
            let q = dir.path().join("quiet.idx");
            let (_, quiet_report) =
                open_or_build_observed(&src, Some(&q), &tiling_opts(threads), &mut |_| {}, &quiet)
                    .unwrap();
            assert_eq!(quiet.boxes.load(Ordering::SeqCst), 0, "{label}");
            assert_eq!(quiet.tiles.load(Ordering::SeqCst), 0, "{label}");
            assert_eq!(quiet.publishing.load(Ordering::SeqCst), 0, "{label}");

            // One that asks is called, and the index and the report are the same.
            let eager = Counting {
                progressive: true,
                ..Counting::default()
            };
            let e = dir.path().join("eager.idx");
            let (_, eager_report) =
                open_or_build_observed(&src, Some(&e), &tiling_opts(threads), &mut |_| {}, &eager)
                    .unwrap();
            assert!(eager.boxes.load(Ordering::SeqCst) > 0, "{label}");
            assert!(eager.tiles.load(Ordering::SeqCst) > 0, "{label}");
            assert_eq!(eager.publishing.load(Ordering::SeqCst), 1, "{label}");

            let exact = threads == 1;
            let want = stable(&plain_report, exact);
            assert_eq!(stable(&quiet_report, exact), want, "{label} at {threads}");
            assert_eq!(stable(&eager_report, exact), want, "{label} at {threads}");
            let base = sections(&plain);
            for other in [&q, &e] {
                let got = sections(other);
                assert_eq!(base.len(), got.len());
                for (k, bytes) in &base {
                    assert!(
                        bytes == &got[k],
                        "{label} at {threads}: section {k} differs"
                    );
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------------------
// Refusal does not depend on being watched (N1).
// ---------------------------------------------------------------------------------------

/// The smallest budget, to within `STEP`, at which `accepts` says yes (it says no at `lo`).
fn least_budget(lo: u64, hi: u64, accepts: &dyn Fn(u64) -> bool) -> u64 {
    const STEP: u64 = 4 << 10;
    let (mut lo, mut hi) = (lo, hi);
    assert!(!accepts(lo) && accepts(hi));
    while hi - lo > STEP {
        let mid = lo + (hi - lo) / 2;
        if accepts(mid) {
            hi = mid;
        } else {
            lo = mid;
        }
    }
    hi
}

/// Many cells with long names, one that places a great many of them, and tiled cells: the
/// per-cell tables and a cell's instances are what the budget refuses, and the tiled cells
/// exercise the scan's buffer and the tile hook.
fn refusal_cells() -> Vec<(String, Vec<Element>)> {
    let mut cells: Vec<(String, Vec<Element>)> = (0..20_000i64)
        .map(|c| {
            let mut elements: Vec<Element> = (0..(if c % 200 == 0 { 40 } else { 2 }))
                .map(|k| oasis_rect(1 + k as u64 % 3, k * 11, c, 5, 6))
                .collect();
            if c > 0 && c % 7 != 0 {
                elements.push(oasis_place(
                    &format!("a_long_cell_name_{:05}", c - 1),
                    Point::new(1, 0),
                    None,
                ));
            }
            (format!("a_long_cell_name_{c:05}"), elements)
        })
        .collect();
    cells.push((
        "TOP".to_string(),
        (0..2_000i64)
            .map(|k| {
                oasis_place(
                    &format!("a_long_cell_name_{:05}", k * 9),
                    Point::new(k, 0),
                    None,
                )
            })
            .collect(),
    ));
    cells
}

#[test]
fn progressive_does_not_change_refusal() {
    let cells = refusal_cells();
    for (label, strict, names) in [
        ("strict", true, NameMode::ExplicitNumbers),
        ("non-strict", false, NameMode::Inline),
    ] {
        let dir = scratch();
        let src = write_source(
            dir.path(),
            "r.oas",
            &oasis_bytes(cells.clone(), names, strict),
        );
        for threads in [1usize, 8] {
            let opts = |budget: u64| IndexOptions {
                memory_budget: budget,
                threads,
                tile_threshold_shapes: 12,
                leaf_target_shapes: 4,
                ..IndexOptions::default()
            };
            let plain = |budget: u64| {
                let out = dir.path().join(format!("p{budget}.idx"));
                let r = open_or_build(&src, Some(&out), &opts(budget), &mut |_| {});
                let _ = fs::remove_file(&out);
                r.is_ok()
            };
            let watched = |budget: u64| {
                let sk = Skeleton::open(&src, &SkeletonOptions::default()).unwrap();
                let out = dir.path().join(format!("w{budget}.idx"));
                let r = open_or_build_observed(&src, Some(&out), &opts(budget), &mut |_| {}, &sk);
                let _ = fs::remove_file(&out);
                if let Err(e) = &r {
                    assert!(
                        !matches!(e, IndexError::Cancelled),
                        "{label}: refused as cancelled"
                    );
                }
                r.is_ok()
            };
            let least = least_budget(1 << 16, 256 << 20, &plain);
            // At the least that works, and a step (16 KiB) below it, watched or not.
            let below = least.saturating_sub(16 << 10);
            for (budget, accepted) in [(least, true), (below, false)] {
                assert_eq!(
                    plain(budget),
                    accepted,
                    "{label} at {threads} threads: unwatched at {budget}"
                );
                assert_eq!(
                    watched(budget),
                    accepted,
                    "{label} at {threads} threads: watched at {budget}"
                );
            }
        }
    }
}

// ---------------------------------------------------------------------------------------
// A cell of a non-strict file, which the skeleton may not read itself.
// ---------------------------------------------------------------------------------------

fn big_cell(shapes: i64) -> Vec<(String, Vec<Element>)> {
    vec![(
        "BIG".to_string(),
        (0..shapes)
            .map(|k| {
                oasis_rect(
                    1 + (k as u64 % 3),
                    (k * 37) % 100_000,
                    (k * 91) % 80_000,
                    20 + k as u64 % 9,
                    10,
                )
            })
            .collect(),
    )]
}

#[test]
fn sequential_cell_appears_while_it_is_scanned() {
    let dir = scratch();
    let src = write_source(
        dir.path(),
        "s.oas",
        &oasis_bytes(big_cell(600_000), NameMode::Inline, false),
    );
    let sk = Skeleton::open(&src, &SkeletonOptions::default()).unwrap();
    assert_eq!(sk.snapshot().cell_count(), 0);
    let mid: Mutex<Option<(bool, bool, bool, usize)>> = Mutex::new(None);
    let mut tap = Tap::new(&sk, "BIG");
    tap.on_version = Some(Box::new(|sk, nth| {
        if nth != 2 {
            return;
        }
        let snap = sk.snapshot();
        let id = snap.cell_by_name("BIG").unwrap();
        let cell = snap.cell(id).unwrap();
        let (events, _) = preview_events(
            sk,
            &Query {
                min_feature: 100,
                texts: false,
                ..Query::flat(id)
            },
        );
        let grids = events
            .iter()
            .map(|e| match e {
                QueryEvent::Coverage(v) => v.len(),
                _ => 0,
            })
            .sum();
        *mid.lock().unwrap() = Some((
            cell.decoded,
            cell.bbox.is_some(),
            snap.scan_coverage(id).is_some_and(|c| !c.complete),
            grids,
        ));
    }));
    let (_, report) =
        open_or_build_observed(&src, None, &tiling_opts(2), &mut |_| {}, &tap).unwrap();
    let (decoded, boxed, partial, grids) = mid.lock().unwrap().take().expect("seen mid-scan");
    assert!(!decoded, "the cell is not decoded before its scan ends");
    assert!(boxed, "its box is the box of the shapes so far");
    assert!(partial, "its coverage is of part of the cell");
    assert!(grids > 0, "and a query of it draws that");
    assert_eq!(report.source_scans, 1);
    let counts = sk.read_counts();
    assert_eq!(counts.sequential_scans, 0);
    assert_eq!(counts.non_strict_cell_reads, 0);
    assert_eq!(counts.cells_read, 0);
    let snap = sk.snapshot();
    let id = snap.cell_by_name("BIG").unwrap();
    assert!(snap.cell(id).unwrap().decoded);
    assert!(snap.scan_coverage(id).unwrap().complete);
}

#[test]
fn numbered_cells_keep_their_coverage_when_the_names_arrive() {
    let dir = scratch();
    let src = write_source(
        dir.path(),
        "n.oas",
        &oasis_bytes(chain_specs(40, 1_100), NameMode::ExplicitNumbers, false),
    );
    let sk = Skeleton::open(&src, &SkeletonOptions::default()).unwrap();
    let tap = Tap::new(&sk, "C5");
    open_or_build_observed(&src, None, &tiling_opts(2), &mut |_| {}, &tap).unwrap();
    let snap = sk.snapshot();
    for c in 0..40 {
        let id = snap.cell_by_name(&format!("C{c}")).unwrap();
        let cov = snap
            .scan_coverage(id)
            .unwrap_or_else(|| panic!("C{c} has coverage"));
        assert!(cov.complete);
        assert!(cov.layers.len() >= 3);
    }
    assert!(
        snap.cell_by_name("TOP")
            .is_some_and(|t| snap.scan_coverage(t).is_none())
    );
    // Every shape of a cell is counted, the last ones handed over at its end among them.
    for c in [0i64, 5, 39] {
        let id = snap.cell_by_name(&format!("C{c}")).unwrap();
        let mut counted = 0u64;
        sk.query(
            &Query {
                depth: 0,
                min_feature: 10,
                texts: false,
                ..Query::flat(id)
            },
            &QueryOptions::with_lod(),
            None,
            &mut |e: QueryEvent| {
                if let QueryEvent::Coverage(grids) = e {
                    counted += grids
                        .iter()
                        .flat_map(|g| g.layers.iter())
                        .map(|l| l.count)
                        .sum::<u64>();
                }
                Control::Continue
            },
        )
        .unwrap();
        assert_eq!(counted, 1_100 + c as u64, "shapes counted in C{c}");
    }
    assert!(
        (0..snap.cell_count() as u32)
            .filter_map(|i| snap.cell(CellId(i)))
            .all(|c| !c.name.starts_with('#'))
    );
}

#[test]
fn a_cell_with_more_instances_than_the_scan_reports_still_shows_its_shapes() {
    // Once with few shapes, whose coverage comes at the end of the cell, and once with so many
    // that it comes while the cell is read and gives it a box on the way.
    for shapes in [1_500i64, 300_000] {
        a_truncated_top(shapes);
    }
}

fn a_truncated_top(shapes: i64) {
    let dir = scratch();
    let mut top: Vec<Element> = (0..shapes)
        .map(|k| {
            oasis_rect(
                1 + (k as u64 % 2),
                (k * 13) % 9_000,
                (k * 29) % 7_000,
                30,
                20,
            )
        })
        .collect();
    top.extend((0..5_000i64).map(|k| oasis_place("LEAF", Point::new(k * 3, 0), None)));
    let specs = vec![
        ("LEAF".to_string(), vec![oasis_rect(1, 0, 0, 2, 2)]),
        ("TOP".to_string(), top),
    ];
    let src = write_source(
        dir.path(),
        "t.oas",
        &oasis_bytes(specs, NameMode::Inline, false),
    );
    let sk = Skeleton::open(&src, &SkeletonOptions::default()).unwrap();
    let mid_scan_box = AtomicBool::new(false);
    let mut tap = Tap::new(&sk, "TOP");
    tap.on_version = Some(Box::new(|sk, _| {
        let snap = sk.snapshot();
        let id = snap.cell_by_name("TOP").unwrap();
        mid_scan_box.fetch_or(snap.cell(id).unwrap().bbox.is_some(), Ordering::SeqCst);
    }));
    let out = dir.path().join("t.idx");
    open_or_build_observed(&src, Some(&out), &tiling_opts(2), &mut |_| {}, &tap).unwrap();
    assert_eq!(
        mid_scan_box.load(Ordering::SeqCst),
        shapes > 100_000,
        "{shapes} shapes: a big cell has a box while it is read"
    );
    let snap = sk.snapshot();
    let id = snap.cell_by_name("TOP").unwrap();
    let cell = snap.cell(id).unwrap();
    assert!(!cell.placements_complete);
    assert!(
        cell.bbox.is_none(),
        "{shapes} shapes: the box is not known until the index lands"
    );
    let (events, _) = preview_events(
        &sk,
        &Query {
            min_feature: 50,
            texts: false,
            ..Query::flat(id)
        },
    );
    let grids: usize = events
        .iter()
        .map(|e| match e {
            QueryEvent::Coverage(v) => v.len(),
            _ => 0,
        })
        .sum();
    assert_eq!(grids, 1, "its own shapes are drawn from their coverage");
}

// ---------------------------------------------------------------------------------------
// What a walk does with coverage.
// ---------------------------------------------------------------------------------------

#[test]
fn coverage_follows_the_view() {
    let src = flat_file(4 << 20, false);
    // No decode on demand, so the cell has nothing but its coverage and its outline.
    let sk = Skeleton::open(
        &src,
        &SkeletonOptions {
            on_demand_bytes: 0,
            ..SkeletonOptions::default()
        },
    )
    .unwrap();
    let id = sk.snapshot().cell_by_name("TOP").unwrap();
    let before = {
        let (events, _) = preview_events(&sk, &Query::flat(id));
        // The outline stands in for shapes the preview is not holding, which is neither the
        // depth nor a size: the box opens by itself once the cell's shapes arrive.
        for e in &events {
            if let QueryEvent::CellBoxes(v) = e {
                for b in v {
                    assert_eq!(b.cut, Cut::Preview, "{b:?}");
                }
            }
        }
        events
            .iter()
            .filter(|e| matches!(e, QueryEvent::CellBoxes(_)))
            .count()
    };
    assert_eq!(before, 1, "before the build the cell is an outline");
    let tap = Tap::new(&sk, "TOP");
    let dir = scratch();
    let out = dir.path().join("a.idx");
    open_or_build_observed(
        &src,
        Some(&out),
        &IndexOptions::default(),
        &mut |_| {},
        &tap,
    )
    .unwrap();
    let snap = sk.snapshot();
    let cov = snap.scan_coverage(id).unwrap().clone();
    let b = snap.cell(id).unwrap().bbox.unwrap();
    let lod = |t: rectilis_geom::Transform, region: Option<Rect>| {
        let mut events = Vec::new();
        sk.query(
            &Query {
                transform: t,
                region,
                min_feature: (b.max_side() / 128).max(1),
                texts: false,
                ..Query::flat(id)
            },
            &QueryOptions::with_lod(),
            None,
            &mut |e: QueryEvent| {
                events.push(e);
                Control::Continue
            },
        )
        .unwrap();
        events
    };
    let id_t = rectilis_geom::Transform::IDENTITY;
    // Straight on: grids, one per cell, of the layers that are there.
    let events = lod(id_t, None);
    let grids: Vec<_> = events
        .iter()
        .flat_map(|e| match e {
            QueryEvent::Coverage(v) => v.clone(),
            _ => Vec::new(),
        })
        .collect();
    assert_eq!(grids.len(), 1);
    assert_eq!(grids[0].bbox, cov.bounds);
    assert_eq!(grids[0].side, SCAN_SIDE);
    assert_eq!(grids[0].layers.len(), cov.layers.len());
    assert!(!events.iter().any(|e| matches!(e, QueryEvent::CellBoxes(_))));
    // A quarter turn is a grid too, turned.
    let quarter = rectilis_geom::Transform {
        rotation_deg: 90.0,
        ..id_t
    };
    let events = lod(quarter, None);
    assert!(
        events
            .iter()
            .any(|e| matches!(e, QueryEvent::Coverage(g) if g[0].orient.swap))
    );
    // Any other turn is densities.
    let skew = rectilis_geom::Transform {
        rotation_deg: 30.0,
        ..id_t
    };
    let events = lod(skew, None);
    assert!(
        events
            .iter()
            .any(|e| matches!(e, QueryEvent::Densities(d) if !d.is_empty()))
    );
    assert!(!events.iter().any(|e| matches!(e, QueryEvent::Coverage(_))));
    // A region the cell is not in draws nothing, not even an outline.
    let away = Rect {
        min: Point::new(b.max.x + 1_000, b.max.y + 1_000),
        max: Point::new(b.max.x + 2_000, b.max.y + 2_000),
    };
    assert!(lod(id_t, Some(away)).is_empty());
    // A layer filter that excludes every layer draws no grid.
    let mut events = Vec::new();
    sk.query(
        &Query {
            layers: rectilis_index::query::LayerFilter::Only(vec![LayerKey {
                layer: 9_999,
                datatype: 0,
            }]),
            min_feature: (b.max_side() / 128).max(1),
            texts: false,
            ..Query::flat(id)
        },
        &QueryOptions::with_lod(),
        None,
        &mut |e: QueryEvent| {
            events.push(e);
            Control::Continue
        },
    )
    .unwrap();
    assert!(!events.iter().any(|e| matches!(e, QueryEvent::Coverage(_))));
}

#[test]
fn coverage_is_the_same_at_any_thread_count() {
    let dir = scratch();
    let src = write_source(
        dir.path(),
        "d.oas",
        &oasis_bytes(chain_specs(300, 1_100), NameMode::ExplicitNumbers, true),
    );
    let mut runs = Vec::new();
    for threads in [1usize, 8] {
        let sk = Skeleton::open(&src, &SkeletonOptions::default()).unwrap();
        let tap = Tap::new(&sk, "C5");
        let out = dir.path().join(format!("t{threads}.idx"));
        open_or_build_observed(&src, Some(&out), &tiling_opts(threads), &mut |_| {}, &tap).unwrap();
        let snap = sk.snapshot();
        let all: Vec<Option<ScanCoverage>> = (0..snap.cell_count() as u32)
            .map(|i| snap.scan_coverage(CellId(i)).cloned())
            .collect();
        assert!(all.iter().filter(|c| c.is_some()).count() >= 300);
        runs.push(all);
    }
    assert!(
        runs[0] == runs[1],
        "the same grids whatever the thread count"
    );
}

#[test]
fn publishing_ends_reads_in_flight() {
    let bytes: u64 = if cfg!(debug_assertions) {
        8 << 20
    } else {
        32 << 20
    };
    let src = flat_file(bytes, false);
    let sk = Skeleton::open(&src, &SkeletonOptions::default()).unwrap();
    let top = sk.snapshot().cell_by_name("TOP").unwrap();
    let stop = AtomicBool::new(false);
    let failed = AtomicUsize::new(0);
    let ran = AtomicUsize::new(0);
    let after = AtomicUsize::new(usize::MAX);
    let mut tap = Tap::new(&sk, "TOP");
    tap.around_publishing = Some(Box::new(|sk, tell| {
        std::thread::scope(|s| {
            for _ in 0..3 {
                s.spawn(|| {
                    while !stop.load(Ordering::SeqCst) {
                        let result = sk.query(
                            &exact_query(top),
                            &exact_options(),
                            None,
                            &mut |_: QueryEvent| Control::Continue,
                        );
                        match result {
                            Ok(_) => ran.fetch_add(1, Ordering::SeqCst),
                            Err(_) => failed.fetch_add(1, Ordering::SeqCst),
                        };
                    }
                });
            }
            std::thread::sleep(std::time::Duration::from_millis(30));
            tell();
            after.store(sk.open_section_handles(), Ordering::SeqCst);
            std::thread::sleep(std::time::Duration::from_millis(30));
            stop.store(true, Ordering::SeqCst);
        });
    }));
    let opts = IndexOptions {
        threads: 4,
        tile_all: true,
        ..IndexOptions::default()
    };
    let dir = scratch();
    let out = dir.path().join("a.idx");
    open_or_build_observed(&src, Some(&out), &opts, &mut |_| {}, &tap).unwrap();
    assert_eq!(failed.load(Ordering::SeqCst), 0, "no query failed");
    assert!(ran.load(Ordering::SeqCst) > 0);
    assert_eq!(
        after.load(Ordering::SeqCst),
        0,
        "no handle is open when publishing returns, whatever was reading"
    );
}

/// How much a watching skeleton adds to a build of a big flat cell. Prints the times; run with
/// `cargo test --release -p rectilis-index --test progressive -- --ignored --nocapture overhead`.
#[test]
#[ignore = "a measurement, not a check"]
fn overhead_of_watching_a_flat_cell() {
    use std::time::Instant;
    let src = flat_file(256 << 20, false);
    let opts = IndexOptions {
        threads: 4,
        ..IndexOptions::default()
    };
    for round in 0..2 {
        let dir = scratch();
        let t = Instant::now();
        let (_, plain_report) =
            open_or_build(&src, Some(&dir.path().join("a.idx")), &opts, &mut |_| {}).unwrap();
        let plain = t.elapsed();
        let sk = Skeleton::open(&src, &SkeletonOptions::default()).unwrap();
        let t = Instant::now();
        let (_, report) = open_or_build_observed(
            &src,
            Some(&dir.path().join("b.idx")),
            &opts,
            &mut |_| {},
            &sk,
        )
        .unwrap();
        let watched = t.elapsed();
        let scan = |r: &rectilis_index::build::IndexReport| {
            r.phase_ms
                .iter()
                .find(|(p, _)| *p == rectilis_index::build::Phase::Scan)
                .map_or(0, |p| p.1)
        };
        println!(
            "round {round}: plain {plain:?}, watched {watched:?}; scan phase {} ms plain, {} ms watched; coverage {} bytes",
            scan(&plain_report),
            scan(&report),
            sk.snapshot().progressive_bytes()
        );
    }
}

#[test]
fn a_part_too_big_to_hold_is_drawn_from_its_coverage() {
    let dir = scratch();
    // One polygon of two million vertices makes a part of its own that decodes to about 40 MiB,
    // more than a query is sized for; three rectangles beside it are ordinary.
    let n = 2_000_000i64;
    let mut points: Vec<Point> = (0..n).map(|i| Point::new(i * 3, (i % 2) * 5)).collect();
    points.push(Point::new(n * 3, -10));
    points.push(Point::new(0, -10));
    let mut elements = vec![
        oasis_rect(1, 0, 20, 30, 30),
        oasis_rect(1, 100, 20, 30, 30),
        oasis_rect(1, 200, 20, 30, 30),
    ];
    elements.push(Element::Polygon(rectilis_oasis::Polygon {
        layer: 2,
        datatype: 0,
        points,
        repetition: None,
        properties: vec![],
    }));
    let src = write_source(
        dir.path(),
        "big.oas",
        &oasis_bytes(vec![("TOP".to_string(), elements)], NameMode::Inline, true),
    );
    let sk = Skeleton::open(&src, &SkeletonOptions::default()).unwrap();
    let top = sk.snapshot().cell_by_name("TOP").unwrap();
    let seen: Mutex<Option<(usize, usize, u64)>> = Mutex::new(None);
    let mut tap = Tap::new(&sk, "TOP");
    tap.on_publishing = Some(Box::new(|sk| {
        let (events, stats) = preview_events(sk, &exact_query(top));
        let shapes = canon(events.iter().map(copy_event).collect());
        let densities = events
            .iter()
            .map(|e| match e {
                QueryEvent::Densities(d) => d.iter().filter(|d| d.key.layer == 2).count(),
                _ => 0,
            })
            .sum();
        *seen.lock().unwrap() = Some((shapes.len(), densities, stats.tiles_from_coverage));
    }));
    let opts = IndexOptions {
        tile_all: true,
        threads: 2,
        ..IndexOptions::default()
    };
    let out = dir.path().join("big.idx");
    let built = open_or_build_observed(&src, Some(&out), &opts, &mut |_| {}, &tap);
    let (shapes, densities, from_coverage) = seen.lock().unwrap().take().expect("queried");
    built.unwrap();
    assert_eq!(shapes, 3, "the ordinary shapes are exact");
    assert!(
        densities > 0 && from_coverage > 0,
        "the big part is a density"
    );
}

fn copy_event(e: &QueryEvent) -> QueryEvent {
    match e {
        QueryEvent::Shapes(b) => QueryEvent::Shapes(rectilis_index::query::ShapeBatch {
            key: b.key,
            starts: b.starts.clone(),
            points: b.points.clone(),
        }),
        _ => QueryEvent::Densities(Vec::new()),
    }
}

// ---------------------------------------------------------------------------------------
// Many small cells, a skeleton that is used again, a sink that blocks.
// ---------------------------------------------------------------------------------------

/// A non-strict file of `cells` cells of 20 rectangles on 6 layers, written as a stream.
fn many_small_cells(path: &Path, cells: u64) {
    use rectilis_oasis::{OasisStreamWriter, StreamWriteOptions};
    let out = std::io::BufWriter::new(fs::File::create(path).unwrap());
    let mut w = OasisStreamWriter::new(out, "1.0", 1000.0, StreamWriteOptions::default()).unwrap();
    for c in 0..cells {
        w.begin_cell(&format!("S{c}"), &[]).unwrap();
        for k in 0..20u64 {
            w.element(&oasis_rect(
                1 + k % 6,
                (k * 37 + c) as i64 % 900,
                (k * 91) as i64 % 700,
                5 + k % 7,
                6,
            ))
            .unwrap();
        }
        w.end_cell().unwrap();
    }
    use std::io::Write;
    w.finish().unwrap().flush().unwrap();
}

#[test]
fn small_cells_get_no_grids() {
    let dir = scratch();
    let src = dir.path().join("small.oas");
    many_small_cells(&src, 3_000);
    let sk = Skeleton::open(&src, &SkeletonOptions::default()).unwrap();
    let tap = Tap::new(&sk, "S0");
    open_or_build_observed(
        &src,
        Some(&dir.path().join("a.idx")),
        &tiling_opts(2),
        &mut |_| {},
        &tap,
    )
    .unwrap();
    let snap = sk.snapshot();
    assert_eq!(snap.cell_count(), 3_000);
    assert_eq!(snap.progressive_bytes(), 0);
    assert_eq!(sk.summing_bytes(), 0);
}

/// What watching costs a build of many small cells (the cold open of a hierarchical design). Run
/// with `cargo test --release -p rectilis-index --test progressive -- --ignored --nocapture many_cells`.
#[test]
#[ignore = "a measurement"]
fn many_cells_watched_cost_about_the_same() {
    use std::time::Instant;
    let dir = scratch();
    let src = dir.path().join("many.oas");
    many_small_cells(&src, 200_000);
    let opts = IndexOptions {
        threads: 4,
        ..IndexOptions::default()
    };
    for round in 0..2 {
        let t = Instant::now();
        open_or_build(
            &src,
            Some(&dir.path().join(format!("p{round}.idx"))),
            &opts,
            &mut |_| {},
        )
        .unwrap();
        let plain = t.elapsed();
        let sk = Skeleton::open(&src, &SkeletonOptions::default()).unwrap();
        let t = Instant::now();
        open_or_build_observed(
            &src,
            Some(&dir.path().join(format!("w{round}.idx"))),
            &opts,
            &mut |_| {},
            &sk,
        )
        .unwrap();
        let watched = t.elapsed();
        println!("round {round}: plain {plain:?}, watched {watched:?}");
        assert!(
            watched < plain * 5 / 2,
            "watched {watched:?} against plain {plain:?}"
        );
    }
}

#[test]
fn a_skeleton_watches_another_build_after_a_cancelled_one() {
    let dir = scratch();
    // One cell of 200,000 shapes: cancelled inside it, its grids are left half done.
    let src = write_source(
        dir.path(),
        "big.oas",
        &oasis_bytes(big_cell(200_000), NameMode::Inline, false),
    );
    let sk = Skeleton::open(&src, &SkeletonOptions::default()).unwrap();
    let flag = CancelFlag::new();
    struct Cancelling<'a>(&'a Skeleton, &'a CancelFlag);
    impl BuildObserver for Cancelling<'_> {
        fn cell(&self, c: &ScannedCell<'_>) {
            self.0.cell(c);
        }
        fn names(&self, c: &[(String, u64)]) {
            self.0.names(c);
        }
        fn wants_progressive(&self) -> bool {
            true
        }
        fn shape_boxes(&self, cell: &CellName, reached: u64, boxes: &[(LayerKey, Rect)]) {
            self.0.shape_boxes(cell, reached, boxes);
            if self.0.summing_bytes() > 0 {
                self.1.cancel();
            }
        }
        fn tiles_written(&self, cell: &str, t: &WrittenTiles<'_>) {
            self.0.tiles_written(cell, t);
        }
        fn publishing(&self) {
            self.0.publishing();
        }
    }
    let opts = IndexOptions {
        cancel: Some(flag.clone()),
        ..tiling_opts(1)
    };
    let cancelled = open_or_build_observed(
        &src,
        Some(&dir.path().join("a.idx")),
        &opts,
        &mut |_| {},
        &Cancelling(&sk, &flag),
    );
    assert!(matches!(cancelled, Err(IndexError::Cancelled)));
    assert_eq!(sk.summing_bytes(), 0, "the half done grids are let go");
    let budget = SkeletonOptions::default().memory_budget;
    assert_eq!(
        sk.cache().capacity(),
        budget - sk.snapshot().used_bytes(),
        "the cache has what the snapshot leaves"
    );
    assert_eq!(sk.open_section_handles(), 0);

    // The same skeleton watches a second build: tiles are shown, and nothing is counted twice.
    let top = AtomicBool::new(false);
    let mut tap = Tap::new(&sk, "BIG");
    tap.on_publishing = Some(Box::new(|sk| {
        let snap = sk.snapshot();
        let id = snap.cell_by_name("BIG").unwrap();
        top.store(
            snap.has_written_tiles(id) && sk.open_section_handles() > 0,
            Ordering::SeqCst,
        );
    }));
    open_or_build_observed(
        &src,
        Some(&dir.path().join("b.idx")),
        &tiling_opts(1),
        &mut |_| {},
        &tap,
    )
    .unwrap();
    assert!(
        top.load(Ordering::SeqCst),
        "written tiles are shown by the second build"
    );
    let snap = sk.snapshot();
    let id = snap.cell_by_name("BIG").unwrap();
    let mut counted = 0u64;
    sk.query(
        &Query {
            min_feature: 10,
            texts: false,
            ..Query::flat(id)
        },
        &QueryOptions::with_lod(),
        None,
        &mut |e: QueryEvent| {
            if let QueryEvent::Coverage(g) = e {
                counted += g
                    .iter()
                    .flat_map(|g| g.layers.iter())
                    .map(|l| l.count)
                    .sum::<u64>();
            }
            Control::Continue
        },
    )
    .unwrap();
    assert_eq!(counted, 200_000, "each shape counted once");
}

#[test]
fn a_sink_that_blocks_does_not_hold_up_publishing() {
    let bytes: u64 = if cfg!(debug_assertions) {
        8 << 20
    } else {
        32 << 20
    };
    let src = flat_file(bytes, false);
    let dir = scratch();
    let sk = Skeleton::open(&src, &SkeletonOptions::default()).unwrap();
    let top = sk.snapshot().cell_by_name("TOP").unwrap();
    let blocked = AtomicBool::new(false);
    let release = AtomicBool::new(false);
    let published_while_blocked = AtomicBool::new(false);
    let mut tap = Tap::new(&sk, "TOP");
    tap.around_publishing = Some(Box::new(|sk, tell| {
        std::thread::scope(|s| {
            s.spawn(|| {
                let _ = sk.query(
                    &exact_query(top),
                    &exact_options(),
                    None,
                    &mut |_: QueryEvent| {
                        blocked.store(true, Ordering::SeqCst);
                        while !release.load(Ordering::SeqCst) {
                            std::thread::yield_now();
                        }
                        Control::Stop
                    },
                );
            });
            while !blocked.load(Ordering::SeqCst) {
                std::thread::yield_now();
            }
            // The sink is stuck in the middle of the walk of the cell.
            let started = std::time::Instant::now();
            tell();
            published_while_blocked.store(
                started.elapsed() < std::time::Duration::from_secs(5)
                    && sk.open_section_handles() == 0,
                Ordering::SeqCst,
            );
            release.store(true, Ordering::SeqCst);
        });
    }));
    let opts = IndexOptions {
        threads: 4,
        tile_all: true,
        ..IndexOptions::default()
    };
    open_or_build_observed(
        &src,
        Some(&dir.path().join("a.idx")),
        &opts,
        &mut |_| {},
        &tap,
    )
    .unwrap();
    assert!(
        published_while_blocked.load(Ordering::SeqCst),
        "publishing returned, with its handles dropped, while a sink was blocked"
    );
}

#[test]
fn texts_of_a_decoded_cell_are_not_lost_when_its_tiles_are_written() {
    use rectilis_oasis::Text;
    let dir = scratch();
    let mut elements: Vec<Element> = (0..40).map(|k| oasis_rect(1, k * 10, 0, 5, 5)).collect();
    elements.push(Element::Text(Text {
        string: NameRef::Name("LABEL".into()),
        layer: 3,
        texttype: 0,
        at: Point::new(1, 1),
        repetition: None,
        properties: vec![],
    }));
    let src = write_source(
        dir.path(),
        "t.oas",
        &oasis_bytes(vec![("TOP".to_string(), elements)], NameMode::Inline, true),
    );
    let sk = Skeleton::open(&src, &SkeletonOptions::default()).unwrap();
    sk.prepass(&CancelFlag::new(), &mut |_| {}).unwrap();
    let top = sk.snapshot().cell_by_name("TOP").unwrap();
    let texts = AtomicUsize::new(0);
    let mut tap = Tap::new(&sk, "TOP");
    tap.on_publishing = Some(Box::new(|sk| {
        assert!(sk.snapshot().has_written_tiles(top));
        let (events, _) = preview_events(sk, &Query::flat(top));
        let n = events
            .iter()
            .map(|e| match e {
                QueryEvent::Texts(t) => t.len(),
                _ => 0,
            })
            .sum();
        texts.store(n, Ordering::SeqCst);
    }));
    let opts = IndexOptions {
        tile_all: true,
        ..tiling_opts(1)
    };
    open_or_build_observed(
        &src,
        Some(&dir.path().join("a.idx")),
        &opts,
        &mut |_| {},
        &tap,
    )
    .unwrap();
    assert_eq!(texts.load(Ordering::SeqCst), 1);
}
