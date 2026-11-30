// SPDX-License-Identifier: MIT OR Apache-2.0
//! The streaming form of a flat shape query. Cutting the region into squares and querying each is
//! not a streaming version of the listing query, because cutting a region does not cut the
//! polygons in it: a polygon straddling a cut meets two squares and a naive loop sends it twice.
//! Every test here therefore asserts that a straddle actually happened, since a fixture where
//! nothing straddles proves nothing about the rule that stops the duplicate.
use std::collections::BTreeMap;
use std::fs;

use rectilis_geom::{Point, Rect};
use rectilis_index::build::IndexOptions;
use rectilis_index::chunks::{ChunkError, ShapeChunks};
use rectilis_index::model::{CellId, Control, LayerKey};
use rectilis_index::query::{LayerFilter, Query, QueryEvent, QueryOptions, ResultForm, ShapeBatch};
use rectilis_index::{Index, open_or_build};
use rectilis_oasis::{
    Cell, Element, NameMode, NameRef, OasisLibrary, Placement, Polygon, Rectangle, Validation,
    WriteOptions, write_oasis,
};

fn rect(x0: i64, y0: i64, x1: i64, y1: i64) -> Rect {
    Rect {
        min: Point::new(x0, y0),
        max: Point::new(x1, y1),
    }
}

fn rectangle(layer: u64, x: i64, y: i64, w: u64, h: u64) -> Element {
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

/// One flat cell on two layers, at a pitch that is not a divisor of any chunk side the tests use,
/// so shapes straddle the cuts rather than lining up with them. One square is deliberately wider
/// than the whole window the tests query, which is the case that tells the ownership rule from a
/// plausible wrong one.
fn fixture() -> Vec<u8> {
    let mut els = Vec::new();
    for i in 0..15i64 {
        for j in 0..15i64 {
            els.push(rectangle(1, 700 * i, 700 * j, 400, 400));
            if (i + j) % 3 == 0 {
                els.push(rectangle(2, 700 * i + 150, 700 * j + 150, 250, 250));
            }
        }
    }
    // Larger than the queried window in both axes, and its own corner is outside it.
    els.push(rectangle(1, -5000, -5000, 30000, 30000));
    // Its lower-left corner sits exactly on the far edge of the 10,000-unit window the tests use,
    // which is the one place a grid that divides the window evenly puts an owner past its last
    // square. On its own layer so a test can find it.
    els.push(rectangle(3, 10_000, 10_000, 400, 400));
    let lib = OasisLibrary {
        version: "1.0".into(),
        unit: 1000.0,
        cells: vec![Cell {
            name: "TOP".into(),
            elements: els,
            properties: vec![],
            name_properties: vec![],
        }],
        layer_names: vec![],
        properties: vec![],
        name_table_properties: vec![],
        table_offsets: None,
        was_gzipped: false,
    };
    let mut bytes = Vec::new();
    write_oasis(
        &lib,
        &WriteOptions {
            names: NameMode::Inline,
            strict: false,
            cblocks: false,
            validation: Validation::Crc32,
            table_offsets_in_end: false,
            use_modal: false,
        },
        &mut bytes,
    )
    .unwrap();
    bytes
}

struct Built {
    _dir: tempfile::TempDir,
    idx: Index,
    top: CellId,
}

fn built() -> Built {
    let dir = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let src = dir.path().join("chunks.oas");
    fs::write(&src, fixture()).unwrap();
    let (idx, _) = open_or_build(&src, None, &IndexOptions::default(), &mut |_| {}).unwrap();
    let top = idx.top_cells()[0];
    Built {
        _dir: dir,
        idx,
        top,
    }
}

type Shape = (LayerKey, Vec<Point>);

/// What the listing query answers: the reference every chunked run is compared with.
fn listed(idx: &Index, cell: CellId, region: Rect) -> Vec<Shape> {
    let query = Query {
        region: Some(region),
        layers: LayerFilter::All,
        form: ResultForm::Flat,
        texts: false,
        ..Query::flat(cell)
    };
    let mut out = Vec::new();
    idx.query(&query, &QueryOptions::default(), &mut |event| {
        if let QueryEvent::Shapes(ShapeBatch {
            key,
            starts,
            points,
        }) = event
        {
            for w in starts.windows(2) {
                out.push((key, points[w[0] as usize..w[1] as usize].to_vec()));
            }
        }
        Control::Continue
    })
    .unwrap();
    out
}

fn streamed(idx: &Index, cell: CellId, region: Rect, chunk: u64) -> Vec<Shape> {
    streamed_with_hits(idx, cell, region, chunk).0
}

/// The streamed answer and how often the cursor's shared cache was hit, which is the only way to
/// tell whether a fixture reaches the cache at all.
fn streamed_with_hits(idx: &Index, cell: CellId, region: Rect, chunk: u64) -> (Vec<Shape>, u64) {
    let mut cursor = ShapeChunks::new(cell, region, chunk);
    let mut out = Vec::new();
    while let Some(batch) = cursor.next_chunk(idx) {
        out.extend(batch.unwrap());
    }
    (out, cursor.cache_hits())
}

/// A shape reduced to plain numbers, so that two answers can be compared without caring how
/// either was produced.
type Plain = (u64, u64, Vec<(i64, i64)>);

/// A multiset, since two different shapes may be identical and both belong in the answer.
fn bag(shapes: Vec<Shape>) -> BTreeMap<Plain, usize> {
    let mut out = BTreeMap::new();
    for (key, points) in shapes {
        let k = (
            key.layer,
            key.datatype,
            points.iter().map(|p| (p.x, p.y)).collect::<Vec<_>>(),
        );
        *out.entry(k).or_insert(0) += 1;
    }
    out
}

/// How many of `shapes` have a bounding box crossing a cut of the grid `chunk` lays over `region`.
/// Zero means the fixture never reached the case these tests are for.
fn straddling(shapes: &[Shape], region: Rect, chunk: u64) -> usize {
    let cuts = |lo: i64, hi: i64, min: i64, max: i64| {
        let mut n = 0;
        let mut at = min + chunk as i64;
        while at < max {
            if lo < at && at <= hi {
                n += 1;
            }
            at += chunk as i64;
        }
        n
    };
    shapes
        .iter()
        .filter(|(_, points)| {
            let bb = Rect::bounding(points.iter().copied()).unwrap();
            cuts(bb.min.x, bb.max.x, region.min.x, region.max.x) > 0
                || cuts(bb.min.y, bb.max.y, region.min.y, region.max.y) > 0
        })
        .count()
}

#[test]
fn a_streamed_query_is_the_listed_one_at_every_chunk_size() {
    let b = built();
    let window = rect(0, 0, 10_000, 10_000);
    let want = listed(&b.idx, b.top, window);
    assert!(!want.is_empty(), "the window must hold shapes");
    for chunk in [1_000, 2_500, 3_333, 7_000, 10_000, 40_000] {
        let crossing = straddling(&want, window, chunk);
        if chunk < 10_000 {
            assert!(
                crossing > 0,
                "chunk {chunk} never cuts a shape, so it proves nothing"
            );
        }
        let got = streamed(&b.idx, b.top, window, chunk);
        assert_eq!(
            bag(got),
            bag(want.clone()),
            "chunk {chunk}, with {crossing} shapes across a cut"
        );
    }
}

#[test]
fn a_shape_wider_than_the_window_is_sent_and_not_lost() {
    let b = built();
    // The whole window sits inside the 30,000-unit square, whose own corner is outside it.
    let window = rect(1_000, 1_000, 4_000, 4_000);
    let want = listed(&b.idx, b.top, window);
    // Wider than the window on both axes, which the grid squares are not: the point is a shape
    // whose own corner lies outside the region, so an ownership rule that used that corner would
    // place the owner in a square the cursor never visits.
    let big = |shapes: &[Shape]| {
        shapes
            .iter()
            .filter(|(_, points)| {
                let bb = Rect::bounding(points.iter().copied()).unwrap();
                bb.min.x < window.min.x
                    && bb.min.y < window.min.y
                    && bb.max.x > window.max.x
                    && bb.max.y > window.max.y
            })
            .count()
    };
    assert_eq!(big(&want), 1, "the fixture must hold one such shape");
    let got = streamed(&b.idx, b.top, window, 1_000);
    assert_eq!(big(&got), 1, "it must be sent exactly once");
    assert_eq!(bag(got), bag(want));
}

#[test]
fn a_chunk_of_zero_asks_the_engine_to_choose_and_answers_the_same() {
    let b = built();
    let window = rect(0, 0, 10_000, 10_000);
    let want = listed(&b.idx, b.top, window);
    assert_eq!(bag(streamed(&b.idx, b.top, window, 0)), bag(want));
}

#[test]
fn a_shape_on_the_far_corner_of_the_window_is_owned_by_the_last_square() {
    let b = built();
    let window = rect(0, 0, 10_000, 10_000);
    let on_edge = |shapes: &[Shape]| shapes.iter().filter(|(k, _)| k.layer == 3).count();
    let want = listed(&b.idx, b.top, window);
    assert_eq!(
        on_edge(&want),
        1,
        "the listing query must answer with the shape on the edge, since a box that touches the \
         window meets it"
    );
    // A side that divides the window exactly: the owner index of a point at 10,000 is then 10,
    // one past the last square, and only the clamp brings it back.
    for chunk in [1_000, 2_000, 5_000] {
        assert_eq!(
            on_edge(&streamed(&b.idx, b.top, window, chunk)),
            1,
            "chunk {chunk} lost or doubled the shape on the far corner"
        );
    }
}

#[test]
fn a_window_of_no_width_is_asked_about_rather_than_skipped() {
    let b = built();
    // A vertical line through the grid squares at 4,900..5,300, so the answer is not empty.
    let line = rect(5_000, 0, 5_000, 10_000);
    let want = listed(&b.idx, b.top, line);
    assert!(!want.is_empty(), "the line must cross some shapes");
    assert_eq!(bag(streamed(&b.idx, b.top, line, 1_000)), bag(want.clone()));
    assert_eq!(bag(streamed(&b.idx, b.top, line, 0)), bag(want));
}

/// A cell of squares placed into a top cell at forty-five degrees, which is the case the engine
/// reports as rounded: the turn does not carry a database unit onto a database unit.
fn turned_fixture() -> Vec<u8> {
    let mut leaf = Vec::new();
    for i in 0..12i64 {
        leaf.push(rectangle(2, 400 * i, 400 * i, 120, 120));
    }
    let top = vec![
        Element::Placement(Placement {
            cell: NameRef::Name("LEAF".into()),
            at: Point::new(1_000, 1_000),
            flip: false,
            magnification: 1.0,
            angle_deg: 45.0,
            repetition: None,
            properties: vec![],
        }),
        // Some straight geometry too, so the answer is not made only of turned shapes.
        rectangle(1, 0, 0, 3_000, 3_000),
    ];
    let lib = OasisLibrary {
        version: "1.0".into(),
        unit: 1000.0,
        cells: vec![
            Cell {
                name: "LEAF".into(),
                elements: leaf,
                properties: vec![],
                name_properties: vec![],
            },
            Cell {
                name: "TOP".into(),
                elements: top,
                properties: vec![],
                name_properties: vec![],
            },
        ],
        layer_names: vec![],
        properties: vec![],
        name_table_properties: vec![],
        table_offsets: None,
        was_gzipped: false,
    };
    let mut bytes = Vec::new();
    write_oasis(
        &lib,
        &WriteOptions {
            names: NameMode::Inline,
            strict: false,
            cblocks: false,
            validation: Validation::Crc32,
            table_offsets_in_end: false,
            use_modal: false,
        },
        &mut bytes,
    )
    .unwrap();
    bytes
}

fn built_turned() -> Built {
    let dir = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let src = dir.path().join("turned.oas");
    fs::write(&src, turned_fixture()).unwrap();
    let (idx, _) = open_or_build(&src, None, &IndexOptions::default(), &mut |_| {}).unwrap();
    let top = idx.top_cells()[0];
    Built {
        _dir: dir,
        idx,
        top,
    }
}

/// Whether a query over `region` makes the engine say its answer was rounded, which is what makes
/// the ownership rule unusable and is therefore the thing a test of the refusal has to confirm the
/// fixture reaches.
fn says_rounded(idx: &Index, cell: CellId, region: Rect) -> bool {
    let query = Query {
        region: Some(region),
        layers: LayerFilter::All,
        form: ResultForm::Flat,
        texts: false,
        ..Query::flat(cell)
    };
    let mut rounded = false;
    idx.query(&query, &QueryOptions::default(), &mut |event| {
        if matches!(event, QueryEvent::Rounded(_)) {
            rounded = true;
        }
        Control::Continue
    })
    .unwrap();
    rounded
}

#[test]
fn a_turned_placement_is_refused_rather_than_walked_in_squares() {
    let b = built_turned();
    let window = rect(0, 0, 6_000, 6_000);
    assert!(
        says_rounded(&b.idx, b.top, window),
        "the fixture must reach the rounded case, or this test proves nothing"
    );
    // The listing query still answers, and is the thing the refusal points a caller at.
    assert!(!listed(&b.idx, b.top, window).is_empty());

    let mut cursor = ShapeChunks::new(b.top, window, 700);
    let mut refused = false;
    while let Some(batch) = cursor.next_chunk(&b.idx) {
        match batch {
            Ok(_) => {}
            Err(ChunkError::Rounded) => {
                refused = true;
                break;
            }
            Err(e) => panic!("the wrong refusal: {e}"),
        }
    }
    assert!(
        refused,
        "a turned placement must be refused; walking it in squares drops polygons silently"
    );
    // And the refusal is final rather than a square to step over.
    assert!(cursor.next_chunk(&b.idx).is_none());
}

#[test]
fn an_inverted_window_asks_about_nothing_rather_than_panicking() {
    let b = built();
    // `Rect`'s fields are public, so a caller can build this; `Rect::intersects` even calls it an
    // overlap, which is how the engine once reported an area of 1.8e20 for one.
    let backwards = Rect {
        min: Point::new(4_000, 4_000),
        max: Point::new(1_000, 1_000),
    };
    let mut cursor = ShapeChunks::new(b.top, backwards, 1_000);
    assert!(cursor.next_chunk(&b.idx).is_none());
}

/// A leaf placed on an orthogonal grid, which the flat fixture above has no equivalent of: that
/// one is a single cell, so a cursor walking it has no hierarchy to descend and its shared cache
/// has nothing to hold. Every equality test above therefore said nothing about the cache. A corpus
/// that does not reach the case it is for proves nothing, and this is the second time in this file.
fn placed_fixture() -> Vec<u8> {
    let mut leaf = Vec::new();
    for i in 0..6i64 {
        for j in 0..6i64 {
            leaf.push(rectangle(1, 60 * i, 60 * j, 40, 40));
        }
    }
    let mut top = Vec::new();
    for i in 0..8i64 {
        for j in 0..8i64 {
            top.push(Element::Placement(Placement {
                cell: NameRef::Name("LEAF".into()),
                at: Point::new(500 * i, 500 * j),
                flip: (i + j) % 2 == 0,
                magnification: 1.0,
                // Quarter turns only: the engine places these exactly, so nothing is refused.
                angle_deg: f64::from(((i + j) % 4) as i32) * 90.0,
                repetition: None,
                properties: vec![],
            }));
        }
    }
    let lib = OasisLibrary {
        version: "1.0".into(),
        unit: 1000.0,
        cells: vec![
            Cell {
                name: "LEAF".into(),
                elements: leaf,
                properties: vec![],
                name_properties: vec![],
            },
            Cell {
                name: "TOP".into(),
                elements: top,
                properties: vec![],
                name_properties: vec![],
            },
        ],
        layer_names: vec![],
        properties: vec![],
        name_table_properties: vec![],
        table_offsets: None,
        was_gzipped: false,
    };
    let mut bytes = Vec::new();
    write_oasis(
        &lib,
        &WriteOptions {
            names: NameMode::Inline,
            strict: false,
            cblocks: false,
            validation: Validation::Crc32,
            table_offsets_in_end: false,
            use_modal: false,
        },
        &mut bytes,
    )
    .unwrap();
    bytes
}

#[test]
fn a_hierarchy_streams_the_same_as_it_lists_however_finely_it_is_cut() {
    let dir = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let src = dir.path().join("placed.oas");
    fs::write(&src, placed_fixture()).unwrap();
    let (idx, _) = open_or_build(&src, None, &IndexOptions::default(), &mut |_| {}).unwrap();
    let top = idx.top_cells()[0];
    let window = idx.cell(top).unwrap().bbox.unwrap();
    let want = listed(&idx, top, window);
    assert!(
        want.len() > 1_000,
        "the fixture must be worth cutting: {}",
        want.len()
    );
    assert!(
        !says_rounded(&idx, top, window),
        "every placement here is a quarter turn, so nothing may be refused"
    );
    for chunk in [0, 97, 500, 1_111, 4_000] {
        let crossing = if chunk == 0 {
            1
        } else {
            straddling(&want, window, chunk)
        };
        assert!(
            crossing > 0,
            "chunk {chunk} cuts nothing, so it proves nothing"
        );
        let (got, hits) = streamed_with_hits(&idx, top, window, chunk);
        assert_eq!(
            bag(got),
            bag(want.clone()),
            "chunk {chunk} over a hierarchy"
        );
        // Without this the test would hold the cache to nothing while appearing to cover it.
        assert!(
            hits > 0,
            "chunk {chunk} never reused a decoded cell, so the cache is untested here"
        );
    }
}

/// The most shapes a single square hands over, which is the memory the caller actually has to
/// hold. Every other test in this file compares answers; none of them looks at the bound, which is
/// the whole reason the iterator exists.
fn peak_held(idx: &Index, cell: CellId, region: Rect, chunk: u64) -> usize {
    let mut cursor = ShapeChunks::new(cell, region, chunk);
    let mut peak = 0;
    while let Some(got) = cursor.next_chunk(idx) {
        peak = peak.max(got.expect("an orthogonal fixture refuses nothing").len());
    }
    peak
}

#[test]
fn a_smaller_square_holds_less_of_the_answer_at_a_time() {
    let dir = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let src = dir.path().join("placed.oas");
    fs::write(&src, placed_fixture()).unwrap();
    let (idx, _) = open_or_build(&src, None, &IndexOptions::default(), &mut |_| {}).unwrap();
    let top = idx.top_cells()[0];
    let window = idx.cell(top).unwrap().bbox.unwrap();
    let all = listed(&idx, top, window).len();

    // One square is the whole answer, which is what `polygons` already does.
    assert_eq!(
        peak_held(&idx, top, window, window.width().max(window.height())),
        all
    );

    let default = peak_held(&idx, top, window, 0);
    let tenth = peak_held(&idx, top, window, 100);
    let hundredth = peak_held(&idx, top, window, 10);
    println!("all {all}, default {default}, chunk 100 {tenth}, chunk 10 {hundredth}");

    // The documented promise, which is about the square and not about a fraction of the answer: a
    // caller who asks for a smaller square holds less. Written as a ratio of the measured peaks
    // rather than against fixed numbers, so the fixture may grow without the test being retuned.
    assert!(default < all, "the default must hold less than everything");
    assert!(
        tenth * 4 < default,
        "a square a tenth of the default side must hold far less: {tenth} against {default}"
    );
    assert!(
        hundredth < tenth,
        "smaller again must not hold more: {hundredth} against {tenth}"
    );
}

/// One flat cell of `els`, written the way the fixtures above are written.
fn one_cell_library(els: Vec<Element>) -> Vec<u8> {
    let lib = OasisLibrary {
        version: "1.0".into(),
        unit: 1000.0,
        cells: vec![Cell {
            name: "TOP".into(),
            elements: els,
            properties: vec![],
            name_properties: vec![],
        }],
        layer_names: vec![],
        properties: vec![],
        name_table_properties: vec![],
        table_offsets: None,
        was_gzipped: false,
    };
    let mut bytes = Vec::new();
    write_oasis(
        &lib,
        &WriteOptions {
            names: NameMode::Inline,
            strict: false,
            cblocks: false,
            validation: Validation::Crc32,
            table_offsets_in_end: false,
            use_modal: false,
        },
        &mut bytes,
    )
    .unwrap();
    bytes
}

/// Every chunk a budgeted cursor hands over, in order, so a test can look at the sizes and not
/// only at the answer.
fn budgeted(
    idx: &Index,
    cell: CellId,
    region: Rect,
    budget: u64,
) -> Result<Vec<Vec<Shape>>, ChunkError> {
    let mut cursor = ShapeChunks::with_budget(cell, region, budget);
    let mut out = Vec::new();
    while let Some(got) = cursor.next_chunk(idx) {
        out.push(got?);
    }
    Ok(out)
}

#[test]
fn a_budget_bounds_every_chunk_rather_than_a_fraction_of_the_answer() {
    let dir = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let src = dir.path().join("placed.oas");
    fs::write(&src, placed_fixture()).unwrap();
    let (idx, _) = open_or_build(&src, None, &IndexOptions::default(), &mut |_| {}).unwrap();
    let top = idx.top_cells()[0];
    let window = idx.cell(top).unwrap().bbox.unwrap();
    let want = listed(&idx, top, window);

    for budget in [10u64, 100, 1_000] {
        let chunks = budgeted(&idx, top, window, budget).unwrap();
        // In points. Counting polygons here would pass whatever the cursor did, every polygon
        // holding at least three points, so the assertion would defend nothing.
        let biggest = chunks
            .iter()
            .map(|c| c.iter().map(|(_, p)| p.len()).sum::<usize>())
            .max()
            .unwrap_or(0);
        assert!(
            biggest as u64 <= budget,
            "budget {budget} was exceeded: {biggest} points"
        );
        // A budget that is met by doing nothing proves nothing: the region must have been cut.
        assert!(
            chunks.len() > 1,
            "budget {budget} cut the region into one square"
        );
        assert_eq!(
            bag(chunks.into_iter().flatten().collect()),
            bag(want.clone()),
            "budget {budget} over a hierarchy"
        );
    }
}

#[test]
fn a_budget_the_whole_answer_meets_asks_one_question_and_not_sixteen() {
    let dir = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let src = dir.path().join("placed.oas");
    fs::write(&src, placed_fixture()).unwrap();
    let (idx, _) = open_or_build(&src, None, &IndexOptions::default(), &mut |_| {}).unwrap();
    let top = idx.top_cells()[0];
    let window = idx.cell(top).unwrap().bbox.unwrap();
    let want = listed(&idx, top, window);

    // This is the case the size-chosen side cannot see: nothing needs cutting, so nothing is cut.
    // The budget is in points, and **exactly** the answer's points is enough: a budget the answer
    // meets is met, not nearly met, so there is no need to ask for one point more than is held.
    let whole: usize = want.iter().map(|(_, p)| p.len()).sum();
    let chunks = budgeted(&idx, top, window, whole as u64).unwrap();
    assert_eq!(chunks.len(), 1, "a region under the budget was still cut");
    assert_eq!(bag(chunks.into_iter().flatten().collect()), bag(want));
}

#[test]
fn a_budget_no_cut_can_meet_is_exceeded_rather_than_losing_a_polygon() {
    // Fifty rectangles with the same bounding box: no cut separates them, so their square cannot
    // be brought under a budget of one. The answer must still be whole.
    let mut els = Vec::new();
    for _ in 0..50 {
        els.push(rectangle(1, 1_000, 1_000, 500, 500));
    }
    let dir = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let src = dir.path().join("stack.oas");
    fs::write(&src, one_cell_library(els)).unwrap();
    let (idx, _) = open_or_build(&src, None, &IndexOptions::default(), &mut |_| {}).unwrap();
    let top = idx.top_cells()[0];
    let window = rect(0, 0, 4_000, 4_000);
    let want = listed(&idx, top, window);
    assert_eq!(want.len(), 50, "the fixture must stack them");

    let chunks = budgeted(&idx, top, window, 1).unwrap();
    assert_eq!(
        bag(chunks.into_iter().flatten().collect()),
        bag(want),
        "a budget that cannot be met must not cost a polygon"
    );
}

#[test]
fn a_budgeted_walk_refuses_a_turned_placement_like_a_square_one() {
    let dir = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let src = dir.path().join("turned.oas");
    fs::write(&src, turned_fixture()).unwrap();
    let (idx, _) = open_or_build(&src, None, &IndexOptions::default(), &mut |_| {}).unwrap();
    let top = idx.top_cells()[0];
    let window = rect(0, 0, 10_000, 10_000);
    assert!(
        matches!(budgeted(&idx, top, window, 10), Err(ChunkError::Rounded)),
        "a budget does not make ownership decidable under a turn"
    );
}

/// Content crowded into a hundredth of the window it is queried over, which is what a die looks
/// like from any region big enough to be worth streaming: dense macros with empty space around
/// them. A uniform fill is the easy case and does not tell one subdivision rule from another.
fn crowded_fixture() -> Vec<u8> {
    let mut els = Vec::new();
    for i in 0..50i64 {
        for j in 0..50i64 {
            els.push(rectangle(1, 200 * i, 200 * j, 40, 40));
        }
    }
    one_cell_library(els)
}

/// A budget is a ceiling on one step, and a cursor could hold it by cutting until every step is
/// nearly empty - which is the over-cutting the budget exists to replace. So the budget also has
/// to be **used**: the number of steps that carry anything must stay near the fewest a cursor
/// could possibly need, which is the answer divided by the budget.
///
/// The ceiling is 2.5x that minimum, a round number above what was measured rather than a
/// prediction. Measured on this fixture, the budget being in points: cutting a full square into
/// quarters needs 2.96x the minimum at a budget of 200 points, where halving its longer side
/// needs 1.56x, and 1.90x against 2.80x at 1,000. The same comparison at 250,000 polygons, where
/// the quantisation of a small fixture cannot flatter either rule, is in the roadmap entry.
#[test]
fn a_budget_is_used_and_not_merely_respected() {
    let dir = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let src = dir.path().join("crowded.oas");
    fs::write(&src, crowded_fixture()).unwrap();
    let (idx, _) = open_or_build(&src, None, &IndexOptions::default(), &mut |_| {}).unwrap();
    let top = idx.top_cells()[0];
    let window = rect(0, 0, 100_000, 100_000);

    for budget in [200u64, 1_000] {
        let chunks = budgeted(&idx, top, window, budget).unwrap();
        let answer: usize = chunks.iter().map(Vec::len).sum();
        assert_eq!(
            answer, 2_500,
            "the fixture must hold what the bound is about"
        );
        // In points, since that is what the budget counts: 2,500 rectangles of four.
        let held: usize = chunks
            .iter()
            .flat_map(|c| c.iter().map(|(_, p)| p.len()))
            .sum();
        assert_eq!(held, 10_000, "rectangles, so four points each");
        let carrying = chunks.iter().filter(|c| !c.is_empty()).count() as u64;
        let minimum = (held as u64).div_ceil(budget);
        assert!(
            carrying * 2 <= minimum * 5,
            "budget {budget}: {carrying} steps carried the answer where {minimum} would do, \
             which is {:.2}x the minimum - the walk is cutting past what the budget asked for",
            carrying as f64 / minimum as f64
        );
    }
}

/// Content along a region a thousand times wider than it is tall, which is what a region over a
/// row of standard cells or a bus looks like. Every other fixture here is square, and a square
/// cannot tell cutting the longer side from cutting the shorter one.
fn long_fixture() -> Vec<u8> {
    let mut els = Vec::new();
    for i in 0..2_500i64 {
        els.push(rectangle(1, 400 * i, 100 * (i % 8), 40, 40));
    }
    one_cell_library(els)
}

/// The cut has to fall on the **longer** side, and this is a correctness rule and not a tuning
/// one. Cutting a single axis is what halving brought in - quartering cut both every time - and
/// cutting the *shorter* one runs that axis out while the other is still a million units long:
/// the square can then no longer be divided, so it is walked to the end and **the budget gives
/// way on a region that could still have been cut**. The promise is that a budget is only
/// exceeded where no cut can divide the square, and the cut has to be looked for where there is
/// room for it.
///
/// Measured here with the rule inverted: a step holds 1,252 points against a budget of 200. On
/// 250,000 polygons over a window sixteen times wider than it is tall, the same inversion runs
/// the short axis out at 125 strips and then stops cutting, so every budget below about 2,000
/// polygons gets the same steps of 2,000 - twenty times a budget of 100 - and a budget of 1,000
/// cost 8.5x the time (8,621 ms against 1,019) for a bound it no longer held. That second
/// measurement was taken while the budget still counted polygons, which is what it counted then;
/// the mechanism does not depend on the unit.
#[test]
fn a_long_region_holds_its_budget_by_cutting_its_length() {
    let dir = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let src = dir.path().join("long.oas");
    fs::write(&src, long_fixture()).unwrap();
    let (idx, _) = open_or_build(&src, None, &IndexOptions::default(), &mut |_| {}).unwrap();
    let top = idx.top_cells()[0];
    // A thousand times wider than it is tall, and the content is spread along its length. Every
    // other fixture here is square, and a square cannot tell the two rules apart.
    let window = rect(0, 0, 1_000_000, 1_000);

    // In points: 2,500 rectangles of four, so 200 points is the fifty rectangles this used to ask
    // for and the region still has to be cut about fifty ways.
    let budget = 200u64;
    let chunks = budgeted(&idx, top, window, budget).unwrap();
    let answer: usize = chunks.iter().map(Vec::len).sum();
    assert_eq!(
        answer, 2_500,
        "the fixture must hold what the bound is about"
    );
    let biggest = chunks
        .iter()
        .map(|c| c.iter().map(|(_, p)| p.len()).sum::<usize>())
        .max()
        .unwrap_or(0);
    assert!(
        biggest as u64 <= budget,
        "a step held {biggest} points against a budget of {budget}: the axis with room to be cut \
         was not the one that was cut"
    );
    // A budget met by never cutting proves nothing: the long axis must have been divided.
    assert!(
        chunks.len() > 1,
        "the region was handed over whole, so nothing about cutting was tested"
    );
}

/// Staircase polygons of `treads` treads each, so a polygon holds about `4 * treads` points
/// rather than the four a rectangle holds. The whole public corpus is rectangles - 4.0 to 4.1
/// points a polygon over 1.2 million of them - so nothing in it can tell a budget in polygons
/// from a budget in points, and the format allows thousands.
fn staircase_fixture(count: i64, treads: i64) -> Vec<u8> {
    let mut els = Vec::new();
    for k in 0..count {
        let (ox, oy) = (1_000 * (k % 10), 1_000 * (k / 10));
        let mut points = Vec::new();
        for t in 0..treads {
            points.push(Point::new(ox + t * 4, oy + t * 4));
            points.push(Point::new(ox + t * 4 + 4, oy + t * 4));
            points.push(Point::new(ox + t * 4 + 4, oy + t * 4 + 4));
        }
        for t in (0..treads).rev() {
            points.push(Point::new(ox + t * 4, oy + t * 4 + 8));
        }
        els.push(Element::Polygon(Polygon {
            layer: 1,
            datatype: 0,
            points,
            repetition: None,
            properties: vec![],
        }));
    }
    one_cell_library(els)
}

/// The budget is in **points**, because points are what a caller holds. A budget in polygons was
/// honoured exactly while a step held 470 times what a caller sizing for rectangles would expect:
/// ten thousand 2,000-point polygons, a budget of 100, and a step carrying 182,000 points - 2.8
/// MiB where 6 KiB was asked for. The corpus cannot show this (a polygon in it is 4.0 points),
/// which is why the fixture is built rather than borrowed.
#[test]
fn a_budget_bounds_the_points_held_and_not_the_polygon_count() {
    let dir = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let src = dir.path().join("stairs.oas");
    fs::write(&src, staircase_fixture(100, 50)).unwrap();
    let (idx, _) = open_or_build(&src, None, &IndexOptions::default(), &mut |_| {}).unwrap();
    let top = idx.top_cells()[0];
    let window = idx.cell(top).unwrap().bbox.unwrap();
    let want = listed(&idx, top, window);
    let points: usize = want.iter().map(|(_, p)| p.len()).sum();
    assert_eq!(want.len(), 100, "the fixture must hold the polygons");
    assert_eq!(points, 20_000, "each must hold two hundred points");

    // Comfortably above the 200 points one polygon holds, so the floor is not what is being
    // tested - the budget can be met here by cutting, and has to be.
    let budget = 1_000u64;
    let chunks = budgeted(&idx, top, window, budget).unwrap();
    let biggest = chunks
        .iter()
        .map(|c| c.iter().map(|(_, p)| p.len()).sum::<usize>())
        .max()
        .unwrap_or(0);
    assert!(
        biggest as u64 <= budget,
        "a step held {biggest} points against a budget of {budget}: the budget is counting \
         polygons, which is not what the caller holds"
    );
    assert_eq!(
        bag(chunks.into_iter().flatten().collect()),
        bag(want),
        "the answer must be whole whatever the budget counts"
    );
}

/// The floor the points unit brings with it: a **single** polygon with more points than the
/// budget. No cut divides one polygon, so the square holding it is walked to the end and the
/// budget gives way - the same rule as the shapes that share a bounding box, and the same choice
/// of which side gives. The plausible wrong implementation keeps a polygon only while it fits,
/// which would lose this polygon rather than exceed the budget; that is why the answer is
/// asserted and not only the step size.
#[test]
fn a_polygon_larger_than_the_budget_is_handed_over_whole() {
    let dir = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let src = dir.path().join("one-stair.oas");
    fs::write(&src, staircase_fixture(1, 50)).unwrap();
    let (idx, _) = open_or_build(&src, None, &IndexOptions::default(), &mut |_| {}).unwrap();
    let top = idx.top_cells()[0];
    let window = idx.cell(top).unwrap().bbox.unwrap();
    let want = listed(&idx, top, window);
    assert_eq!(want.len(), 1, "one polygon");
    assert_eq!(want[0].1.len(), 200, "of two hundred points");

    let chunks = budgeted(&idx, top, window, 50).unwrap();
    // One step, and this is the half of the claim that a mutation found untested: taking the
    // polygon although it alone is over the budget is what makes this one walk. Refusing it and
    // halving instead leaves the answer whole too - every test passed - but the region is halved
    // to a single unit before the polygon can be handed over, which is about thirty steps of
    // nothing. The peak is the same either way, since the polygon has to be held when it is
    // delivered whichever walk delivers it.
    assert_eq!(
        chunks.len(),
        1,
        "a lone polygon over the budget was halved around rather than handed over"
    );
    assert_eq!(
        bag(chunks.into_iter().flatten().collect()),
        bag(want),
        "a budget no cut can meet must cost nothing of the answer"
    );
}
