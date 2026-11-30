// SPDX-License-Identifier: MIT OR Apache-2.0
//! Shapes kept as repetitions (`QueryOptions::keep_repetitions`): off by default and then nothing
//! changes; on, every `Repeated` event stands for exactly the polygons the expanded query sends in
//! its place, in the same order and the same batches, and its offsets are those of the copies that
//! meet the region.
use std::fs;

use rectilis_fixtures::{cases, instancing_case, library_bytes, oasis_cases, oasis_raw_cases};
use rectilis_geom::{Point, Rect, Transform};
use rectilis_index::build::IndexOptions;
use rectilis_index::model::{CellId, Control, LayerKey};
use rectilis_index::query::{
    LayerFilter, Query, QueryEvent, QueryOptions, RepOffsets, RepeatedShape, ResultForm,
};
use rectilis_index::{Index, open_or_build};
use rectilis_oasis::{NameMode, OasisLibrary, Validation, WriteOptions, write_oasis};
use xxhash_rust::xxh3::Xxh3;

struct Lib {
    label: String,
    bytes: Vec<u8>,
    top: String,
    /// Worth the full set of transforms and regions: it has repeated shapes.
    rich: bool,
}

fn write_options(names: NameMode, strict: bool, cblocks: bool) -> WriteOptions {
    WriteOptions {
        names,
        strict,
        cblocks,
        validation: Validation::Crc32,
        table_offsets_in_end: strict,
        use_modal: false,
    }
}

fn oasis(lib: &OasisLibrary, names: NameMode, strict: bool, cblocks: bool) -> Option<Vec<u8>> {
    let mut bytes = Vec::new();
    write_oasis(lib, &write_options(names, strict, cblocks), &mut bytes).ok()?;
    Some(bytes)
}

/// Every fixture: the GDSII cases, the OASIS cases in two ways of writing them, the raw OASIS
/// cases and the instancing case.
fn libraries() -> Vec<Lib> {
    let mut out = Vec::new();
    for case in cases() {
        out.push(Lib {
            label: case.name.to_string(),
            bytes: library_bytes(&case.library).unwrap(),
            top: case.top,
            rich: false,
        });
    }
    let modes = [
        (NameMode::Inline, false, false),
        (NameMode::ExplicitNumbers, true, true),
    ];
    let mut oasis_libs: Vec<_> = oasis_cases()
        .into_iter()
        .map(|c| (c.name, c.top, c.library))
        .collect();
    let inst = instancing_case();
    oasis_libs.push((inst.name, inst.top, inst.library));
    for (name, top, library) in oasis_libs {
        for (names, strict, cblocks) in modes {
            let Some(bytes) = oasis(&library, names, strict, cblocks) else {
                continue;
            };
            out.push(Lib {
                label: format!("{name} strict={strict}"),
                bytes,
                top: top.clone(),
                rich: name.contains("repetitions")
                    || name.contains("modal")
                    || name == "instancing",
            });
        }
    }
    for case in oasis_raw_cases() {
        out.push(Lib {
            label: case.name.to_string(),
            bytes: case.bytes,
            top: case.top,
            rich: false,
        });
    }
    out
}

struct Built {
    _dir: tempfile::TempDir,
    idx: Index,
}

fn build(bytes: &[u8], tile_all: bool) -> Option<Built> {
    let dir = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let src = dir.path().join("layout.bin");
    fs::write(&src, bytes).unwrap();
    let opts = IndexOptions {
        tile_all,
        ..IndexOptions::default()
    };
    let (idx, _) = open_or_build(&src, None, &opts, &mut |_| {}).ok()?;
    Some(Built { _dir: dir, idx })
}

fn rect(x0: i64, y0: i64, x1: i64, y1: i64) -> Rect {
    Rect {
        min: Point::new(x0, y0),
        max: Point::new(x1, y1),
    }
}

/// A part of `r`: `[x0, y0, x1, y1]` in thousandths of its width and height.
fn part(r: &Rect, [a, b, c, d]: [i128; 4]) -> Rect {
    let along = |lo: i64, hi: i64, k: i128| {
        (i128::from(lo) + (i128::from(hi) - i128::from(lo)) * k / 1000) as i64
    };
    rect(
        along(r.min.x, r.max.x, a),
        along(r.min.y, r.max.y, b),
        along(r.min.x, r.max.x, c),
        along(r.min.y, r.max.y, d),
    )
}

fn transforms(rich: bool) -> Vec<Transform> {
    let mut v = vec![Transform::IDENTITY];
    if rich {
        v.push(Transform {
            mirror_x: false,
            rotation_deg: 90.0,
            magnification: 2.0,
            dx: 37.0,
            dy: -11.0,
        });
        v.push(Transform {
            mirror_x: true,
            rotation_deg: 180.0,
            magnification: 1.0,
            dx: 0.0,
            dy: 0.0,
        });
        v.push(Transform {
            mirror_x: false,
            rotation_deg: 30.0,
            magnification: 1.0,
            dx: 0.0,
            dy: 0.0,
        });
    }
    v
}

/// The options a query is run with, before `keep_repetitions` is set.
fn option_sets(rich: bool) -> Vec<QueryOptions> {
    let small = QueryOptions {
        batch_shapes: 3,
        ..QueryOptions::with_lod()
    };
    if rich {
        vec![
            QueryOptions::default(),
            QueryOptions::with_lod(),
            small,
            QueryOptions {
                batch_shapes: 7,
                ..QueryOptions::default()
            },
        ]
    } else {
        vec![QueryOptions::default(), small]
    }
}

/// The queries every fixture is asked: whole, by its box and by parts of it, exact and with a
/// level of detail, under each transform; and once in hierarchical form.
fn queries(idx: &Index, top: CellId, rich: bool) -> Vec<Query> {
    let Ok(Some(bbox)) = idx.cell(top).map(|c| c.bbox) else {
        return vec![Query::flat(top)];
    };
    let mut out = Vec::new();
    for t in transforms(rich) {
        let Some(b) = t.apply_rect(&bbox) else {
            continue;
        };
        let mut regions = vec![None, Some(b), Some(part(&b, [400, 400, 600, 600]))];
        if rich {
            regions.push(Some(part(&b, [0, 0, 500, 1000])));
            regions.push(Some(part(&b, [0, 400, 1000, 420])));
            regions.push(Some(part(&b, [123, 77, 345, 301])));
        }
        for region in regions {
            for min_feature in [0, b.max_side() / 50] {
                out.push(Query {
                    top,
                    transform: t,
                    region,
                    layers: LayerFilter::All,
                    depth: u32::MAX,
                    min_feature,
                    form: ResultForm::Flat,
                    texts: true,
                });
            }
        }
    }
    out.push(Query {
        region: Some(bbox),
        form: ResultForm::Hierarchical,
        ..Query::flat(top)
    });
    out
}

/// Every event of a query as text, and how it ended.
fn stream(idx: &Index, q: &Query, opts: &QueryOptions) -> Vec<String> {
    let mut out = Vec::new();
    let r = idx.query(q, opts, &mut |e: QueryEvent| {
        out.push(format!("{e:?}"));
        Control::Continue
    });
    match r {
        Ok(stats) => out.push(format!("ok shapes={} texts={}", stats.shapes, stats.texts)),
        Err(e) => out.push(format!("err {e}")),
    }
    out
}

/// Runs `each` on every fixture, tiled both ways, for every query and option set.
fn for_each_query(mut each: impl FnMut(&str, &Index, &Query, &QueryOptions)) -> usize {
    let mut n = 0;
    for lib in libraries() {
        for tile_all in [false, true] {
            let Some(built) = build(&lib.bytes, tile_all) else {
                continue;
            };
            let Some(top) = built.idx.cell_by_name(&lib.top) else {
                continue;
            };
            for q in queries(&built.idx, top, lib.rich) {
                for opts in option_sets(lib.rich) {
                    let label = format!("{} tile_all={tile_all} {q:?}", lib.label);
                    each(&label, &built.idx, &q, &opts);
                    n += 1;
                }
            }
        }
    }
    n
}

/// The default options send what they always did: the digest of every event of every query of
/// every fixture must not move. The digest covers each event's `Debug` text, so a field added to a
/// type an event carries moves it although the answer is the same; every take is therefore
/// recorded below with what moved and how that was established, and a take with no such account
/// is a regression waved through. `dump_streams` is how the account is got.
///
/// Taken five times. First before repeated shapes existed. Re-taken when tile parts drawn from
/// their stored coverage grids began to arrive as one `CoverageGrid` each instead of a `Density`
/// per covered cell (M3 Task 10b): 118 of the 5,320 queries changed, all with the level of detail
/// on and none under the 30 degree transform, and in every one the events other than densities and
/// grids were the same, in the same order. Re-taken on 2026-10-27 for `CellBox::child_area`, a
/// field derived from the child's own box: the dump of all 5,320 queries, 543 MB of event text, is
/// byte-identical to the dump taken at the commit before that field once `child_area: N` is elided
/// from it: the field appears 2,432 times, once on every `CellBox` of the 744 `CellBoxes` events,
/// and the two dumps differ nowhere else, so no query answers differently. Re-taken on 2026-10-28
/// for `QueryEvent::Rounded`, which is a new event and not a new field, so the account is of what
/// was added rather than of what moved: 1,324 of them appear, in 352 of the 5,320 queries, over
/// fourteen fixtures - every one of them a fixture with a placement turned by other than a right
/// angle, which is the only thing that sends it - two or four per affected query, and no cell
/// twice in any query, which is the deduplication holding over the whole corpus rather than over a
/// fixture. With those 1,324 lines elided the dump is byte-identical to the one taken at `66b06b1`,
/// so nothing else is sent and no query answers differently.
/// Re-taken on 2026-11-01 for `CellBox::cut`, the reason a placement was reported as a box rather
/// than descended into: the token appears 2,432 times, once on every `CellBox` of the 744
/// `CellBoxes` events, the same count as `child_area` because it sits on the same struct, and every
/// one of them reads `cut: Detail`. That this is the only value the corpus can send is itself an
/// account and not an accident: every query here asks for `depth: u32::MAX`, so nothing is ever
/// held back by the depth, and a built index has neither a cycle to walk nor a cell left unread, so
/// the other three reasons belong to the skeleton alone and are covered by `tests/cut.rs` and
/// `tests/skeleton.rs` instead. With `cut: Detail` elided the 518 MB dump is byte-identical to the
/// one taken at `08b1613`, so no query answers differently. Two notes on the identifiers above,
/// neither of which changes an account: the first two takes were recorded against commits of a
/// history that preceded the single-root rewrite, which this repository no longer holds; and the
/// 2026-10-28 take was made at `bb3a724`, renamed to `66b06b1` when the Python extension's build
/// directory was stripped from the history, which moved no file this test reads.
#[test]
fn off_by_default_changes_nothing() {
    let mut h = Xxh3::new();
    let n = for_each_query(|label, idx, q, opts| {
        h.update(label.as_bytes());
        for line in stream(idx, q, opts) {
            h.update(line.as_bytes());
            h.update(b"\n");
        }
    });
    assert!(n > 1000, "only {n} queries");
    assert_eq!(
        h.digest(),
        0xb86b_ba58_ce00_458b,
        "the event streams of the default options changed ({n} queries)"
    );
}

/// How a mismatch above is diagnosed, without a bisect: dump every event of every default-option
/// query at the commit that fails and again at the last commit whose digest held, and diff the two
/// files. A field added to a `Debug` shows as one added token on each event that carries it and
/// nothing else; an answer that changed shows as changed events. The file is `RECTILIS_DUMP` when it
/// is set, else a named file in the temporary directory, and the test prints the path.
///
/// ```text
/// RECTILIS_DUMP=/tmp/head.txt cargo test --release -p rectilis-index --test repeated -- \
///     --ignored --exact dump_streams
/// ```
#[test]
#[ignore = "a diagnostic, not a check: it writes a 543 MB dump"]
fn dump_streams() {
    let path = std::env::var_os("RECTILIS_DUMP").map_or_else(
        || std::env::temp_dir().join("rectilis-query-streams.txt"),
        std::path::PathBuf::from,
    );
    let mut out = String::new();
    let n = for_each_query(|label, idx, q, opts| {
        out.push_str(label);
        out.push('\n');
        for line in stream(idx, q, opts) {
            out.push_str(&line);
            out.push('\n');
        }
    });
    out.push_str(&n.to_string());
    out.push_str(" queries\n");
    fs::write(&path, out).unwrap();
    println!("wrote {} queries to {}", n, path.display());
}

// ---------------------------------------------------------------------------------------
// Repeated shapes on.
// ---------------------------------------------------------------------------------------

/// One thing a query delivered: a polygon (a copy of a repeated shape counts as the polygon it
/// stands for) or any other event, as text.
#[derive(Debug, PartialEq)]
enum Token {
    Polygon(LayerKey, Vec<Point>),
    Other(String),
}

/// A query's answer as tokens, the positions where its events ended, how it finished (with the
/// statistics that do not depend on the form), and the repeated shapes it sent.
struct Answer {
    tokens: Vec<Token>,
    ends: Vec<usize>,
    end: String,
    repeated: Vec<RepeatedShape>,
}

fn answer(idx: &Index, q: &Query, opts: &QueryOptions) -> Answer {
    let mut tokens = Vec::new();
    let mut ends = Vec::new();
    let mut repeated = Vec::new();
    let r = idx.query(q, opts, &mut |e: QueryEvent| {
        match e {
            QueryEvent::Shapes(b) => {
                for w in b.starts.windows(2) {
                    let pts = b.points[w[0] as usize..w[1] as usize].to_vec();
                    tokens.push(Token::Polygon(b.key, pts));
                }
            }
            QueryEvent::Repeated(r) => {
                assert!(r.copies() > 0, "a repeated shape with no copies");
                let b = r.to_batch();
                assert_eq!(b.key, r.key);
                for w in b.starts.windows(2) {
                    let pts = b.points[w[0] as usize..w[1] as usize].to_vec();
                    tokens.push(Token::Polygon(b.key, pts));
                }
                repeated.push(r);
            }
            other => tokens.push(Token::Other(format!("{other:?}"))),
        }
        ends.push(tokens.len());
        Control::Continue
    });
    let end = match r {
        Ok(s) => {
            assert_eq!(s.repeated, repeated.len() as u64);
            format!(
                "ok shapes={} texts={} boxes={} densities={} grids={}",
                s.shapes + s.repeated_copies,
                s.texts,
                s.cell_boxes,
                s.densities,
                s.coverage_grids
            )
        }
        Err(e) => format!("err {e}"),
    };
    Answer {
        tokens,
        ends,
        end,
        repeated,
    }
}

#[derive(Default)]
struct Seen {
    repeated: u64,
    copies: u64,
    grids: u64,
    lists: u64,
    turned: u64,
}

/// `on` is `off` with some of its polygons sent as repeated shapes: the same polygons in the same
/// order, every event boundary of `off` still a boundary, and at most two more for each repeated
/// shape (the polygons of a batch before and after it).
fn assert_same(label: &str, off: &Answer, on: &Answer) {
    assert_eq!(off.end, on.end, "{label}: the queries ended differently");
    if off.end.starts_with("err") {
        return;
    }
    assert_eq!(off.tokens.len(), on.tokens.len(), "{label}: polygon count");
    if let Some(at) = off.tokens.iter().zip(&on.tokens).position(|(a, b)| a != b) {
        panic!(
            "{label}: item {at} differs: {:?} against {:?}",
            off.tokens[at], on.tokens[at]
        );
    }
    let on_ends: std::collections::HashSet<usize> = on.ends.iter().copied().collect();
    for e in &off.ends {
        assert!(
            on_ends.contains(e),
            "{label}: a batch ends at {e} only when expanded"
        );
    }
    let mut distinct = on.ends.clone();
    distinct.dedup();
    let mut off_distinct = off.ends.clone();
    off_distinct.dedup();
    assert!(
        distinct.len() <= off_distinct.len() + 2 * on.repeated.len(),
        "{label}: {} batches for {} expanded and {} repeated shapes",
        distinct.len(),
        off_distinct.len(),
        on.repeated.len()
    );
}

fn keep(opts: &QueryOptions, k: u64) -> QueryOptions {
    QueryOptions {
        keep_repetitions: k,
        ..*opts
    }
}

/// On every fixture, under every transform, region, level of detail and batch size, a query
/// keeping repetitions sends exactly the polygons, events and errors of the expanded one.
#[test]
fn repeated_equals_expanded() {
    let mut seen = Seen::default();
    let n = for_each_query(|label, idx, q, opts| {
        let off = answer(idx, q, opts);
        for k in [1, 50] {
            let on = answer(idx, q, &keep(opts, k));
            assert_same(&format!("{label} keep={k}"), &off, &on);
            for r in &on.repeated {
                seen.repeated += 1;
                seen.copies += r.copies();
                match r.offsets {
                    RepOffsets::Grid { .. } => seen.grids += 1,
                    RepOffsets::List(_) => seen.lists += 1,
                }
                if q.transform.rotation_deg == 90.0 {
                    seen.turned += 1;
                }
                if k == 50 {
                    assert!(r.copies() > 0);
                }
            }
            if q.transform.rotation_deg == 30.0 {
                assert!(on.repeated.is_empty(), "{label}: kept under 30 degrees");
            }
        }
    });
    assert!(n > 1000, "only {n} queries");
    assert!(
        seen.repeated > 10_000 && seen.copies > 1_000_000,
        "{} repeated shapes, {} copies",
        seen.repeated,
        seen.copies
    );
    assert!(seen.grids > 1000 && seen.lists > 1000 && seen.turned > 1000);
}

fn instancing_index(tile_all: bool) -> (Built, CellId) {
    let case = instancing_case();
    let bytes = oasis(&case.library, NameMode::Inline, false, false).unwrap();
    let built = build(&bytes, tile_all).unwrap();
    let top = built.idx.cell_by_name("TOP").unwrap();
    (built, top)
}

fn flat(top: CellId, transform: Transform, region: Rect) -> Query {
    Query {
        transform,
        region: Some(region),
        texts: false,
        ..Query::flat(top)
    }
}

fn copy_box(points: &[Point], off: Point) -> Rect {
    Rect::bounding(points.iter().map(|p| Point::new(p.x + off.x, p.y + off.y))).unwrap()
}

/// The copies of a repeated shape are those that meet the region and no others, and a grid's
/// steps are the transformed steps.
#[test]
fn region_limits_offsets() {
    let turned = Transform {
        mirror_x: false,
        rotation_deg: 90.0,
        magnification: 2.0,
        dx: 37.0,
        dy: -11.0,
    };
    for tile_all in [false, true] {
        let (built, top) = instancing_index(tile_all);
        let idx = &built.idx;
        // A window over the grid of 96 x 64 rectangles at a pitch of 128 x 96 in REP at the
        // origin: columns 1 to 3 and rows 1 and 2 meet it.
        let window = rect(130, 100, 400, 250);
        for (t, col, row) in [
            (Transform::IDENTITY, Point::new(128, 0), Point::new(0, 96)),
            (turned, Point::new(0, 256), Point::new(-192, 0)),
        ] {
            let region = t.apply_rect(&window).unwrap();
            let q = flat(top, t, region);
            let a = answer(idx, &q, &keep(&QueryOptions::default(), 1));
            let grid = a
                .repeated
                .iter()
                .find(|r| r.key.layer == 1 && r.points.len() == 4)
                .expect("the grid of layer 1 is kept");
            match &grid.offsets {
                RepOffsets::Grid {
                    cols,
                    rows,
                    col_step,
                    row_step,
                    ..
                } => {
                    assert_eq!((cols.clone(), rows.clone()), (1..4, 1..3));
                    assert_eq!((*col_step, *row_step), (col, row));
                }
                other => panic!("the grid came as {other:?}"),
            }
            assert_eq!(grid.copies(), 6);
        }
        // Every copy of every repeated shape meets the region, under every transform and
        // window; the expanded query says which copies there should be (repeated_equals_expanded).
        // A displacement of half a unit rounds each copy on its own, so nothing is kept under it.
        let half = |rotation_deg: f64, dx: f64, dy: f64| Transform {
            mirror_x: false,
            rotation_deg,
            magnification: 1.0,
            dx,
            dy,
        };
        let fractional = [half(0.0, 0.5, -0.5), half(90.0, -2.5, 7.25)];
        for t in transforms(true).into_iter().chain(fractional) {
            for w in [
                window,
                rect(-100, -100, 50, 50),
                rect(2000, 3300, 2600, 3600),
                rect(0, 5700, 6000, 5810),
                rect(0, 0, 6000, 8300),
            ] {
                let Some(region) = t.apply_rect(&w) else {
                    continue;
                };
                let q = flat(top, t, region);
                let a = answer(idx, &q, &keep(&QueryOptions::default(), 1));
                for r in &a.repeated {
                    for off in r.offsets() {
                        let b = copy_box(&r.points, off);
                        assert!(b.intersects(&region), "{t:?} {w:?}: {b:?} outside");
                    }
                }
                let off = answer(idx, &q, &QueryOptions::default());
                assert_same(&format!("{t:?} {w:?}"), &off, &a);
                if t.dx.fract() != 0.0 {
                    assert!(a.repeated.is_empty(), "{t:?}: kept with a fractional move");
                }
            }
        }
    }
}

/// A grid of four billion copies costs nothing in a small window, and a window over a million
/// of them is refused by the query's budget, not drawn or allocated.
#[test]
fn huge_repetitions_stay_cheap_and_are_budgeted() {
    let rep = rectilis_oasis::Rectangle {
        layer: 1,
        datatype: 0,
        at: Point::new(0, 0),
        width: 10,
        height: 10,
        repetition: Some(rectilis_oasis::Repetition::Grid {
            cols: 1 << 16,
            rows: 1 << 16,
            col_step: Point::new(20, 0),
            row_step: Point::new(0, 20),
        }),
        properties: vec![],
    };
    let lib = OasisLibrary {
        version: "1.0".to_string(),
        unit: 1000.0,
        cells: vec![rectilis_oasis::Cell {
            name: "TOP".to_string(),
            elements: vec![rectilis_oasis::Element::Rectangle(rep)],
            properties: vec![],
            name_properties: vec![],
        }],
        layer_names: vec![],
        properties: vec![],
        name_table_properties: vec![],
        table_offsets: None,
        was_gzipped: false,
    };
    let bytes = oasis(&lib, NameMode::Inline, false, false).unwrap();
    let built = build(&bytes, false).unwrap();
    let top = built.idx.cell_by_name("TOP").unwrap();
    let small = flat(top, Transform::IDENTITY, rect(1000, 1000, 1100, 1100));
    let a = answer(&built.idx, &small, &keep(&QueryOptions::default(), 1));
    assert_eq!(a.repeated.len(), 1);
    assert_eq!(a.repeated[0].copies(), 36);
    let wide = flat(top, Transform::IDENTITY, rect(0, 0, 20_000, 20_000));
    let opts = QueryOptions {
        max_instances: 1000,
        ..keep(&QueryOptions::default(), 1)
    };
    let r = built.idx.query(&wide, &opts, &mut |_| Control::Continue);
    assert!(
        matches!(r, Err(rectilis_index::IndexError::BudgetExceeded { .. })),
        "{r:?}"
    );
    // With room, the million copies come in pieces no bigger than a batch, and they are the
    // expanded query's polygons in its batches. With batches that never fill, the pending bytes
    // (68 MB of polygons against `PENDING_BYTES`) are what cut them.
    for batch_shapes in [4096, 1 << 30] {
        let opts = QueryOptions {
            batch_shapes,
            ..QueryOptions::default()
        };
        let on = answer(&built.idx, &wide, &keep(&opts, 1));
        assert_eq!(
            on.repeated.iter().map(RepeatedShape::copies).sum::<u64>(),
            1001 * 1001
        );
        assert!(
            on.repeated
                .iter()
                .all(|r| r.copies() <= batch_shapes as u64)
        );
        assert!(on.repeated.len() > 1);
        let off = answer(&built.idx, &wide, &opts);
        assert_same(&format!("batch {batch_shapes}"), &off, &on);
    }
}

/// A repetition with fewer copies than the option asks for is expanded as before.
#[test]
fn fewer_copies_than_asked_are_expanded() {
    let (built, top) = instancing_index(false);
    let q = flat(top, Transform::IDENTITY, rect(-100, -100, 6000, 8300));
    let small = answer(&built.idx, &q, &keep(&QueryOptions::default(), 2));
    let big = answer(&built.idx, &q, &keep(&QueryOptions::default(), 1201));
    assert!(small.repeated.iter().any(|r| r.copies() == 1200));
    assert!(big.repeated.iter().all(|r| r.copies() < 1200));
    assert!(big.repeated.len() < small.repeated.len());
}
