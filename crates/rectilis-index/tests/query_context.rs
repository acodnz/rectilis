// SPDX-License-Identifier: MIT OR Apache-2.0
//! The shared query cache and cancellation: a cache shared between queries changes how long a
//! query takes and nothing it returns, a cancelled query stops quickly, and a walk that does not
//! finish (cancelled or otherwise) never leaves a partial raster or cell behind for the next query.
use std::fs;
use std::sync::mpsc;
use std::time::Duration;

use rectilis_fixtures::{cases, library_bytes};
use rectilis_geom::Point;
use rectilis_index::build::IndexOptions;
use rectilis_index::model::{CancelFlag, Control};
use rectilis_index::qcache::QueryCache;
use rectilis_index::query::{Query, QueryContext, QueryEvent, QueryOptions, QueryStats};
use rectilis_index::{Index, open_or_build};
use rectilis_oasis::{
    Cell, Element, NameMode, NameRef, OasisLibrary, Rectangle, Repetition, Validation,
    WriteOptions, write_oasis,
};

struct Built {
    _dir: tempfile::TempDir,
    idx: Index,
}

fn build_bytes(bytes: &[u8], opts: &IndexOptions) -> Built {
    let dir = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let src = dir.path().join("layout.bin");
    fs::write(&src, bytes).unwrap();
    let (idx, _) = open_or_build(&src, None, opts, &mut |_| {}).unwrap();
    Built { _dir: dir, idx }
}

fn pt(x: i64, y: i64) -> Point {
    Point::new(x, y)
}

fn cell(name: &str, elements: Vec<Element>) -> Cell {
    Cell {
        name: name.into(),
        elements,
        properties: vec![],
        name_properties: vec![],
    }
}

fn rectangle(layer: u64, x: i64, y: i64, w: u64, h: u64) -> Element {
    Element::Rectangle(Rectangle {
        layer,
        datatype: 0,
        at: pt(x, y),
        width: w,
        height: h,
        repetition: None,
        properties: vec![],
    })
}

fn place(name: &str, at: Point, repetition: Option<Repetition>) -> Element {
    Element::Placement(rectilis_oasis::Placement {
        cell: NameRef::Name(name.into()),
        at,
        flip: false,
        magnification: 1.0,
        angle_deg: 0.0,
        repetition,
        properties: vec![],
    })
}

fn bytes_of(cells: Vec<Cell>) -> Vec<u8> {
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

fn tiled() -> IndexOptions {
    IndexOptions {
        tile_all: true,
        ..IndexOptions::default()
    }
}

/// A `n` x `n` array of CELL (twelve bars, three layers) 400 units across; `bar` is the bars'
/// width, so two layouts differ in what CELL holds and not in the ids or names.
fn array_of_cells(n: u64, bar: u64) -> Vec<u8> {
    let mut els = Vec::new();
    for i in 0..4 {
        els.push(rectangle(1, 50 * i, 0, bar, 400));
    }
    for i in 0..4 {
        els.push(rectangle(2, 0, 100 * i, 400, bar));
    }
    for i in 0..4 {
        els.push(rectangle(3, 20 + 90 * i, 20 + 90 * i, 30, 30));
    }
    let rep = Repetition::Grid {
        cols: n,
        rows: n,
        col_step: pt(1_000, 0),
        row_step: pt(0, 1_000),
    };
    bytes_of(vec![
        cell("TOP", vec![place("CELL", pt(0, 0), Some(rep))]),
        cell("CELL", els),
    ])
}

/// `count` different cells of ten shapes each, every one placed twice by TOP.
fn many_cells(count: i64) -> Vec<u8> {
    let mut top = Vec::new();
    let mut cells = Vec::new();
    for c in 0..count {
        let name = format!("C{c}");
        let els: Vec<Element> = (0..10)
            .map(|i| rectangle(1 + (i % 3) as u64, 40 * i, 10 * c % 90, 30, 30))
            .collect();
        cells.push(cell(&name, els));
        top.push(place(&name, pt(1_000 * c, 0), None));
        top.push(place(&name, pt(1_000 * c, 2_000), None));
    }
    let mut all = vec![cell("TOP", top)];
    all.extend(cells);
    bytes_of(all)
}

fn flat(idx: &Index, min_feature: u64) -> Query {
    Query {
        min_feature,
        texts: false,
        ..Query::flat(idx.cell_by_name("TOP").unwrap())
    }
}

/// Every event, as text, in the order they came.
fn run_ctx(
    idx: &Index,
    q: &Query,
    opts: &QueryOptions,
    ctx: QueryContext<'_>,
) -> (Vec<String>, QueryStats) {
    let mut events = Vec::new();
    let stats = idx
        .query_with(q, opts, ctx, &mut |e: QueryEvent| {
            events.push(format!("{e:?}"));
            Control::Continue
        })
        .unwrap();
    (events, stats)
}

fn run_plain(idx: &Index, q: &Query, opts: &QueryOptions) -> (Vec<String>, QueryStats) {
    run_ctx(idx, q, opts, QueryContext::default())
}

fn with<'a>(cache: &'a QueryCache) -> QueryContext<'a> {
    QueryContext {
        cache: Some(cache),
        cancel: None,
        hidden: None,
        context: None,
    }
}

#[test]
fn same_events_with_and_without_shared_cache() {
    let opts = QueryOptions::with_lod();
    let mut checked = 0;
    for case in cases() {
        if matches!(case.name, "duplicate_structure_names" | "strans_abs_flags") {
            continue;
        }
        let b = build_bytes(
            &library_bytes(&case.library).unwrap(),
            &IndexOptions::default(),
        );
        let top = b.idx.cell_by_name(&case.top).unwrap();
        for min_feature in [1u64, 8, 64] {
            for texts in [false, true] {
                let q = Query {
                    min_feature,
                    texts,
                    ..Query::flat(top)
                };
                let (plain, _) = run_plain(&b.idx, &q, &opts);
                let cache = QueryCache::new(8 << 20);
                let (cold, _) = run_ctx(&b.idx, &q, &opts, with(&cache));
                let (warm, _) = run_ctx(&b.idx, &q, &opts, with(&cache));
                assert_eq!(plain, cold, "{}: cold cache, {min_feature}", case.name);
                assert_eq!(plain, warm, "{}: warm cache, {min_feature}", case.name);
                checked += 1;
            }
        }
    }
    assert!(checked >= 30, "only {checked} runs");
}

#[test]
fn second_query_builds_no_rasters() {
    let b = build_bytes(&array_of_cells(20, 40), &IndexOptions::default());
    let opts = QueryOptions::with_lod();
    // 400 units at 40 per pixel is ten pixels: drawn from one raster of CELL.
    let q = flat(&b.idx, 40);
    let cache = QueryCache::new(8 << 20);
    let (first, s1) = run_ctx(&b.idx, &q, &opts, with(&cache));
    assert_eq!(s1.cell_rasters_built, 1, "{s1:?}");
    assert_eq!(s1.shared_cache_hits, 0);
    assert!(cache.bytes() > 0);
    let (second, s2) = run_ctx(&b.idx, &q, &opts, with(&cache));
    assert_eq!(s2.cell_rasters_built, 0, "{s2:?}");
    assert!(s2.shared_cache_hits >= 1, "{s2:?}");
    assert_eq!(s2.instances_from_cell_raster, 400);
    assert_eq!(first, second);
    cache.clear();
    assert_eq!(cache.bytes(), 0);
    let (_, s3) = run_ctx(&b.idx, &q, &opts, with(&cache));
    assert_eq!(s3.cell_rasters_built, 1, "{s3:?}");
}

#[test]
fn cache_stays_within_bytes() {
    let b = build_bytes(&many_cells(64), &IndexOptions::default());
    let opts = QueryOptions::with_lod();
    let q = flat(&b.idx, 20);
    let (want, _) = run_plain(&b.idx, &q, &opts);
    for budget in [0u64, 1, 5_000, 40_000, 1 << 20, 64 << 20] {
        let cache = QueryCache::new(budget);
        for _ in 0..3 {
            let (got, _) = run_ctx(&b.idx, &q, &opts, with(&cache));
            assert_eq!(want, got, "budget {budget}");
            assert!(
                cache.bytes() <= budget,
                "budget {budget}: holds {}",
                cache.bytes()
            );
        }
        // The decoded half too: a flat query without the level of detail decodes every cell.
        let plain = Query {
            min_feature: 0,
            ..q.clone()
        };
        let (want_cells, _) = run_plain(&b.idx, &plain, &QueryOptions::default());
        let (got_cells, _) = run_ctx(&b.idx, &plain, &QueryOptions::default(), with(&cache));
        assert_eq!(want_cells, got_cells);
        assert!(cache.bytes() <= budget, "budget {budget} after decodes");
    }
    // A roomy cache really does keep both kinds: decoded cells from a walk without the level of
    // detail, rasters (and the cells their builds decode) from one with it.
    let cells = QueryCache::new(64 << 20);
    run_ctx(
        &b.idx,
        &flat(&b.idx, 0),
        &QueryOptions::default(),
        with(&cells),
    );
    assert!(cells.bytes() > 0);
    let rasters = QueryCache::new(64 << 20);
    run_ctx(&b.idx, &q, &opts, with(&rasters));
    assert!(rasters.bytes() > cells.bytes());
}

#[test]
fn cache_clears_for_another_index() {
    let a = build_bytes(&array_of_cells(20, 40), &IndexOptions::default());
    // The same names and ids, other geometry: a stale raster would be a wrong answer.
    let b = build_bytes(&array_of_cells(20, 20), &IndexOptions::default());
    let opts = QueryOptions::with_lod();
    let cache = QueryCache::new(8 << 20);
    let qa = flat(&a.idx, 40);
    let qb = flat(&b.idx, 40);
    let (want_b, _) = run_plain(&b.idx, &qb, &opts);
    let (ea, _) = run_ctx(&a.idx, &qa, &opts, with(&cache));
    assert!(cache.bytes() > 0);
    let (eb, sb) = run_ctx(&b.idx, &qb, &opts, with(&cache));
    assert_eq!(want_b, eb);
    assert_eq!(sb.shared_cache_hits, 0, "{sb:?}");
    assert_eq!(sb.cell_rasters_built, 1);
    // Back to the first: what it held is gone, so it is built again, with the same result.
    let (ea2, sa2) = run_ctx(&a.idx, &qa, &opts, with(&cache));
    assert_eq!(sa2.shared_cache_hits, 0, "{sa2:?}");
    assert_eq!(sa2.cell_rasters_built, 1);
    assert_eq!(ea, ea2);
}

#[test]
fn cancel_before_start_returns_at_once() {
    let b = build_bytes(&array_of_cells(20, 40), &IndexOptions::default());
    let flag = CancelFlag::new();
    let copy = flag.clone();
    copy.cancel();
    assert!(flag.is_cancelled());
    let ctx = QueryContext {
        cache: None,
        cancel: Some(&flag),
        hidden: None,
        context: None,
    };
    let (events, stats) = run_ctx(&b.idx, &flat(&b.idx, 0), &QueryOptions::default(), ctx);
    assert!(events.is_empty());
    assert!(stats.cancelled && stats.stopped, "{stats:?}");
    assert_eq!(stats.shapes, 0);
    assert_eq!(stats.instances_visited, 0);
}

#[test]
fn cancel_from_another_thread_stops_quickly() {
    let bytes = bytes_of(vec![
        cell(
            "TOP",
            vec![place(
                "DOT",
                pt(0, 0),
                Some(Repetition::Grid {
                    cols: 1_000,
                    rows: 1_000,
                    col_step: pt(100, 0),
                    row_step: pt(0, 100),
                }),
            )],
        ),
        cell("DOT", vec![rectangle(1, 0, 0, 10, 10)]),
    ]);
    let b = build_bytes(&bytes, &IndexOptions::default());
    let q = flat(&b.idx, 0);
    let flag = CancelFlag::new();
    let ctx = QueryContext {
        cache: None,
        cancel: Some(&flag),
        hidden: None,
        context: None,
    };
    let (tx, rx) = mpsc::channel::<()>();
    let mut batches = 0u32;
    let mut after = 0u32;
    let stats = std::thread::scope(|s| {
        let flag = &flag;
        s.spawn(move || {
            rx.recv().unwrap();
            flag.cancel();
        });
        let mut first = true;
        b.idx
            .query_with(&q, &QueryOptions::default(), ctx, &mut |_: QueryEvent| {
                batches += 1;
                if first {
                    first = false;
                    tx.send(()).unwrap();
                    // Hold the walk until the flag is up, so what comes after is counted from there.
                    while !flag.is_cancelled() {
                        std::thread::sleep(Duration::from_micros(50));
                    }
                } else if flag.is_cancelled() {
                    after += 1;
                }
                Control::Continue
            })
            .unwrap()
    });
    assert!(stats.cancelled && stats.stopped, "{stats:?}");
    assert!(after <= 2, "{after} batches after the cancel");
    assert!(stats.shapes < 1_000_000, "{stats:?}");
    assert!(batches >= 1);
}

/// What `three_runs` needs to know about a layout.
struct Layout<'a> {
    idx: &'a Index,
    q: Query,
    opts: QueryOptions,
}

/// When the first run is cancelled.
#[derive(Clone, Copy)]
enum Trigger {
    /// By another thread once the sink has seen this many events, the walk held until it has.
    Events(usize),
    /// By another thread this long after the query started, with nothing to hold the walk.
    After(Duration),
}

/// The three runs of C1: one cancelled, then the same query with the same cache, then with a
/// fresh cache. The last two must be the same events. Returns whether the first was cancelled.
fn three_runs(l: &Layout<'_>, trigger: Trigger) -> bool {
    let cache = QueryCache::new(32 << 20);
    let flag = CancelFlag::new();
    let ctx = QueryContext {
        cache: Some(&cache),
        cancel: Some(&flag),
        hidden: None,
        context: None,
    };
    let (tx, rx) = mpsc::channel::<()>();
    let cancelled = std::thread::scope(|s| {
        let flag = &flag;
        s.spawn(move || {
            match trigger {
                Trigger::Events(_) => {
                    let _ = rx.recv();
                }
                Trigger::After(d) => {
                    let _ = rx.recv();
                    std::thread::sleep(d);
                }
            }
            flag.cancel();
        });
        let mut seen = 0usize;
        let mut sent = false;
        if matches!(trigger, Trigger::After(_)) {
            tx.send(()).unwrap();
            sent = true;
        }
        let stats = l
            .idx
            .query_with(&l.q, &l.opts, ctx, &mut |_: QueryEvent| {
                seen += 1;
                if let Trigger::Events(n) = trigger
                    && seen >= n
                    && !sent
                {
                    sent = true;
                    tx.send(()).unwrap();
                    while !flag.is_cancelled() {
                        std::thread::sleep(Duration::from_micros(50));
                    }
                }
                Control::Continue
            })
            .unwrap();
        if !sent {
            // The walk ended before the trigger: let the thread finish.
            let _ = tx.send(());
        }
        stats.cancelled
    });
    let (again, _) = run_ctx(l.idx, &l.q, &l.opts, with(&cache));
    let (fresh, _) = run_ctx(l.idx, &l.q, &l.opts, with(&QueryCache::new(32 << 20)));
    let (plain, _) = run_plain(l.idx, &l.q, &l.opts);
    assert_eq!(fresh, plain);
    assert_eq!(again, fresh, "a cancelled run left something in the cache");
    cancelled
}

#[test]
fn cancelled_raster_is_never_published() {
    // 64 tiled cells, drawn as rasters.
    let b = build_bytes(&many_cells(64), &tiled());
    // One grid to an event, so that the sink sees the rasters come one by one.
    let l = Layout {
        idx: &b.idx,
        q: flat(&b.idx, 20),
        opts: QueryOptions {
            batch_shapes: 1,
            ..QueryOptions::with_lod()
        },
    };
    let (_, stats) = run_plain(l.idx, &l.q, &l.opts);
    assert_eq!(stats.cell_rasters_built, 64, "{stats:?}");
    assert!(
        three_runs(&l, Trigger::Events(1)),
        "the first run was not cancelled"
    );
    // Cancels that land anywhere in the walk, a raster build among them.
    let mut cancelled = 0;
    for micros in [0u64, 10, 30, 60, 100, 150, 250, 400, 700, 1_200, 2_500] {
        cancelled += u32::from(three_runs(
            &l,
            Trigger::After(Duration::from_micros(micros)),
        ));
    }
    assert!(cancelled >= 1, "no run was cancelled");

    // The decoded half: an untiled layout of many cells, walked without the level of detail.
    let u = build_bytes(&many_cells(64), &IndexOptions::default());
    let l = Layout {
        idx: &u.idx,
        q: flat(&u.idx, 0),
        opts: QueryOptions::default(),
    };
    assert!(
        three_runs(&l, Trigger::Events(1)),
        "the first run was not cancelled"
    );
    let mut cancelled = 0;
    for micros in [0u64, 10, 30, 60, 100, 150, 250, 400, 700, 1_200, 2_500] {
        cancelled += u32::from(three_runs(
            &l,
            Trigger::After(Duration::from_micros(micros)),
        ));
    }
    assert!(cancelled >= 1, "no run was cancelled");
}

#[test]
fn eight_threads_share_one_cache() {
    let rasters = build_bytes(&many_cells(64), &tiled());
    let plain = build_bytes(&many_cells(64), &IndexOptions::default());
    let lod = QueryOptions::with_lod();
    let dflt = QueryOptions::default();
    let jobs = [
        (&rasters.idx, flat(&rasters.idx, 20), lod),
        (&plain.idx, flat(&plain.idx, 0), dflt),
        (&plain.idx, flat(&plain.idx, 20), lod),
    ];
    let want: Vec<_> = jobs
        .iter()
        .map(|(idx, q, o)| run_plain(idx, q, o).0)
        .collect();
    // Roomy, and tight enough that threads evict each other's entries.
    for budget in [64u64 << 20, 30_000] {
        let cache = QueryCache::new(budget);
        std::thread::scope(|s| {
            for t in 0..8 {
                let (cache, jobs, want) = (&cache, &jobs, &want);
                s.spawn(move || {
                    for round in 0..4 {
                        let k = (t + round) % jobs.len();
                        let (idx, q, o) = &jobs[k];
                        let (got, _) = run_ctx(idx, q, o, with(cache));
                        assert_eq!(&want[k], &got, "thread {t}, round {round}");
                    }
                });
            }
        });
        assert!(
            cache.bytes() <= budget,
            "holds {} of {budget}",
            cache.bytes()
        );
    }
}
