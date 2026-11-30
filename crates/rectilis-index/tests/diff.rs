// SPDX-License-Identifier: MIT OR Apache-2.0
//! Layout versus layout: the exact difference between two indexed files over a region, per layer.
//! A file against itself is empty on every layer, and anything else is reported with the area it
//! covers, which is what a gate in continuous integration passes or fails on.
use std::fs;

use rectilis_geom::{Point, Rect};
use rectilis_index::build::IndexOptions;
use rectilis_index::diff::{
    Area, DiffError, DiffOptions, Side, Which, compare, compare_oct, walk, walk_all, walk_all_oct,
    walk_oct,
};
use rectilis_index::model::{Control, LayerKey};
use rectilis_index::query::LayerFilter;
use rectilis_index::{Index, open_or_build};
use rectilis_oasis::{
    Cell, Element, NameMode, NameRef, OasisLibrary, Rectangle, Validation, WriteOptions,
    write_oasis,
};

fn scratch() -> tempfile::TempDir {
    tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap()
}

struct Built {
    _dir: tempfile::TempDir,
    idx: Index,
}

fn pt(x: i64, y: i64) -> Point {
    Point::new(x, y)
}

fn rect(x0: i64, y0: i64, x1: i64, y1: i64) -> Rect {
    Rect {
        min: pt(x0, y0),
        max: pt(x1, y1),
    }
}

fn layer(n: u64) -> LayerKey {
    LayerKey {
        layer: n,
        datatype: 0,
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

fn library(cells: Vec<Cell>) -> OasisLibrary {
    OasisLibrary {
        version: "1.0".into(),
        unit: 1000.0,
        cells,
        layer_names: vec![],
        properties: vec![],
        name_table_properties: vec![],
        table_offsets: None,
        was_gzipped: false,
    }
}

/// One cell named TOP holding `elements`, written as OASIS and indexed.
fn built(elements: Vec<Element>) -> Built {
    built_with_unit(1000.0, elements)
}

fn cell(name: &str, elements: Vec<Element>) -> Cell {
    Cell {
        name: name.into(),
        elements,
        properties: vec![],
        name_properties: vec![],
    }
}

fn place(name: &str, at: Point) -> Element {
    Element::Placement(rectilis_oasis::Placement {
        cell: NameRef::Name(name.into()),
        at,
        flip: false,
        magnification: 1.0,
        angle_deg: 0.0,
        repetition: None,
        properties: vec![],
    })
}

fn polygon(layer: u64, points: Vec<Point>) -> Element {
    Element::Polygon(rectilis_oasis::Polygon {
        layer,
        datatype: 0,
        points,
        repetition: None,
        properties: vec![],
    })
}

/// A library of several cells, the first of which is TOP, written as OASIS and indexed.
fn built_cells(cells: Vec<Cell>) -> Built {
    write_and_index(library(cells))
}

/// As `built`, with the OASIS unit (grid steps per micron) set, so the database unit of the two
/// sides can be made to differ.
fn built_with_unit(unit: f64, elements: Vec<Element>) -> Built {
    let lib = library(vec![cell("TOP", elements)]);
    write_and_index(OasisLibrary { unit, ..lib })
}

fn write_and_index(lib: OasisLibrary) -> Built {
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
    let dir = scratch();
    let src = dir.path().join("layout.oas");
    fs::write(&src, &bytes).unwrap();
    let (idx, _) = open_or_build(&src, None, &IndexOptions::default(), &mut |_| {}).unwrap();
    Built { _dir: dir, idx }
}

fn side(b: &Built) -> Side<'_> {
    Side {
        index: &b.idx,
        top: b.idx.cell_by_name("TOP").unwrap(),
    }
}

/// The whole plane these fixtures sit in, so no test is bounded by its region by accident.
fn everywhere() -> Rect {
    rect(-1_000, -1_000, 1_000, 1_000)
}

/// The property a gate is built on. On its own it proves little - a comparison that always
/// answers "no difference" passes it too - so it guards against over-reporting, and the tests
/// below drive what the comparison actually does.
#[test]
fn a_layout_against_itself_is_empty_on_every_layer() {
    let shapes = vec![
        rectangle(1, 0, 0, 100, 100),
        rectangle(1, 300, 0, 40, 500),
        rectangle(2, 10, 10, 80, 80),
    ];
    let a = built(shapes.clone());
    let b = built(shapes);
    let d = compare(&side(&a), &side(&b), everywhere(), &LayerFilter::All).unwrap();
    assert!(d.is_empty(), "a file differs from itself: {:?}", d.layers());
    assert_eq!(d.area(), Area::Units(0));
    assert_eq!(d.layers().len(), 0);
}

#[test]
fn a_rectangle_that_moved_is_reported_on_its_layer_with_the_area_it_uncovers() {
    let a = built(vec![rectangle(1, 0, 0, 100, 100)]);
    let b = built(vec![rectangle(1, 50, 0, 100, 100)]);
    let d = compare(&side(&a), &side(&b), everywhere(), &LayerFilter::All).unwrap();
    assert!(!d.is_empty());
    assert_eq!(d.layers().len(), 1, "one layer differs");
    assert_eq!(d.layers()[0].key, layer(1));
    // The two strips the move left behind: x in 0..50 and 100..150, both 100 high.
    assert_eq!(d.area(), Area::Units(2 * 50 * 100));
    assert_eq!(d.layers()[0].region.area(), 2 * 50 * 100);
    assert_eq!(
        d.layers()[0].region.bbox(),
        Some(rect(0, 0, 150, 100)),
        "the difference spans both strips"
    );
}

/// A query answers with any polygon that meets the region, not with it cut to the region, so the
/// difference is cut here. Without that, a die walked region by region would count a shape
/// straddling a boundary once in every region it reaches into.
#[test]
fn a_difference_that_straddles_the_region_is_counted_only_inside_it() {
    let a = built(vec![rectangle(1, 100, 0, 200, 100)]);
    let b = built(vec![]);
    let region = rect(0, 0, 200, 200);
    let d = compare(&side(&a), &side(&b), region, &LayerFilter::All).unwrap();
    assert_eq!(d.layers().len(), 1);
    assert_eq!(
        d.area(),
        Area::Units(100 * 100),
        "only the part inside the region"
    );
    assert_eq!(
        d.layers()[0].region.bbox(),
        Some(rect(100, 0, 200, 100)),
        "cut at the region's edge"
    );
}

/// A database unit of one size cannot be compared with one of another: the same coordinate means
/// a different distance, so every shape would appear to have moved. Refused rather than answered,
/// because the answer would be a number that looks like a verdict.
#[test]
fn two_files_whose_database_units_differ_are_refused() {
    let a = built_with_unit(1000.0, vec![rectangle(1, 0, 0, 100, 100)]);
    let b = built_with_unit(2000.0, vec![rectangle(1, 0, 0, 100, 100)]);
    let e = compare(&side(&a), &side(&b), everywhere(), &LayerFilter::All).unwrap_err();
    let said = e.to_string();
    assert!(
        said.contains("database unit"),
        "the refusal should name the units: {said}"
    );
    // The same unit on both sides is compared as usual.
    let c = built_with_unit(2000.0, vec![rectangle(1, 0, 0, 100, 100)]);
    assert!(
        compare(&side(&b), &side(&c), everywhere(), &LayerFilter::All)
            .unwrap()
            .is_empty()
    );
}

/// An empty list of layers is refused by every walk: it would compare nothing and report clean,
/// and "no layers" is what a caller most easily writes when it means "every layer".
#[test]
fn a_walk_of_no_layers_is_refused_and_every_layer_is_compared() {
    let a = built(vec![rectangle(1, 0, 0, 100, 100)]);
    let b = built(vec![rectangle(1, 50, 0, 100, 100)]);
    let none = DiffOptions {
        layers: LayerFilter::Only(vec![]),
        ..DiffOptions::default()
    };
    let (sa, sb) = (side(&a), side(&b));
    let mut each = |_: &_| Control::Continue;
    let mut each_oct = |_: &_| Control::Continue;
    let refused = [
        walk(&sa, &sb, everywhere(), &none, &mut each).unwrap_err(),
        walk_all(&sa, &sb, &none, &mut each).unwrap_err(),
        walk_oct(&sa, &sb, everywhere(), &none, &mut each_oct).unwrap_err(),
        walk_all_oct(&sa, &sb, &none, &mut each_oct).unwrap_err(),
        compare(&sa, &sb, everywhere(), &none.layers).unwrap_err(),
        compare_oct(&sa, &sb, everywhere(), &none.layers).unwrap_err(),
    ];
    for e in refused {
        assert!(matches!(e, DiffError::NoLayers), "{e:?}");
        assert_eq!(e.code().as_str(), "invalid_argument");
    }
    let all = walk_all(&sa, &sb, &DiffOptions::default(), &mut each).unwrap();
    assert!(!all.is_empty());
}

/// A layer one file has and the other does not is the whole of that layer, and the comparison is
/// symmetric: XOR does not care which side the geometry is on.
#[test]
fn a_layer_only_in_one_file_is_reported_whole() {
    let a = built(vec![
        rectangle(1, 0, 0, 100, 100),
        rectangle(7, 0, 0, 20, 30),
    ]);
    let b = built(vec![rectangle(1, 0, 0, 100, 100)]);
    for (first, second) in [(&a, &b), (&b, &a)] {
        let d = compare(&side(first), &side(second), everywhere(), &LayerFilter::All).unwrap();
        assert_eq!(d.layers().len(), 1);
        assert_eq!(d.layers()[0].key, layer(7));
        assert_eq!(d.area(), Area::Units(20 * 30));
    }
}

/// Layers are compared apart: the same geometry on two different layers is two whole differences,
/// not a match.
#[test]
fn layers_are_compared_apart() {
    let a = built(vec![
        rectangle(1, 0, 0, 100, 100),
        rectangle(2, 0, 0, 50, 50),
    ]);
    let b = built(vec![
        rectangle(1, 0, 0, 100, 100),
        rectangle(3, 0, 0, 50, 50),
    ]);
    let d = compare(&side(&a), &side(&b), everywhere(), &LayerFilter::All).unwrap();
    let keys: Vec<LayerKey> = d.layers().iter().map(|l| l.key).collect();
    assert_eq!(
        keys,
        vec![layer(2), layer(3)],
        "in key order, layer 1 shared"
    );
    assert_eq!(d.area(), Area::Units(2 * 50 * 50));
}

/// The comparison is of what the layouts hold, not of how they are written: an edit inside a cell
/// is found at every placement of it.
#[test]
fn an_edit_inside_a_placed_cell_is_found_at_every_placement() {
    let top = vec![place("LEAF", pt(0, 0)), place("LEAF", pt(500, 0))];
    let a = built_cells(vec![
        cell("TOP", top.clone()),
        cell("LEAF", vec![rectangle(1, 0, 0, 100, 100)]),
    ]);
    let b = built_cells(vec![
        cell("TOP", top),
        cell("LEAF", vec![rectangle(1, 50, 0, 100, 100)]),
    ]);
    let d = compare(&side(&a), &side(&b), everywhere(), &LayerFilter::All).unwrap();
    assert_eq!(d.layers().len(), 1);
    assert_eq!(d.layers()[0].key, layer(1));
    assert_eq!(
        d.area(),
        Area::Units(2 * 2 * 50 * 100),
        "the same edit under both placements"
    );
    assert_eq!(d.layers()[0].region.bbox(), Some(rect(0, 0, 650, 100)));
}

/// The refusal names the side the polygon is on, whichever way round the two are given: a reader
/// has to know which file to go and look in.
#[test]
fn a_refusal_names_the_side_the_polygon_is_on() {
    let square = built(vec![rectangle(4, 0, 0, 100, 100)]);
    let triangle = built(vec![polygon(4, vec![pt(0, 0), pt(100, 0), pt(0, 100)])]);
    let d = compare(
        &side(&square),
        &side(&triangle),
        everywhere(),
        &LayerFilter::All,
    )
    .unwrap();
    assert_eq!(d.refused().len(), 1);
    assert_eq!(d.refused()[0].side, Which::Second);
    assert_eq!(d.refused()[0].key, layer(4));

    let d = compare(
        &side(&triangle),
        &side(&square),
        everywhere(),
        &LayerFilter::All,
    )
    .unwrap();
    assert_eq!(d.refused()[0].side, Which::First);
}

// ---------------------------------------------------------------------------------------
// Walking an area in regions.
// ---------------------------------------------------------------------------------------

/// The field documents itself as "the one it chose when none was given", and on the two paths that
/// answer without walking it reported the 0 that means "choose one" - the one number it says it
/// never is. A summary of an identical pair is the run a gate meets most, so it is the one a
/// reader is most likely to read this from.
#[test]
fn a_summary_that_walked_nothing_still_names_the_region_side_it_would_have_used() {
    let shapes = vec![rectangle(1, 0, 0, 100, 100)];
    let a = built(shapes.clone());
    let b = built(shapes);

    let skipped = walk(
        &side(&a),
        &side(&b),
        everywhere(),
        &DiffOptions::default(),
        &mut |_| Control::Continue,
    )
    .unwrap();

    assert!(skipped.skipped_identical(), "the pair is identical");
    assert_eq!(skipped.regions_compared(), 0);
    assert_ne!(skipped.region_side(), 0, "0 means no side was chosen");

    // And it is the side a walk of the same area would have used.
    let walked = walk(
        &side(&a),
        &side(&b),
        everywhere(),
        &DiffOptions {
            layers: LayerFilter::All,
            skip_identical: false,
            ..DiffOptions::default()
        },
        &mut |_| Control::Continue,
    )
    .unwrap();
    assert_eq!(skipped.region_side(), walked.region_side());
}

/// The property the walk rests on: how an area is cut into regions cannot change what the
/// difference covers. A shape cut by a region boundary is counted in each region for the part
/// inside it, and the parts add up to the whole.
#[test]
fn walking_an_area_in_regions_gives_the_same_area_as_one_region() {
    let a = built(vec![
        rectangle(1, 0, 0, 1_000, 40),
        rectangle(2, 300, 300, 500, 500),
    ]);
    let b = built(vec![rectangle(1, 0, 0, 1_000, 40)]);
    let over = rect(0, 0, 1_000, 1_000);
    let whole = compare(&side(&a), &side(&b), over, &LayerFilter::All).unwrap();
    for region_side in [37, 100, 256, 999, 10_000] {
        let options = DiffOptions {
            layers: LayerFilter::All,
            region_side,
            sliver: 0,
            skip_identical: true,
            skip_shared_hierarchy: true,
            ..DiffOptions::default()
        };
        let s = walk(&side(&a), &side(&b), over, &options, &mut |_| {
            Control::Continue
        })
        .unwrap();
        assert_eq!(
            s.area(),
            whole.area(),
            "region_side {region_side} changed the area"
        );
        assert_eq!(s.layers().len(), 1);
        assert_eq!(s.layers()[0].key, layer(2));
        assert_eq!(s.layers()[0].area, Area::Units(500 * 500));
        assert_eq!(s.layers()[0].bbox, Some(rect(300, 300, 800, 800)));
    }
}

/// A difference anywhere in either file is found without the caller saying where: the area walked
/// is the union of the two top cells' boxes.
#[test]
fn the_whole_of_both_files_is_walked_without_being_told_where() {
    let a = built(vec![rectangle(1, 0, 0, 10, 10)]);
    let b = built(vec![
        rectangle(1, 0, 0, 10, 10),
        rectangle(1, 900_000, 900_000, 20, 20),
    ]);
    let options = DiffOptions {
        layers: LayerFilter::All,
        region_side: 100_000,
        sliver: 0,
        skip_identical: true,
        skip_shared_hierarchy: true,
        ..DiffOptions::default()
    };
    let s = walk_all(&side(&a), &side(&b), &options, &mut |_| Control::Continue).unwrap();
    assert_eq!(s.area(), Area::Units(20 * 20));
    assert_eq!(
        s.layers()[0].bbox,
        Some(rect(900_000, 900_000, 900_020, 900_020))
    );
    assert!(s.regions_compared() > 1, "it was walked, not done in one");
}

#[test]
fn a_pair_that_agrees_is_clean_however_finely_it_is_walked() {
    let shapes = vec![rectangle(1, 0, 0, 1_000, 1_000), rectangle(2, 10, 10, 5, 5)];
    let a = built(shapes.clone());
    let b = built(shapes);
    let options = DiffOptions {
        layers: LayerFilter::All,
        region_side: 64,
        sliver: 0,
        skip_identical: true,
        skip_shared_hierarchy: true,
        ..DiffOptions::default()
    };
    let s = walk_all(&side(&a), &side(&b), &options, &mut |_| Control::Continue).unwrap();
    assert!(s.is_empty(), "{:?}", s.layers());
    assert_eq!(s.area(), Area::Units(0));
}

/// The caller sees each region's difference as it is found, so a client can report or draw one
/// without the whole die's geometry being held, and can stop the walk.
#[test]
fn each_region_is_handed_to_the_caller_and_the_walk_can_be_stopped() {
    let a = built(vec![rectangle(1, 0, 0, 1_000, 1_000)]);
    let b = built(vec![]);
    let over = rect(0, 0, 1_000, 1_000);
    let options = DiffOptions {
        layers: LayerFilter::All,
        region_side: 250,
        sliver: 0,
        skip_identical: true,
        skip_shared_hierarchy: true,
        ..DiffOptions::default()
    };
    let mut seen = 0;
    let s = walk(&side(&a), &side(&b), over, &options, &mut |d| {
        seen += 1;
        assert!(!d.is_empty(), "only a region that differs is handed over");
        Control::Continue
    })
    .unwrap();
    assert_eq!(seen, 16, "four by four regions, all of them differing");
    assert_eq!(s.area(), Area::Units(1_000 * 1_000));

    let mut seen = 0;
    let stopped = walk(&side(&a), &side(&b), over, &options, &mut |_| {
        seen += 1;
        Control::Stop
    })
    .unwrap();
    assert_eq!(seen, 1);
    assert!(
        stopped.area() < Area::Units(1_000 * 1_000),
        "it stopped early"
    );
    assert!(stopped.stopped());
}

/// The last region of a row or column is cut to the area, not to a whole step, so a walk never
/// reports a difference outside the area it was asked about.
#[test]
fn a_walk_does_not_reach_outside_the_area_it_was_given() {
    let a = built(vec![rectangle(1, 0, 0, 1_000, 100)]);
    let b = built(vec![]);
    let options = DiffOptions {
        layers: LayerFilter::All,
        region_side: 200,
        sliver: 0,
        skip_identical: true,
        skip_shared_hierarchy: true,
        ..DiffOptions::default()
    };
    // 300 is not a whole number of steps: the second region would reach to 400 if it were not cut.
    let s = walk(
        &side(&a),
        &side(&b),
        rect(0, 0, 300, 100),
        &options,
        &mut |_| Control::Continue,
    )
    .unwrap();
    assert_eq!(s.area(), Area::Units(300 * 100));
    assert_eq!(s.layers()[0].bbox, Some(rect(0, 0, 300, 100)));
}

/// Only a region that differs is handed over, so a client reporting or drawing differences is not
/// woken for every region of a die that matches. Both files hold the same big shape, so every
/// region has geometry to compare and only one of them differs.
#[test]
fn only_a_region_that_differs_is_handed_over() {
    let shared = rectangle(2, 0, 0, 1_000, 1_000);
    let a = built(vec![shared.clone(), rectangle(1, 10, 10, 50, 50)]);
    let b = built(vec![shared]);
    // Without the hierarchy skip: this is about which of the regions walked reach the caller, so
    // all sixteen have to be walked. With it on the two files share fifteen of them and only one
    // is compared, which is what `a_region_the_hierarchy_rules_out_is_not_compared` holds.
    let options = DiffOptions {
        layers: LayerFilter::All,
        region_side: 250,
        sliver: 0,
        skip_identical: true,
        skip_shared_hierarchy: false,
        ..DiffOptions::default()
    };
    let mut handed = Vec::new();
    let s = walk(
        &side(&a),
        &side(&b),
        rect(0, 0, 1_000, 1_000),
        &options,
        &mut |d| {
            handed.push(d.region());
            Control::Continue
        },
    )
    .unwrap();
    assert_eq!(s.regions_compared(), 16, "the whole area was walked");
    assert_eq!(
        handed,
        vec![rect(0, 0, 250, 250)],
        "only the region holding the difference"
    );
    assert_eq!(s.area(), Area::Units(50 * 50));
}

// ---------------------------------------------------------------------------------------
// Slivers.
// ---------------------------------------------------------------------------------------

/// A sliver is dropped and a real difference is not, and - the part that is easy to get wrong -
/// the answer still does not depend on how the area was cut. A region boundary falling inside the
/// square leaves a one-unit piece of it, which the sliver rule must not mistake for a sliver: the
/// rule is not region-local, so the walk compares a window wider than the region and cuts after.
#[test]
fn a_sliver_is_dropped_and_a_cut_region_is_not_mistaken_for_one() {
    let a = built(vec![
        rectangle(1, 0, 0, 100, 100),
        rectangle(1, 200, 0, 1_000, 1),
    ]);
    let b = built(vec![]);
    let over = rect(0, 0, 1_300, 200);
    for region_side in [99, 101, 37, 1_300] {
        let kept = walk(
            &side(&a),
            &side(&b),
            over,
            &DiffOptions {
                layers: LayerFilter::All,
                region_side,
                sliver: 1,
                skip_identical: true,
                skip_shared_hierarchy: true,
                ..DiffOptions::default()
            },
            &mut |_| Control::Continue,
        )
        .unwrap();
        assert_eq!(
            kept.area(),
            Area::Units(100 * 100),
            "region_side {region_side}: the square whole, the sliver gone"
        );
        assert_eq!(kept.layers()[0].bbox, Some(rect(0, 0, 100, 100)));
    }
    // With no sliver rule both are reported.
    let all = walk(
        &side(&a),
        &side(&b),
        over,
        &DiffOptions {
            layers: LayerFilter::All,
            region_side: 99,
            sliver: 0,
            skip_identical: true,
            skip_shared_hierarchy: true,
            ..DiffOptions::default()
        },
        &mut |_| Control::Continue,
    )
    .unwrap();
    assert_eq!(all.area(), Area::Units(100 * 100 + 1_000));
}

/// The sliver rule judges a difference by its narrow direction, not by its area: a one-unit strip
/// a thousand long has more area than a small square and is still noise.
#[test]
fn the_sliver_rule_goes_by_width_not_by_area() {
    let a = built(vec![rectangle(1, 0, 0, 1_000, 1), rectangle(2, 0, 0, 4, 4)]);
    let b = built(vec![]);
    let options = DiffOptions {
        layers: LayerFilter::All,
        region_side: 10_000,
        sliver: 1,
        skip_identical: true,
        skip_shared_hierarchy: true,
        ..DiffOptions::default()
    };
    let s = walk(
        &side(&a),
        &side(&b),
        rect(0, 0, 1_000, 1_000),
        &options,
        &mut |_| Control::Continue,
    )
    .unwrap();
    assert_eq!(
        s.layers().len(),
        1,
        "the strip is gone, the small square stays"
    );
    assert_eq!(s.layers()[0].key, layer(2));
    assert_eq!(s.area(), Area::Units(4 * 4));
}

/// The window a region is compared over has to be twice the sliver wide, not once: opening shrinks
/// and then grows, so a point's fate depends on the difference up to `2 * sliver` away. At a
/// sliver of one the two are the same width and nothing shows it, so this holds it at two and
/// three, with region boundaries falling at several places inside the square.
#[test]
fn the_sliver_window_is_twice_the_sliver_wide() {
    let a = built(vec![
        rectangle(1, 0, 0, 100, 100),
        rectangle(1, 300, 0, 1_000, 3),
    ]);
    let b = built(vec![]);
    let over = rect(0, 0, 1_400, 200);
    for sliver in [2, 3] {
        for region_side in [97, 98, 99, 101, 103, 1_400] {
            let s = walk(
                &side(&a),
                &side(&b),
                over,
                &DiffOptions {
                    layers: LayerFilter::All,
                    region_side,
                    sliver,
                    skip_identical: true,
                    skip_shared_hierarchy: true,
                    ..DiffOptions::default()
                },
                &mut |_| Control::Continue,
            )
            .unwrap();
            assert_eq!(
                s.area(),
                Area::Units(100 * 100),
                "sliver {sliver}, region_side {region_side}"
            );
        }
    }
}

/// A region side is a length, and no one length suits both a fixture a thousand units across and
/// a die a billion across: at 65,536 units a real die would be walked in hundreds of millions of
/// regions. 0 asks for one to be chosen from the area, which keeps the count bounded whatever the
/// area is, and the answer is the same as any explicit side.
#[test]
fn the_default_region_side_is_chosen_from_the_area() {
    let a = built(vec![rectangle(1, 0, 0, 100, 100)]);
    let b = built(vec![]);
    for far in [1_000_i64, 1_000_000, 1_000_000_000] {
        let over = rect(0, 0, far, far);
        let s = walk(
            &side(&a),
            &side(&b),
            over,
            &DiffOptions {
                layers: LayerFilter::All,
                region_side: 0,
                sliver: 0,
                skip_identical: true,
                skip_shared_hierarchy: true,
                ..DiffOptions::default()
            },
            &mut |_| Control::Continue,
        )
        .unwrap();
        assert_eq!(
            s.area(),
            Area::Units(100 * 100),
            "the answer, over {far} units"
        );
        assert!(
            s.regions_compared() <= 64 * 64,
            "{far} units took {} regions",
            s.regions_compared()
        );
        assert!(s.region_side() > 0, "the side it chose is reported");
        // The chosen side gives the answer an explicit one does.
        let explicit = walk(
            &side(&a),
            &side(&b),
            over,
            &DiffOptions {
                layers: LayerFilter::All,
                region_side: s.region_side(),
                sliver: 0,
                skip_identical: true,
                skip_shared_hierarchy: true,
                ..DiffOptions::default()
            },
            &mut |_| Control::Continue,
        )
        .unwrap();
        assert_eq!(explicit.regions_compared(), s.regions_compared());
        assert_eq!(explicit.area(), s.area());
    }
}

#[test]
fn the_default_options_choose_the_region_side() {
    assert_eq!(DiffOptions::default().region_side, 0);
}

// ---------------------------------------------------------------------------------------
// What cannot be compared.
// ---------------------------------------------------------------------------------------

/// A layer the boolean engine cannot take is reported as refused, not raised as an error that
/// ends the run: one forty-five degree via should not stop a die from being compared on every
/// other layer. A gate reads `refused` and knows the verdict is partial.
#[test]
fn a_layer_that_cannot_be_compared_is_reported_and_the_rest_still_is() {
    let a = built(vec![
        rectangle(1, 0, 0, 100, 100),
        polygon(4, vec![pt(0, 0), pt(100, 0), pt(0, 100)]),
    ]);
    let b = built(vec![rectangle(1, 50, 0, 100, 100)]);
    let d = compare(&side(&a), &side(&b), everywhere(), &LayerFilter::All).unwrap();
    // Layer 1 is compared as always.
    assert_eq!(d.layers().len(), 1);
    assert_eq!(d.layers()[0].key, layer(1));
    assert_eq!(d.area(), Area::Units(2 * 50 * 100));
    // Layer 4 is named, with the side it is on and where to look.
    assert_eq!(d.refused().len(), 1);
    let r = &d.refused()[0];
    assert_eq!(r.key, layer(4));
    assert_eq!(r.side, Which::First);
    assert_eq!(r.at, Some(rect(0, 0, 100, 100)));
}

/// A walk carries the refusals up, once per side and layer however many regions met them, and a
/// summary that holds any is not a clean verdict even when nothing differed.
#[test]
fn a_walk_gathers_what_it_could_not_compare() {
    let shared = rectangle(1, 0, 0, 1_000, 1_000);
    let a = built(vec![
        shared.clone(),
        polygon(4, vec![pt(0, 0), pt(900, 0), pt(0, 900)]),
    ]);
    let b = built(vec![shared]);
    let s = walk(
        &side(&a),
        &side(&b),
        rect(0, 0, 1_000, 1_000),
        &DiffOptions {
            layers: LayerFilter::All,
            region_side: 250,
            sliver: 0,
            skip_identical: true,
            skip_shared_hierarchy: true,
            ..DiffOptions::default()
        },
        &mut |_| Control::Continue,
    )
    .unwrap();
    assert!(s.is_empty(), "nothing differed on a layer it could compare");
    assert_eq!(s.area(), Area::Units(0));
    assert_eq!(
        s.refused().len(),
        1,
        "once for the layer, not once per region: {:?}",
        s.refused()
    );
    assert_eq!(s.refused()[0].key, layer(4));
    assert!(
        !s.is_complete(),
        "a summary with a refusal is not a clean verdict"
    );
}

#[test]
fn a_comparison_with_nothing_refused_is_complete() {
    let a = built(vec![rectangle(1, 0, 0, 100, 100)]);
    let b = built(vec![rectangle(1, 0, 0, 100, 100)]);
    let s = walk_all(&side(&a), &side(&b), &DiffOptions::default(), &mut |_| {
        Control::Continue
    })
    .unwrap();
    assert!(s.is_complete());
    assert!(s.is_empty());
}

// ---------------------------------------------------------------------------------------
// Skipping what fingerprints identical.
// ---------------------------------------------------------------------------------------

/// Two tops whose fingerprints agree hold the same content to the bottom of the hierarchy, so
/// every region of any area is empty and none of them needs comparing. This is the case a gate
/// meets most: the run where nothing changed.
#[test]
fn two_tops_that_fingerprint_alike_are_not_compared_at_all() {
    let cells = vec![
        cell(
            "TOP",
            vec![place("LEAF", pt(0, 0)), place("LEAF", pt(500, 0))],
        ),
        cell("LEAF", vec![rectangle(1, 0, 0, 100, 100)]),
    ];
    let a = built_cells(cells.clone());
    let b = built_cells(cells);
    let s = walk_all(&side(&a), &side(&b), &DiffOptions::default(), &mut |_| {
        Control::Continue
    })
    .unwrap();
    assert!(s.is_empty());
    assert!(s.is_complete());
    assert!(s.skipped_identical(), "the fingerprints matched");
    assert_eq!(s.regions_compared(), 0, "no region was queried");
}

/// It only fires when the content really is the same, and turning it off cannot change the
/// answer - only the work.
#[test]
fn the_skip_does_not_fire_when_the_content_differs_and_never_changes_the_answer() {
    let a = built_cells(vec![
        cell(
            "TOP",
            vec![place("LEAF", pt(0, 0)), place("LEAF", pt(500, 0))],
        ),
        cell("LEAF", vec![rectangle(1, 0, 0, 100, 100)]),
    ]);
    let b = built_cells(vec![
        cell(
            "TOP",
            vec![place("LEAF", pt(0, 0)), place("LEAF", pt(500, 0))],
        ),
        cell("LEAF", vec![rectangle(1, 50, 0, 100, 100)]),
    ]);
    let s = walk_all(&side(&a), &side(&b), &DiffOptions::default(), &mut |_| {
        Control::Continue
    })
    .unwrap();
    assert!(!s.skipped_identical(), "a leaf moved");
    assert!(s.regions_compared() > 0);
    assert_eq!(
        s.area(),
        Area::Units(2 * 2 * 50 * 100),
        "the edit under both placements"
    );

    // The same pair with the skip turned off: the same answer, the same work.
    let off = DiffOptions {
        layers: LayerFilter::All,
        skip_identical: false,
        skip_shared_hierarchy: false,
        ..DiffOptions::default()
    };
    let without = walk_all(&side(&a), &side(&b), &off, &mut |_| Control::Continue).unwrap();
    assert_eq!(without.area(), s.area());
    assert_eq!(without.regions_compared(), s.regions_compared());
}

/// Turned off, an identical pair is compared region by region and comes to the same verdict. That
/// is the differential test for the skip: the shortcut must agree with the long way round.
#[test]
fn an_identical_pair_compared_the_long_way_round_agrees() {
    let cells = vec![
        cell(
            "TOP",
            vec![place("LEAF", pt(0, 0)), place("LEAF", pt(500, 0))],
        ),
        cell("LEAF", vec![rectangle(1, 0, 0, 100, 100)]),
    ];
    let a = built_cells(cells.clone());
    let b = built_cells(cells);
    let off = DiffOptions {
        layers: LayerFilter::All,
        skip_identical: false,
        skip_shared_hierarchy: false,
        ..DiffOptions::default()
    };
    let long = walk_all(&side(&a), &side(&b), &off, &mut |_| Control::Continue).unwrap();
    assert!(!long.skipped_identical());
    assert!(long.regions_compared() > 0, "it really did the work");
    assert!(long.is_empty(), "and found what the shortcut says");
    assert_eq!(long.area(), Area::Units(0));
}

/// Geometry written one way in one file and another way in the other is not shown to be the same,
/// so the skip does not fire - and the comparison then finds no difference, because there is
/// none. A fingerprint that cannot tell costs time, never correctness.
#[test]
fn geometry_written_differently_is_compared_and_found_equal() {
    let flat = built(vec![
        rectangle(1, 0, 0, 100, 100),
        rectangle(1, 500, 0, 100, 100),
    ]);
    let placed = built_cells(vec![
        cell(
            "TOP",
            vec![place("LEAF", pt(0, 0)), place("LEAF", pt(500, 0))],
        ),
        cell("LEAF", vec![rectangle(1, 0, 0, 100, 100)]),
    ]);
    let s = walk_all(
        &side(&flat),
        &side(&placed),
        &DiffOptions::default(),
        &mut |_| Control::Continue,
    )
    .unwrap();
    assert!(!s.skipped_identical(), "one is flat and one is placed");
    assert!(s.regions_compared() > 0);
    assert!(s.is_empty(), "the geometry is the same all the same");
}

/// Cutting an area up is for bounding the memory one comparison takes, so there is a floor under
/// a chosen region side: an area of a few hundred units is walked in one piece, not in thousands
/// of regions of nine units each costing two queries to answer nothing.
#[test]
fn a_small_area_is_walked_in_one_region() {
    let a = built(vec![rectangle(1, 0, 0, 100, 100)]);
    let b = built(vec![rectangle(1, 50, 0, 100, 100)]);
    let s = walk(
        &side(&a),
        &side(&b),
        rect(0, 0, 150, 100),
        &DiffOptions {
            layers: LayerFilter::All,
            region_side: 0,
            sliver: 0,
            skip_identical: true,
            skip_shared_hierarchy: true,
            ..DiffOptions::default()
        },
        &mut |_| Control::Continue,
    )
    .unwrap();
    assert_eq!(s.regions_compared(), 1, "one region, not a grid of slivers");
    assert_eq!(s.area(), Area::Units(2 * 50 * 100));
    assert!(s.region_side() >= 150);
}

// ---------------------------------------------------------------------------------------
// Skipping what the two hierarchies share.
// ---------------------------------------------------------------------------------------

/// A pair that differs inside one cell placed in four corners of a wide area. Everything between
/// the placements is shared, so a walk that reads the hierarchy first has nothing to compare
/// there.
fn four_corners(x: i64) -> Built {
    built_cells(vec![
        cell(
            "TOP",
            vec![
                place("LEAF", pt(0, 0)),
                place("LEAF", pt(900, 0)),
                place("LEAF", pt(0, 900)),
                place("LEAF", pt(900, 900)),
            ],
        ),
        cell("LEAF", vec![rectangle(1, x, 0, 50, 50)]),
    ])
}

/// The point of it: the regions where the two files share their hierarchy are never compared, and
/// the verdict is the one the full comparison reaches.
#[test]
fn a_region_the_hierarchy_rules_out_is_not_compared() {
    let (a, b) = (four_corners(0), four_corners(20));
    let over = rect(-50, -50, 1_050, 1_050);
    let walked = |skip_shared_hierarchy| {
        let options = DiffOptions {
            layers: LayerFilter::All,
            region_side: 100,
            skip_shared_hierarchy,
            ..DiffOptions::default()
        };
        walk(&side(&a), &side(&b), over, &options, &mut |_| {
            Control::Continue
        })
        .unwrap()
    };
    let pruned = walked(true);
    let whole = walked(false);

    assert_eq!(pruned.area(), whole.area(), "the same verdict");
    assert_eq!(pruned.layers(), whole.layers(), "on the same layers");
    assert!(!pruned.area().is_zero(), "the leaf was redrawn");
    assert!(
        pruned.regions_compared() < whole.regions_compared() / 4,
        "compared {} regions of {}",
        pruned.regions_compared(),
        whole.regions_compared()
    );
    assert_eq!(
        pruned.regions_skipped() + pruned.regions_compared(),
        whole.regions_compared(),
        "every region is either compared or skipped"
    );
}

/// The property the option rests on, over several region sizes and with the sliver rule on, whose
/// window reaches outside the region it answers for: skipping what the hierarchies share cannot
/// change what a walk reports, only how much of it is read.
#[test]
fn skipping_shared_hierarchy_cannot_change_the_answer() {
    let (a, b) = (four_corners(0), four_corners(20));
    let over = rect(-50, -50, 1_050, 1_050);
    for region_side in [60, 100, 333, 4_096] {
        let mut skipped = None;
        for sliver in [0, 1, 7] {
            let walked = |skip_shared_hierarchy| {
                let options = DiffOptions {
                    layers: LayerFilter::All,
                    region_side,
                    sliver,
                    skip_shared_hierarchy,
                    ..DiffOptions::default()
                };
                walk(&side(&a), &side(&b), over, &options, &mut |_| {
                    Control::Continue
                })
                .unwrap()
            };
            let pruned = walked(true);
            let whole = walked(false);
            assert_eq!(
                (pruned.area(), pruned.layers()),
                (whole.area(), whole.layers()),
                "region side {region_side}, sliver {sliver}"
            );
            // And the sliver width does not change which regions are skipped. It cannot: the rule
            // only takes area away, so a region the two sides share reports nothing however wide
            // the window its answer is taken from. A walk that tested the window would skip fewer
            // regions the wider the sliver, which is what this holds against.
            let at = *skipped.get_or_insert(pruned.regions_skipped());
            assert_eq!(
                pruned.regions_skipped(),
                at,
                "region side {region_side}: sliver {sliver} changed what was skipped"
            );
        }
    }
}

/// A pair with nothing in common has every region compared, so the option costs a hierarchy read
/// and saves nothing. It must not go wrong, and it must not claim a saving it did not make.
#[test]
fn a_pair_that_shares_nothing_skips_nothing() {
    let a = built(vec![rectangle(1, 0, 0, 1_000, 1_000)]);
    let b = built(vec![rectangle(1, 0, 0, 999, 1_000)]);
    let options = DiffOptions {
        layers: LayerFilter::All,
        region_side: 500,
        skip_shared_hierarchy: true,
        ..DiffOptions::default()
    };
    let s = walk(
        &side(&a),
        &side(&b),
        rect(0, 0, 1_000, 1_000),
        &options,
        &mut |_| Control::Continue,
    )
    .unwrap();
    assert_eq!(s.regions_skipped(), 0);
    assert_eq!(s.regions_compared(), 4);
}

/// The sliver window does not widen what has to be compared, which is worth a fixture of its own
/// because the saving is real and no other test can tell the two rules apart.
///
/// The difference is in x 0..100 and the regions are 120 wide, so the second region, 120..240,
/// holds none of it. With `--sliver 10` its answer is taken from a window reaching back to 99,
/// which touches the difference - but an opening only ever takes area away, so nothing of it can
/// appear inside 120..240, and the region is skipped all the same.
#[test]
fn the_sliver_window_does_not_widen_what_must_be_compared() {
    let top = vec![place("LEAF", pt(0, 0))];
    let built = |w: u64| {
        built_cells(vec![
            cell("TOP", top.clone()),
            cell("LEAF", vec![rectangle(1, 0, 0, w, 100)]),
        ])
    };
    let (a, b) = (built(100), built(90));
    let over = rect(0, 0, 480, 100);
    let walked = |sliver| {
        let options = DiffOptions {
            layers: LayerFilter::All,
            region_side: 120,
            sliver,
            skip_identical: true,
            skip_shared_hierarchy: true,
            ..DiffOptions::default()
        };
        walk(&side(&a), &side(&b), over, &options, &mut |_| {
            Control::Continue
        })
        .unwrap()
    };
    let near = walked(10);
    let none = walked(0);
    assert_eq!(none.regions_compared(), 1, "only the region holding it");
    assert_eq!(
        (near.regions_compared(), near.regions_skipped()),
        (none.regions_compared(), none.regions_skipped()),
        "the window reaches the difference but cannot bring any of it into the region"
    );
    // And the verdict is the one the walk reaches without the skip, sliver and all.
    let off = DiffOptions {
        layers: LayerFilter::All,
        region_side: 120,
        sliver: 10,
        skip_identical: false,
        skip_shared_hierarchy: false,
        ..DiffOptions::default()
    };
    let whole = walk(&side(&a), &side(&b), over, &off, &mut |_| Control::Continue).unwrap();
    assert_eq!(near.area(), whole.area());
    assert_eq!(near.layers(), whole.layers());
}

/// What the hierarchy skip *does* change, which is not the difference: whether the comparison was
/// of the whole of what is there.
///
/// A shape the boolean engine cannot take makes a layer refused, and a refusal is kept for the
/// whole walk, so one forty-five degree polygon anywhere costs the verdict on its layer over the
/// entire area. When the two files share that polygon the skip never compares the region holding
/// it, so there is no refusal and the answer is complete - the fingerprint answers what the
/// geometry could not. The two runs do not disagree: one of them knows more.
///
/// It is held here and not only through the binary because it moves a gate's exit code, from "a
/// layer could not be compared" to a verdict, and a default that does that must be pinned by a
/// test that names it.
#[test]
fn a_shared_layer_the_engine_cannot_compare_leaves_the_answer_complete() {
    let triangle = polygon(4, vec![pt(500, 500), pt(600, 500), pt(500, 600)]);
    let a = built(vec![rectangle(1, 0, 0, 100, 100), triangle.clone()]);
    let b = built(vec![rectangle(1, 50, 0, 100, 100), triangle]);
    let over = rect(0, 0, 700, 700);
    let walked = |skip_shared_hierarchy| {
        let options = DiffOptions {
            layers: LayerFilter::All,
            region_side: 100,
            sliver: 0,
            skip_identical: true,
            skip_shared_hierarchy,
            ..DiffOptions::default()
        };
        walk(&side(&a), &side(&b), over, &options, &mut |_| {
            Control::Continue
        })
        .unwrap()
    };
    let pruned = walked(true);
    let whole = walked(false);

    // The difference itself is the same either way, which is the part that must never move.
    assert_eq!(pruned.area(), Area::Units(2 * 50 * 100));
    assert_eq!(pruned.area(), whole.area());
    assert_eq!(pruned.layers(), whole.layers());

    // And the completeness is not the same, in the direction of knowing more.
    assert!(pruned.refused().is_empty(), "{:?}", pruned.refused());
    assert!(pruned.is_complete());
    assert_eq!(whole.refused().len(), 1);
    assert_eq!(whole.refused()[0].key, layer(4));
    assert!(!whole.is_complete());
}

// ---------------------------------------------------------------------------------------
// A placement the grid cannot hold.
// ---------------------------------------------------------------------------------------

fn turned(name: &str, at: Point, angle_deg: f64) -> Element {
    Element::Placement(rectilis_oasis::Placement {
        cell: NameRef::Name(name.into()),
        at,
        flip: false,
        magnification: 1.0,
        angle_deg,
        repetition: None,
        properties: vec![],
    })
}

/// A quarter turn, a mirror and a whole translation all send integer points to integer points. A
/// forty-five degree turn does not: it multiplies every coordinate by the square root of two, so
/// the image of a database unit is not a database unit and the geometry has to be rounded.
///
/// That rounding must not be reported as an exact difference. It was: a diamond whose own edges
/// are diagonal comes out of such a placement *axis-aligned*, so the boolean engine has nothing
/// to refuse, and a diamond of 200 square units was reported as a 196 square unit square with
/// `is_complete` true - a wrong number with a clean verdict, which is the one answer a gate must
/// never be given.
#[test]
fn a_placement_the_grid_cannot_hold_is_not_an_exact_difference() {
    let diamond = polygon(1, vec![pt(0, 10), pt(10, 0), pt(20, 10), pt(10, 20)]);
    let a = built_cells(vec![
        cell("TOP", vec![turned("D", pt(0, 0), 45.0)]),
        cell("D", vec![diamond]),
    ]);
    let nothing = built_cells(vec![cell("TOP", vec![])]);

    let d = compare(&side(&a), &side(&nothing), everywhere(), &LayerFilter::All).unwrap();
    assert!(
        !d.is_complete(),
        "a rounded placement was reported as an exact difference: area {}",
        d.area()
    );
    assert_eq!(d.rounded().len(), 1, "{:?}", d.rounded());
    assert_eq!(
        d.rounded()[0].side,
        Which::First,
        "the file the placement is in"
    );

    // The number is still reported, with the warning beside it: a reader who wants it can have it
    // and now knows what it is worth.
    assert_eq!(
        d.area(),
        Area::Units(196),
        "and the diamond's own area is 200"
    );

    // A quarter turn moves the grid onto itself, so nothing is rounded and nothing is reported.
    // A rectangle and not the diamond: the diamond's own edges are diagonal under any rotation, so
    // the boolean engine would refuse it and that is a different reason for the same verdict.
    let upright = built_cells(vec![
        cell("TOP", vec![turned("R", pt(0, 0), 90.0)]),
        cell("R", vec![rectangle(1, 0, 0, 20, 10)]),
    ]);
    let exact = compare(
        &side(&upright),
        &side(&nothing),
        everywhere(),
        &LayerFilter::All,
    )
    .unwrap();
    assert!(exact.is_complete(), "{:?}", exact.rounded());
    assert!(exact.rounded().is_empty());
    assert_eq!(
        exact.area(),
        Area::Units(200),
        "the rectangle, turned a quarter and exact"
    );
}

/// A walk gathers rounded placements as it gathers refusals, so a die's verdict says it is not a
/// verdict however many regions met one.
#[test]
fn a_walk_gathers_the_placements_it_had_to_round() {
    let diamond = polygon(1, vec![pt(0, 10), pt(10, 0), pt(20, 10), pt(10, 20)]);
    let a = built_cells(vec![
        cell(
            "TOP",
            vec![turned("D", pt(0, 0), 45.0), turned("D", pt(500, 0), 45.0)],
        ),
        cell("D", vec![diamond]),
    ]);
    let nothing = built_cells(vec![cell("TOP", vec![])]);
    let options = DiffOptions {
        layers: LayerFilter::All,
        region_side: 100,
        sliver: 0,
        skip_identical: true,
        skip_shared_hierarchy: true,
        ..DiffOptions::default()
    };
    let s = walk(
        &side(&a),
        &side(&nothing),
        rect(-100, -100, 700, 200),
        &options,
        &mut |_| Control::Continue,
    )
    .unwrap();
    assert!(!s.is_complete());
    assert_eq!(s.rounded().len(), 1, "one cell, however many placements");

    // The walk folds its regions into one entry per cell, so the same thing has to be held where
    // the folding cannot hide it: one comparison reaching both placements at once.
    let both = compare(
        &side(&a),
        &side(&nothing),
        rect(-100, -100, 700, 200),
        &LayerFilter::All,
    )
    .unwrap();
    assert_eq!(
        both.rounded().len(),
        1,
        "a cell placed twice is one fact about the answer, not two: {:?}",
        both.rounded()
    );

    // And the sliver rule does not sieve it away. A rounded cell is a fact about what was read,
    // not a shape that can be thin, and a run with a sliver set must still say it is not exact.
    let with_sliver = DiffOptions {
        layers: LayerFilter::All,
        sliver: 3,
        ..options
    };
    let sieved = walk(
        &side(&a),
        &side(&nothing),
        rect(-100, -100, 700, 200),
        &with_sliver,
        &mut |_| Control::Continue,
    )
    .unwrap();
    assert!(!sieved.is_complete(), "a sliver run is no more exact");
    assert_eq!(sieved.rounded().len(), 1);
}

/// A bounded walk answers as the walk does while it is within its bound, and refuses rather than
/// answering for part of the area once it is not: a bound under the geometry read is
/// `budget_exceeded`, and a cancel is `cancelled`.
#[test]
fn a_bounded_walk_refuses_more_geometry_than_its_bound_and_stops_when_cancelled() {
    use rectilis_index::ErrorCode;
    use rectilis_index::diff::{Bounds, walk_bounded};
    use rectilis_index::model::CancelFlag;

    let a = built(vec![
        rectangle(1, 0, 0, 100, 100),
        rectangle(2, 0, 200, 900, 50),
    ]);
    let b = built(vec![rectangle(1, 50, 0, 100, 100)]);
    let options = DiffOptions {
        region_side: 300,
        ..DiffOptions::default()
    };
    let mut nothing = |_: &rectilis_index::diff::Difference| Control::Continue;
    let whole = walk(&side(&a), &side(&b), everywhere(), &options, &mut nothing).unwrap();
    let roomy = Bounds {
        cancel: None,
        bytes: Some(1 << 20),
    };
    let bounded = walk_bounded(
        &side(&a),
        &side(&b),
        everywhere(),
        &options,
        roomy,
        &mut nothing,
    )
    .unwrap();
    assert_eq!(bounded.area(), whole.area());
    assert_eq!(bounded.layers(), whole.layers());

    // Three rectangles of four points are read, the long one in three regions: well over 100.
    let tight = Bounds {
        cancel: None,
        bytes: Some(100),
    };
    let e = walk_bounded(
        &side(&a),
        &side(&b),
        everywhere(),
        &options,
        tight,
        &mut nothing,
    )
    .unwrap_err();
    assert_eq!(e.code(), ErrorCode::BudgetExceeded, "{e}");

    let cancel = CancelFlag::new();
    cancel.cancel();
    let stopped = Bounds {
        cancel: Some(&cancel),
        bytes: None,
    };
    let e = walk_bounded(
        &side(&a),
        &side(&b),
        everywhere(),
        &options,
        stopped,
        &mut nothing,
    )
    .unwrap_err();
    assert_eq!(e.code(), ErrorCode::Cancelled, "{e}");
}

/// The difference split by the file that alone covers each part of it: a reviewer's question of a
/// change is whether it was added or removed, and the area alone cannot say.
#[test]
fn each_part_of_the_difference_is_on_the_side_that_alone_covers_it() {
    let shared = rectangle(1, 500, 0, 50, 50);
    let a = built(vec![rectangle(1, 0, 0, 100, 100), shared.clone()]);
    let b = built(vec![rectangle(1, 0, 300, 40, 40), shared]);
    let d = compare(&side(&a), &side(&b), everywhere(), &LayerFilter::All).unwrap();
    let l = &d.layers()[0];
    assert_eq!(l.first_only.bbox(), Some(rect(0, 0, 100, 100)));
    assert_eq!(l.first_only.area(), 100 * 100);
    assert_eq!(l.second_only.bbox(), Some(rect(0, 300, 40, 340)));
    assert_eq!(l.second_only.area(), 40 * 40);
    assert_eq!(l.region.area(), l.first_only.area() + l.second_only.area());

    // The other way round, the sides change places.
    let d = compare(&side(&b), &side(&a), everywhere(), &LayerFilter::All).unwrap();
    assert_eq!(d.layers()[0].first_only.bbox(), Some(rect(0, 300, 40, 340)));
    assert_eq!(d.layers()[0].second_only.bbox(), Some(rect(0, 0, 100, 100)));
}

/// A shape moved by its own width leaves a difference twice as wide as either half of it. The
/// sliver rule judges the whole, as it did before the difference had sides, and only then is it
/// split: each half alone is thinner than the rule and would have been dropped.
#[test]
fn a_sliver_rule_judges_the_difference_whole_before_it_is_split() {
    let a = built(vec![rectangle(1, 0, 0, 10, 100)]);
    let b = built(vec![rectangle(1, 10, 0, 10, 100)]);
    let options = DiffOptions {
        sliver: 6,
        ..DiffOptions::default()
    };
    let mut parts = Vec::new();
    walk(&side(&a), &side(&b), everywhere(), &options, &mut |d| {
        for l in d.layers() {
            parts.push((l.first_only.clone(), l.second_only.clone()));
        }
        Control::Continue
    })
    .unwrap();
    let first: u128 = parts.iter().map(|(f, _)| f.area()).sum();
    let second: u128 = parts.iter().map(|(_, s)| s.area()).sum();
    assert_eq!((first, second), (10 * 100, 10 * 100));
    assert!(parts.iter().all(|(f, s)| {
        f.bbox().is_none_or(|b| b.max.x <= 10) && s.bbox().is_none_or(|b| b.min.x >= 10)
    }));
}

/// The pieces `diff --findings` writes are of one side each: two halves that touch are two pieces,
/// and a piece cut by the walk's regions is put back together on its own side.
#[test]
fn the_pieces_of_the_difference_are_each_of_one_side_and_whole() {
    use rectilis_index::findings::DifferencePieces;
    // Abutting halves, each crossing the regions' cuts, and a shape on the second side only.
    let a = built(vec![rectangle(1, 0, 0, 100, 400)]);
    let b = built(vec![
        rectangle(1, 100, 0, 100, 400),
        rectangle(1, 600, 600, 50, 50),
    ]);
    let options = DiffOptions {
        region_side: 128,
        ..DiffOptions::default()
    };
    let mut pieces = Vec::new();
    let mut cut = DifferencePieces::new();
    walk(&side(&a), &side(&b), everywhere(), &options, &mut |d| {
        cut.add(d, &mut |p| {
            pieces.push(p);
            Control::Continue
        })
    })
    .unwrap();
    cut.finish(&mut |p| {
        pieces.push(p);
        Control::Continue
    })
    .unwrap();
    let mut found: Vec<(Which, Option<Rect>, String)> = pieces
        .iter()
        .map(|p| (p.side, p.region.bbox(), p.finding.rule.clone()))
        .collect();
    found.sort_by_key(|(side, b, _)| (*side, b.map(|b| (b.min.x, b.min.y))));
    assert_eq!(
        found,
        vec![
            (
                Which::First,
                Some(rect(0, 0, 100, 400)),
                "diff 1/0".to_string()
            ),
            (
                Which::Second,
                Some(rect(100, 0, 200, 400)),
                "diff 1/0".to_string()
            ),
            (
                Which::Second,
                Some(rect(600, 600, 650, 650)),
                "diff 1/0".to_string()
            ),
        ]
    );
    for p in &pieces {
        assert_eq!(
            p.finding.bbox(),
            p.region.bbox(),
            "the finding is the region"
        );
    }
}

/// The difference of a window is cut by the density of the layouts: a region of the first grid
/// holding more points than a region is compared with at once is compared as its quarters.
/// However many workers compare it, and however it was cut, it answers the pieces `diff
/// --findings` writes, in the same order, and refuses a window holding more geometry than its
/// bound.
#[test]
fn a_window_is_cut_by_its_density_and_answered_alike_by_any_number_of_workers() {
    use rectilis_index::ErrorCode;
    use rectilis_index::findings::{
        DifferencePieces, REGION_POINTS, WINDOW_REGIONS, WindowError, window_pieces,
    };

    // Staircases of a thousand steps, the second layout's moved by a third of a step, crowded into
    // one region of the first grid: more points than it is compared with at once.
    const STEPS: i64 = 1_000;
    let staircase = |x: i64, y: i64| -> Element {
        let side = 10 * STEPS;
        let mut points = vec![pt(x, y), pt(x + side, y)];
        for i in 0..STEPS {
            points.push(pt(x + side - 10 * i, y + side - 10 * i));
            points.push(pt(x + side - 10 * (i + 1), y + side - 10 * i));
        }
        polygon(1, points)
    };
    let crowd = |by: i64| -> Vec<Element> {
        (0..9)
            .flat_map(|i| (0..9).map(move |j| (i, j)))
            .map(|(i, j)| staircase(i * 11_000 + by, j * 11_000))
            .collect()
    };
    assert!(2 * 81 * (2 * STEPS + 2) as u64 > REGION_POINTS);
    let (a, b) = (built(crowd(0)), built(crowd(3)));
    let window = rect(0, 0, 800_000, 800_000);

    let by_place = |p: &rectilis_index::findings::DifferencePiece| {
        (
            p.key,
            p.side == Which::Second,
            p.finding.bbox().map(|b| (b.min.x, b.min.y)),
        )
    };
    let mut cut = DifferencePieces::new();
    let mut written = Vec::new();
    walk(
        &side(&a),
        &side(&b),
        window,
        &DiffOptions::default(),
        &mut |d| {
            cut.add(d, &mut |p| {
                written.push(p);
                Control::Continue
            })
        },
    )
    .unwrap();
    cut.finish(&mut |p| {
        written.push(p);
        Control::Continue
    })
    .unwrap();
    written.sort_by_key(by_place);

    let pieces = |workers: usize, bytes: Option<u64>| {
        window_pieces(
            &side(&a),
            &side(&b),
            window,
            &LayerFilter::All,
            bytes,
            None,
            workers,
        )
    };
    let (one, alone) = pieces(1, None).unwrap();
    assert!(
        alone.regions_compared() > WINDOW_REGIONS * WINDOW_REGIONS,
        "{} regions",
        alone.regions_compared()
    );
    let mut sorted = one.clone();
    sorted.sort_by_key(by_place);
    assert!(sorted == written, "the pieces diff --findings writes");

    let (many, summary) = pieces(4, None).unwrap();
    assert!(
        many == one,
        "the same pieces in the same order on four workers"
    );
    assert_eq!(summary.area(), alone.area());
    assert_eq!(summary.regions_compared(), alone.regions_compared());
    match pieces(4, Some(10_000)) {
        Err(WindowError::Walk(e)) => assert_eq!(e.code(), ErrorCode::BudgetExceeded, "{e}"),
        Err(e) => panic!("{e}"),
        Ok(_) => panic!("answered within 10,000 bytes"),
    }
}
