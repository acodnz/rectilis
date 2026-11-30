// SPDX-License-Identifier: MIT OR Apache-2.0
//! The comparison by the octilinear engine: a layer whose geometry runs at forty-five degrees is
//! compared exactly instead of refused, and what comes back is in the unit that engine is exact
//! in. On rectilinear input it must agree with the comparison that was already there, which is the
//! oracle this file leans on hardest.
use std::fs;

use rectilis_geom::{BoolOp, OctRegion, Point, Rect, boolean_oct};
use rectilis_index::build::IndexOptions;
use rectilis_index::diff::{
    Area, DiffOptions, DiffRegion, Difference, Side, compare, compare_oct, walk, walk_all_oct,
    walk_oct,
};
use rectilis_index::model::{Control, LayerKey};
use rectilis_index::query::LayerFilter;
use rectilis_index::{Index, open_or_build};
use rectilis_oasis::{
    Cell, Element, NameMode, OasisLibrary, Rectangle, Validation, WriteOptions, write_oasis,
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

fn polygon(layer: u64, points: Vec<Point>) -> Element {
    Element::Polygon(rectilis_oasis::Polygon {
        layer,
        datatype: 0,
        points,
        repetition: None,
        properties: vec![],
    })
}

/// A diamond of half-diagonal `r` about `(x, y)`: four edges at forty-five degrees, and an area of
/// `2 * r * r` that no rectilinear engine can state.
fn diamond(layer_no: u64, x: i64, y: i64, r: i64) -> Element {
    polygon(
        layer_no,
        vec![pt(x + r, y), pt(x, y + r), pt(x - r, y), pt(x, y - r)],
    )
}

fn built(elements: Vec<Element>) -> Built {
    let lib = OasisLibrary {
        version: "1.0".into(),
        unit: 1000.0,
        cells: vec![Cell {
            name: "TOP".into(),
            elements,
            properties: vec![],
            name_properties: vec![],
        }],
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

#[test]
fn a_diamond_one_engine_refuses_is_compared_exactly_by_the_other() {
    // Not the shape that was reported as 196 - that was a diamond under a placement turned by
    // forty-five degrees, where the flattener rounds onto the grid before either engine sees it,
    // and `tests/diff.rs` holds that path. This one is written as geometry, and the first engine
    // refuses it outright while the second states its area exactly.
    let a = built(vec![diamond(1, 0, 0, 10)]);
    let b = built(vec![]);

    let refused = compare(&side(&a), &side(&b), everywhere(), &LayerFilter::All).unwrap();
    assert_eq!(refused.refused().len(), 1, "the layer should be refused");
    assert_eq!(refused.refused()[0].key, layer(1));
    assert!(refused.layers().is_empty());

    let taken = compare_oct(&side(&a), &side(&b), everywhere(), &LayerFilter::All).unwrap();
    assert!(taken.refused().is_empty(), "{:?}", taken.refused());
    assert_eq!(taken.layers().len(), 1);
    assert_eq!(taken.layers()[0].key, layer(1));
    assert_eq!(taken.area(), Area::Eighths(200 * 8));
}

#[test]
fn the_two_engines_agree_on_rectilinear_input() {
    // The oracle. Areas in different units compare as areas, which is what `Area` is for: eight
    // eighths are one square unit and a test that said otherwise would be testing the unit rather
    // than the engine.
    let a = built(vec![
        rectangle(1, 0, 0, 100, 100),
        rectangle(1, 300, 0, 40, 500),
        rectangle(2, 10, 10, 80, 80),
    ]);
    let b = built(vec![
        rectangle(1, 50, 0, 100, 100),
        rectangle(1, 300, 0, 40, 500),
        rectangle(3, 0, 0, 7, 9),
    ]);

    let flat = compare(&side(&a), &side(&b), everywhere(), &LayerFilter::All).unwrap();
    let oct = compare_oct(&side(&a), &side(&b), everywhere(), &LayerFilter::All).unwrap();

    assert_eq!(
        oct.area(),
        flat.area(),
        "{} against {}",
        oct.area(),
        flat.area()
    );
    assert!(!flat.is_empty(), "the fixture should differ somewhere");
    let keys: Vec<LayerKey> = flat.layers().iter().map(|l| l.key).collect();
    let oct_keys: Vec<LayerKey> = oct.layers().iter().map(|l| l.key).collect();
    assert_eq!(keys, oct_keys);
    for (f, o) in flat.layers().iter().zip(oct.layers()) {
        assert_eq!(
            Area::Units(f.region.area()),
            o.region.area(),
            "layer {:?}",
            f.key
        );
    }
}

#[test]
fn a_walk_adds_the_eighths_up_over_regions_it_cut_the_area_into() {
    // The area is cut into regions and a diamond is cut with it, so this holds the clip and the
    // adding up together: how the area is cut must not change the answer. The region side is far
    // smaller than the diamond, so it is cut several ways.
    let a = built(vec![diamond(1, 0, 0, 40)]);
    let b = built(vec![]);

    let mut regions = 0;
    let mut from_callback = Area::Eighths(0);
    let summary = walk_oct(
        &side(&a),
        &side(&b),
        rect(-100, -100, 100, 100),
        &DiffOptions {
            layers: LayerFilter::All,
            region_side: 13,
            ..DiffOptions::default()
        },
        &mut |d: &Difference<OctRegion>| {
            regions += 1;
            let Area::Eighths(n) = d.area() else {
                panic!("an octilinear walk reported an area in whole units");
            };
            let Area::Eighths(held) = from_callback else {
                unreachable!()
            };
            from_callback = Area::Eighths(held + n);
            Control::Continue
        },
    )
    .unwrap();

    assert!(regions > 1, "the diamond should have been cut up");
    assert_eq!(summary.area(), Area::Eighths(2 * 40 * 40 * 8));
    assert_eq!(from_callback, summary.area());
    assert!(summary.is_complete());
}

#[test]
fn the_whole_of_both_files_is_walked_when_no_box_is_given() {
    let a = built(vec![diamond(1, 0, 0, 10), rectangle(2, 0, 0, 5, 5)]);
    let b = built(vec![rectangle(2, 0, 0, 5, 5)]);

    let summary = walk_all_oct(
        &side(&a),
        &side(&b),
        &DiffOptions::default(),
        &mut |_: &Difference<OctRegion>| Control::Continue,
    )
    .unwrap();

    assert_eq!(summary.area(), Area::Eighths(200 * 8));
    assert_eq!(summary.layers().len(), 1);
    assert_eq!(summary.layers()[0].key, layer(1));
}

#[test]
fn a_sliver_rule_applies_to_an_octilinear_difference() {
    // The refusal that used to be here is gone, because the engine can open a region now. What
    // takes its place is the rule doing its job on geometry at forty-five degrees: a strip one
    // unit wide is noise from the grid and goes, and the diamond beside it stays.
    //
    // Stays, not comes back unchanged - and that is the thing worth stating. A rectangle wider
    // than the rule is returned exactly as it was, because shrinking and growing a box are
    // inverse. A diamond is not a box: its tips are genuinely thinner than the rule, so they go
    // with the strip, which is what a rule about width is for.
    let a = built(vec![diamond(1, 0, 0, 40), rectangle(1, 200, 0, 400, 1)]);
    let b = built(vec![]);

    let summary = walk_oct(
        &side(&a),
        &side(&b),
        everywhere(),
        &DiffOptions {
            layers: LayerFilter::All,
            sliver: 1,
            ..DiffOptions::default()
        },
        &mut |_: &Difference<OctRegion>| Control::Continue,
    )
    .unwrap();

    // The engine's own answer for the whole shape is the oracle for the walk, which is what is
    // under test here: that the rule is applied over a window and cut back without changing it.
    let whole = boolean_oct(
        &[rectilis_geom::Polygon {
            points: vec![pt(40, 0), pt(0, 40), pt(-40, 0), pt(0, -40)],
        }],
        &[],
        BoolOp::Or,
    )
    .unwrap();
    let want = whole.opened(1).area_eighths();

    assert_eq!(summary.area(), Area::Eighths(want));
    assert!(
        want < whole.area_eighths(),
        "a diamond's tips are thinner than the rule and should have gone"
    );
    assert!(want > 0, "the diamond itself should not have gone");
}

#[test]
fn a_sliver_rule_on_an_octilinear_difference_does_not_depend_on_the_region_side() {
    // The property the whole walk rests on, now that the rule reaches this engine too: how the
    // area is cut cannot change the answer. The rule is not region-local - whether a piece is
    // thin depends on what lies beside it - so this is the test that the widened window and the
    // cut back to the region are right.
    let a = built(vec![diamond(1, 0, 0, 40), rectangle(1, 200, 0, 400, 1)]);
    let b = built(vec![]);

    let mut answers = Vec::new();
    for region_side in [0, 7, 13, 50, 500] {
        let summary = walk_oct(
            &side(&a),
            &side(&b),
            everywhere(),
            &DiffOptions {
                layers: LayerFilter::All,
                sliver: 1,
                region_side,
                ..DiffOptions::default()
            },
            &mut |_: &Difference<OctRegion>| Control::Continue,
        )
        .unwrap();
        answers.push((region_side, summary.area()));
    }

    let (_, first) = answers[0];
    for (region_side, area) in &answers {
        assert_eq!(*area, first, "region_side {region_side} changed the area");
    }
}

#[test]
fn the_two_engines_agree_under_a_sliver_rule_on_rectilinear_input() {
    // The oracle, on the rule itself. A strip one unit wide beside a square wider than the rule:
    // the strip goes and the square comes back whole, by either engine, in either unit.
    let a = built(vec![
        rectangle(1, 0, 0, 100, 100),
        rectangle(1, 300, 0, 400, 1),
    ]);
    let b = built(vec![]);
    let options = DiffOptions {
        layers: LayerFilter::All,
        sliver: 1,
        ..DiffOptions::default()
    };

    let flat = walk(
        &side(&a),
        &side(&b),
        everywhere(),
        &options,
        &mut |_: &Difference| Control::Continue,
    )
    .unwrap();
    let oct = walk_oct(
        &side(&a),
        &side(&b),
        everywhere(),
        &options,
        &mut |_: &Difference<OctRegion>| Control::Continue,
    )
    .unwrap();

    assert_eq!(flat.area(), Area::Units(100 * 100), "the strip should go");
    assert_eq!(
        oct.area(),
        flat.area(),
        "{} against {}",
        oct.area(),
        flat.area()
    );
}

#[test]
fn an_empty_octilinear_walk_names_the_unit_it_did_not_measure_in() {
    // As for a comparison: the unit of an empty answer is the engine's own, so a caller reading
    // the walk of an unchanged layout is told the same thing as one reading a walk that differs.
    let shapes = vec![diamond(1, 0, 0, 10)];
    let a = built(shapes.clone());
    let b = built(shapes);

    let summary = walk_oct(
        &side(&a),
        &side(&b),
        everywhere(),
        &DiffOptions::default(),
        &mut |_: &Difference<OctRegion>| Control::Continue,
    )
    .unwrap();

    assert!(summary.is_empty());
    assert!(summary.skipped_identical(), "the pair is identical");
    assert!(
        matches!(summary.area(), Area::Eighths(0)),
        "an empty octilinear walk named the wrong unit: {}",
        summary.area()
    );
}

#[test]
fn the_rectilinear_walk_still_takes_a_sliver_rule() {
    // The control for the refusal above: the rule is refused for the kind of region that cannot
    // be opened, and not for every walk.
    let a = built(vec![rectangle(1, 0, 0, 100, 100)]);
    let b = built(vec![rectangle(1, 0, 0, 100, 101)]);

    let summary = walk(
        &side(&a),
        &side(&b),
        everywhere(),
        &DiffOptions {
            layers: LayerFilter::All,
            sliver: 3,
            ..DiffOptions::default()
        },
        &mut |_: &Difference| Control::Continue,
    )
    .unwrap();

    // A strip one unit high is noise from the grid, and the rule drops it.
    assert_eq!(summary.area(), Area::Units(0));
}

#[test]
fn a_box_in_whole_units_is_rounded_outward_from_one_in_halves() {
    // A box is a bound, so a bound rounded outward is still a bound and one rounded inward is
    // not. This region's rightmost point is where two diagonals cross, at half a unit, which is
    // the case that makes the rounding visible: the wedge `y >= x` cut by `x + y <= 9`.
    let rising = rectilis_geom::Polygon {
        points: vec![pt(0, 0), pt(9, 9), pt(0, 9)],
    };
    let falling = rectilis_geom::Polygon {
        points: vec![pt(0, 0), pt(9, 0), pt(0, 9)],
    };

    let r = boolean_oct(&[rising], &[falling], BoolOp::And).unwrap();

    // Tight, in halves: the tip is at four and a half units, which is nine halves.
    assert_eq!(r.bbox_halves(), Some(rect(0, 0, 9, 18)));
    // Rounded outward, in whole units: five and not four.
    assert_eq!(DiffRegion::bbox(&r), Some(rect(0, 0, 5, 9)));

    // The same wedge below the origin, where rounding towards zero and rounding down are not the
    // same thing: the tip is at minus four and a half, and the box has to reach minus four.
    let rising = rectilis_geom::Polygon {
        points: vec![pt(-9, -9), pt(0, 0), pt(-9, 0)],
    };
    let falling = rectilis_geom::Polygon {
        points: vec![pt(-9, -9), pt(0, -9), pt(-9, 0)],
    };

    let r = boolean_oct(&[rising], &[falling], BoolOp::And).unwrap();

    assert_eq!(r.bbox_halves(), Some(rect(-18, -18, -9, 0)));
    assert_eq!(DiffRegion::bbox(&r), Some(rect(-9, -9, -4, 0)));
}

#[test]
fn two_areas_that_differ_never_compare_equal_however_large() {
    // Converting the whole-unit side to eighths before comparing would put every area past an
    // eighth of `u128` beyond conversion, and two of those would have had to be called equal: all
    // four of these distinct areas would have compared the same. Comparing without multiplying is
    // exact for every value of either unit.
    let family = [1u128 << 125, (1u128 << 125) + 1, 1u128 << 126, u128::MAX];
    for (i, a) in family.iter().enumerate() {
        for (j, b) in family.iter().enumerate() {
            assert_eq!(
                Area::Units(*a) == Area::Units(*b),
                i == j,
                "{a} against {b} square units"
            );
        }
    }

    // A mixed pair that large is still ordered the right way round: the same number of square
    // units is eight times the area of that number of eighths.
    assert!(Area::Units(u128::MAX) > Area::Eighths(u128::MAX));
    assert_eq!(
        Area::Units(u128::MAX / 8),
        Area::Eighths((u128::MAX / 8) * 8)
    );
    assert!(Area::Units(u128::MAX / 8) < Area::Eighths((u128::MAX / 8) * 8 + 1));
}

#[test]
fn an_area_is_the_same_area_in_either_unit() {
    assert_eq!(Area::Units(3), Area::Eighths(24));
    assert_ne!(Area::Units(3), Area::Eighths(23));
    assert!(Area::Units(0).is_zero() && Area::Eighths(0).is_zero());
    assert_eq!(Area::Units(3).eighths(), Some(24));
    // Past expressing in eighths, which is the one place the unit cannot be converted away.
    assert_eq!(Area::Units(u128::MAX).eighths(), None);
    assert_ne!(Area::Units(u128::MAX), Area::Eighths(u128::MAX));
}
