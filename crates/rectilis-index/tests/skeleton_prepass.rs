// SPDX-License-Identifier: MIT OR Apache-2.0
//! The skeleton's content: cells decoded in parallel before anyone asks (the prepass) and visible
//! cells decoded on demand, one at a time. The shapes a preview emits are the shapes an index
//! emits, nothing but strict OASIS and GDSII is ever read in pieces, and a decode is charged as
//! it grows.
//!
//! A counting allocator watches the live heap so that `DECODE_BYTES_PER_SOURCE_BYTE` is measured,
//! not guessed. Its counters are shared by every test of this file, so the tests take turns.
use std::alloc::{GlobalAlloc, Layout, System};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::{self, File};
use std::io::BufWriter;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Barrier, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use rectilis_fixtures::{LargeMode, LargeOptions, cases, generate_large, library_bytes};
use rectilis_geom::{Point, Rect};
use rectilis_index::build::IndexOptions;
use rectilis_index::model::{CancelFlag, CellId, Control, LayerKey};
use rectilis_index::query::{CellBox, Cut, Query, QueryEvent, QueryOptions};
use rectilis_index::skeleton::{
    DECODE_BYTES_PER_SOURCE_BYTE, PrepassProgress, Skeleton, SkeletonBuilder, SkeletonKind,
    SkeletonOptions, SkeletonSnapshot,
};
use rectilis_index::{IndexError, open_or_build};
use rectilis_oasis::{
    Cell, Element, NameMode, NameRef, OasisLibrary, OasisStreamWriter, Placement, Polygon,
    PropValue, Property, Rectangle, SBoundingBox, StreamWriteOptions, Text, Validation,
    WriteOptions, s_bounding_box, write_oasis,
};

// ---------------------------------------------------------------------------------------
// The counting allocator.
// ---------------------------------------------------------------------------------------

struct Counting;

static CURRENT: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);
static TURN: Mutex<()> = Mutex::new(());

// SAFETY: every call is forwarded unchanged to the system allocator; the counters only observe.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // SAFETY: the caller's contract for `alloc` is passed on as it came.
        let p = unsafe { System.alloc(layout) };
        if !p.is_null() {
            let now = CURRENT.fetch_add(layout.size(), Ordering::Relaxed) + layout.size();
            PEAK.fetch_max(now, Ordering::Relaxed);
        }
        p
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        CURRENT.fetch_sub(layout.size(), Ordering::Relaxed);
        // SAFETY: `ptr` and `layout` are those of an earlier `alloc` through this allocator.
        unsafe { System.dealloc(ptr, layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        // SAFETY: the caller's contract for `realloc` is passed on as it came.
        let p = unsafe { System.realloc(ptr, layout, new_size) };
        if !p.is_null() {
            CURRENT.fetch_sub(layout.size(), Ordering::Relaxed);
            let now = CURRENT.fetch_add(new_size, Ordering::Relaxed) + new_size;
            PEAK.fetch_max(now, Ordering::Relaxed);
        }
        p
    }
}

#[global_allocator]
static ALLOC: Counting = Counting;

fn turn() -> MutexGuard<'static, ()> {
    TURN.lock().unwrap_or_else(PoisonError::into_inner)
}

// ---------------------------------------------------------------------------------------
// Files.
// ---------------------------------------------------------------------------------------

fn pt(x: i64, y: i64) -> Point {
    Point::new(x, y)
}

fn rect_of(x0: i64, y0: i64, x1: i64, y1: i64) -> Rect {
    Rect {
        min: pt(x0, y0),
        max: pt(x1, y1),
    }
}

/// A directory in the target directory, removed when dropped.
fn scratch() -> tempfile::TempDir {
    tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap()
}

/// What a cell of a streamed strict OASIS file holds.
#[derive(Clone, Default)]
struct Spec {
    name: String,
    /// Rectangles of 100 by 100 on layers 1 to 3, 200 apart along rows of 1,000.
    rects: u64,
    /// Triangles on layer 5, along the same grid.
    polys: u64,
    /// Texts on layer 7 at the grid's points.
    texts: u64,
    /// Cells placed, with where.
    places: Vec<(String, Point)>,
}

impl Spec {
    fn new(name: &str, rects: u64) -> Spec {
        Spec {
            name: name.to_string(),
            rects,
            ..Spec::default()
        }
    }
}

fn grid_at(i: u64) -> Point {
    pt((i % 1_000) as i64 * 200, (i / 1_000) as i64 * 200)
}

fn rectangle(i: u64) -> Element {
    Element::Rectangle(Rectangle {
        layer: 1 + i % 3,
        datatype: 0,
        at: grid_at(i),
        width: 100,
        height: 100,
        repetition: None,
        properties: vec![],
    })
}

fn triangle(i: u64) -> Element {
    let o = grid_at(i);
    Element::Polygon(Polygon {
        layer: 5,
        datatype: 0,
        points: vec![o, pt(o.x + 80, o.y), pt(o.x, o.y + 80)],
        repetition: None,
        properties: vec![],
    })
}

fn label(i: u64) -> Element {
    Element::Text(Text {
        string: NameRef::Name("label".to_string()),
        layer: 7,
        texttype: 0,
        at: grid_at(i),
        repetition: None,
        properties: vec![],
    })
}

/// Writes a strict OASIS file of `specs` (children before parents), each cell with its box, with
/// no CBLOCKs, so that a cell's size in the file is what its records take.
fn write_strict(path: &Path, specs: &[Spec]) {
    write_strict_with(path, specs, false);
}

/// As `write_strict`, with the cells' records in CBLOCKs when `cblocks` is set: the regular
/// records of these files deflate to a fiftieth or less, so a cell is small in the file and big
/// once it is decoded.
fn write_strict_with(path: &Path, specs: &[Spec], cblocks: bool) {
    let out = BufWriter::new(File::create(path).unwrap());
    let mut w = OasisStreamWriter::new(
        out,
        "1.0",
        1000.0,
        StreamWriteOptions {
            cblocks,
            ..StreamWriteOptions::default()
        },
    )
    .unwrap();
    w.file_property(&Property {
        name: NameRef::Name("S_BOUNDING_BOXES_AVAILABLE".to_string()),
        values: vec![PropValue::UInt(2)],
        standard: true,
    })
    .unwrap();
    let mut boxes: HashMap<String, Option<Rect>> = HashMap::new();
    for s in specs {
        w.begin_cell(&s.name, &[]).unwrap();
        let mut extent: Option<Rect> = None;
        let mut grow = |r: Rect| extent = Some(extent.map_or(r, |e| e.union(&r)));
        for i in 0..s.rects {
            w.element(&rectangle(i)).unwrap();
            let o = grid_at(i);
            grow(rect_of(o.x, o.y, o.x + 100, o.y + 100));
        }
        for i in 0..s.polys {
            w.element(&triangle(i)).unwrap();
            let o = grid_at(i);
            grow(rect_of(o.x, o.y, o.x + 80, o.y + 80));
        }
        for i in 0..s.texts {
            w.element(&label(i)).unwrap();
            let o = grid_at(i);
            grow(rect_of(o.x, o.y, o.x, o.y));
        }
        for (child, at) in &s.places {
            w.element(&Element::Placement(Placement {
                cell: NameRef::Name(child.clone()),
                at: *at,
                flip: false,
                magnification: 1.0,
                angle_deg: 0.0,
                repetition: None,
                properties: vec![],
            }))
            .unwrap();
            if let Some(Some(b)) = boxes.get(child) {
                grow(rect_of(
                    b.min.x + at.x,
                    b.min.y + at.y,
                    b.max.x + at.x,
                    b.max.y + at.y,
                ));
            }
        }
        w.end_cell().unwrap();
        let property = match extent {
            Some(r) => s_bounding_box(&SBoundingBox::Known(r)),
            None => s_bounding_box(&SBoundingBox::Empty),
        };
        w.cell_name_properties(&s.name, &[property]).unwrap();
        boxes.insert(s.name.clone(), extent);
    }
    w.finish().unwrap();
}

/// `n` cells `C0` to `C{n - 1}`, `C{i}` with `per * (i + 1)` rectangles, and a `TOP` placing all.
fn graded(dir: &Path, n: usize, per: u64) -> PathBuf {
    let mut specs: Vec<Spec> = (0..n)
        .map(|i| Spec::new(&format!("C{i}"), per * (i as u64 + 1)))
        .collect();
    let mut top = Spec::new("TOP", 0);
    top.places = (0..n)
        .map(|i| (format!("C{i}"), pt(i as i64 * 300_000, 0)))
        .collect();
    specs.push(top);
    let path = dir.join("graded.oas");
    write_strict(&path, &specs);
    path
}

/// A strict file of `n` cells of one rectangle each, and a `TOP`.
fn many_small(dir: &Path, n: usize) -> PathBuf {
    let mut specs: Vec<Spec> = (0..n).map(|i| Spec::new(&format!("S{i}"), 1)).collect();
    let mut top = Spec::new("TOP", 0);
    top.places = (0..n.min(64))
        .map(|i| (format!("S{i}"), pt(i as i64 * 1_000, 0)))
        .collect();
    specs.push(top);
    let path = dir.join("many.oas");
    write_strict(&path, &specs);
    path
}

/// A small OASIS file that is not strict: names in place, no table offsets worth the name.
fn non_strict_oasis(n: usize) -> Vec<u8> {
    let cells = (0..n)
        .map(|i| Cell {
            name: format!("C{i}"),
            elements: vec![rectangle(i as u64)],
            properties: vec![],
            name_properties: vec![],
        })
        .collect();
    let lib = OasisLibrary {
        version: "1.0".into(),
        unit: 1000.0,
        cells,
        layer_names: vec![],
        properties: vec![],
        name_table_properties: vec![],
        table_offsets: None,
        was_gzipped: false,
    };
    let options = WriteOptions {
        names: NameMode::Inline,
        strict: false,
        cblocks: false,
        validation: Validation::Crc32,
        table_offsets_in_end: false,
        use_modal: false,
    };
    let mut bytes = Vec::new();
    write_oasis(&lib, &options, &mut bytes).unwrap();
    bytes
}

fn gds_case(dir: &Path, name: &str) -> (PathBuf, String) {
    let case = cases()
        .into_iter()
        .find(|c| c.name == name)
        .expect("a fixture case");
    let path = dir.join(format!("{name}.gds"));
    fs::write(&path, library_bytes(&case.library).unwrap()).unwrap();
    (path, case.top)
}

/// The 32 MiB hierarchical strict file the on-demand test uses, made once and kept in the target
/// directory.
fn big_hierarchical() -> (PathBuf, u64) {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("skeleton-prepass-fixtures");
    fs::create_dir_all(&dir).unwrap();
    let out = dir.join("hierarchical-32mib.oas");
    let seed = dir.join("deep_hierarchy.gds");
    let (path, _) = gds_case(&dir, "deep_hierarchy");
    assert_eq!(path, seed);
    let cells_file = dir.join("hierarchical-32mib.cells");
    if let (Ok(meta), Ok(cells)) = (fs::metadata(&out), fs::read_to_string(&cells_file))
        && meta.len() >= 32 << 20
        && let Ok(cells) = cells.trim().parse::<u64>()
    {
        return (out, cells);
    }
    let report = generate_large(
        &seed,
        &out,
        &LargeOptions {
            target_bytes: 32 << 20,
            mode: LargeMode::Hierarchical,
            seed: 7,
            fill: false,
        },
    )
    .expect("generate");
    fs::write(&cells_file, report.cells.to_string()).unwrap();
    (out, report.cells)
}

// ---------------------------------------------------------------------------------------
// Querying.
// ---------------------------------------------------------------------------------------

fn opts() -> SkeletonOptions {
    SkeletonOptions {
        threads: 4,
        ..SkeletonOptions::default()
    }
}

fn exact() -> QueryOptions {
    QueryOptions {
        max_depth: u32::MAX,
        ..QueryOptions::default()
    }
}

fn polygon_key(points: &[Point]) -> Vec<(i64, i64)> {
    // The same polygon from any corner.
    let n = points.len();
    let at = (0..n)
        .min_by_key(|&i| (points[i].x, points[i].y))
        .unwrap_or(0);
    (0..n)
        .map(|k| {
            let p = points[(at + k) % n];
            (p.x, p.y)
        })
        .collect()
}

#[derive(Default, Debug, PartialEq, Eq)]
struct Gathered {
    shapes: BTreeMap<LayerKey, Vec<Vec<(i64, i64)>>>,
    texts: Vec<(LayerKey, String, i64, i64)>,
    boxes: Vec<CellBox>,
}

impl Gathered {
    fn take(&mut self, e: QueryEvent) -> Control {
        match e {
            QueryEvent::Shapes(b) => {
                let polys = self.shapes.entry(b.key).or_default();
                for k in 0..b.starts.len() - 1 {
                    let (a, z) = (b.starts[k] as usize, b.starts[k + 1] as usize);
                    polys.push(polygon_key(&b.points[a..z]));
                }
            }
            QueryEvent::Texts(v) => {
                for t in v {
                    self.texts.push((t.key, t.string, t.at.x, t.at.y));
                }
            }
            QueryEvent::CellBoxes(v) => self.boxes.extend(v),
            _ => {}
        }
        Control::Continue
    }

    fn canonical(mut self) -> Gathered {
        for v in self.shapes.values_mut() {
            v.sort();
        }
        self.texts.sort();
        self
    }

    fn polygons(&self) -> usize {
        self.shapes.values().map(Vec::len).sum()
    }
}

fn index_gathered(path: &Path, top: &str, q: impl Fn(CellId) -> Query) -> Gathered {
    let (idx, _) = open_or_build(path, None, &IndexOptions::default(), &mut |_| {}).unwrap();
    let id = idx.cell_by_name(top).expect("top in the index");
    let mut g = Gathered::default();
    idx.query(&q(id), &exact(), &mut |e: QueryEvent| g.take(e))
        .unwrap();
    g.canonical()
}

fn preview_gathered(sk: &Skeleton, top: &str, q: impl Fn(CellId) -> Query) -> Gathered {
    let id = sk
        .snapshot()
        .cell_by_name(top)
        .expect("top in the skeleton");
    let mut g = Gathered::default();
    sk.query(&q(id), &exact(), None, &mut |e: QueryEvent| g.take(e))
        .unwrap();
    g.canonical()
}

fn run_prepass(sk: &Skeleton) -> PrepassProgress {
    let mut last = PrepassProgress::default();
    sk.prepass(&CancelFlag::new(), &mut |p| last = p)
        .expect("prepass");
    last
}

fn snapshot_state(snap: &SkeletonSnapshot) -> Vec<String> {
    (0..snap.cell_count())
        .map(|i| {
            let id = CellId(i as u32);
            let c = snap.cell(id).unwrap();
            format!(
                "{} dec={} complete={} bbox={:?}/{:?} v={} cv={} rec={} kids={:?}",
                c.name,
                c.decoded,
                c.placements_complete,
                c.bbox,
                c.bbox_from,
                snap.version(id),
                snap.content_version(id),
                snap.records(id),
                snap.children(id),
            )
        })
        .collect()
}

// ---------------------------------------------------------------------------------------
// The prepass.
// ---------------------------------------------------------------------------------------

#[test]
fn prepass_decodes_small_cells_first() {
    let _t = turn();
    let dir = scratch();
    let path = graded(dir.path(), 40, 50);
    let probe = Skeleton::open(&path, &opts()).unwrap();
    let snap = probe.snapshot();
    // Every cell with its size, smallest first, ties by offset.
    let mut by_size: Vec<(u64, u64, String)> = (0..snap.cell_count())
        .map(|i| {
            let c = snap.cell(CellId(i as u32)).unwrap();
            let r = c.source_range.clone().unwrap();
            (r.end - r.start, r.start, c.name.clone())
        })
        .collect();
    by_size.sort();
    let want = 10;
    let budget: u64 = by_size[..want].iter().map(|c| c.0).sum();
    let chosen: HashSet<&str> = by_size[..want].iter().map(|c| c.2.as_str()).collect();

    let sk = Skeleton::open(
        &path,
        &SkeletonOptions {
            total_bytes: budget,
            ..opts()
        },
    )
    .unwrap();
    let mut reports = Vec::new();
    sk.prepass(&CancelFlag::new(), &mut |p| reports.push(p))
        .unwrap();
    let last = *reports.last().expect("a report");
    assert_eq!(last.decoded as usize, want);
    assert_eq!(last.bytes, budget);
    assert_eq!(last.total as usize, snap.cell_count());
    assert_eq!(last.skipped as usize, snap.cell_count() - want);

    let after = sk.snapshot();
    assert_eq!(after.decoded(), want);
    for i in 0..after.cell_count() {
        let id = CellId(i as u32);
        let c = after.cell(id).unwrap();
        assert_eq!(c.decoded, chosen.contains(c.name.as_str()), "{}", c.name);
        if c.decoded {
            // The cell's own shapes, counted, boxed and cached.
            let want = c.name[1..].parse::<u64>().map_or(0, |k| 50 * (k + 1));
            assert_eq!(u64::from(after.records(id)), want, "{}", c.name);
            assert!(c.placements_complete);
        }
    }
    // Rectangles on layers 1 to 3 were noted.
    let layers: Vec<u64> = after.layers().iter().map(|k| k.layer).collect();
    assert_eq!(layers, vec![1, 2, 3]);
    assert!(sk.cache().used_bytes() > 0);
    // Every read was of a cell by its offset, none non-strict, no scan.
    let counts = sk.read_counts();
    assert_eq!(counts.cells_read as usize, want);
    assert_eq!(counts.non_strict_cell_reads, 0);
    assert_eq!(counts.sequential_scans, 0);
}

#[test]
fn prepass_respects_total_bytes() {
    let _t = turn();
    let dir = scratch();
    let path = graded(dir.path(), 40, 50);
    for total_bytes in [0, 1_000, 5_000, 1 << 30] {
        let sk = Skeleton::open(
            &path,
            &SkeletonOptions {
                total_bytes,
                ..opts()
            },
        )
        .unwrap();
        let last = run_prepass(&sk);
        assert!(last.bytes <= total_bytes, "{total_bytes}: {last:?}");
        let decoded_bytes: u64 = {
            let snap = sk.snapshot();
            (0..snap.cell_count())
                .filter_map(|i| snap.cell(CellId(i as u32)))
                .filter(|c| c.decoded)
                .map(|c| {
                    let r = c.source_range.clone().unwrap();
                    r.end - r.start
                })
                .sum()
        };
        assert_eq!(decoded_bytes, last.bytes);
        assert_eq!(sk.snapshot().decoded() as u32, last.decoded);
    }
    // A cell over `cell_bytes` is not decoded, however much room there is.
    let sk = Skeleton::open(
        &path,
        &SkeletonOptions {
            cell_bytes: 600,
            ..opts()
        },
    )
    .unwrap();
    let snap0 = sk.snapshot();
    run_prepass(&sk);
    let snap = sk.snapshot();
    assert!(snap.decoded() > 0 && snap.decoded() < snap.cell_count());
    for i in 0..snap.cell_count() {
        let c = snap.cell(CellId(i as u32)).unwrap();
        let r = snap0
            .cell(CellId(i as u32))
            .unwrap()
            .source_range
            .clone()
            .unwrap();
        assert_eq!(c.decoded, r.end - r.start <= 600, "{}", c.name);
    }
}

#[test]
fn prepass_is_cancellable() {
    let _t = turn();
    let dir = scratch();
    let path = many_small(dir.path(), 3_000);
    let sk = Skeleton::open(&path, &opts()).unwrap();
    let total = sk.snapshot().cell_count();
    let cancel = CancelFlag::new();
    let mut seen = Vec::new();
    sk.prepass(&cancel, &mut |p| {
        seen.push(p);
        cancel.cancel();
    })
    .expect("a cancelled prepass is Ok");
    assert_eq!(seen.len(), 1, "stopped after the batch in hand");
    let decoded = sk.snapshot().decoded();
    assert!(decoded > 0 && decoded < total, "{decoded} of {total}");
    // What was decoded stays, and a prepass that is not cancelled finishes the rest.
    let last = run_prepass(&sk);
    assert_eq!(sk.snapshot().decoded(), total);
    assert_eq!(last.total as usize, total);
}

#[test]
fn same_snapshot_with_1_and_8_threads() {
    let _t = turn();
    let dir = scratch();
    let mut specs: Vec<Spec> = (0..300)
        .map(|i| {
            let mut s = Spec::new(&format!("L{i}"), 3 + (i as u64 * 7) % 40);
            s.polys = (i as u64) % 5;
            s.texts = (i as u64) % 3;
            s
        })
        .collect();
    let mut mid = Spec::new("MID", 5);
    mid.places = (0..300)
        .step_by(7)
        .map(|i| (format!("L{i}"), pt(i as i64 * 50_000, 0)))
        .collect();
    specs.push(mid);
    let mut top = Spec::new("TOP", 0);
    top.places = vec![
        ("MID".to_string(), pt(0, 0)),
        ("L3".to_string(), pt(0, 900_000)),
    ];
    specs.push(top);
    let path = dir.path().join("det.oas");
    write_strict(&path, &specs);

    let run = |threads: usize| {
        let sk = Skeleton::open(
            &path,
            &SkeletonOptions {
                threads,
                total_bytes: 20_000,
                ..opts()
            },
        )
        .unwrap();
        run_prepass(&sk);
        let snap = sk.snapshot();
        let state = snapshot_state(&snap);
        let top = snap.cell_by_name("TOP").unwrap();
        let mut events = Vec::new();
        sk.query(&Query::flat(top), &exact(), None, &mut |e: QueryEvent| {
            events.push(format!("{e:?}"));
            Control::Continue
        })
        .unwrap();
        let tops = snap.top_cells().to_vec();
        (
            state,
            snap.layers().to_vec(),
            tops,
            events,
            sk.cache().used_bytes(),
        )
    };
    let (one, eight) = (run(1), run(8));
    assert!(one.0.iter().any(|s| s.contains("dec=true")));
    assert!(one.0.iter().any(|s| s.contains("dec=false")));
    assert_eq!(one, eight, "the same cells decoded, the same events");
}

// ---------------------------------------------------------------------------------------
// What the preview shows is what the index shows.
// ---------------------------------------------------------------------------------------

#[test]
fn preview_shapes_equal_index_shapes() {
    let _t = turn();
    let dir = scratch();
    let mut checked = 0;
    for case in cases() {
        // The two the M2 plan leaves out: they name a structure twice, and they are written with
        // absolute magnification and angle flags the flattener honours and the source does not.
        if matches!(case.name, "duplicate_structure_names" | "strans_abs_flags") {
            continue;
        }
        let (path, top) = gds_case(dir.path(), case.name);
        let sk = Skeleton::open(&path, &opts()).unwrap();
        assert_eq!(sk.kind(), SkeletonKind::Gds);
        let last = run_prepass(&sk);
        assert_eq!(last.skipped, 0, "{}", case.name);
        assert!(sk.snapshot().complete(), "{}", case.name);

        let whole = |id| Query::flat(id);
        let want = index_gathered(&path, &top, whole);
        let got = preview_gathered(&sk, &top, whole);
        assert_eq!(got.shapes, want.shapes, "{}", case.name);
        assert_eq!(got.texts, want.texts, "{}: texts", case.name);

        // The same with a region over a quarter of the top, and without texts.
        let snap = sk.snapshot();
        let b = snap
            .cell(snap.cell_by_name(&top).unwrap())
            .and_then(|c| c.bbox)
            .expect("a box");
        let quarter = rect_of(
            b.min.x,
            b.min.y,
            b.min.x + (b.max.x - b.min.x) / 2,
            b.min.y + (b.max.y - b.min.y) / 2,
        );
        let cut = |id| Query {
            region: Some(quarter),
            texts: false,
            ..Query::flat(id)
        };
        let want = index_gathered(&path, &top, cut);
        let got = preview_gathered(&sk, &top, cut);
        assert_eq!(got.shapes, want.shapes, "{}: region", case.name);
        assert!(got.texts.is_empty());
        checked += 1;
    }
    assert!(checked >= 15, "only {checked} fixtures");
}

#[test]
fn gds_boxes_from_decode_equal_index_boxes() {
    let _t = turn();
    let dir = scratch();
    let mut compared = 0;
    for case in cases() {
        if matches!(case.name, "duplicate_structure_names" | "strans_abs_flags") {
            continue;
        }
        let (path, _) = gds_case(dir.path(), case.name);
        let sk = Skeleton::open(&path, &opts()).unwrap();
        // Before the prepass a GDSII skeleton has no cells, and so no boxes.
        assert_eq!(sk.snapshot().cell_count(), 0);
        run_prepass(&sk);
        let snap = sk.snapshot();
        let (idx, _) = open_or_build(&path, None, &IndexOptions::default(), &mut |_| {}).unwrap();
        for id in idx.cells() {
            let info = idx.cell(id).unwrap();
            if info.ghost {
                continue;
            }
            let cell = snap
                .cell(snap.cell_by_name(info.name).expect("the cell"))
                .unwrap();
            assert_eq!(cell.bbox, info.bbox, "{}: {}", case.name, info.name);
            assert!(cell.decoded && cell.placements_complete);
            if cell.bbox.is_some() {
                assert_eq!(cell.bbox_from, rectilis_index::skeleton::BoxSource::Decoded);
            }
            assert_eq!(
                u64::from(snap.records(snap.cell_by_name(info.name).unwrap())),
                info.shape_records + info.text_records,
                "{}: {}",
                case.name,
                info.name
            );
            compared += 1;
        }
    }
    assert!(compared > 20, "only {compared} cells");
}

#[test]
fn strict_texts_resolve_and_layers_are_noted() {
    let _t = turn();
    let dir = scratch();
    let mut cell = Spec::new("LABELLED", 4);
    cell.texts = 3;
    cell.polys = 2;
    let path = dir.path().join("labels.oas");
    write_strict(&path, &[cell]);
    let sk = Skeleton::open(&path, &opts()).unwrap();
    assert_eq!(sk.kind(), SkeletonKind::Strict);
    run_prepass(&sk);
    let snap = sk.snapshot();
    let layers: Vec<u64> = snap.layers().iter().map(|k| k.layer).collect();
    assert_eq!(layers, vec![1, 2, 3, 5, 7]);
    let id = snap.cell_by_name("LABELLED").unwrap();
    assert_eq!(snap.records(id), 9);
    let with = preview_gathered(&sk, "LABELLED", Query::flat);
    assert_eq!(with.polygons(), 6);
    assert_eq!(with.texts.len(), 3);
    assert!(with.texts.iter().all(|t| t.1 == "label"));
    let without = preview_gathered(&sk, "LABELLED", |id| Query {
        texts: false,
        ..Query::flat(id)
    });
    assert!(without.texts.is_empty());
}

// ---------------------------------------------------------------------------------------
// On demand.
// ---------------------------------------------------------------------------------------

#[test]
fn on_demand_decodes_visible_cell() {
    let _t = turn();
    let (path, cells) = big_hierarchical();
    assert!(cells > 100_000);
    // The prepass is given no room (this file's cells are all under 64 KiB, so with room it
    // would decode them all), so every cell is left for a query to ask for.
    let sk = Skeleton::open(
        &path,
        &SkeletonOptions {
            memory_budget: 1 << 30,
            threads: 4,
            cell_bytes: 64 << 10,
            total_bytes: 0,
            on_demand_bytes: 64 << 20,
            on_demand_peak: 1 << 30,
        },
    )
    .unwrap();
    run_prepass(&sk);
    assert_eq!(sk.snapshot().decoded(), 0);
    assert_eq!(sk.read_counts().cells_read, 0);
    let snap0 = sk.snapshot();
    let top = snap0.cell_by_name("TOP").unwrap();

    // 1. TOP is a box, and is asked for: it is read at once, and lands.
    let mut g = Gathered::default();
    let stats = sk
        .query(&Query::flat(top), &exact(), None, &mut |e: QueryEvent| {
            g.take(e)
        })
        .unwrap();
    assert_eq!(g.boxes.len(), 1);
    assert!(!sk.snapshot().unchanged(&stats.deps.expect("deps")));
    assert_eq!(sk.read_counts().cells_read, 1);
    assert!(sk.snapshot().cell(top).unwrap().decoded);
    // 2. With TOP decoded, everything below the level of detail is boxes: where is COPY_n?
    let n = cells / 2;
    let copy = sk.snapshot().cell_by_name(&format!("COPY_{n}")).unwrap();
    let wide = {
        let b = sk
            .snapshot()
            .cell(top)
            .unwrap()
            .bbox
            .expect("TOP has a box");
        (b.max.x - b.min.x) as u64
    };
    let mut g = Gathered::default();
    let stats = sk
        .query(
            &Query {
                min_feature: wide / 10,
                ..Query::flat(top)
            },
            &QueryOptions {
                lod_raster_px: 32,
                ..exact()
            },
            None,
            &mut |e: QueryEvent| g.take(e),
        )
        .unwrap();
    assert!(g.boxes.len() > 1_000);
    assert_eq!(
        sk.read_counts().cells_read,
        1,
        "no cell is big enough to ask for"
    );
    assert_eq!(sk.generation(), 1);
    // More cells than a walk lists: its answer is always built again.
    assert!(stats.deps.is_none());
    let placed = g
        .boxes
        .iter()
        .find(|b| b.cell == copy)
        .expect("COPY_n placed in TOP")
        .bbox;

    // 3. Zoom onto it, a hundred pixels across: it is asked for and lands; a query is repeated
    //    until nothing more is asked for.
    let view = |g: &mut Gathered| {
        let q = Query {
            region: Some(placed),
            min_feature: ((placed.max.x - placed.min.x) as u64 / 100).max(1),
            ..Query::flat(top)
        };
        let opts = QueryOptions {
            lod_raster_px: 32,
            ..exact()
        };
        sk.query(&q, &opts, None, &mut |e: QueryEvent| g.take(e))
            .unwrap()
    };
    let mut rounds = 0;
    let shapes_seen = loop {
        let before = sk.generation();
        let mut g = Gathered::default();
        let stats = view(&mut g);
        rounds += 1;
        // TOP places more cells than a walk lists, so its answer carries no `deps`: it is
        // built again whenever anything lands (see the report).
        assert!(stats.deps.is_none());
        if sk.generation() == before {
            break g.polygons();
        }
        // The seed nests a cell in a cell, each as big on screen as the last: one level lands per
        // round.
        assert!(rounds < 400, "never settles");
    };
    assert!(shapes_seen > 0, "the zoomed view has shapes");

    // Exactly the cells the view needs were read: TOP, COPY_n, and cells below COPY_n.
    let snap = sk.snapshot();
    let mut below: HashSet<CellId> = HashSet::new();
    let mut stack = vec![copy];
    while let Some(c) = stack.pop() {
        if below.insert(c) {
            stack.extend(snap.children(c).iter().map(|&(k, _)| k));
        }
    }
    let decoded: HashSet<CellId> = (0..snap.cell_count())
        .map(|i| CellId(i as u32))
        .filter(|&id| snap.cell(id).is_some_and(|c| c.decoded))
        .collect();
    assert!(decoded.contains(&top) && decoded.contains(&copy));
    assert!(
        decoded.iter().all(|c| *c == top || below.contains(c)),
        "cells outside the view were read"
    );
    let counts = sk.read_counts();
    assert_eq!(
        counts.cells_read as usize,
        decoded.len(),
        "each read landed"
    );
    eprintln!("{rounds} rounds, {} cells read of {cells}", decoded.len());
    assert!(decoded.len() < 400, "{} cells read", decoded.len());
    assert_eq!(counts.non_strict_cell_reads, 0);
    assert_eq!(counts.sequential_scans, 0);
    // The shapes are inside the view.
    let mut g = Gathered::default();
    view(&mut g);
    for polys in g.shapes.values() {
        for poly in polys {
            for &(x, y) in poly {
                assert!(
                    x >= placed.min.x - 2_000
                        && x <= placed.max.x + 2_000
                        && y >= placed.min.y - 2_000
                        && y <= placed.max.y + 2_000
                );
            }
        }
    }
}

#[test]
fn on_demand_decodes_one_at_a_time() {
    let _t = turn();
    let dir = scratch();
    // Sixteen cells of 20,000 rectangles each, a few milliseconds apiece to decode.
    let mut specs: Vec<Spec> = (0..16)
        .map(|i| Spec::new(&format!("BIG{i}"), 20_000))
        .collect();
    specs.push(Spec::new("TOP", 0));
    let path = dir.path().join("big-cells.oas");
    write_strict(&path, &specs);
    let sk = Skeleton::open(
        &path,
        &SkeletonOptions {
            threads: 4,
            on_demand_peak: 1 << 30,
            ..SkeletonOptions::default()
        },
    )
    .unwrap();
    let ids: Vec<CellId> = (0..8)
        .map(|i| sk.snapshot().cell_by_name(&format!("BIG{i}")).unwrap())
        .collect();
    let barrier = Barrier::new(ids.len());
    let results: Vec<(usize, bool)> = std::thread::scope(|s| {
        let handles: Vec<_> = ids
            .iter()
            .map(|&id| {
                let (sk, barrier) = (&sk, &barrier);
                s.spawn(move || {
                    barrier.wait();
                    let mut g = Gathered::default();
                    let stats = sk
                        .query(&Query::flat(id), &exact(), None, &mut |e: QueryEvent| {
                            g.take(e)
                        })
                        .expect("an outline, not an error");
                    (g.boxes.len(), stats.deps.is_some())
                })
            })
            .collect();
        handles.into_iter().map(|h| h.join().unwrap()).collect()
    });
    // None of the eight had the content yet: each got the cell's outline.
    assert!(results.iter().all(|&(boxes, deps)| boxes == 1 && deps));
    assert!(sk.settle(Duration::from_secs(60)), "the queue drains");
    assert_eq!(sk.pending_on_demand(), 0);
    assert_eq!(
        sk.decodes_in_progress_peak(),
        1,
        "decodes took the one permit in turn"
    );
    let snap = sk.snapshot();
    for &id in &ids {
        assert!(snap.cell(id).unwrap().decoded);
        assert_eq!(snap.records(id), 20_000);
    }
    assert_eq!(snap.decoded(), 8, "only the eight asked for");
    assert_eq!(sk.read_counts().cells_read, 8);
    // Asked again, each has its shapes.
    for &id in &ids {
        let mut g = Gathered::default();
        sk.query(&Query::flat(id), &exact(), None, &mut |e: QueryEvent| {
            g.take(e)
        })
        .unwrap();
        assert_eq!(g.polygons(), 20_000);
        assert!(g.boxes.is_empty());
    }
}

#[test]
fn on_demand_queue_drains_without_duplicate_reads() {
    let _t = turn();
    let dir = scratch();
    // One permit holder busy for a while, many cells asked for meanwhile, some twice.
    let mut specs: Vec<Spec> = vec![Spec::new("SLOW", 400_000)];
    specs.extend((0..40).map(|i| Spec::new(&format!("Q{i}"), 10)));
    specs.push(Spec::new("TOP", 0));
    let path = dir.path().join("queue.oas");
    write_strict(&path, &specs);
    let sk = Skeleton::open(
        &path,
        &SkeletonOptions {
            threads: 2,
            on_demand_peak: 1 << 30,
            ..SkeletonOptions::default()
        },
    )
    .unwrap();
    let snap = sk.snapshot();
    let slow = snap.cell_by_name("SLOW").unwrap();
    let ask = |id: CellId| {
        sk.query(&Query::flat(id), &exact(), None, &mut |_: QueryEvent| {
            Control::Continue
        })
        .unwrap();
    };
    std::thread::scope(|s| {
        let h = s.spawn(|| ask(slow));
        // Wait until the slow decode holds the permit.
        for _ in 0..20_000 {
            if sk.decodes_in_progress_peak() > 0 {
                break;
            }
            std::thread::sleep(Duration::from_micros(100));
        }
        for round in 0..2 {
            for i in 0..40 {
                ask(snap.cell_by_name(&format!("Q{i}")).unwrap());
            }
            let _ = round;
        }
        h.join().unwrap();
    });
    assert!(sk.settle(Duration::from_secs(60)));
    let after = sk.snapshot();
    assert_eq!(after.decoded(), 41);
    // Each cell was read once: duplicates were not queued twice.
    assert_eq!(sk.read_counts().cells_read, 41);
    assert_eq!(sk.decodes_in_progress_peak(), 1);
}

/// A `BIG` cell of 700,000 rectangles and a `SMALL` one, placed by a `TOP`, with
/// `on_demand_peak` as given. Whatever happens to the decode of `BIG`, the query is `Ok`, the
/// cell stays an outline, is marked too big and is never tried again. Returns whether `BIG` was
/// read, and its size in the file.
fn over_the_limit(cblocks: bool, on_demand_peak: u64) -> (bool, u64) {
    let dir = scratch();
    let mut specs = vec![Spec::new("BIG", 700_000), Spec::new("SMALL", 100)];
    let mut top = Spec::new("TOP", 0);
    top.places = vec![
        ("BIG".to_string(), pt(0, 0)),
        ("SMALL".to_string(), pt(0, 10_000_000)),
    ];
    specs.push(top);
    let path = dir.path().join("limit.oas");
    write_strict_with(&path, &specs, cblocks);
    let sk = Skeleton::open(
        &path,
        &SkeletonOptions {
            threads: 2,
            on_demand_bytes: 64 << 20,
            on_demand_peak,
            ..SkeletonOptions::default()
        },
    )
    .unwrap();
    let snap = sk.snapshot();
    let (big, small, top) = (
        snap.cell_by_name("BIG").unwrap(),
        snap.cell_by_name("SMALL").unwrap(),
        snap.cell_by_name("TOP").unwrap(),
    );
    let len = {
        let r = snap.cell(big).unwrap().source_range.clone().unwrap();
        r.end - r.start
    };
    assert_eq!(
        sk.effective_on_demand_bytes(),
        on_demand_peak / DECODE_BYTES_PER_SOURCE_BYTE
    );
    let passes_the_size_gate = len <= sk.effective_on_demand_bytes();

    let query = |id: CellId| {
        let mut g = Gathered::default();
        let stats = sk
            .query(&Query::flat(id), &exact(), None, &mut |e: QueryEvent| {
                g.take(e)
            })
            .expect("the query is Ok whatever happens to the decode");
        (g, stats)
    };
    // TOP is small, and lands; then BIG and SMALL are asked for.
    query(top);
    let (g, _) = query(top);
    assert_eq!(
        g.boxes.len(),
        2,
        "both children are outlines in this answer"
    );
    assert!(g.shapes.is_empty());
    assert!(sk.too_big(big), "BIG is over the on-demand limit");
    assert!(!sk.too_big(small));
    let snap = sk.snapshot();
    assert!(!snap.cell(big).unwrap().decoded);
    assert!(snap.cell(small).unwrap().decoded);
    let big_was_read = sk.read_counts().cells_read == if passes_the_size_gate { 3 } else { 2 };
    assert!(big_was_read, "{:?}", sk.read_counts());
    // BIG is not read again, and the cell stays an outline while the rest is drawn.
    let reads = sk.read_counts().cells_read;
    let generation = sk.generation();
    let (g, stats) = query(top);
    assert_eq!(g.boxes.len(), 1, "only BIG is an outline now");
    assert_eq!(g.polygons(), 100);
    assert_eq!(sk.read_counts().cells_read, reads);
    assert_eq!(sk.generation(), generation);
    assert!(sk.snapshot().unchanged(&stats.deps.unwrap()));
    (passes_the_size_gate, len)
}

#[test]
fn on_demand_over_limit_stays_outline() {
    let _t = turn();
    // A cell of 4 MiB in the file, where 1 MiB of peak allows a fraction of that: it is dropped
    // without being read.
    let (gate, len) = over_the_limit(false, 1 << 20);
    assert!(len > 3 << 20 && !gate, "{len}");
    // A cell that deflates to a few dozen KiB passes that gate and is dropped as it grows past
    // the peak: it is read, and what was read is thrown away.
    let (gate, len) = over_the_limit(true, 4 << 20);
    assert!(len < 200 << 10 && gate, "{len}");
}

#[test]
fn preview_sizing_needs_no_index() {
    let _t = turn();
    let peak = 8 << 20;
    let snap = SkeletonBuilder::new(1e-9).on_demand_peak(peak).build();
    for budget in [256u64 << 20, 2 << 30] {
        let s = snap.sizing(budget);
        assert_eq!(s.options.cell_cache_bytes, (64 << 20).min(budget / 16));
        assert_eq!(
            s.options.raster_cache_bytes,
            QueryOptions::with_lod().raster_cache_bytes.min(budget / 64)
        );
        assert!(s.options.lod_instance_px > 0 && s.options.lod_raster_px > 0);
        assert_eq!(
            s.cache_bytes,
            s.options.cell_cache_bytes + s.options.raster_cache_bytes
        );
        assert_eq!(s.exclusive_bytes, peak);
        assert_eq!(
            s.per_query_bytes,
            rectilis_index::query::PENDING_BYTES + rectilis_index::blocks::MAX_RECORD_FOOTPRINT
        );
    }
    // After a prepass the biggest decoded cell is part of what a query takes.
    let dir = scratch();
    let path = graded(dir.path(), 10, 50);
    let sk = Skeleton::open(&path, &opts()).unwrap();
    let before = sk.snapshot().sizing(1 << 30);
    run_prepass(&sk);
    let snap = sk.snapshot();
    let after = snap.sizing(1 << 30);
    assert!(snap.largest_decoded() > 0);
    assert_eq!(
        after.per_query_bytes,
        before.per_query_bytes + snap.largest_decoded()
    );
}

// ---------------------------------------------------------------------------------------
// The patent boundary.
// ---------------------------------------------------------------------------------------

#[test]
fn sequential_source_is_never_read_by_skeleton() {
    let _t = turn();
    let dir = scratch();
    let plain = dir.path().join("plain.oas");
    fs::write(&plain, non_strict_oasis(20)).unwrap();
    let gz = dir.path().join("plain.oas.gz");
    {
        let mut enc = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        std::io::Write::write_all(&mut enc, &fs::read(&plain).unwrap()).unwrap();
        fs::write(&gz, enc.finish().unwrap()).unwrap();
    }
    for path in [&plain, &gz] {
        let sk = Skeleton::open(path, &opts()).unwrap();
        assert_eq!(sk.kind(), SkeletonKind::Sequential, "{path:?}");
        let mut called = 0;
        sk.prepass(&CancelFlag::new(), &mut |_| called += 1)
            .unwrap();
        assert_eq!(called, 0, "returns at once");
        // Queries ask for nothing and read nothing.
        for id in 0..3 {
            let r = sk.query(
                &Query::flat(CellId(id)),
                &exact(),
                None,
                &mut |_: QueryEvent| Control::Continue,
            );
            assert!(matches!(r, Err(IndexError::UnknownCell(_))), "{r:?}");
        }
        let counts = sk.read_counts();
        assert_eq!(counts.non_strict_cell_reads, 0);
        assert_eq!(counts.sequential_scans, 0);
        assert_eq!(counts.cells_read, 0);
        assert_eq!(sk.pending_on_demand(), 0);
    }
    // Strict OASIS and GDSII read cells, and only cells: no scan, nothing non-strict.
    let strict = graded(dir.path(), 12, 20);
    let (gds, _) = gds_case(dir.path(), "deep_hierarchy");
    for path in [&strict, &gds] {
        let sk = Skeleton::open(path, &opts()).unwrap();
        let last = run_prepass(&sk);
        assert!(last.decoded > 0);
        let counts = sk.read_counts();
        assert_eq!(counts.cells_read, u64::from(last.decoded));
        assert_eq!(counts.non_strict_cell_reads, 0);
        assert_eq!(counts.sequential_scans, 0);
    }
}

// ---------------------------------------------------------------------------------------
// The measurement.
// ---------------------------------------------------------------------------------------

/// A GDSII file of one structure `BIG` of about `bytes` of five-point boundaries.
fn gds_boundaries(path: &Path, bytes: u64) {
    let case = cases()
        .into_iter()
        .find(|c| c.name == "boxes_layers")
        .unwrap();
    let tiny = library_bytes(&case.library).unwrap();
    // The library ends with ENDSTR and ENDLIB, four bytes each.
    let tail = tiny.len() - 8;
    assert_eq!(&tiny[tail..tail + 4], &[0, 4, 7, 0]);
    assert_eq!(&tiny[tail + 4..], &[0, 4, 4, 0]);
    // One boundary: BOUNDARY, LAYER, DATATYPE, XY of five points.
    let mut one = vec![0, 4, 8, 0, 0, 6, 0x0D, 2, 0, 1, 0, 6, 0x0E, 2, 0, 0];
    one.extend_from_slice(&[0, 44, 0x10, 3]);
    for (x, y) in [(0i32, 0i32), (100, 0), (100, 100), (0, 100), (0, 0)] {
        one.extend_from_slice(&x.to_be_bytes());
        one.extend_from_slice(&y.to_be_bytes());
    }
    one.extend_from_slice(&[0, 4, 0x11, 0]);
    let mut out = tiny[..tail].to_vec();
    // Keep the header and the first BGNSTR, and name the structure BIG.
    let bgn = out
        .windows(4)
        .position(|w| w == [0, 28, 5, 2])
        .expect("BGNSTR");
    out.truncate(bgn + 28);
    out.extend_from_slice(&[0, 8, 6, 6, b'B', b'I', b'G', 0]);
    let n = bytes as usize / one.len();
    out.reserve(n * one.len() + 16);
    for _ in 0..n {
        out.extend_from_slice(&one);
    }
    out.extend_from_slice(&tiny[tail..]);
    fs::write(path, out).unwrap();
}

/// Writes a strict OASIS file of one cell `BIG` of about `bytes` of `kind`.
fn oasis_big(path: &Path, kind: &str, bytes: u64) {
    let out = BufWriter::new(File::create(path).unwrap());
    let mut w = OasisStreamWriter::new(
        out,
        "1.0",
        1000.0,
        StreamWriteOptions {
            cblocks: false,
            ..StreamWriteOptions::default()
        },
    )
    .unwrap();
    w.begin_cell("BIG", &[]).unwrap();
    let per = match kind {
        "rectangles" => 6,
        "polygons" => 12,
        _ => 8,
    };
    for i in 0..bytes / per {
        let e = match kind {
            "rectangles" => rectangle(i),
            "polygons" => triangle(i),
            _ => label(i),
        };
        w.element(&e).unwrap();
    }
    w.end_cell().unwrap();
    w.finish().unwrap();
}

#[test]
fn decode_budget_factor_is_measured() {
    let _t = turn();
    let dir = scratch();
    // 1 to 64 MiB of source: the biggest of rectangles in a release build, and less where a
    // debug build would take minutes.
    let sizes: &[u64] = if cfg!(debug_assertions) {
        &[1, 2, 4]
    } else {
        &[1, 4, 16, 64]
    };
    let mut worst = 0.0f64;
    for kind in ["rectangles", "polygons", "texts", "gds boundaries"] {
        let mut points: Vec<(f64, f64)> = Vec::new();
        for &mib in sizes {
            // GDSII boundaries and texts are measured to 16 MiB: their records are many more
            // than a rectangle's, and the lists they fill are what costs.
            if mib > 16 && kind != "rectangles" {
                continue;
            }
            let path = dir
                .path()
                .join(format!("{}-{mib}.bin", kind.replace(' ', "-")));
            if kind == "gds boundaries" {
                gds_boundaries(&path, mib << 20);
            } else {
                oasis_big(&path, kind, mib << 20);
            }
            let sk = Skeleton::open(
                &path,
                &SkeletonOptions {
                    threads: 1,
                    cell_bytes: u64::MAX / 4,
                    total_bytes: u64::MAX / 4,
                    memory_budget: 8 << 30,
                    ..SkeletonOptions::default()
                },
            )
            .unwrap();
            // A GDSII skeleton learns its cells from the spans in the prepass; the OASIS ones
            // from the tables at open.
            let base = CURRENT.load(Ordering::Relaxed);
            PEAK.store(base, Ordering::Relaxed);
            let last = run_prepass(&sk);
            let peak = PEAK.load(Ordering::Relaxed).saturating_sub(base);
            assert_eq!(last.decoded, 1, "{kind} {mib}: {last:?}");
            let snap = sk.snapshot();
            let c = snap.cell(snap.cell_by_name("BIG").unwrap()).unwrap();
            let r = c.source_range.clone().unwrap();
            let len = (r.end - r.start) as f64;
            let ratio = peak as f64 / len;
            eprintln!(
                "{kind:>15} {mib:>3} MiB: source {len:>12.0} B, peak {peak:>13} B, {ratio:.2} per byte"
            );
            points.push((len, peak as f64));
        }
        // The slope against the size of the cell, by the first and last point.
        let (a, b) = (points[0], points[points.len() - 1]);
        let slope = (b.1 - a.1) / (b.0 - a.0);
        let top_ratio = b.1 / b.0;
        eprintln!("{kind:>15}: slope {slope:.2}, at the largest {top_ratio:.2}");
        worst = worst.max(slope).max(top_ratio);
    }
    eprintln!("worst: {worst:.2}; DECODE_BYTES_PER_SOURCE_BYTE = {DECODE_BYTES_PER_SOURCE_BYTE}");
    assert!(
        worst <= DECODE_BYTES_PER_SOURCE_BYTE as f64,
        "a decode takes {worst:.2} bytes per source byte at its peak, over the {DECODE_BYTES_PER_SOURCE_BYTE} declared"
    );
}

// ---------------------------------------------------------------------------------------
// Memory stays inside the share.
// ---------------------------------------------------------------------------------------

#[test]
fn cold_prepass_keeps_the_live_heap_inside_the_budget() {
    let _t = turn();
    let dir = scratch();
    // 120 cells of 10,000 rectangles: about 90 MB decoded in all, against a share of 24 MiB.
    let mut specs: Vec<Spec> = (0..120)
        .map(|i| Spec::new(&format!("R{i}"), 10_000))
        .collect();
    specs.push(Spec::new("TOP", 0));
    let path = dir.path().join("cold.oas");
    write_strict(&path, &specs);
    let budget = 24u64 << 20;
    let sk = Skeleton::open(
        &path,
        &SkeletonOptions {
            memory_budget: budget,
            threads: 4,
            ..SkeletonOptions::default()
        },
    )
    .unwrap();
    let base = CURRENT.load(Ordering::Relaxed);
    PEAK.store(base, Ordering::Relaxed);
    let last = run_prepass(&sk);
    let peak = (PEAK.load(Ordering::Relaxed) - base) as u64;
    eprintln!("cold prepass: peak {peak} B of {budget}, {last:?}");
    assert!(last.decoded > 0, "{last:?}");
    assert!(
        last.decoded < 120,
        "the cache cannot hold all of it, so the prepass stops: {last:?}"
    );
    assert!(peak <= budget, "peak {peak} over the share {budget}");
    let snap = sk.snapshot();
    assert!(snap.used_bytes() + sk.cache().used_bytes() <= budget);
}

#[test]
fn a_view_of_more_cells_than_the_cache_holds_settles() {
    let _t = turn();
    let dir = scratch();
    let mut specs = vec![Spec::new("A", 20_000), Spec::new("B", 20_000)];
    let mut top = Spec::new("TOP", 0);
    top.places = vec![
        ("A".to_string(), pt(0, 0)),
        ("B".to_string(), pt(0, 100_000)),
    ];
    specs.push(top);
    let path = dir.path().join("two.oas");
    write_strict(&path, &specs);
    let sized = |memory_budget| SkeletonOptions {
        memory_budget,
        threads: 2,
        on_demand_peak: 1 << 30,
        ..SkeletonOptions::default()
    };
    // What one cell's shapes take in the cache, and what the snapshot takes.
    let probe = Skeleton::open(&path, &sized(1 << 30)).unwrap();
    let used = probe.snapshot().used_bytes();
    run_prepass(&probe);
    let one = probe.cache().used_bytes() / 2;
    assert!(one > 100_000);

    // Room for one and a half: each fits alone, both do not.
    let sk = Skeleton::open(&path, &sized(used + one + one / 2)).unwrap();
    let top = sk.snapshot().cell_by_name("TOP").unwrap();
    let base = CURRENT.load(Ordering::Relaxed);
    PEAK.store(base, Ordering::Relaxed);
    let mut rounds = 0;
    let last = loop {
        let before = sk.generation();
        let mut last = Gathered::default();
        sk.query(&Query::flat(top), &exact(), None, &mut |e: QueryEvent| {
            last.take(e)
        })
        .unwrap();
        rounds += 1;
        if sk.generation() == before {
            break last;
        }
        assert!(rounds < 20, "every landing makes the next walk ask again");
    };
    // Stable from here on, however often it is asked.
    let settled = sk.generation();
    for _ in 0..5 {
        sk.query(&Query::flat(top), &exact(), None, &mut |_: QueryEvent| {
            Control::Continue
        })
        .unwrap();
    }
    assert_eq!(sk.generation(), settled);
    assert!(sk.settle(Duration::from_secs(10)));
    // One of the two is drawn; the other is out of the cache for good and is an outline. The box
    // says a preview has no shapes for the cell, which is the only one of the four reasons that
    // is true here: the depth did not cut it, it is big enough to draw, and there is no cycle.
    assert_eq!(last.polygons(), 20_000);
    assert_eq!(last.boxes.len(), 1);
    assert_eq!(last.boxes[0].cut, Cut::Preview, "{:?}", last.boxes);
    assert!(sk.cache().used_bytes() <= sk.cache().capacity());
    let peak = (PEAK.load(Ordering::Relaxed) - base) as u64;
    assert!(
        peak <= used + 3 * one + (8 << 20),
        "the heap stayed near the cache ({peak} B)"
    );
}

/// A GDSII file of `n` empty structures `S0000000...`.
fn gds_structures(path: &Path, n: usize) {
    let case = cases()
        .into_iter()
        .find(|c| c.name == "boxes_layers")
        .unwrap();
    let tiny = library_bytes(&case.library).unwrap();
    let tail = tiny.len() - 4;
    assert_eq!(&tiny[tail..], &[0, 4, 4, 0]);
    let bgn = tiny
        .windows(4)
        .position(|w| w == [0, 28, 5, 2])
        .expect("BGNSTR");
    let mut out = tiny[..bgn].to_vec();
    for i in 0..n {
        out.extend_from_slice(&[0, 28, 5, 2]);
        out.extend_from_slice(&[0; 24]);
        out.extend_from_slice(&[0, 12, 6, 6]);
        out.extend_from_slice(format!("S{i:07}").as_bytes());
        out.extend_from_slice(&[0, 4, 7, 0]);
    }
    out.extend_from_slice(&tiny[tail..]);
    fs::write(path, out).unwrap();
}

#[test]
fn gds_structures_over_the_budget_stop_the_scan() {
    let _t = turn();
    let dir = scratch();
    let path = dir.path().join("many-structures.gds");
    gds_structures(&path, 300_000);
    let budget = 4u64 << 20;
    let sk = Skeleton::open(
        &path,
        &SkeletonOptions {
            memory_budget: budget,
            ..opts()
        },
    )
    .unwrap();
    let base = CURRENT.load(Ordering::Relaxed);
    PEAK.store(base, Ordering::Relaxed);
    let r = sk.prepass(&CancelFlag::new(), &mut |_| {});
    let peak = (PEAK.load(Ordering::Relaxed) - base) as u64;
    assert!(
        matches!(
            r,
            Err(IndexError::TablesOverBudget {
                what: "skeleton cell names",
                ..
            })
        ),
        "{r:?}"
    );
    // The spans of 300,000 structures are over 14 MB; the scan stopped at the share.
    assert!(peak <= 2 * budget, "peak {peak}");
    assert_eq!(sk.snapshot().cell_count(), 0);
    // Within the budget the same kind of file is fine.
    let small = dir.path().join("few-structures.gds");
    gds_structures(&small, 1_000);
    let sk = Skeleton::open(&small, &opts()).unwrap();
    run_prepass(&sk);
    assert_eq!(sk.snapshot().cell_count(), 1_000);
}

#[test]
fn a_cell_asked_for_twice_before_it_lands_is_decoded_once_and_drawn() {
    let _t = turn();
    let dir = scratch();
    let specs = vec![
        Spec::new("SLOW", 800_000),
        Spec::new("A", 20_000),
        Spec::new("TOP", 0),
    ];
    let path = dir.path().join("twice.oas");
    write_strict(&path, &specs);
    let sk = Skeleton::open(
        &path,
        &SkeletonOptions {
            threads: 2,
            on_demand_peak: 1 << 30,
            ..SkeletonOptions::default()
        },
    )
    .unwrap();
    let snap = sk.snapshot();
    let (slow, a) = (
        snap.cell_by_name("SLOW").unwrap(),
        snap.cell_by_name("A").unwrap(),
    );
    let ask = |id: CellId| {
        let mut g = Gathered::default();
        sk.query(&Query::flat(id), &exact(), None, &mut |e: QueryEvent| {
            g.take(e)
        })
        .unwrap();
        g
    };
    // A is decoded, then its shapes leave the cache.
    ask(a);
    assert_eq!(ask(a).polygons(), 20_000);
    sk.cache().set_capacity(0);
    sk.cache().set_capacity(1 << 28);
    let reads = sk.read_counts().cells_read;
    std::thread::scope(|s| {
        let h = s.spawn(|| ask(slow));
        // The slow decode holds the permit.
        let mut waited = 0;
        while sk.decodes_in_progress_peak() == 0 || sk.settle(Duration::ZERO) {
            std::thread::sleep(Duration::from_micros(100));
            waited += 1;
            assert!(waited < 50_000);
        }
        // Two walks ask for A before the first decode lands; neither may spend the other's turn.
        let first = ask(a);
        let second = ask(a);
        assert_eq!(first.boxes.len(), 1, "an outline while it waits");
        assert_eq!(second.boxes.len(), 1);
        h.join().unwrap();
    });
    assert!(sk.settle(Duration::from_secs(60)));
    assert!(!sk.too_big(a), "a cell that fits the cache is not given up");
    let g = ask(a);
    assert_eq!(g.polygons(), 20_000);
    assert!(g.boxes.is_empty());
    // SLOW once, A once more.
    assert_eq!(sk.read_counts().cells_read, reads + 2);
}
