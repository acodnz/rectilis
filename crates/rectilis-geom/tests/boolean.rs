// SPDX-License-Identifier: MIT OR Apache-2.0
use rectilis_geom::{BoolOp, BooleanError, Point, Polygon, Rect, Region, boolean, merge};

/// The rectangle `(x0, y0)`-`(x1, y1)` as a counter-clockwise polygon.
fn rect_poly(x0: i64, y0: i64, x1: i64, y1: i64) -> Polygon {
    Polygon {
        points: vec![
            Point::new(x0, y0),
            Point::new(x1, y0),
            Point::new(x1, y1),
            Point::new(x0, y1),
        ],
    }
}

fn rect(x0: i64, y0: i64, x1: i64, y1: i64) -> Rect {
    Rect::from_points(Point::new(x0, y0), Point::new(x1, y1))
}

#[test]
fn and_of_two_overlapping_rectangles_is_the_overlap() {
    let a = [rect_poly(0, 0, 100, 100)];
    let b = [rect_poly(50, 50, 150, 150)];

    let r = boolean(&a, &b, BoolOp::And).unwrap();

    assert_eq!(r.rects(), [rect(50, 50, 100, 100)]);
    assert_eq!(r.area(), 50 * 50);
}

#[test]
fn or_of_two_abutting_rectangles_is_one_rectangle() {
    let a = [rect_poly(0, 0, 100, 100)];
    let b = [rect_poly(100, 0, 200, 100)];

    let r = boolean(&a, &b, BoolOp::Or).unwrap();

    assert_eq!(r.rects(), [rect(0, 0, 200, 100)]);
    assert_eq!(r.area(), 200 * 100);
}

#[test]
fn not_takes_the_overlap_out_of_the_first_operand() {
    let a = [rect_poly(0, 0, 100, 100)];
    let b = [rect_poly(50, 0, 150, 100)];

    let r = boolean(&a, &b, BoolOp::Not).unwrap();

    assert_eq!(r.rects(), [rect(0, 0, 50, 100)]);
}

#[test]
fn xor_is_the_symmetric_difference() {
    let a = [rect_poly(0, 0, 100, 100)];
    let b = [rect_poly(50, 0, 150, 100)];

    let r = boolean(&a, &b, BoolOp::Xor).unwrap();

    assert_eq!(r.rects(), [rect(0, 0, 50, 100), rect(100, 0, 150, 100)]);
    assert_eq!(r.area(), 2 * 50 * 100);
}

#[test]
fn not_with_an_empty_second_operand_returns_the_first() {
    let a = [rect_poly(0, 0, 100, 100)];

    let r = boolean(&a, &[], BoolOp::Not).unwrap();

    assert_eq!(r.rects(), [rect(0, 0, 100, 100)]);
}

/// An independent area for `a op b`, by a different algorithm from the one under test: the plane
/// is cut into elementary cells at every vertex abscissa and ordinate, and each cell is classified
/// by casting a ray from its centre. Coordinates are doubled so a centre is always odd on both
/// axes and can never fall on an edge or a vertex, which removes every tie.
mod oracle {
    use rectilis_geom::{BoolOp, Polygon};

    fn inside(polys: &[Polygon], px2: i128, py2: i128) -> bool {
        polys.iter().any(|p| {
            let pts = &p.points;
            let mut crossings = 0u32;
            for i in 0..pts.len() {
                let (s, e) = (pts[i], pts[(i + 1) % pts.len()]);
                let (sx, sy) = (i128::from(s.x) * 2, i128::from(s.y) * 2);
                let (ey, ex) = (i128::from(e.y) * 2, i128::from(e.x) * 2);
                // A horizontal edge sits at an even ordinate and the ray at an odd one, so only
                // the vertical edges to the right of the centre can be crossed.
                if sx == ex && (sy > py2) != (ey > py2) && sx > px2 {
                    crossings += 1;
                }
            }
            crossings % 2 == 1
        })
    }

    pub fn area(a: &[Polygon], b: &[Polygon], op: BoolOp) -> u128 {
        let coords = |f: fn(&rectilis_geom::Point) -> i64| {
            let mut v: Vec<i128> = a
                .iter()
                .chain(b)
                .flat_map(|p| p.points.iter().map(|pt| i128::from(f(pt)) * 2))
                .collect();
            v.sort_unstable();
            v.dedup();
            v
        };
        let (xs, ys) = (coords(|p| p.x), coords(|p| p.y));
        let mut total: u128 = 0;
        for xw in xs.windows(2) {
            for yw in ys.windows(2) {
                let (cx, cy) = ((xw[0] + xw[1]) / 2, (yw[0] + yw[1]) / 2);
                let holds = match op {
                    BoolOp::And => inside(a, cx, cy) && inside(b, cx, cy),
                    BoolOp::Or => inside(a, cx, cy) || inside(b, cx, cy),
                    BoolOp::Not => inside(a, cx, cy) && !inside(b, cx, cy),
                    BoolOp::Xor => inside(a, cx, cy) != inside(b, cx, cy),
                };
                if holds {
                    // The cell is measured in doubled units on both axes.
                    total += ((xw[1] - xw[0]) * (yw[1] - yw[0])) as u128 / 4;
                }
            }
        }
        total
    }
}

const EVERY_OP: [BoolOp; 4] = [BoolOp::And, BoolOp::Or, BoolOp::Not, BoolOp::Xor];

#[test]
fn a_ring_that_doubles_back_encloses_a_hole() {
    // Outer 0..100 with a 25..75 hole, reached by a zero-width slit at x = 50.
    let donut = Polygon {
        points: vec![
            Point::new(0, 0),
            Point::new(50, 0),
            Point::new(50, 25),
            Point::new(75, 25),
            Point::new(75, 75),
            Point::new(25, 75),
            Point::new(25, 25),
            Point::new(50, 25),
            Point::new(50, 0),
            Point::new(100, 0),
            Point::new(100, 100),
            Point::new(0, 100),
        ],
    };
    let a = [donut];
    let b = [rect_poly(40, 40, 60, 60)];

    assert_eq!(
        boolean(&a, &[], BoolOp::Or).unwrap().area(),
        100 * 100 - 50 * 50
    );
    // The second operand lies wholly in the hole, so it meets nothing.
    assert!(boolean(&a, &b, BoolOp::And).unwrap().is_empty());
    for op in EVERY_OP {
        assert_eq!(
            boolean(&a, &b, op).unwrap().area(),
            oracle::area(&a, &b, op),
            "{op:?}"
        );
    }
}

#[test]
fn an_operand_is_the_union_of_its_polygons() {
    let a = [rect_poly(0, 0, 60, 100), rect_poly(40, 0, 100, 100)];
    let b = [rect_poly(0, 0, 100, 50)];

    let r = boolean(&a, &b, BoolOp::And).unwrap();

    assert_eq!(r.rects(), [rect(0, 0, 100, 50)]);
    assert_eq!(r.area(), oracle::area(&a, &b, BoolOp::And));
}

#[test]
fn a_diagonal_edge_is_refused_and_names_the_polygon() {
    let diagonal = Polygon {
        points: vec![Point::new(0, 0), Point::new(10, 10), Point::new(0, 10)],
    };
    let a = [rect_poly(0, 0, 1, 1)];
    let b = [rect_poly(0, 0, 1, 1), diagonal];

    assert_eq!(
        boolean(&a, &b, BoolOp::And),
        Err(BooleanError::NotManhattan {
            operand: 1,
            polygon: 1
        })
    );
}

#[test]
fn every_op_agrees_with_the_independent_area_on_random_rectangles() {
    // A deterministic xorshift, so a failure is always the same case.
    let mut state = 0x2545_F491_4F6C_DD1Du64;
    let mut next = |n: i64| {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        (state % u64::try_from(n).unwrap()) as i64
    };
    for case in 0..200 {
        let mut operand = |count: usize| -> Vec<Polygon> {
            (0..count)
                .map(|_| {
                    let (x, y) = (next(40), next(40));
                    let (w, h) = (1 + next(25), 1 + next(25));
                    rect_poly(x, y, x + w, y + h)
                })
                .collect()
        };
        let (a, b) = (operand(1 + case % 4), operand(1 + case % 3));
        for op in EVERY_OP {
            let r = boolean(&a, &b, op).unwrap();
            assert_eq!(r.area(), oracle::area(&a, &b, op), "case {case}, {op:?}");
            // The rectangles of a region must not overlap, or the area is a double count.
            for (i, p) in r.rects().iter().enumerate() {
                for q in &r.rects()[i + 1..] {
                    let overlap = p.intersection(q).map(|o| o.area()).unwrap_or(0);
                    assert_eq!(overlap, 0, "case {case}, {op:?}: {p:?} overlaps {q:?}");
                }
            }
        }
    }
}

#[test]
fn a_result_is_not_split_where_it_need_not_be() {
    // Two overlapping rectangles of one operand cover a plain rectangle between them.
    let a = [rect_poly(0, 0, 60, 100), rect_poly(40, 0, 100, 100)];

    let r = boolean(&a, &[], BoolOp::Or).unwrap();

    assert_eq!(r.rects(), [rect(0, 0, 100, 100)]);
}

#[test]
fn a_region_clipped_to_a_box_keeps_only_what_is_inside_it() {
    let r = boolean(&[rect_poly(0, 0, 300, 100)], &[], BoolOp::Or).unwrap();
    assert_eq!(r.area(), 300 * 100);
    let inside = r.clipped(&rect(100, 0, 200, 100));
    assert_eq!(inside.area(), 100 * 100);
    assert_eq!(inside.bbox(), Some(rect(100, 0, 200, 100)));
    // A box holding all of it keeps all of it.
    assert_eq!(r.clipped(&rect(-10, -10, 400, 400)).area(), 300 * 100);
    // A box that only touches along an edge encloses no area, and neither does one outside.
    assert!(r.clipped(&rect(300, 0, 400, 100)).is_empty());
    assert!(r.clipped(&rect(1_000, 0, 1_100, 100)).is_empty());
}

// ---------------------------------------------------------------------------------------
// Sizing: growing, shrinking and opening a region.
// ---------------------------------------------------------------------------------------

/// A region of the given rectangles, built through the engine so it keeps the invariant.
fn region_of(rects: &[(i64, i64, i64, i64)]) -> rectilis_geom::Region {
    let polys: Vec<Polygon> = rects
        .iter()
        .map(|&(x0, y0, x1, y1)| rect_poly(x0, y0, x1, y1))
        .collect();
    boolean(&polys, &[], BoolOp::Or).unwrap()
}

#[test]
fn growing_a_region_adds_to_every_side() {
    let r = region_of(&[(0, 0, 100, 100)]);
    let grown = r.grown(10);
    assert_eq!(grown.rects(), [rect(-10, -10, 110, 110)]);
    assert_eq!(grown.area(), 120 * 120);
}

#[test]
fn shrinking_a_region_takes_from_every_side() {
    let r = region_of(&[(0, 0, 100, 100)]);
    let shrunk = r.shrunk(10);
    assert_eq!(shrunk.rects(), [rect(10, 10, 90, 90)]);
    assert_eq!(shrunk.area(), 80 * 80);
}

#[test]
fn a_region_thinner_than_the_shrink_vanishes() {
    // One unit wide and a thousand long: a sliver, however much area it has.
    let strip = region_of(&[(0, 0, 1_000, 1)]);
    assert_eq!(strip.area(), 1_000);
    assert!(strip.shrunk(1).is_empty());
    // A shrink takes `by` from each side, so two units across also comes to nothing and three
    // leaves one. What survives is what is more than `2 * by` across.
    assert!(region_of(&[(0, 0, 1_000, 2)]).shrunk(1).is_empty());
    assert_eq!(region_of(&[(0, 0, 1_000, 3)]).shrunk(1).area(), 998);
}

#[test]
fn growing_closes_a_gap_between_two_rectangles() {
    let pair = region_of(&[(0, 0, 100, 100), (110, 0, 210, 100)]);
    assert_eq!(pair.rects().len(), 2);
    // Five each way meets in the middle, so the two become one.
    let grown = pair.grown(5);
    assert_eq!(grown.rects(), [rect(-5, -5, 215, 105)]);
    assert_eq!(grown.area(), 220 * 110);
}

#[test]
fn opening_drops_a_sliver_and_leaves_what_is_wide_untouched() {
    let square = (0, 0, 100, 100);
    let sliver = (500, 0, 1_500, 1);
    let both = region_of(&[square, sliver]);
    assert_eq!(both.area(), 100 * 100 + 1_000);

    let opened = both.opened(1);
    assert_eq!(
        opened.area(),
        100 * 100,
        "the sliver is gone, the square is whole"
    );
    assert_eq!(opened.rects(), [rect(0, 0, 100, 100)]);

    // Opening by nothing is nothing.
    assert_eq!(both.opened(0).rects(), both.rects());
}

/// Opening judges a shape by its narrow direction, however long it is in the other: a corridor
/// three units across comes back whole at one and is gone at two.
#[test]
fn opening_judges_a_shape_by_its_narrow_direction() {
    let corridor = region_of(&[(0, 0, 1_000, 3)]);
    assert_eq!(corridor.opened(1).rects(), corridor.rects());
    assert!(corridor.opened(2).is_empty());
}

#[test]
fn an_empty_region_grows_and_shrinks_to_nothing() {
    let empty = boolean(&[], &[], BoolOp::Or).unwrap();
    assert!(empty.is_empty());
    assert!(empty.grown(10).is_empty());
    assert!(empty.shrunk(10).is_empty());
    assert!(empty.opened(10).is_empty());
}

// ---------------------------------------------------------------------------------------
// Moving a region, merging polygons, and the length of a boundary.
// ---------------------------------------------------------------------------------------

#[test]
fn a_region_can_be_moved() {
    let r = region_of(&[(0, 0, 100, 60), (200, 0, 300, 60)]);
    let moved = r.translated(Point::new(10, -5));
    assert_eq!(moved.area(), r.area());
    assert_eq!(
        moved.rects(),
        [rect(10, -5, 110, 55), rect(210, -5, 310, 55)]
    );
    // Moving back is the same region again.
    assert_eq!(moved.translated(Point::new(-10, 5)).rects(), r.rects());
}

/// Merge is the union of a layer's polygons, which is what the boolean engine already means by an
/// operand. Naming it says so, since merge is an operation in its own right.
#[test]
fn merge_is_the_union_of_the_polygons_given() {
    let touching = [rect_poly(0, 0, 100, 100), rect_poly(100, 0, 200, 100)];
    let merged = merge(&touching).unwrap();
    assert_eq!(
        merged.rects(),
        [rect(0, 0, 200, 100)],
        "one rectangle, not two"
    );
    assert_eq!(merged.area(), 200 * 100);

    let overlapping = [rect_poly(0, 0, 100, 100), rect_poly(50, 50, 150, 150)];
    let merged = merge(&overlapping).unwrap();
    assert_eq!(
        merged.area(),
        2 * 100 * 100 - 50 * 50,
        "the overlap counted once"
    );

    assert!(merge(&[]).unwrap().is_empty());
}

#[test]
fn the_perimeter_of_a_rectangle_is_its_four_sides() {
    assert_eq!(region_of(&[(0, 0, 100, 60)]).perimeter(), 2 * (100 + 60));
}

/// Two rectangles that abut are one shape, and the edge they share is not boundary. A perimeter
/// taken rectangle by rectangle would count it twice.
#[test]
fn an_edge_two_rectangles_share_is_not_boundary() {
    let pair = region_of(&[(0, 0, 100, 100), (100, 0, 200, 100)]);
    assert_eq!(pair.rects().len(), 1, "the engine already made them one");
    assert_eq!(pair.perimeter(), 2 * (200 + 100));

    // Abutting over part of their height: the shared part is not boundary, the rest is.
    let step = region_of(&[(0, 0, 100, 100), (100, 0, 200, 40)]);
    assert!(step.rects().len() > 1, "two slabs");
    // Outside: 200 across the bottom, 40 up the right, 100 left along the top of the low part,
    // 60 up, 100 across the top of the tall part, 100 down the left.
    assert_eq!(step.perimeter(), 200 + 40 + 100 + 60 + 100 + 100);
}

/// A hole has a boundary of its own, and it counts.
#[test]
fn a_hole_adds_its_own_boundary() {
    let outer = rect_poly(0, 0, 100, 100);
    let hole = rect_poly(25, 25, 75, 75);
    let donut = boolean(&[outer], &[hole], BoolOp::Not).unwrap();
    assert_eq!(donut.area(), 100 * 100 - 50 * 50);
    assert_eq!(donut.perimeter(), 4 * 100 + 4 * 50);
}

#[test]
fn an_empty_region_has_no_perimeter() {
    assert_eq!(merge(&[]).unwrap().perimeter(), 0);
}

/// Two shapes touching at a corner only: the corner is a point, not an edge, so the perimeter is
/// both squares' sides and nothing is lost.
#[test]
fn shapes_that_touch_at_a_corner_keep_all_their_sides() {
    let diagonal = region_of(&[(0, 0, 100, 100), (100, 100, 200, 200)]);
    assert_eq!(diagonal.perimeter(), 2 * 4 * 100);
}

// ---------------------------------------------------------------------------------------
// Width, spacing and enclosure.
// ---------------------------------------------------------------------------------------

/// Width is judged by a box, not by a radius. A radius can only take an even amount off a shape,
/// so it cannot say "narrower than 7"; opening with a `width` by `width` box keeps exactly what
/// can hold that box, which is what "at least this wide" means.
#[test]
fn at_least_wide_keeps_what_can_hold_the_box_and_nothing_else() {
    for w in [1_u64, 2, 3, 7, 8] {
        let exact = region_of(&[(0, 0, w as i64, w as i64)]);
        assert_eq!(
            exact.at_least_wide(w).rects(),
            exact.rects(),
            "a {w} by {w} square is {w} wide"
        );
        assert!(
            exact.at_least_wide(w + 1).is_empty(),
            "and is not {} wide",
            w + 1
        );
    }
}

/// The narrow direction decides it, however long the other is.
#[test]
fn a_long_thin_shape_is_as_wide_as_its_narrow_direction() {
    let strip = region_of(&[(0, 0, 10_000, 5)]);
    assert_eq!(strip.at_least_wide(5).rects(), strip.rects());
    assert!(strip.at_least_wide(6).is_empty());
    assert_eq!(strip.narrower_than(6).area(), strip.area());
    assert!(strip.narrower_than(5).is_empty());
}

/// The width check: where a region is narrower than the rule, and nothing else. A shape wide
/// enough is reported nowhere, not reported smaller.
#[test]
fn narrower_than_reports_where_the_rule_is_broken() {
    // A wide pad with a thin neck out of it.
    let shape = region_of(&[(0, 0, 100, 100), (100, 40, 400, 43)]);
    let thin = shape.narrower_than(10);
    assert!(!thin.is_empty(), "the neck is three across");
    assert!(
        thin.bbox().unwrap().min.x >= 100,
        "the pad is not reported: {:?}",
        thin.bbox()
    );
    assert_eq!(thin.area(), 300 * 3, "the whole neck and only the neck");
    // Everything is at least one wide, so nothing breaks a rule of one.
    assert!(shape.narrower_than(1).is_empty());
}

/// The spacing check is the width check on the gap, so it needs to be told where the world ends:
/// outside a region the gap is infinite and no rule can be broken there.
#[test]
fn gaps_narrower_than_finds_the_space_between_two_shapes() {
    let pair = region_of(&[(0, 0, 100, 100), (104, 0, 204, 100)]);
    let within = rect(0, 0, 204, 100);
    // The gap is four across.
    assert!(
        pair.gaps_narrower_than(4, within).is_empty(),
        "four is not under four"
    );
    let tight = pair.gaps_narrower_than(5, within);
    assert_eq!(tight.area(), 4 * 100, "the whole gap");
    assert_eq!(tight.bbox(), Some(rect(100, 0, 104, 100)));
    // A region with no gap in it breaks no spacing rule.
    let solid = region_of(&[(0, 0, 204, 100)]);
    assert!(solid.gaps_narrower_than(50, within).is_empty());
}

/// The clearance against the edge of `within` is judged, and it fuses to a real violation.
///
/// Every other test here picks a `within` that hugs the shapes, so this - the documented
/// behaviour of the box edge - has never been pinned. A caller asking "what breaks the spacing
/// rule in this window" naturally leaves room around the shapes; the room it left is narrower
/// than the rule, so the room is reported too.
///
/// This is the right answer for a region: beyond `within` the gap is as wide as a world this
/// call cannot see, so it cannot be ruled either way, and reporting it is the only answer that
/// does not quietly pass a real violation lying across the window edge. It is the wrong answer
/// for a *finding*, whose second edge would be the caller's own window rather than anything in
/// the layout - and the two cannot be told apart afterwards, because they abut.
#[test]
fn the_clearance_against_the_edge_of_within_is_judged_and_fuses_to_a_real_violation() {
    let pair = region_of(&[(0, 0, 100, 100), (130, 0, 230, 100)]);
    let rule = 50;

    // Hugging the shapes, only the gap between them is narrow: 30 across and 100 tall.
    let hugging = rect(0, 0, 230, 100);
    let real = pair.gaps_narrower_than(rule, hugging);
    assert_eq!(real.area(), 30 * 100, "the gap between the two shapes");
    assert_eq!(real.bbox(), Some(rect(100, 0, 130, 100)));

    // The same question with 20 of headroom above. The headroom is under the rule, so it is
    // narrow, and it runs the whole width of the window.
    let roomy = rect(0, 0, 230, 120);
    let found = pair.gaps_narrower_than(rule, roomy);
    assert_eq!(
        found.area(),
        30 * 100 + 230 * 20,
        "the gap, plus the headroom the caller left"
    );
    // The headroom sits on top of the gap along y = 100, so the two are one connected piece and
    // the bounding box is the whole window. Nothing in the answer separates them.
    assert_eq!(found.bbox(), Some(rect(0, 0, 230, 120)));
}

/// Enclosure: where this region is not covered by the other with `by` to spare. A via inside a
/// pad with enough metal around it is reported nowhere; one too near an edge is reported.
#[test]
fn not_enclosed_by_finds_what_is_too_near_the_edge() {
    let pad = region_of(&[(0, 0, 100, 100)]);
    let safe = region_of(&[(40, 40, 60, 60)]);
    assert!(
        safe.not_enclosed_by(&pad, 20).is_empty(),
        "forty units of pad all round is enough for twenty"
    );
    assert!(
        !safe.not_enclosed_by(&pad, 41).is_empty(),
        "forty-one is not"
    );

    // A via touching the pad's edge is short on every rule above zero - and it has to be held at
    // each edge separately, because a shrink that takes from one side only still passes the far
    // one.
    for via in [
        (0, 40, 20, 60),
        (80, 40, 100, 60),
        (40, 0, 60, 20),
        (40, 80, 60, 100),
    ] {
        let edge = region_of(&[via]);
        assert!(
            !edge.not_enclosed_by(&pad, 1).is_empty(),
            "a via at {via:?} touches the pad's edge"
        );
    }
    // And one outside the pad altogether is reported whole.
    let outside = region_of(&[(200, 200, 220, 220)]);
    assert_eq!(outside.not_enclosed_by(&pad, 1).area(), 20 * 20);
}

#[test]
fn the_width_rules_of_an_empty_region_find_nothing() {
    let empty = merge(&[]).unwrap();
    assert!(empty.at_least_wide(5).is_empty());
    assert!(empty.narrower_than(5).is_empty());
    assert!(empty.gaps_narrower_than(5, rect(0, 0, 100, 100)).is_empty());
    assert!(empty.not_enclosed_by(&empty, 5).is_empty());
}

/// A rule of zero is no rule: nothing is narrower than nothing.
#[test]
fn a_rule_of_zero_finds_nothing() {
    let r = region_of(&[(0, 0, 100, 1)]);
    assert!(r.narrower_than(0).is_empty());
    assert_eq!(r.at_least_wide(0).rects(), r.rects());
    assert!(r.gaps_narrower_than(0, rect(0, 0, 100, 100)).is_empty());
}

/// What is wide enough and what is not are a partition of the region: together they are all of it
/// and they do not overlap. Random shapes, every rule from one to eight.
#[test]
fn wide_enough_and_too_narrow_partition_the_region() {
    let mut seed = 0x9E37_79B9_7F4A_7C15_u64;
    let mut next = |bound: i64| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        i64::try_from(seed % u64::try_from(bound).unwrap()).unwrap()
    };
    for case in 0..120 {
        let count = 1 + (case % 4);
        let boxes: Vec<(i64, i64, i64, i64)> = (0..count)
            .map(|_| {
                let (x, y) = (next(60), next(60));
                let (w, h) = (1 + next(20), 1 + next(20));
                (x, y, x + w, y + h)
            })
            .collect();
        let r = region_of(&boxes);
        if r.is_empty() {
            continue;
        }
        for width in 1_u64..=8 {
            let wide = r.at_least_wide(width);
            let thin = r.narrower_than(width);
            assert_eq!(
                wide.area() + thin.area(),
                r.area(),
                "case {case} width {width}: {boxes:?}"
            );
            // And neither holds any area the region does not.
            assert!(wide.without(&r).is_empty(), "case {case} width {width}");
            assert!(thin.without(&r).is_empty(), "case {case} width {width}");
        }
    }
}

// ---------------------------------------------------------------------------------------
// Polygons out of a region.
// ---------------------------------------------------------------------------------------

/// The shoelace sum of a ring: positive for a counter-clockwise ring, negative for a clockwise
/// one, twice the area it encloses.
fn twice_signed_area(p: &Polygon) -> i128 {
    let pts = &p.points;
    let mut sum = 0i128;
    for i in 0..pts.len() {
        let a = pts[i];
        let b = pts[(i + 1) % pts.len()];
        sum += i128::from(a.x) * i128::from(b.y) - i128::from(b.x) * i128::from(a.y);
    }
    sum
}

#[test]
fn a_rectangle_comes_out_as_one_ring_of_four_points() {
    let rings = region_of(&[(0, 0, 100, 60)]).rings();
    assert_eq!(rings.len(), 1);
    assert_eq!(rings[0].points.len(), 4, "{:?}", rings[0].points);
    assert_eq!(
        twice_signed_area(&rings[0]),
        2 * 100 * 60,
        "counter-clockwise"
    );
}

/// A shape made of several slabs is one ring, and the points where a slab boundary crosses a
/// straight edge are not corners.
#[test]
fn a_step_is_one_ring_of_six_points() {
    let step = region_of(&[(0, 0, 100, 100), (100, 0, 200, 40)]);
    assert!(step.rects().len() > 1, "two slabs");
    let rings = step.rings();
    assert_eq!(rings.len(), 1);
    assert_eq!(
        rings[0].points.len(),
        6,
        "six corners, not eight: {:?}",
        rings[0].points
    );
    assert_eq!(twice_signed_area(&rings[0]), 2 * (100 * 100 + 100 * 40));
}

/// A hole is a ring of its own, wound the other way, so the signed areas add up to the region's.
#[test]
fn a_hole_is_a_ring_wound_the_other_way() {
    let donut = boolean(
        &[rect_poly(0, 0, 100, 100)],
        &[rect_poly(25, 25, 75, 75)],
        BoolOp::Not,
    )
    .unwrap();
    let rings = donut.rings();
    assert_eq!(rings.len(), 2);
    let signed: Vec<i128> = rings.iter().map(twice_signed_area).collect();
    assert_eq!(signed.iter().filter(|a| **a > 0).count(), 1, "one outer");
    assert_eq!(signed.iter().filter(|a| **a < 0).count(), 1, "one hole");
    let total: i128 = signed.iter().sum();
    assert_eq!(total, 2 * i128::try_from(donut.area()).unwrap());
}

#[test]
fn shapes_apart_are_rings_apart() {
    let two = region_of(&[(0, 0, 100, 100), (500, 0, 600, 100)]);
    assert_eq!(two.rings().len(), 2);
}

/// Two shapes meeting at a corner are two shapes. A walk that took the wrong turn there would
/// stitch them into one ring that touches itself.
#[test]
fn shapes_meeting_at_a_corner_are_two_rings() {
    let diagonal = region_of(&[(0, 0, 100, 100), (100, 100, 200, 200)]);
    let rings = diagonal.rings();
    assert_eq!(rings.len(), 2, "{rings:?}");
    for r in &rings {
        assert_eq!(r.points.len(), 4);
        assert_eq!(twice_signed_area(r), 2 * 100 * 100);
    }
}

#[test]
fn an_empty_region_has_no_rings() {
    assert!(merge(&[]).unwrap().rings().is_empty());
}

/// The oracle: however many rings and holes a region comes to, their signed areas add up to the
/// area the region already knows, and every ring closes.
#[test]
fn the_signed_areas_of_the_rings_add_up_to_the_region() {
    let mut seed = 0x2545_F491_4F6C_DD1D_u64;
    let mut next = |bound: i64| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        i64::try_from(seed % u64::try_from(bound).unwrap()).unwrap()
    };
    for case in 0..2_000 {
        let count = 1 + (case % 6);
        let boxes: Vec<(i64, i64, i64, i64)> = (0..count)
            .map(|_| {
                let (x, y) = (next(30), next(30));
                let (w, h) = (1 + next(14), 1 + next(14));
                (x, y, x + w, y + h)
            })
            .collect();
        let r = region_of(&boxes);
        let rings = r.rings();
        let total: i128 = rings.iter().map(twice_signed_area).sum();
        assert_eq!(
            total,
            2 * i128::try_from(r.area()).unwrap(),
            "case {case}: {boxes:?}"
        );
        for ring in &rings {
            assert!(ring.points.len() >= 4, "case {case}: {ring:?}");
            assert_eq!(ring.points.len() % 2, 0, "rectilinear rings are even");
        }
    }
}

/// A region's rings read back as the region, in any order and either way round.
///
/// The layouts are small boxes on a small grid, so frames, islands in holes and parts meeting at
/// a corner all turn up, and every ring list is read back as given, reversed in order, and with
/// every ring run the other way.
#[test]
fn a_regions_rings_read_back_as_the_region_in_any_order() {
    let mut seed = 0x6A09_E667_F3BC_C908_u64;
    let mut next = |bound: i64| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        i64::try_from(seed % u64::try_from(bound).unwrap()).unwrap()
    };
    let mut nested = 0;
    for case in 0..2_000 {
        let count = 4 + (case % 12);
        let boxes: Vec<(i64, i64, i64, i64)> = (0..count)
            .map(|_| {
                let (x, y) = (next(10), next(10));
                let (w, h) = (1 + next(4), 1 + next(4));
                (x, y, x + w, y + h)
            })
            .collect();
        let r = region_of(&boxes);
        let rings = r.rings();
        if rings
            .iter()
            .filter(|ring| twice_signed_area(ring) > 0)
            .count()
            > 1
            && rings.iter().any(|ring| twice_signed_area(ring) < 0)
        {
            nested += 1;
        }
        let mut backwards = rings.clone();
        backwards.reverse();
        let turned_round: Vec<Polygon> = rings
            .iter()
            .map(|ring| Polygon {
                points: ring.points.iter().rev().copied().collect(),
            })
            .collect();
        for read in [rings, backwards, turned_round] {
            let back = Region::from_rings(&read).expect("rectilinear rings");
            assert!(
                back.without(&r).is_empty() && r.without(&back).is_empty(),
                "case {case}: {boxes:?}"
            );
        }
    }
    assert!(
        nested > 50,
        "only {nested} cases had a hole and two outlines"
    );
}

/// A frame as wide as the coordinate range walks into rings and reads back. The walk steps along
/// each edge by the sign of its length, and an edge from the bottom of the range to the top is
/// longer than a coordinate holds.
#[test]
fn a_frame_across_the_whole_coordinate_range_walks_into_rings_and_back() {
    let (low, high) = (i64::MIN, i64::MAX);
    let frame = merge(&[rect_poly(low, low, high, high)])
        .unwrap()
        .without(&merge(&[rect_poly(-10, -10, 10, 10)]).unwrap());

    let rings = frame.rings();

    assert_eq!(rings.len(), 2, "{rings:?}");
    let back = Region::from_rings(&rings).expect("rectilinear rings");
    assert!(back.without(&frame).is_empty() && frame.without(&back).is_empty());
}

// ---------------------------------------------------------------------------------------
// Transforming a region.
// ---------------------------------------------------------------------------------------

fn turned(degrees: f64) -> rectilis_geom::Transform {
    rectilis_geom::Transform {
        rotation_deg: degrees,
        ..rectilis_geom::Transform::IDENTITY
    }
}

#[test]
fn the_identity_leaves_a_region_alone() {
    let r = region_of(&[(0, 0, 100, 60), (200, 0, 300, 60)]);
    let same = r.transformed(&rectilis_geom::Transform::IDENTITY).unwrap();
    assert_eq!(same.rects(), r.rects());
}

/// A quarter turn keeps the area and swaps the sides, exactly.
#[test]
fn a_quarter_turn_swaps_the_sides_and_keeps_the_area() {
    let r = region_of(&[(0, 0, 100, 60)]);
    let turned_once = r.transformed(&turned(90.0)).unwrap();
    assert_eq!(turned_once.area(), r.area());
    assert_eq!(turned_once.rects(), [rect(-60, 0, 0, 100)]);
    // Four quarter turns is where it started.
    let round = turned_once
        .transformed(&turned(90.0))
        .unwrap()
        .transformed(&turned(90.0))
        .unwrap()
        .transformed(&turned(90.0))
        .unwrap();
    assert_eq!(round.rects(), r.rects());
}

#[test]
fn a_mirror_keeps_the_area_and_turns_the_y_coordinates_over() {
    let r = region_of(&[(0, 10, 100, 60)]);
    let flipped = r
        .transformed(&rectilis_geom::Transform {
            mirror_x: true,
            ..rectilis_geom::Transform::IDENTITY
        })
        .unwrap();
    assert_eq!(flipped.area(), r.area());
    assert_eq!(flipped.rects(), [rect(0, -60, 100, -10)]);
}

#[test]
fn a_whole_number_magnification_scales_the_area_by_its_square() {
    let r = region_of(&[(0, 0, 100, 60)]);
    let bigger = r
        .transformed(&rectilis_geom::Transform {
            magnification: 3.0,
            ..rectilis_geom::Transform::IDENTITY
        })
        .unwrap();
    assert_eq!(bigger.area(), r.area() * 9);
    assert_eq!(bigger.rects(), [rect(0, 0, 300, 180)]);
}

#[test]
fn a_displacement_moves_it_as_translated_would() {
    let r = region_of(&[(0, 0, 100, 60)]);
    let moved = r
        .transformed(&rectilis_geom::Transform {
            dx: 7.0,
            dy: -3.0,
            ..rectilis_geom::Transform::IDENTITY
        })
        .unwrap();
    assert_eq!(moved.rects(), r.translated(Point::new(7, -3)).rects());
}

/// The refusals, which are the point: a transform that would not leave the region rectilinear,
/// or would not leave it on the grid, has no exact answer and is not guessed at. A rotation of
/// forty-five degrees turns a rectangle into a diamond, and a region cannot hold one.
#[test]
fn a_transform_a_region_cannot_hold_is_refused() {
    let r = region_of(&[(0, 0, 100, 60)]);
    assert!(r.transformed(&turned(45.0)).is_none(), "a diamond");
    assert!(r.transformed(&turned(30.0)).is_none());
    assert!(
        r.transformed(&rectilis_geom::Transform {
            magnification: 0.5,
            ..rectilis_geom::Transform::IDENTITY
        })
        .is_none(),
        "half of an odd coordinate is not on the grid"
    );
    assert!(
        r.transformed(&rectilis_geom::Transform {
            dx: 0.5,
            ..rectilis_geom::Transform::IDENTITY
        })
        .is_none(),
        "half a unit is not on the grid"
    );
}

/// A turn is a bijection, so what was disjoint stays disjoint and a hole stays a hole.
#[test]
fn a_turn_keeps_the_holes_and_the_pieces() {
    let donut = boolean(
        &[rect_poly(0, 0, 100, 100)],
        &[rect_poly(25, 25, 75, 75)],
        BoolOp::Not,
    )
    .unwrap();
    let turned_once = donut.transformed(&turned(90.0)).unwrap();
    assert_eq!(turned_once.area(), donut.area());
    assert_eq!(turned_once.rings().len(), 2, "still a hole");
    assert_eq!(turned_once.perimeter(), donut.perimeter());
}

#[test]
fn an_empty_region_transforms_to_nothing() {
    let empty = merge(&[]).unwrap();
    assert!(empty.transformed(&turned(90.0)).unwrap().is_empty());
}

/// A region promises disjoint rectangles in column-major order, and a turn can move them out of
/// it. Two stacked one above the other become two side by side, and a quarter turn anticlockwise
/// puts the upper one to the *left*, so the sequence comes out backwards unless it is put right.
#[test]
fn a_turn_leaves_the_rectangles_in_order() {
    let r = region_of(&[(0, 0, 10, 10), (0, 100, 10, 110)]);
    assert_eq!(r.rects().len(), 2);
    let turned_once = r.transformed(&turned(90.0)).unwrap();
    let xs: Vec<i64> = turned_once.rects().iter().map(|k| k.min.x).collect();
    assert_eq!(xs, vec![-110, -10], "left to right: {xs:?}");
    for pair in turned_once.rects().windows(2) {
        assert!(
            (pair[0].min.x, pair[0].min.y) <= (pair[1].min.x, pair[1].min.y),
            "out of column-major order: {:?}",
            turned_once.rects()
        );
    }
    assert_eq!(turned_once.area(), r.area());
}

/// A public error is read by callers in other languages, so it has to say what happened in words
/// and not only in field values.
#[test]
fn the_refusal_says_which_operand_and_which_polygon() {
    let diagonal = Polygon {
        points: vec![Point::new(0, 0), Point::new(100, 0), Point::new(0, 100)],
    };
    let square = rect_poly(0, 0, 10, 10);

    let e = boolean(
        std::slice::from_ref(&square),
        std::slice::from_ref(&diagonal),
        BoolOp::Xor,
    )
    .unwrap_err();
    let said = e.to_string();
    for part in ["polygon 0", "second", "horizontal"] {
        assert!(said.contains(part), "{part:?} missing from {said:?}");
    }

    let e = boolean(&[square, diagonal], &[], BoolOp::Or).unwrap_err();
    assert!(e.to_string().contains("polygon 1"), "{e}");
    assert!(e.to_string().contains("first"), "{e}");

    // And it is an error in the ordinary sense, so `?` and `Box<dyn Error>` take it.
    fn boxed() -> Result<(), Box<dyn std::error::Error>> {
        boolean(&[], &[], BoolOp::Or)?;
        Ok(())
    }
    assert!(boxed().is_ok());
}

/// Two separate squares are two components; the area is partitioned, not duplicated.
#[test]
fn two_separate_squares_are_two_components() {
    let r = region_of(&[(0, 0, 100, 100), (200, 0, 300, 100)]);

    let parts = r.components();

    assert_eq!(parts.len(), 2);
    assert_eq!(parts[0].rects(), [rect(0, 0, 100, 100)]);
    assert_eq!(parts[1].rects(), [rect(200, 0, 300, 100)]);
    assert_eq!(
        parts.iter().map(Region::area).sum::<u128>(),
        r.area(),
        "the components partition the area"
    );
}

/// Two squares that share an edge are one component, whatever the decomposition cut them into.
#[test]
fn two_squares_that_share_an_edge_are_one_component() {
    let r = region_of(&[(0, 0, 100, 100), (100, 0, 200, 100)]);

    assert_eq!(r.components().len(), 1);
    assert_eq!(r.components()[0].area(), r.area());
}

/// An empty region has no components, rather than one empty one.
#[test]
fn an_empty_region_has_no_components() {
    assert!(Region::default().components().is_empty());
}

/// A ring of area is one component that keeps its hole.
///
/// This is why components exist rather than a ring count: the outline and the hole are two rings of
/// one piece, and anything reporting the piece has to keep them together or it claims the hole.
#[test]
fn a_ring_of_area_is_one_component_that_keeps_its_hole() {
    let frame = region_of(&[
        (0, 0, 300, 100),
        (0, 200, 300, 300),
        (0, 100, 100, 200),
        (200, 100, 300, 200),
    ]);

    let parts = frame.components();

    assert_eq!(parts.len(), 1, "a frame is one piece");
    assert_eq!(parts[0].area(), 300 * 300 - 100 * 100);
    let rings = parts[0].rings();
    assert_eq!(rings.len(), 2, "an outline and a hole");
    assert!(rings.iter().any(|p| p.area2() > 0), "the outline");
    assert!(rings.iter().any(|p| p.area2() < 0), "the hole");
    assert_eq!(
        rings.iter().map(Polygon::area2).sum::<i128>(),
        2 * i128::from(300 * 300 - 100 * 100),
        "the signed areas add up to the piece"
    );
}

/// A corner pinch joins the area, and the components agree with the outline about it.
///
/// Two squares meeting at a single point share no edge but do share a point, so as closed sets
/// they are one. The claim worth pinning is not which convention is prettier but that the two
/// answers do not disagree: whatever `rings` makes of the pinch, a component's rings are the rings
/// of that component.
#[test]
fn a_corner_pinch_joins_the_area_and_the_components_agree_with_the_outline() {
    let r = region_of(&[(0, 0, 100, 100), (100, 100, 200, 200)]);

    let parts = r.components();

    assert_eq!(parts.len(), 1, "one point is enough to join them");
    assert_eq!(parts[0].area(), r.area());
    assert_eq!(parts[0].rects(), r.rects(), "and it is the whole region");
    assert_eq!(parts[0].rings(), r.rings());
}

/// Walked through the pinch, a piece has one outer boundary, which is what lets a finding take
/// its outline by position: two squares meeting at a corner are one ring that visits the corner
/// twice, where `rings` gives them one ring each.
#[test]
fn walked_through_a_pinch_two_squares_at_a_corner_are_one_ring() {
    let r = region_of(&[(0, 0, 100, 100), (100, 100, 200, 200)]);

    assert_eq!(r.rings().len(), 2);
    let through = r.rings_through_pinches();
    assert_eq!(through.len(), 1, "{through:?}");
    assert_eq!(through[0].points.len(), 8);
    assert_eq!(through[0].area2(), 2 * i128::try_from(r.area()).unwrap());
    let corner = Point::new(100, 100);
    assert_eq!(
        through[0].points.iter().filter(|p| **p == corner).count(),
        2,
        "through the corner, both ways"
    );
}

/// On a dense random grid, every piece has exactly one ring with positive area when walked
/// through its pinches, and its outline less its holes is the piece again.
///
/// A grid of unit cells filled at random pinches everywhere: diagonal neighbours with no shared
/// edge, holes meeting the outside at a corner, holes meeting each other at one. Those are the
/// cases where the two walks differ, and the second assertion is what a finding's reader does
/// with the rings.
#[test]
fn walked_through_its_pinches_every_piece_has_one_outline() {
    let mut seed = 0x51_7CC1_B727_220A_u64;
    let mut next = || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };
    let mut pinched = 0;
    for _ in 0..40 {
        let mut cells = Vec::new();
        for x in 0..12 {
            for y in 0..12 {
                if next() % 2 == 0 {
                    cells.push((x * 10, y * 10, x * 10 + 10, y * 10 + 10));
                }
            }
        }
        for piece in region_of(&cells).components() {
            let rings = piece.rings_through_pinches();
            let outer: Vec<usize> = (0..rings.len()).filter(|&i| rings[i].area2() > 0).collect();
            assert_eq!(outer.len(), 1, "{piece:?}");
            if piece.rings().iter().filter(|ring| ring.area2() > 0).count() > 1 {
                pinched += 1;
            }
            let holes: Vec<Polygon> = (0..rings.len())
                .filter(|i| *i != outer[0])
                .map(|i| rings[i].clone())
                .collect();
            let back = boolean(&[rings[outer[0]].clone()], &holes, BoolOp::Not).unwrap();
            let own: Vec<(i64, i64, i64, i64)> = piece
                .rects()
                .iter()
                .map(|r| (r.min.x, r.min.y, r.max.x, r.max.y))
                .collect();
            assert_eq!(
                back,
                region_of(&own),
                "the outline less its holes is the piece"
            );
        }
    }
    assert!(
        pinched > 0,
        "the grid has to pinch for this to test anything"
    );
}

/// Many separate pieces are counted once each, and the components partition the area.
#[test]
fn a_comb_of_teeth_has_one_component_per_tooth() {
    let teeth: Vec<(i64, i64, i64, i64)> = (0..40).map(|i| (i * 30, 0, i * 30 + 10, 100)).collect();
    let r = region_of(&teeth);

    let parts = r.components();

    assert_eq!(parts.len(), 40);
    assert!(parts.iter().all(|p| p.area() == 10 * 100));
    assert_eq!(parts.iter().map(Region::area).sum::<u128>(), r.area());
}

/// Two corners facing diagonally are not a violation of this rule, and a channel is.
///
/// This is the question the edge-pair work left open, asked of the engine instead of answered on
/// paper: the rule is "no `space` by `space` box fits in the gap", and a gap open on the diagonal
/// lets such a box slide in from the open side however close the two corners come. So a pure
/// corner-to-corner approach is passed, at any distance, while the channel between two facing
/// edges is reported.
///
/// That is the projection convention and not the euclidean one, which would catch the corner as
/// well, and it is a property of this rule rather than a choice made here - the metric belongs
/// where a rule is written. A caller that wants the euclidean superset has to ask a different
/// question, and this engine does not have one yet.
#[test]
fn a_gap_between_two_corners_facing_diagonally_is_not_narrow_but_a_channel_is() {
    let rule = 50;
    // Ten apart on both axes: a euclidean distance of about 14, far inside the rule.
    let diagonal = region_of(&[(0, 0, 100, 100), (110, 110, 210, 210)]);
    let room = rect(-100, -100, 310, 310);

    let found = diagonal.gaps_narrower_than(rule, room);

    // The headroom of `room` is wider than the rule all round, so anything reported would be the
    // corner itself. Nothing is.
    assert!(
        found.is_empty(),
        "a diagonal approach is not reported: {:?}",
        found.rects()
    );

    // And the fixture is live rather than empty: the same two shapes under a rule wide enough to
    // catch the room around them do report something. So the emptiness above is this rule's
    // answer about this geometry, and not a fixture that holds nothing.
    assert!(
        !diagonal.gaps_narrower_than(300, room).is_empty(),
        "a wide enough rule catches the room around the shapes"
    );

    // The same two shapes, moved so that their edges face each other across 10, are reported -
    // and over exactly the length they face, not a millimetre more.
    let facing = region_of(&[(0, 0, 100, 100), (110, 0, 210, 100)]);

    let channel = facing.gaps_narrower_than(rule, room);

    assert_eq!(
        channel.area(),
        10 * 100,
        "the channel between the two edges"
    );
    assert_eq!(channel.bbox(), Some(rect(100, 0, 110, 100)));
}

/// The pieces of a region by comparing every pair of its rectangles, with no use of the order
/// they are held in. This is what [`Region::components`] has to agree with whatever it does to
/// get there: two rectangles belong together when their x ranges touch and their y ranges touch,
/// both closed; the pieces come in the order of their lowest member and keep that order inside.
fn pieces_pairwise(rects: &[Rect]) -> Vec<Vec<Rect>> {
    let n = rects.len();
    let mut parent: Vec<usize> = (0..n).collect();
    fn root(parent: &mut [usize], mut i: usize) -> usize {
        while parent[i] != i {
            i = parent[i];
        }
        i
    }
    for i in 0..n {
        for j in (i + 1)..n {
            let (a, b) = (rects[i], rects[j]);
            let x = b.min.x <= a.max.x && a.min.x <= b.max.x;
            let y = b.min.y <= a.max.y && a.min.y <= b.max.y;
            if x && y {
                let (ra, rb) = (root(&mut parent, i), root(&mut parent, j));
                if ra != rb {
                    parent[rb] = ra;
                }
            }
        }
    }
    let mut slot: Vec<Option<usize>> = vec![None; n];
    let mut out: Vec<Vec<Rect>> = Vec::new();
    for (i, rect) in rects.iter().enumerate() {
        let r = root(&mut parent, i);
        let at = *slot[r].get_or_insert_with(|| {
            out.push(Vec::new());
            out.len() - 1
        });
        out[at].push(*rect);
    }
    out
}

/// A small reproducible generator, so a failure names the case that produced it.
fn next(seed: &mut u64) -> u64 {
    *seed = seed
        .wrapping_mul(6_364_136_223_846_793_005)
        .wrapping_add(1_442_695_040_888_963_407);
    *seed >> 33
}

/// The pieces are the pairwise answer on geometry chosen to attack how they are found rather than
/// what they mean: rectangles stacked in one column with no two touching (where a cut-off on x
/// does nothing), several such columns side by side, a mesh of crossing bars (where one rectangle
/// touches a great many), and random squares that abut, overlap and meet at corners.
#[test]
fn the_pieces_are_the_pairwise_answer_on_geometry_that_attacks_the_search() {
    let mut cases: Vec<(String, Vec<Polygon>)> = Vec::new();

    // One column: 40 stripes of the same width, none touching.
    cases.push((
        "one column of stripes".to_string(),
        (0..40)
            .map(|i| rect_poly(0, i * 40, 400, i * 40 + 20))
            .collect(),
    ));
    // Three columns of stripes, the middle one offset so its stripes bridge the others.
    let mut three = Vec::new();
    for c in 0..3i64 {
        for i in 0..20i64 {
            let y = i * 40 + if c == 1 { 10 } else { 0 };
            three.push(rect_poly(c * 400, y, c * 400 + 400, y + 20));
        }
    }
    cases.push(("three columns of stripes".to_string(), three));
    // A mesh: 12 horizontal bars crossed by 12 vertical ones, all one piece.
    let mut mesh = Vec::new();
    for i in 0..12i64 {
        mesh.push(rect_poly(0, i * 40, 480, i * 40 + 10));
        mesh.push(rect_poly(i * 40, 0, i * 40 + 10, 480));
    }
    cases.push(("a mesh of bars".to_string(), mesh));
    // Squares on a coarse grid, so abutting edges and bare corners both come up often.
    let mut seed = 0x5eed_1234u64;
    for case in 0..24 {
        let polys: Vec<Polygon> = (0..30)
            .map(|_| {
                let x = (next(&mut seed) % 8) as i64 * 20;
                let y = (next(&mut seed) % 8) as i64 * 20;
                let w = 10 + (next(&mut seed) % 3) as i64 * 10;
                let h = 10 + (next(&mut seed) % 3) as i64 * 10;
                rect_poly(x, y, x + w, y + h)
            })
            .collect();
        cases.push((format!("random squares {case}"), polys));
    }

    for (what, polys) in cases {
        let r = merge(&polys).unwrap();
        let want = pieces_pairwise(r.rects());
        let got: Vec<Vec<Rect>> = r.components().iter().map(|p| p.rects().to_vec()).collect();
        assert_eq!(got, want, "the pieces of {what}");
        assert_eq!(
            got.iter().flatten().count(),
            r.rects().len(),
            "every rectangle of {what} is in one piece"
        );
    }
}

// ----------------------------------------------------------- selecting by relation
//
// Every operation above answers with an area. These answer with a *choice*: which whole pieces of
// one region stand in some relation to another. That is what a derived layer in a real check is
// made of - the contacts that land on a pad, the tracks that leave their well - and it is the one
// thing an engine that only intersects areas cannot express, because an intersection returns the
// overlap and these return the piece.

/// Two 100-unit squares a gap apart, and the thing each test relates them to.
fn pair() -> Region {
    merge(&[rect_poly(0, 0, 100, 100), rect_poly(200, 0, 300, 100)]).unwrap()
}

#[test]
fn interacting_keeps_the_whole_piece_not_the_overlap() {
    let subject = pair();
    let probe = merge(&[rect_poly(50, 50, 250, 60)]).unwrap();

    let hit = subject.interacting(&probe);

    // Both squares are met, and each comes back entire: this is a selection, not an intersection.
    assert_eq!(hit.area(), 100 * 100 * 2);
    assert_eq!(hit.components().len(), 2);
}

#[test]
fn interacting_drops_a_piece_the_probe_misses() {
    let subject = pair();
    let probe = merge(&[rect_poly(50, 50, 60, 60)]).unwrap();

    let hit = subject.interacting(&probe);

    assert_eq!(hit.rects(), [rect(0, 0, 100, 100)]);
    assert_eq!(
        subject.not_interacting(&probe).rects(),
        [rect(200, 0, 300, 100)]
    );
}

#[test]
fn a_piece_meeting_the_probe_along_an_edge_is_interacting() {
    // Touching at zero distance, sharing a 100-unit edge and no area at all.
    let subject = pair();
    let probe = merge(&[rect_poly(100, 0, 150, 100)]).unwrap();

    assert_eq!(subject.interacting(&probe).rects(), [rect(0, 0, 100, 100)]);
}

#[test]
fn a_piece_meeting_the_probe_at_one_corner_is_interacting() {
    // A single point in common. `components` already treats a corner as joined, and this agrees
    // with it: the two answers would be hard to reason about together if they disagreed.
    let subject = pair();
    let probe = merge(&[rect_poly(100, 100, 150, 150)]).unwrap();

    assert_eq!(subject.interacting(&probe).rects(), [rect(0, 0, 100, 100)]);
}

#[test]
fn a_piece_one_unit_clear_of_the_probe_is_not_interacting() {
    // The nearest a thing can be without touching, on integer coordinates. This is the edge the
    // whole operation turns on: at zero it is selected, at one it is not.
    let subject = pair();
    let probe = merge(&[rect_poly(101, 0, 150, 100)]).unwrap();

    assert!(subject.interacting(&probe).is_empty());
    assert_eq!(subject.not_interacting(&probe).area(), subject.area());
}

#[test]
fn overlapping_wants_area_where_interacting_takes_a_touch() {
    let subject = pair();
    let touching = merge(&[rect_poly(100, 0, 150, 100)]).unwrap();
    let biting = merge(&[rect_poly(99, 0, 150, 100)]).unwrap();

    assert!(subject.overlapping(&touching).is_empty());
    assert_eq!(subject.interacting(&touching).area(), 100 * 100);
    assert_eq!(subject.overlapping(&biting).rects(), [rect(0, 0, 100, 100)]);
    assert_eq!(subject.not_overlapping(&touching).area(), subject.area());
}

#[test]
fn inside_wants_the_whole_piece_covered() {
    let subject = pair();
    let over_one = merge(&[rect_poly(-10, -10, 110, 110)]).unwrap();
    let over_part = merge(&[rect_poly(-10, -10, 90, 110)]).unwrap();

    assert_eq!(subject.inside(&over_one).rects(), [rect(0, 0, 100, 100)]);
    assert!(subject.inside(&over_part).is_empty());
    assert_eq!(
        subject.not_inside(&over_one).rects(),
        [rect(200, 0, 300, 100)]
    );
}

#[test]
fn a_piece_exactly_covered_is_inside() {
    let subject = pair();
    let exact = merge(&[rect_poly(0, 0, 100, 100)]).unwrap();

    assert_eq!(subject.inside(&exact).rects(), [rect(0, 0, 100, 100)]);
}

#[test]
fn a_piece_with_a_hole_punched_in_the_probe_under_it_is_not_inside() {
    // Covered everywhere but one unit in the middle. An engine that judged by bounding box, or by
    // area alone, would call this inside.
    let subject = merge(&[rect_poly(0, 0, 100, 100)]).unwrap();
    let holed = boolean(
        &[rect_poly(-10, -10, 110, 110)],
        &[rect_poly(50, 50, 51, 51)],
        BoolOp::Not,
    )
    .unwrap();
    // Not round-tripped through `merge`: merge is a union, so the hole's ring would come back as
    // a filled square and the probe would have no hole in it at all.
    assert_eq!(holed.area(), 120 * 120 - 1);

    assert!(subject.inside(&holed).is_empty());
    assert_eq!(subject.not_inside(&holed).area(), 100 * 100);
}

#[test]
fn every_selection_splits_the_region_in_two() {
    // The property that makes these safe to build a derived layer from: a piece is kept by
    // exactly one of each pair, so the two answers tile the input with nothing lost or doubled.
    let subject = merge(&[
        rect_poly(0, 0, 100, 100),
        rect_poly(200, 0, 300, 100),
        rect_poly(400, 0, 500, 100),
        rect_poly(0, 200, 100, 300),
    ])
    .unwrap();
    let probe = merge(&[rect_poly(50, 50, 250, 60), rect_poly(0, 200, 100, 300)]).unwrap();

    for (yes, no) in [
        (subject.interacting(&probe), subject.not_interacting(&probe)),
        (subject.overlapping(&probe), subject.not_overlapping(&probe)),
        (subject.inside(&probe), subject.not_inside(&probe)),
    ] {
        assert_eq!(yes.area() + no.area(), subject.area());
        assert!(yes.interacting(&no).is_empty() || yes.is_empty() || no.is_empty());
    }
}

#[test]
fn selecting_against_nothing_keeps_nothing_and_loses_nothing() {
    let subject = pair();
    let empty = Region::default();

    assert!(subject.interacting(&empty).is_empty());
    assert!(subject.overlapping(&empty).is_empty());
    assert!(subject.inside(&empty).is_empty());
    assert_eq!(subject.not_interacting(&empty).area(), subject.area());
    assert_eq!(subject.not_inside(&empty).area(), subject.area());
    assert!(Region::default().interacting(&subject).is_empty());
}
