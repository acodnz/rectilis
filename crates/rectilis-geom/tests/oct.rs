// SPDX-License-Identifier: MIT OR Apache-2.0
//! The octilinear boolean engine, against the rectilinear one and against exact arithmetic.
use rectilis_geom::{
    BoolOp, BooleanError, MAX_OCT_COORD, OctRegion, Perimeter, Point, Polygon, Rect, Rounding,
    Trapezoid, boolean, boolean_oct,
};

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

/// A right triangle with the right angle at `(x, y)` and legs of `s`, rising to the right. Its
/// hypotenuse is at forty-five degrees, and a pair of these is what makes a vertex land on an odd
/// half unit - which a corpus of diamonds and squares never does, because every vertex of a
/// diamond has coordinates of one parity.
fn wedge(x: i64, y: i64, s: i64) -> Polygon {
    Polygon {
        points: vec![
            Point::new(x, y),
            Point::new(x + s, y),
            Point::new(x + s, y + s),
        ],
    }
}

/// `p` moved by `(dx, dy)`, so a shape can be placed twice without writing it twice.
fn translated(p: &Polygon, dx: i64, dy: i64) -> Polygon {
    Polygon {
        points: p
            .points
            .iter()
            .map(|q| Point::new(q.x + dx, q.y + dy))
            .collect(),
    }
}

/// A diamond of half-diagonal `r` about the origin: four edges at forty-five degrees.
fn diamond(r: i64) -> Polygon {
    Polygon {
        points: vec![
            Point::new(r, 0),
            Point::new(0, r),
            Point::new(-r, 0),
            Point::new(0, -r),
        ],
    }
}

#[test]
fn a_rectangle_keeps_the_area_of_a_rectangle_in_eighths() {
    let r = boolean_oct(&[rect_poly(0, 0, 10, 4)], &[], BoolOp::Or).unwrap();

    // Forty square units, and the unit of the octilinear engine is an eighth of one.
    assert_eq!(r.area_eighths(), 40 * 8);
}

#[test]
fn a_diamond_has_its_exact_area_where_the_other_engine_refuses_it() {
    // Two half-diagonals of ten, so `2 * r * r`, which is 200 square units - a *whole* number, and
    // worth saying because it means this shape is not what the unit is for. What the engine does
    // for a diamond is take it at all: the rectilinear one refuses every diagonal edge.
    //
    // It is also not the shape that was once reported as 196. That was a diamond under a placement
    // turned by forty-five degrees, where the flattener rounds the geometry onto the grid before
    // either engine sees it, and `crates/rectilis-index/tests/diff.rs` holds that path. No boolean
    // engine can recover it, and choosing one does not: the rounding is reported as a result.
    let r = boolean_oct(&[diamond(10)], &[], BoolOp::Or).unwrap();
    assert_eq!(r.area_eighths(), 200 * 8);

    let e = boolean(&[diamond(10)], &[], BoolOp::Or).unwrap_err();
    assert_eq!(
        e,
        BooleanError::NotManhattan {
            operand: 0,
            polygon: 0
        }
    );
}

#[test]
fn an_odd_wedge_has_an_area_no_whole_number_of_units_could_hold() {
    // The triangle (0,0)-(1,0)-(1,1): area one half, which is four eighths. A result in whole
    // square units could only round it, which is the whole reason for the unit.
    let wedge = Polygon {
        points: vec![Point::new(0, 0), Point::new(1, 0), Point::new(1, 1)],
    };

    let r = boolean_oct(&[wedge], &[], BoolOp::Or).unwrap();

    assert_eq!(r.area_eighths(), 4);
}

#[test]
fn an_arbitrary_angle_is_still_refused() {
    // Thirty degrees is curvilinear data as far as this engine is concerned, and has its own
    // roadmap row. The refusal names the operand and the polygon, as the Manhattan one did.
    let slanted = Polygon {
        points: vec![Point::new(0, 0), Point::new(10, 3), Point::new(0, 10)],
    };

    let e = boolean_oct(&[rect_poly(0, 0, 5, 5)], &[slanted], BoolOp::Or).unwrap_err();

    assert_eq!(
        e,
        BooleanError::NotOctilinear {
            operand: 1,
            polygon: 0
        }
    );
}

#[test]
fn two_diamonds_crossing_meet_where_the_diagonals_cross() {
    // The crossing of two forty-five degree edges is at a half-integer abscissa, which is the
    // whole numeric problem. Two unit-scale diamonds offset by one along x: the intersection is a
    // square turned by forty-five degrees whose own area is exactly half of one of them.
    let a = diamond(2);
    let b = Polygon {
        points: diamond(2)
            .points
            .iter()
            .map(|p| Point::new(p.x + 2, p.y))
            .collect(),
    };

    let r = boolean_oct(&[a], &[b], BoolOp::And).unwrap();

    // Each diamond has area `2 * 2 * 2` = 8; the overlap of two such, offset by half the
    // diagonal, is a diamond of half-diagonal one, area 2.
    assert_eq!(r.area_eighths(), 2 * 8);
}

#[test]
fn the_octilinear_engine_agrees_with_the_rectilinear_one_on_rectilinear_input() {
    // The rectilinear engine is an oracle that already exists and is held by a corpus of its own,
    // so the strongest thing that can be said about the new sweep is that it reproduces the old
    // one wherever the old one has an answer. Areas are compared, in the one unit both can state.
    let mut seed = 0x5171_8a3d_u64;
    let mut next = move |n: i64| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed % u64::try_from(n).unwrap()) as i64
    };

    for case in 0..60 {
        let op = [BoolOp::And, BoolOp::Or, BoolOp::Not, BoolOp::Xor][case % 4];
        let mut a = Vec::new();
        let mut b = Vec::new();
        for (side, n) in [(&mut a, 1 + next(3)), (&mut b, 1 + next(3))] {
            for _ in 0..n {
                let (x, y) = (next(80), next(80));
                let (w, h) = (1 + next(40), 1 + next(40));
                side.push(rect_poly(x, y, x + w, y + h));
            }
        }

        let flat = boolean(&a, &b, op).unwrap();
        let oct = boolean_oct(&a, &b, op).unwrap();

        assert_eq!(
            oct.area_eighths(),
            flat.area() * 8,
            "case {case} with {op:?} disagrees: {} eighths against {} units",
            oct.area_eighths(),
            flat.area()
        );
    }
}

#[test]
fn a_wedge_is_one_trapezoid_with_one_side_degenerate() {
    // The area tests above would all pass on a decomposition stuffed with empty trapezoids, since
    // an empty one adds nothing to a sum. A mutation that kept them survived the whole file, which
    // is what this test is here for: the decomposition itself is a public result, so it is read.
    let wedge = Polygon {
        points: vec![Point::new(0, 0), Point::new(1, 0), Point::new(1, 1)],
    };

    let r = boolean_oct(&[wedge], &[], BoolOp::Or).unwrap();

    assert_eq!(
        r.trapezoids(),
        [Trapezoid {
            x0: 0,
            x1: 2,
            lo0: 0,
            hi0: 0,
            lo1: 0,
            hi1: 2,
        }]
    );
}

#[test]
fn the_trapezoids_of_a_result_are_non_empty_and_tile_it_in_order() {
    // The three things the type documents about its own decomposition, held over a corpus rather
    // than asserted in prose: no trapezoid is empty, they are in column-major order, and they do
    // not overlap - which for vertical-sided trapezoids means that within one column of abscissae
    // the intervals are disjoint and ascending.
    let mut seed = 0x27d4_eb2f_u64;
    let mut next = move |n: i64| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed % u64::try_from(n).unwrap()) as i64
    };

    for case in 0..40 {
        let op = [BoolOp::And, BoolOp::Or, BoolOp::Not, BoolOp::Xor][case % 4];
        let side = |n: i64, next: &mut dyn FnMut(i64) -> i64| {
            (0..n)
                .map(|_| {
                    let (x, y, r) = (next(40), next(40), 1 + next(12));
                    // A diamond, so every operand has forty-five degree edges.
                    Polygon {
                        points: vec![
                            Point::new(x + r, y),
                            Point::new(x, y + r),
                            Point::new(x - r, y),
                            Point::new(x, y - r),
                        ],
                    }
                })
                .collect::<Vec<_>>()
        };
        let a = side(1 + next(3), &mut next);
        let b = side(1 + next(3), &mut next);

        let r = boolean_oct(&a, &b, op).unwrap();

        let mut last: Option<&Trapezoid> = None;
        for t in r.trapezoids() {
            assert!(t.x0 < t.x1, "case {case}: {t:?} has no width");
            assert_ne!(t.area_eighths(), 0, "case {case}: {t:?} is empty");
            assert!(
                t.lo0 <= t.hi0 && t.lo1 <= t.hi1,
                "case {case}: {t:?} is inverted"
            );
            if let Some(p) = last {
                let ordered = (p.x0, p.lo0) < (t.x0, t.lo0);
                assert!(ordered, "case {case}: {p:?} then {t:?} is out of order");
                // Same column: the previous interval ends at or below this one's start, at both
                // sides, which is disjointness for a pair of vertical-sided trapezoids.
                if p.x0 == t.x0 {
                    assert_eq!(
                        p.x1, t.x1,
                        "case {case}: {p:?} and {t:?} share a column unevenly"
                    );
                    assert!(
                        p.hi0 <= t.lo0 && p.hi1 <= t.lo1,
                        "case {case}: {p:?} meets {t:?}"
                    );
                }
            }
            last = Some(t);
        }
    }
}

#[test]
fn slabs_with_the_same_bounding_lines_are_one_trapezoid() {
    // Two squares meeting along an edge: the abscissa they share is a slab boundary, but neither
    // bounding line changes across it, so the union is one trapezoid and not two. The rectilinear
    // sweep merges such a run; this one has to as well, or every client downstream of it counts
    // an interior edge as boundary.
    let a = [rect_poly(0, 0, 5, 5)];
    let b = [rect_poly(5, 0, 10, 5)];

    let r = boolean_oct(&a, &b, BoolOp::Or).unwrap();

    assert_eq!(
        r.trapezoids(),
        [Trapezoid {
            x0: 0,
            x1: 20,
            lo0: 0,
            hi0: 10,
            lo1: 0,
            hi1: 10,
        }]
    );
    assert_eq!(r.area_eighths(), 50 * 8);
}

#[test]
fn a_diamond_stays_two_trapezoids_because_its_lines_do_change() {
    // The control for the test above: a run is merged only where the lines are the same. A
    // diamond's bounding lines swap slope at the widest point, so the merge must not fire.
    let r = boolean_oct(&[diamond(10)], &[], BoolOp::Or).unwrap();

    assert_eq!(r.trapezoids().len(), 2);
    assert_eq!(r.area_eighths(), 200 * 8);
}

#[test]
fn a_rectangle_has_an_orthogonal_perimeter_and_no_diagonal() {
    let r = boolean_oct(&[rect_poly(0, 0, 10, 4)], &[], BoolOp::Or).unwrap();

    // Twenty-eight database units, and the engine counts in halves of one.
    assert_eq!(
        r.perimeter(),
        Perimeter {
            orthogonal: 28 * 2,
            diagonal: 0
        }
    );
}

#[test]
fn a_diamond_has_a_perimeter_that_is_all_diagonal() {
    // Four edges, each ten units across and ten up, so each is `10 * sqrt(2)` long. The whole
    // boundary is `40 * sqrt(2)`, which no single integer holds and the pair holds exactly.
    let r = boolean_oct(&[diamond(10)], &[], BoolOp::Or).unwrap();

    assert_eq!(
        r.perimeter(),
        Perimeter {
            orthogonal: 0,
            diagonal: 40 * 2
        }
    );
}

#[test]
fn an_octagon_needs_both_halves_of_the_pair() {
    // A ten-by-ten square with each corner cut back by two: four edges of six, and four diagonals
    // of two. `24 + 8 * sqrt(2)`, which is the whole point of the return shape - 1 and the square
    // root of two are linearly independent over the rationals, so the pair is unique.
    let octagon = Polygon {
        points: vec![
            Point::new(2, 0),
            Point::new(8, 0),
            Point::new(10, 2),
            Point::new(10, 8),
            Point::new(8, 10),
            Point::new(2, 10),
            Point::new(0, 8),
            Point::new(0, 2),
        ],
    };

    let r = boolean_oct(&[octagon], &[], BoolOp::Or).unwrap();

    assert_eq!(
        r.perimeter(),
        Perimeter {
            orthogonal: 24 * 2,
            diagonal: 8 * 2
        }
    );
    // And the area: a hundred less the four corner triangles of two square units each.
    assert_eq!(r.area_eighths(), (100 - 4 * 2) * 8);
}

#[test]
fn an_edge_two_trapezoids_share_is_not_boundary() {
    // An L, as two rectangles of different heights meeting along a line. The vertical line at ten
    // is boundary above five and interior below it, so the two trapezoids' sides cancel in part
    // and not in whole - which is the one case the cancellation has to split for.
    let a = [rect_poly(0, 0, 10, 10)];
    let b = [rect_poly(10, 0, 20, 5)];

    let r = boolean_oct(&a, &b, BoolOp::Or).unwrap();

    // The outline is 20 + 5 + 10 + 5 + 10 + 10, which is 60.
    assert_eq!(
        r.perimeter(),
        Perimeter {
            orthogonal: 60 * 2,
            diagonal: 0
        }
    );
}

#[test]
fn a_hole_is_boundary_too() {
    let outer = [rect_poly(0, 0, 20, 20)];
    let inner = [rect_poly(5, 5, 15, 15)];

    let r = boolean_oct(&outer, &inner, BoolOp::Not).unwrap();

    // Eighty outside and forty inside.
    assert_eq!(
        r.perimeter(),
        Perimeter {
            orthogonal: 120 * 2,
            diagonal: 0
        }
    );
}

#[test]
fn the_perimeter_agrees_with_the_rectilinear_engine_on_rectilinear_input() {
    // The same oracle the area has: on input the old engine can take, the new one must reproduce
    // it. A rectilinear boundary has no diagonal part, so the pair's second half must be nothing.
    let mut seed = 0x9e37_79b9_u64;
    let mut next = move |n: i64| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed % u64::try_from(n).unwrap()) as i64
    };

    for case in 0..60 {
        let op = [BoolOp::And, BoolOp::Or, BoolOp::Not, BoolOp::Xor][case % 4];
        let mut a = Vec::new();
        let mut b = Vec::new();
        for (side, n) in [(&mut a, 1 + next(3)), (&mut b, 1 + next(3))] {
            for _ in 0..n {
                let (x, y) = (next(60), next(60));
                let (w, h) = (1 + next(30), 1 + next(30));
                side.push(rect_poly(x, y, x + w, y + h));
            }
        }

        let flat = boolean(&a, &b, op).unwrap();
        let oct = boolean_oct(&a, &b, op).unwrap();

        assert_eq!(
            oct.perimeter(),
            Perimeter {
                orthogonal: flat.perimeter() * 2,
                diagonal: 0
            },
            "case {case} with {op:?}"
        );
    }
}

#[test]
fn a_diamond_comes_back_as_its_own_outline() {
    // The outline is in doubled units, which is the contract and not an accident: a vertex where
    // two diagonals cross is at a half database unit and is not a point at all in whole ones.
    let r = boolean_oct(&[diamond(10)], &[], BoolOp::Or).unwrap();

    let rings = r.rings();
    assert_eq!(rings.len(), 1);
    let mut pts = rings[0].points.clone();
    pts.sort();
    assert_eq!(
        pts,
        vec![
            Point::new(-20, 0),
            Point::new(0, -20),
            Point::new(0, 20),
            Point::new(20, 0),
        ]
    );
}

#[test]
fn an_octagon_keeps_its_eight_corners_and_no_more() {
    let octagon = Polygon {
        points: vec![
            Point::new(2, 0),
            Point::new(8, 0),
            Point::new(10, 2),
            Point::new(10, 8),
            Point::new(8, 10),
            Point::new(2, 10),
            Point::new(0, 8),
            Point::new(0, 2),
        ],
    };

    let r = boolean_oct(&[octagon], &[], BoolOp::Or).unwrap();

    let rings = r.rings();
    assert_eq!(rings.len(), 1);
    // Eight, not twelve: the slab boundaries the sweep cut at are not corners of the shape, and a
    // point where the boundary runs straight is not a vertex.
    assert_eq!(rings[0].points.len(), 8);
}

#[test]
fn a_hole_is_a_ring_of_its_own_wound_the_other_way() {
    let outer = [rect_poly(0, 0, 20, 20)];
    let inner = [rect_poly(5, 5, 15, 15)];

    let r = boolean_oct(&outer, &inner, BoolOp::Not).unwrap();

    let rings = r.rings();
    assert_eq!(rings.len(), 2);
    // One wound each way, so the signed areas have opposite signs.
    let signs: Vec<bool> = rings.iter().map(|p| p.area2() > 0).collect();
    assert!(signs.contains(&true) && signs.contains(&false), "{signs:?}");
}

#[test]
fn the_signed_areas_of_the_rings_add_up_to_the_area() {
    // The exact cross-check between the two results, and the reason the unit works out: the rings
    // are in doubled units, so twice a ring's signed area by the shoelace formula is already in
    // eighths of a square database unit. The two computations share no code - one sums trapezoids,
    // the other walks a stitched boundary - so agreement is evidence rather than tautology.
    let mut seed = 0xda3e_39cb_u64;
    let mut next = move |n: i64| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed % u64::try_from(n).unwrap()) as i64
    };

    for case in 0..60 {
        let op = [BoolOp::And, BoolOp::Or, BoolOp::Not, BoolOp::Xor][case % 4];
        let shape = |next: &mut dyn FnMut(i64) -> i64| {
            let (x, y, s) = (next(40), next(40), 2 + next(10));
            if next(2) == 0 {
                Polygon {
                    points: vec![
                        Point::new(x + s, y),
                        Point::new(x, y + s),
                        Point::new(x - s, y),
                        Point::new(x, y - s),
                    ],
                }
            } else {
                rect_poly(x, y, x + s, y + s)
            }
        };
        let a: Vec<Polygon> = (0..1 + next(3)).map(|_| shape(&mut next)).collect();
        let b: Vec<Polygon> = (0..1 + next(3)).map(|_| shape(&mut next)).collect();

        let r = boolean_oct(&a, &b, op).unwrap();

        let from_rings: i128 = r.rings().iter().map(Polygon::area2).sum();
        assert_eq!(
            from_rings,
            i128::try_from(r.area_eighths()).unwrap(),
            "case {case} with {op:?}: {} rings",
            r.rings().len()
        );
    }
}

#[test]
fn the_outline_agrees_with_the_rectilinear_engine_on_rectilinear_input() {
    // Same oracle again, on shape rather than on a number: the old engine's rings doubled are the
    // new engine's rings.
    let mut seed = 0x1f12_3bb5_u64;
    let mut next = move |n: i64| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed % u64::try_from(n).unwrap()) as i64
    };

    let normalise = |mut rings: Vec<Polygon>, scale: i64| {
        let mut out: Vec<Vec<Point>> = Vec::new();
        for p in &mut rings {
            let mut pts: Vec<Point> = p
                .points
                .iter()
                .map(|q| Point::new(q.x * scale, q.y * scale))
                .collect();
            pts.sort();
            out.push(pts);
        }
        out.sort();
        out
    };

    for case in 0..40 {
        let op = [BoolOp::And, BoolOp::Or, BoolOp::Not, BoolOp::Xor][case % 4];
        let mut a = Vec::new();
        let mut b = Vec::new();
        for (side, n) in [(&mut a, 1 + next(3)), (&mut b, 1 + next(3))] {
            for _ in 0..n {
                let (x, y) = (next(50), next(50));
                let (w, h) = (1 + next(25), 1 + next(25));
                side.push(rect_poly(x, y, x + w, y + h));
            }
        }

        let flat = boolean(&a, &b, op).unwrap();
        let oct = boolean_oct(&a, &b, op).unwrap();

        assert_eq!(
            normalise(oct.rings(), 1),
            normalise(flat.rings(), 2),
            "case {case} with {op:?}"
        );
    }
}

#[test]
fn two_diamonds_touching_at_a_point_pinch_the_boundary() {
    // A vertex where four diagonal edges meet, which is the only place the turn preference has
    // anything to decide: everywhere else the boundary has one way out and the preference cannot
    // be wrong. A mutation that mislabelled one of the eight directions survived the whole file
    // until this case existed.
    let a = [diamond(10)];
    let b = [Polygon {
        points: diamond(10)
            .points
            .iter()
            .map(|p| Point::new(p.x + 20, p.y))
            .collect(),
    }];

    let r = boolean_oct(&a, &b, BoolOp::Or).unwrap();

    // Two hundred each, touching only at (10, 0), so nothing is shared.
    assert_eq!(r.area_eighths(), 400 * 8);
    let from_rings: i128 = r.rings().iter().map(Polygon::area2).sum();
    assert_eq!(from_rings, i128::try_from(r.area_eighths()).unwrap());
    assert_eq!(
        r.perimeter(),
        Perimeter {
            orthogonal: 0,
            diagonal: 80 * 2
        }
    );
    // Two rings and not one figure of eight: hugging the leftmost turn at the pinch keeps the walk
    // inside the diamond it arrived in. The signed-area check above cannot tell the two apart,
    // because both give the same total, so the structure is asserted on its own.
    let mut areas: Vec<i128> = r.rings().iter().map(Polygon::area2).collect();
    areas.sort_unstable();
    assert_eq!(areas, vec![1600, 1600]);
    assert!(r.rings().iter().all(|p| p.points.len() == 4));
}

#[test]
fn a_diamond_and_a_square_meeting_at_a_corner_pinch_it_too() {
    // The same, with an orthogonal direction on one side of the pinch and a diagonal on the other,
    // so the preference has to order a turn between the two families.
    let a = [diamond(10)];
    let b = [rect_poly(10, 0, 20, 10)];

    let r = boolean_oct(&a, &b, BoolOp::Or).unwrap();

    assert_eq!(r.area_eighths(), (200 + 100) * 8);
    let from_rings: i128 = r.rings().iter().map(Polygon::area2).sum();
    assert_eq!(from_rings, i128::try_from(r.area_eighths()).unwrap());
}

#[test]
fn clipping_cuts_an_octilinear_region_to_a_box() {
    let r = boolean_oct(&[diamond(10)], &[], BoolOp::Or).unwrap();

    // The right half: the box takes x from zero, and a diamond is symmetric about it.
    let half = r.clipped(&Rect::from_points(Point::new(0, -10), Point::new(10, 10)));
    assert_eq!(half.area_eighths(), 100 * 8);

    // A box that holds the whole of it changes nothing.
    let all = r.clipped(&Rect::from_points(Point::new(-50, -50), Point::new(50, 50)));
    assert_eq!(all.area_eighths(), 200 * 8);

    // A box beside it leaves nothing.
    let none = r.clipped(&Rect::from_points(
        Point::new(100, 100),
        Point::new(200, 200),
    ));
    assert!(none.is_empty());

    // A box that cuts across the diagonals, which is where a clip of a trapezoid stops being one
    // trapezoid: the top corner alone, above y = 5. That is a diamond of half-diagonal five.
    let cap = r.clipped(&Rect::from_points(Point::new(-10, 5), Point::new(10, 10)));
    assert_eq!(cap.area_eighths(), 25 * 8);
}

#[test]
fn clipping_agrees_with_intersecting_the_box_as_an_operand() {
    // Two paths to the same answer that share only the sweep: one cuts the trapezoids of a result
    // to a box, the other hands the box to the engine as a second operand.
    let mut seed = 0xc2b2_ae35_u64;
    let mut next = move |n: i64| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed % u64::try_from(n).unwrap()) as i64
    };

    for case in 0..60 {
        let shapes: Vec<Polygon> = (0..1 + next(3))
            .map(|_| {
                let (x, y, s) = (next(40), next(40), 2 + next(12));
                if next(2) == 0 {
                    Polygon {
                        points: vec![
                            Point::new(x + s, y),
                            Point::new(x, y + s),
                            Point::new(x - s, y),
                            Point::new(x, y - s),
                        ],
                    }
                } else {
                    rect_poly(x, y, x + s, y + s)
                }
            })
            .collect();
        let (bx, by) = (next(40), next(40));
        let (bw, bh) = (1 + next(30), 1 + next(30));
        let box_ = Rect::from_points(Point::new(bx, by), Point::new(bx + bw, by + bh));

        let whole = boolean_oct(&shapes, &[], BoolOp::Or).unwrap();
        let as_operand =
            boolean_oct(&shapes, &[rect_poly(bx, by, bx + bw, by + bh)], BoolOp::And).unwrap();

        assert_eq!(
            whole.clipped(&box_).area_eighths(),
            as_operand.area_eighths(),
            "case {case} clipping to {box_:?}"
        );
    }
}

#[test]
fn a_clipped_region_still_closes_its_own_outline() {
    // Clipping makes trapezoids by cutting rather than by sweeping, so the invariant that holds
    // the sweep together is worth re-checking on the result: the rings must still add up.
    let r = boolean_oct(&[diamond(10)], &[diamond(14)], BoolOp::Xor).unwrap();
    let cut = r.clipped(&Rect::from_points(Point::new(-7, -3), Point::new(9, 11)));

    let from_rings: i128 = cut.rings().iter().map(Polygon::area2).sum();
    assert_eq!(from_rings, i128::try_from(cut.area_eighths()).unwrap());
}

#[test]
fn a_clipped_decomposition_is_non_empty_and_in_order() {
    // A clip makes trapezoids by cutting, so the sweep's own invariants are not inherited and have
    // to be re-checked. A mutation that kept the empty pieces survived until this test existed,
    // because every other check here reads an area and an empty trapezoid adds nothing to a sum.
    //
    // The order asserted is the weaker one the type promises. A clip splits the trapezoids of one
    // column at different abscissae - where a side of the box crosses a side of a trapezoid
    // depends on the trapezoid - so a shared left side no longer implies a shared right one.
    let mut seed = 0x7f4a_7c15_u64;
    let mut next = move |n: i64| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed % u64::try_from(n).unwrap()) as i64
    };

    for case in 0..40 {
        let shapes: Vec<Polygon> = (0..2 + next(3))
            .map(|_| {
                let (x, y, s) = (next(30), next(30), 2 + next(14));
                Polygon {
                    points: vec![
                        Point::new(x + s, y),
                        Point::new(x, y + s),
                        Point::new(x - s, y),
                        Point::new(x, y - s),
                    ],
                }
            })
            .collect();
        let (bx, by) = (next(30), next(30));
        let box_ = Rect::from_points(
            Point::new(bx, by),
            Point::new(bx + 1 + next(25), by + 1 + next(25)),
        );

        let cut = boolean_oct(&shapes, &[], BoolOp::Or)
            .unwrap()
            .clipped(&box_);

        let mut last: Option<&Trapezoid> = None;
        for t in cut.trapezoids() {
            assert!(t.x0 < t.x1, "case {case}: {t:?} has no width");
            assert_ne!(t.area_eighths(), 0, "case {case}: {t:?} is empty");
            assert!(
                t.lo0 <= t.hi0 && t.lo1 <= t.hi1,
                "case {case}: {t:?} is inverted"
            );
            if let Some(p) = last {
                assert!(
                    (p.x0, p.x1, p.lo0) <= (t.x0, t.x1, t.lo0),
                    "case {case}: {p:?} then {t:?} is out of order"
                );
            }
            last = Some(t);
        }
        // And the outline still closes, which is the check that spans both results.
        let from_rings: i128 = cut.rings().iter().map(Polygon::area2).sum();
        assert_eq!(
            from_rings,
            i128::try_from(cut.area_eighths()).unwrap(),
            "case {case}"
        );
    }
}

#[test]
fn a_box_on_an_odd_half_is_what_the_unit_is_for() {
    // The case half units exist for, which no fixture here reached until a review counted: a
    // region whose extreme is where two diagonals of *opposite* slope cross, which is at an odd
    // number of half units. Round each ordinate outward to an even number - that is, abandon the
    // half-unit contract - and every other test in this file still passes.
    //
    // `y >= x` cut by `x + y <= 9`: a wedge whose tip is at four and a half units.
    let rising = Polygon {
        points: vec![Point::new(0, 0), Point::new(9, 9), Point::new(0, 9)],
    };
    let falling = Polygon {
        points: vec![Point::new(0, 0), Point::new(9, 0), Point::new(0, 9)],
    };

    let r = boolean_oct(&[rising], &[falling], BoolOp::And).unwrap();

    assert_eq!(
        r.bbox_halves(),
        Some(Rect {
            min: Point::new(0, 0),
            max: Point::new(9, 18),
        })
    );

    // And below the origin, where rounding toward zero and rounding down are not the same.
    let rising = Polygon {
        points: vec![Point::new(-9, -9), Point::new(0, 0), Point::new(-9, 0)],
    };
    let falling = Polygon {
        points: vec![Point::new(-9, -9), Point::new(0, -9), Point::new(-9, 0)],
    };

    let r = boolean_oct(&[rising], &[falling], BoolOp::And).unwrap();

    assert_eq!(
        r.bbox_halves(),
        Some(Rect {
            min: Point::new(-18, -18),
            max: Point::new(-9, 0),
        })
    );
}

#[test]
fn a_diamonds_box_is_in_half_units() {
    // The box of a region whose vertices can sit at a half unit cannot be stated in whole ones
    // without rounding, so it is stated in halves like the outline and the perimeter are.
    let r = boolean_oct(&[diamond(10)], &[], BoolOp::Or).unwrap();

    assert_eq!(
        r.bbox_halves(),
        Some(Rect {
            min: Point::new(-20, -20),
            max: Point::new(20, 20),
        })
    );
}

#[test]
fn an_empty_region_has_no_box() {
    // Not a box of zero area at the origin, which would claim the region is somewhere.
    let r = boolean_oct(&[diamond(10)], &[diamond(10)], BoolOp::Xor).unwrap();

    assert!(r.is_empty());
    assert_eq!(r.bbox_halves(), None);
}

#[test]
fn the_box_is_the_rectilinear_box_doubled_on_rectilinear_input() {
    // The oracle again, on the box: the old engine's box doubled is the new engine's box.
    let mut seed = 0x6c0b_7d41_u64;
    let mut next = move |n: i64| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed % u64::try_from(n).unwrap()) as i64
    };

    for case in 0..40 {
        let op = [BoolOp::And, BoolOp::Or, BoolOp::Not, BoolOp::Xor][case % 4];
        let mut a = Vec::new();
        let mut b = Vec::new();
        for (side, n) in [(&mut a, 1 + next(3)), (&mut b, 1 + next(3))] {
            for _ in 0..n {
                let (x, y) = (next(60), next(60));
                let (w, h) = (1 + next(30), 1 + next(30));
                side.push(rect_poly(x, y, x + w, y + h));
            }
        }

        let flat = boolean(&a, &b, op).unwrap();
        let oct = boolean_oct(&a, &b, op).unwrap();

        let doubled = flat.bbox().map(|b| Rect {
            min: Point::new(2 * b.min.x, 2 * b.min.y),
            max: Point::new(2 * b.max.x, 2 * b.max.y),
        });
        assert_eq!(oct.bbox_halves(), doubled, "case {case} with {op:?}");
    }
}

#[test]
fn the_box_contains_every_trapezoid_of_a_region_that_is_not_rectilinear() {
    // The oracle above only reaches rectilinear input, where no coordinate is odd. This one holds
    // where the halves matter, by the definition of a bounding box rather than by an oracle.
    let mut seed = 0xb7e1_51c3_u64;
    let mut next = move |n: i64| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed % u64::try_from(n).unwrap()) as i64
    };

    // A corpus that does not reach the case it is for proves nothing, so the count is asserted
    // below rather than hoped for. A box on an *odd* half is the whole reason the unit is halves:
    // it is where two diagonals of opposite slope cross.
    let mut odd_sided = 0;
    for case in 0..40 {
        let op = [BoolOp::And, BoolOp::Or, BoolOp::Not, BoolOp::Xor][case % 4];
        let shape = |next: &mut dyn FnMut(i64) -> i64| {
            let (x, y, s) = (next(40), next(40), 2 + next(10));
            match next(3) {
                0 => Polygon {
                    points: vec![
                        Point::new(x + s, y),
                        Point::new(x, y + s),
                        Point::new(x - s, y),
                        Point::new(x, y - s),
                    ],
                },
                1 => wedge(x, y, s),
                _ => rect_poly(x, y, x + s, y + s),
            }
        };
        let a: Vec<Polygon> = (0..1 + next(3)).map(|_| shape(&mut next)).collect();
        let b: Vec<Polygon> = (0..1 + next(3)).map(|_| shape(&mut next)).collect();

        let r = boolean_oct(&a, &b, op).unwrap();
        let Some(box_) = r.bbox_halves() else {
            assert!(r.is_empty(), "case {case}: a region with area and no box");
            continue;
        };
        odd_sided += usize::from(
            [box_.min.x, box_.min.y, box_.max.x, box_.max.y]
                .iter()
                .any(|v| v % 2 != 0),
        );

        // Contains every corner, and is tight: each of its four sides is touched.
        let mut touched = [false; 4];
        for t in r.trapezoids() {
            for (x, lo, hi) in [(t.x0, t.lo0, t.hi0), (t.x1, t.lo1, t.hi1)] {
                assert!(box_.min.x <= x && x <= box_.max.x, "case {case}: x {x}");
                assert!(
                    box_.min.y <= lo && hi <= box_.max.y,
                    "case {case}: y {lo}..{hi}"
                );
                touched[0] |= x == box_.min.x;
                touched[1] |= x == box_.max.x;
                touched[2] |= lo == box_.min.y;
                touched[3] |= hi == box_.max.y;
            }
        }
        assert_eq!(touched, [true; 4], "case {case}: the box is not tight");
    }
    assert!(
        odd_sided > 0,
        "no case put a side of the box on an odd half unit, so this corpus never tested halves"
    );
}

#[test]
fn a_coordinate_past_what_doubling_can_hold_is_refused_and_not_wrapped() {
    // The rectilinear engine answers here; this one cannot, because it holds twice every
    // coordinate and compares intercepts built from them. A refusal naming the polygon, never a
    // wrapped sum - which in a release build is not a crash but a wrong ordering of a slab's
    // lines, and so a wrong area.
    let far = MAX_OCT_COORD + 1;
    let out_of_range = rect_poly(far - 10, 0, far, 10);

    assert!(
        boolean(std::slice::from_ref(&out_of_range), &[], BoolOp::Or).is_ok(),
        "the rectilinear engine has no such bound and should still take it"
    );

    let e = boolean_oct(&[rect_poly(0, 0, 1, 1)], &[out_of_range], BoolOp::Or).unwrap_err();

    assert_eq!(
        e,
        BooleanError::CoordinateOutOfRange {
            operand: 1,
            polygon: 0
        }
    );
    assert!(e.to_string().contains("doubled"), "{e}");
}

#[test]
fn a_coordinate_at_the_bound_is_taken_exactly() {
    // The bound is inclusive, and the worst case for it is not a corner but a diagonal: the
    // largest intercept an operand can make is `2 * (y - m * x)` with both coordinates at the
    // bound and opposite in sign, which is four times the bound.
    let b = MAX_OCT_COORD;
    let (cx, cy) = (b - 10, -(b - 10));
    let diagonal = Polygon {
        points: vec![
            Point::new(cx + 10, cy),
            Point::new(cx, cy + 10),
            Point::new(cx - 10, cy),
            Point::new(cx, cy - 10),
        ],
    };

    let r = boolean_oct(&[diagonal], &[], BoolOp::Or).unwrap();

    // Two half-diagonals of ten, wherever it sits.
    assert_eq!(r.area_eighths(), 200 * 8);
    assert_eq!(
        r.bbox_halves(),
        Some(Rect {
            min: Point::new(2 * (cx - 10), 2 * (cy - 10)),
            max: Point::new(2 * (cx + 10), 2 * (cy + 10)),
        })
    );
    // And a square with a corner on the bound in both axes.
    let corner = boolean_oct(&[rect_poly(b - 10, b - 10, b, b)], &[], BoolOp::Or).unwrap();
    assert_eq!(corner.area_eighths(), 100 * 8);
}

#[test]
fn a_box_reaches_an_extreme_that_only_a_right_hand_side_touches() {
    // A trapezoid's right side can hold an extreme on its own. Where a region's lowest point is
    // also its rightmost, no trapezoid starts there, so nothing reads that ordinate as a left-hand
    // one; reading only the left-hand ordinates - which is what the sorted order would let a
    // reader do for the abscissae - would miss it. Four shapes, because the first trapezoid is
    // read apart from the rest: a lone wedge tests that one and a square beside a wedge the rest.
    let down = Polygon {
        points: vec![Point::new(0, 0), Point::new(10, 0), Point::new(10, -10)],
    };
    let up = Polygon {
        points: vec![Point::new(0, 0), Point::new(10, 0), Point::new(10, 10)],
    };
    let down_at_ten = Polygon {
        points: vec![Point::new(10, 0), Point::new(20, 0), Point::new(20, -10)],
    };
    let up_at_ten = Polygon {
        points: vec![Point::new(10, 10), Point::new(20, 20), Point::new(20, 10)],
    };

    for (what, operands, want) in [
        (
            "a lone wedge falling to the right",
            vec![down.clone()],
            (0, -20, 20, 0),
        ),
        (
            "a lone wedge rising to the right",
            vec![up.clone()],
            (0, 0, 20, 20),
        ),
        (
            "a square beside a wedge falling to the right",
            vec![rect_poly(0, 0, 10, 10), down_at_ten],
            (0, -20, 40, 20),
        ),
        (
            "a square beside a wedge rising to the right",
            vec![rect_poly(0, 0, 10, 10), up_at_ten],
            (0, 0, 40, 40),
        ),
    ] {
        let r = boolean_oct(&operands, &[], BoolOp::Or).unwrap();

        assert_eq!(
            r.bbox_halves(),
            Some(Rect {
                min: Point::new(want.0, want.1),
                max: Point::new(want.2, want.3),
            }),
            "{what}: {:?}",
            r.trapezoids()
        );
    }
}

// ---------------------------------------------------------------------------------------
// The opening: the one step the engine could not take.
// ---------------------------------------------------------------------------------------

/// Twice the signed area of a ring, which for a ring in half units is already in eighths.
fn rings_area(r: &rectilis_geom::OctRegion) -> i128 {
    r.rings().iter().map(Polygon::area2).sum()
}

#[test]
fn a_shape_wider_than_the_rule_comes_back_whole() {
    // Shrinking and growing a box are inverse, so a rectangle the rule cannot thin is returned
    // exactly as it was. Three units across against a rule of one, which takes one off each side.
    let r = boolean_oct(&[rect_poly(0, 0, 100, 3)], &[], BoolOp::Or).unwrap();

    let opened = r.opened(1);

    assert_eq!(opened.area_eighths(), 100 * 3 * 8);
    assert_eq!(opened.bbox_halves(), r.bbox_halves());
    assert_eq!(opened.perimeter(), r.perimeter());
}

#[test]
fn a_strip_the_width_of_the_rule_is_gone() {
    // `by` comes off each side, so what survives is what is more than `2 * by` across and a part
    // exactly that wide goes with the rest - however much area it holds, which is the whole point
    // of a sliver rule.
    let strip = boolean_oct(&[rect_poly(0, 0, 10_000, 2)], &[], BoolOp::Or).unwrap();

    assert_eq!(strip.area_eighths(), 10_000 * 2 * 8);
    assert!(
        strip.opened(1).is_empty(),
        "{:?}",
        strip.opened(1).trapezoids()
    );
}

#[test]
fn a_diamond_opened_loses_its_tips_and_keeps_its_middle() {
    // Worth one exact figure, because it is the case no rectilinear engine can check. Eroding
    // `|x| + |y| <= 10` by a box of reach two leaves `|x| + |y| <= 6`, since the worst corner of
    // the box adds two to each term. Growing that back by the box gives the octagon
    // `|x| <= 8, |y| <= 8, |x| + |y| <= 10`: a sixteen by sixteen square less four corner
    // triangles with legs of six, so `256 - 4 * 18`, which is 184.
    let r = boolean_oct(&[diamond(10)], &[], BoolOp::Or).unwrap();

    let opened = r.opened(2);

    assert_eq!(opened.area_eighths(), 184 * 8);
    // Eight corners and no more, so the tips really were cut rather than rounded off somewhere.
    assert_eq!(opened.rings().len(), 1);
    assert_eq!(opened.rings()[0].points.len(), 8);
    // And the two computations still agree, which is the check that shares no code.
    assert_eq!(
        rings_area(&opened),
        i128::try_from(opened.area_eighths()).unwrap()
    );
}

#[test]
fn the_octilinear_opening_agrees_with_the_rectilinear_one_on_rectilinear_input() {
    // The oracle that has paid four times already, on the fifth contract. `opened` is built from
    // `grown` and `shrunk`, so this holds all three of them at once.
    let mut seed = 0x2ab4_91c7_u64;
    let mut next = move |n: i64| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed % u64::try_from(n).unwrap()) as i64
    };

    for case in 0..40 {
        let op = [BoolOp::And, BoolOp::Or, BoolOp::Not, BoolOp::Xor][case % 4];
        let by = 1 + u64::try_from(next(4)).unwrap();
        let mut a = Vec::new();
        let mut b = Vec::new();
        for (side, n) in [(&mut a, 1 + next(3)), (&mut b, 1 + next(3))] {
            for _ in 0..n {
                let (x, y) = (next(60), next(60));
                let (w, h) = (1 + next(30), 1 + next(30));
                side.push(rect_poly(x, y, x + w, y + h));
            }
        }

        let flat = boolean(&a, &b, op).unwrap().opened(by);
        let oct = boolean_oct(&a, &b, op).unwrap().opened(by);

        assert_eq!(
            oct.area_eighths(),
            flat.area() * 8,
            "case {case} with {op:?} opened by {by}"
        );
        // And on shape, not only on area: the old engine's outline doubled is the new one's.
        let mut want: Vec<Vec<(i64, i64)>> = flat
            .rings()
            .iter()
            .map(|r| r.points.iter().map(|p| (2 * p.x, 2 * p.y)).collect())
            .collect();
        let mut got: Vec<Vec<(i64, i64)>> = oct
            .rings()
            .iter()
            .map(|r| r.points.iter().map(|p| (p.x, p.y)).collect())
            .collect();
        for ring in want.iter_mut().chain(got.iter_mut()) {
            ring.sort_unstable();
        }
        want.sort_unstable();
        got.sort_unstable();
        assert_eq!(
            got, want,
            "case {case} with {op:?} opened by {by}: the outlines differ"
        );
    }
}

#[test]
fn an_opening_is_inside_what_it_opens_and_is_already_open() {
    // Two properties the rectilinear engine's tests rest on, held here where no oracle reaches:
    // an opening only ever takes area away, and opening something twice is opening it once. Both
    // are checked on geometry at forty-five degrees, which is the half an oracle cannot see.
    let mut seed = 0x7fd1_2b65_u64;
    let mut next = move |n: i64| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed % u64::try_from(n).unwrap()) as i64
    };

    for case in 0..40 {
        let op = [BoolOp::And, BoolOp::Or, BoolOp::Not, BoolOp::Xor][case % 4];
        let by = 1 + u64::try_from(next(3)).unwrap();
        let shape = |next: &mut dyn FnMut(i64) -> i64| {
            let (x, y, s) = (next(50), next(50), 4 + next(14));
            if next(2) == 0 {
                Polygon {
                    points: vec![
                        Point::new(x + s, y),
                        Point::new(x, y + s),
                        Point::new(x - s, y),
                        Point::new(x, y - s),
                    ],
                }
            } else {
                rect_poly(x, y, x + s, y + s)
            }
        };
        let a: Vec<Polygon> = (0..1 + next(3)).map(|_| shape(&mut next)).collect();
        let b: Vec<Polygon> = (0..1 + next(3)).map(|_| shape(&mut next)).collect();

        let r = boolean_oct(&a, &b, op).unwrap();
        let opened = r.opened(by);

        assert!(
            opened.without(&r).is_empty(),
            "case {case} with {op:?} opened by {by}: the opening left the region"
        );
        assert!(
            opened.area_eighths() <= r.area_eighths(),
            "case {case}: opening added area"
        );
        let twice = opened.opened(by);
        assert_eq!(
            twice.area_eighths(),
            opened.area_eighths(),
            "case {case} with {op:?} by {by}: opening twice is not opening once"
        );
        assert_eq!(twice.perimeter(), opened.perimeter(), "case {case}");
        // The outline still closes the area it reports, after all of that.
        assert_eq!(
            rings_area(&opened),
            i128::try_from(opened.area_eighths()).unwrap(),
            "case {case}"
        );
    }
}

#[test]
fn every_sloped_side_of_every_result_has_an_even_intercept() {
    // The invariant the whole scheme rests on, held from outside the engine, where it can fail.
    //
    // A result of the sweep is fed back in as an operand by `grown`, `shrunk` and `without`, and
    // those operands are already in half units, so the doubling that makes every intercept even
    // does not happen on the way in. If a sloped side's intercept were ever odd, two diagonals of
    // opposite slope could cross at a quarter unit - which half units cannot hold, and the engine
    // would be wrong rather than refusing. Horizontal sides are unconstrained: a horizontal only
    // ever meets a diagonal, and it meets it at an integer whatever its own height.
    let mut seed = 0xc41d_7ae9_u64;
    let mut next = move |n: i64| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed % u64::try_from(n).unwrap()) as i64
    };

    let even_intercepts = |r: &rectilis_geom::OctRegion, what: &str| {
        for t in r.trapezoids() {
            for (y0, y1) in [(t.lo0, t.lo1), (t.hi0, t.hi1)] {
                let m = (y1 - y0) / (t.x1 - t.x0);
                assert!(
                    m == -1 || m == 0 || m == 1,
                    "{what}: a side of slope {m} is not octilinear"
                );
                if m != 0 {
                    assert_eq!(
                        (y0 - m * t.x0).rem_euclid(2),
                        0,
                        "{what}: a sloped side has an odd intercept, {t:?}"
                    );
                }
            }
        }
    };

    for case in 0..40 {
        let op = [BoolOp::And, BoolOp::Or, BoolOp::Not, BoolOp::Xor][case % 4];
        let by = 1 + u64::try_from(next(3)).unwrap();
        let shape = |next: &mut dyn FnMut(i64) -> i64| {
            let (x, y, s) = (next(50), next(50), 3 + next(12));
            if next(2) == 0 {
                Polygon {
                    points: vec![
                        Point::new(x + s, y),
                        Point::new(x, y + s),
                        Point::new(x - s, y),
                        Point::new(x, y - s),
                    ],
                }
            } else {
                rect_poly(x, y, x + s, y + s)
            }
        };
        let a: Vec<Polygon> = (0..1 + next(3)).map(|_| shape(&mut next)).collect();
        let b: Vec<Polygon> = (0..1 + next(3)).map(|_| shape(&mut next)).collect();

        let r = boolean_oct(&a, &b, op).unwrap();
        even_intercepts(&r, &format!("case {case}: the result"));
        even_intercepts(&r.grown(by), &format!("case {case}: grown"));
        even_intercepts(&r.shrunk(by), &format!("case {case}: shrunk"));
        even_intercepts(&r.opened(by), &format!("case {case}: opened"));
        even_intercepts(
            &r.clipped(&Rect {
                min: Point::new(10, 10),
                max: Point::new(40, 40),
            }),
            &format!("case {case}: clipped"),
        );
    }
}

#[test]
fn opening_by_nothing_is_the_region_itself() {
    // A rule of zero is no rule, which is what the diff's default sliver means.
    let r = boolean_oct(&[diamond(10)], &[], BoolOp::Or).unwrap();

    assert_eq!(r.opened(0), r);
    assert_eq!(r.grown(0), r);
    assert_eq!(r.shrunk(0), r);
}

#[test]
fn growing_an_empty_region_leaves_it_empty() {
    // Nothing grown is nothing: there is no seed to grow from, and a box of reach does not become
    // a shape on its own.
    let empty = boolean_oct(&[diamond(10)], &[diamond(10)], BoolOp::Xor).unwrap();

    assert!(empty.is_empty());
    assert!(empty.grown(5).is_empty());
    assert!(empty.shrunk(5).is_empty());
    assert!(empty.opened(5).is_empty());
}

#[test]
fn a_box_wider_than_the_engine_can_hold_cuts_nothing_and_does_not_overflow() {
    // A box is a question about the geometry, not geometry itself, so a caller may ask about one
    // wider than any operand may be - and doubling such a box left `i64`, which aborted where the
    // rectilinear engine answered. It is clamped now, which changes no answer: the part of a box
    // beyond what an operand may reach holds nothing to cut.
    let r = boolean_oct(&[diamond(10)], &[], BoolOp::Or).unwrap();
    let everything = Rect {
        min: Point::new(i64::MIN / 2, i64::MIN / 2),
        max: Point::new(i64::MAX / 2, i64::MAX / 2),
    };

    assert_eq!(r.clipped(&everything).area_eighths(), r.area_eighths());

    // The rectilinear engine takes the same box, which is the symmetry that was missing.
    let square = boolean(&[rect_poly(0, 0, 10, 10)], &[], BoolOp::Or).unwrap();
    assert_eq!(square.clipped(&everything).area(), square.area());

    // A box wholly beyond the range cuts everything away rather than keeping everything.
    let beyond = Rect {
        min: Point::new(MAX_OCT_COORD, MAX_OCT_COORD),
        max: Point::new(i64::MAX / 2, i64::MAX / 2),
    };
    assert!(r.clipped(&beyond).is_empty());
}

// ---------------------------------------------------------------------------------------
// The three rules, on geometry no rectilinear engine can hold.
// ---------------------------------------------------------------------------------------

#[test]
fn a_diamond_is_narrow_at_its_tips_however_wide_it_is_across_the_middle() {
    // The rule no rectilinear engine can answer on this shape, and the answer is not a surprise
    // once seen. The largest axis-aligned square inside `|x| + |y| <= 10` has side 10: its corners
    // sit at `(+-5, +-5)`, where `|x| + |y|` is exactly 10. So a box of side 9 fits with room to
    // move, a box of side 10 fits in one position only - a point, of no area - and anything wider
    // does not fit at all.
    //
    // `at_least_wide(w)` uses a box of side `w - 1`, so the rule holds somewhere up to `w = 10`
    // and nowhere at `w = 11`.
    let r = boolean_oct(&[diamond(10)], &[], BoolOp::Or).unwrap();

    assert!(!r.at_least_wide(10).is_empty(), "a box of side 9 fits");
    assert!(
        r.at_least_wide(11).is_empty(),
        "a box of side 10 fits in one position, which has no area"
    );

    // And the rule's own answer: what is narrower than ten is the four tips, and the tips plus
    // the middle are the whole diamond.
    let narrow = r.narrower_than(10);
    let wide = r.at_least_wide(10);
    assert!(!narrow.is_empty());
    assert_eq!(
        narrow.area_eighths() + wide.area_eighths(),
        r.area_eighths(),
        "the parts a box fits in and the parts it does not should be the whole"
    );
    assert!(narrow.without(&r).is_empty(), "the rule left the region");
    // The four tips, as four rings.
    assert_eq!(narrow.rings().len(), 4, "{:?}", narrow.rings().len());
}

#[test]
fn a_width_rule_of_nothing_is_no_rule() {
    let r = boolean_oct(&[diamond(10)], &[], BoolOp::Or).unwrap();

    for width in [0, 1] {
        assert_eq!(r.at_least_wide(width), r, "width {width}");
        assert!(r.narrower_than(width).is_empty(), "width {width}");
    }
    assert!(
        r.gaps_narrower_than(
            1,
            &Rect {
                min: Point::new(-20, -20),
                max: Point::new(20, 20),
            }
        )
        .expect("a box inside the range")
        .is_empty()
    );
}

#[test]
fn the_three_rules_agree_with_the_rectilinear_engine_on_rectilinear_input() {
    // The oracle that has paid for itself six times now, on the three rules together.
    let mut seed = 0x9c2e_41b7_u64;
    let mut next = move |n: i64| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed % u64::try_from(n).unwrap()) as i64
    };

    for case in 0..40 {
        let op = [BoolOp::And, BoolOp::Or, BoolOp::Not, BoolOp::Xor][case % 4];
        let rule = 2 + u64::try_from(next(9)).unwrap();
        let mut a = Vec::new();
        let mut b = Vec::new();
        for (side, n) in [(&mut a, 1 + next(3)), (&mut b, 1 + next(3))] {
            for _ in 0..n {
                let (x, y) = (next(60), next(60));
                let (w, h) = (1 + next(30), 1 + next(30));
                side.push(rect_poly(x, y, x + w, y + h));
            }
        }
        let within = Rect {
            min: Point::new(-10, -10),
            max: Point::new(100, 100),
        };

        let flat = boolean(&a, &b, op).unwrap();
        let oct = boolean_oct(&a, &b, op).unwrap();

        assert_eq!(
            oct.at_least_wide(rule).area_eighths(),
            flat.at_least_wide(rule).area() * 8,
            "case {case} with {op:?}: at_least_wide({rule})"
        );
        assert_eq!(
            oct.narrower_than(rule).area_eighths(),
            flat.narrower_than(rule).area() * 8,
            "case {case} with {op:?}: narrower_than({rule})"
        );
        assert_eq!(
            oct.gaps_narrower_than(rule, &within)
                .expect("a box inside the range")
                .area_eighths(),
            flat.gaps_narrower_than(rule, within).area() * 8,
            "case {case} with {op:?}: gaps_narrower_than({rule})"
        );
        // Enclosure, with the second operand as the thing that must enclose the first.
        let (inner_flat, inner_oct) = (
            boolean(&a, &[], BoolOp::Or).unwrap(),
            boolean_oct(&a, &[], BoolOp::Or).unwrap(),
        );
        let (outer_flat, outer_oct) = (
            boolean(&b, &[], BoolOp::Or).unwrap(),
            boolean_oct(&b, &[], BoolOp::Or).unwrap(),
        );
        assert_eq!(
            inner_oct.not_enclosed_by(&outer_oct, rule).area_eighths(),
            inner_flat.not_enclosed_by(&outer_flat, rule).area() * 8,
            "case {case}: not_enclosed_by({rule})"
        );
    }
}

#[test]
fn a_rule_leaves_the_region_it_judges_and_its_two_halves_are_the_whole() {
    // Two properties no oracle reaches, on mixed octilinear input: a width rule answers inside the
    // region it was asked about, and what fits plus what does not is all of it.
    let mut seed = 0x31b7_ca05_u64;
    let mut next = move |n: i64| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed % u64::try_from(n).unwrap()) as i64
    };

    for case in 0..40 {
        let op = [BoolOp::And, BoolOp::Or, BoolOp::Not, BoolOp::Xor][case % 4];
        let rule = 2 + u64::try_from(next(7)).unwrap();
        let shape = |next: &mut dyn FnMut(i64) -> i64| {
            let (x, y, s) = (next(50), next(50), 4 + next(14));
            match next(3) {
                0 => Polygon {
                    points: vec![
                        Point::new(x + s, y),
                        Point::new(x, y + s),
                        Point::new(x - s, y),
                        Point::new(x, y - s),
                    ],
                },
                1 => wedge(x, y, s),
                _ => rect_poly(x, y, x + s, y + s),
            }
        };
        let a: Vec<Polygon> = (0..1 + next(3)).map(|_| shape(&mut next)).collect();
        let b: Vec<Polygon> = (0..1 + next(3)).map(|_| shape(&mut next)).collect();

        let r = boolean_oct(&a, &b, op).unwrap();
        let wide = r.at_least_wide(rule);
        let narrow = r.narrower_than(rule);

        assert!(
            wide.without(&r).is_empty(),
            "case {case} with {op:?}: at_least_wide({rule}) left the region"
        );
        assert!(
            narrow.without(&r).is_empty(),
            "case {case} with {op:?}: narrower_than({rule}) left the region"
        );
        assert_eq!(
            wide.area_eighths() + narrow.area_eighths(),
            r.area_eighths(),
            "case {case} with {op:?} at {rule}: the two halves are not the whole"
        );
        // And a region wide enough everywhere breaks no width rule.
        assert!(
            r.at_least_wide(rule).narrower_than(rule).is_empty(),
            "case {case}: what a box fits in is narrower than the box somewhere"
        );
    }
}

#[test]
fn a_translation_changes_no_area_and_no_boundary() {
    // The one transform of an octilinear region that is exact. A right-angle turn is not: a
    // decomposition into trapezoids with *vertical* sides is not one when the sides are
    // horizontal, so it would have to be re-swept, and that is not here.
    let r = boolean_oct(&[diamond(10)], &[rect_poly(0, 0, 5, 5)], BoolOp::Xor).unwrap();

    let moved = r
        .translated(Point::new(1_000, -7))
        .expect("a thousand units is well inside the range");

    assert_eq!(moved.area_eighths(), r.area_eighths());
    assert_eq!(moved.perimeter(), r.perimeter());
    assert_eq!(moved.trapezoids().len(), r.trapezoids().len());
    let (was, now) = (r.bbox_halves().unwrap(), moved.bbox_halves().unwrap());
    assert_eq!(now.min.x - was.min.x, 2_000);
    assert_eq!(now.min.y - was.min.y, -14);
    // Back again is where it started, to the trapezoid.
    assert_eq!(moved.translated(Point::new(-1_000, 7)), Some(r));
}

#[test]
fn every_sloped_side_of_every_rule_has_an_even_intercept_too() {
    // The invariant the half-unit sweep rests on, over the results the rules produce. Each of them
    // feeds a result of the engine back in as an operand, so each is a place it could be broken.
    let mut seed = 0x5bd3_90ae_u64;
    let mut next = move |n: i64| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed % u64::try_from(n).unwrap()) as i64
    };

    let even_intercepts = |r: &rectilis_geom::OctRegion, what: &str| {
        for t in r.trapezoids() {
            for (y0, y1) in [(t.lo0, t.lo1), (t.hi0, t.hi1)] {
                let m = (y1 - y0) / (t.x1 - t.x0);
                assert!(m == -1 || m == 0 || m == 1, "{what}: slope {m}");
                if m != 0 {
                    assert_eq!(
                        (y0 - m * t.x0).rem_euclid(2),
                        0,
                        "{what}: a sloped side has an odd intercept, {t:?}"
                    );
                }
            }
        }
    };

    let within = Rect {
        min: Point::new(-20, -20),
        max: Point::new(80, 80),
    };
    for case in 0..30 {
        let op = [BoolOp::And, BoolOp::Or, BoolOp::Not, BoolOp::Xor][case % 4];
        let rule = 2 + u64::try_from(next(7)).unwrap();
        let shape = |next: &mut dyn FnMut(i64) -> i64| {
            let (x, y, s) = (next(50), next(50), 3 + next(12));
            match next(3) {
                0 => Polygon {
                    points: vec![
                        Point::new(x + s, y),
                        Point::new(x, y + s),
                        Point::new(x - s, y),
                        Point::new(x, y - s),
                    ],
                },
                1 => wedge(x, y, s),
                _ => rect_poly(x, y, x + s, y + s),
            }
        };
        let a: Vec<Polygon> = (0..1 + next(3)).map(|_| shape(&mut next)).collect();
        let b: Vec<Polygon> = (0..1 + next(3)).map(|_| shape(&mut next)).collect();

        let r = boolean_oct(&a, &b, op).unwrap();
        let other = boolean_oct(&b, &[], BoolOp::Or).unwrap();
        even_intercepts(
            &r.at_least_wide(rule),
            &format!("case {case}: at_least_wide"),
        );
        even_intercepts(
            &r.narrower_than(rule),
            &format!("case {case}: narrower_than"),
        );
        even_intercepts(
            &r.gaps_narrower_than(rule, &within)
                .expect("a box inside the range"),
            &format!("case {case}: gaps_narrower_than"),
        );
        even_intercepts(
            &r.not_enclosed_by(&other, rule),
            &format!("case {case}: not_enclosed_by"),
        );
        even_intercepts(
            &r.translated(Point::new(7, -3)).expect("inside the range"),
            &format!("case {case}: translated"),
        );
    }
}

#[test]
fn a_translation_that_would_leave_the_range_is_refused_rather_than_made() {
    // The one operation here that could *manufacture* an operand the engine refuses to be given.
    // Two translations by legal offsets used to put a legal region at twice the bound, after which
    // the next operation overflowed - a panic in debug, and in release the wrong slab ordering and
    // wrong area the bound exists to prevent. A review found it; nothing here had moved a region
    // by more than a thousand units.
    let r = boolean_oct(&[diamond(10)], &[], BoolOp::Or).unwrap();

    // One step that lands inside the bound is fine; the step that would double it is refused.
    let far = r
        .translated(Point::new(MAX_OCT_COORD - 20, MAX_OCT_COORD - 20))
        .expect("the bound itself is reachable");
    assert_eq!(far.area_eighths(), r.area_eighths());
    assert_eq!(
        far.translated(Point::new(MAX_OCT_COORD, MAX_OCT_COORD)),
        None
    );

    // And an offset past the bound is refused on its own account.
    assert_eq!(r.translated(Point::new(MAX_OCT_COORD + 1, 0)), None);
    assert_eq!(r.translated(Point::new(0, i64::MIN)), None);

    // What survives the refusal is still usable, which is the point of refusing rather than
    // clamping: the next operation would have overflowed on what the old code handed back.
    assert!(far.grown(1).area_eighths() > far.area_eighths());
}

#[test]
fn a_universe_the_engine_cannot_hold_is_refused_rather_than_narrowed() {
    // `clipped` clamps its box, because there a box only *selects* geometry and narrowing it to a
    // bound no trapezoid exceeds changes nothing. The spacing rule's box **is** the universe, so
    // narrowing it invents a gap at the new edge - a review measured six thousand square units of
    // spacing violation that the caller's own box did not contain. A false violation is the worst
    // answer a rule can give, so the question is refused instead.
    let r = boolean_oct(
        &[rect_poly(-1_000, -1_000, MAX_OCT_COORD - 3, 1_000)],
        &[],
        BoolOp::Or,
    )
    .unwrap();
    let past = Rect {
        min: Point::new(-2_000, -2_000),
        max: Point::new(i64::MAX / 4, 2_000),
    };

    assert_eq!(r.gaps_narrower_than(5, &past), None);

    // A box inside the range is answered, and this one really does leave a gap of three at its
    // edge - which is the violation the clamp used to invent out of a box that had none.
    let inside = Rect {
        min: Point::new(-2_000, -2_000),
        max: Point::new(MAX_OCT_COORD, 2_000),
    };
    let found = r
        .gaps_narrower_than(5, &inside)
        .expect("a box inside the range");
    assert!(!found.is_empty(), "a gap of three is narrower than five");
}

#[test]
fn a_window_of_no_area_asks_about_nothing_rather_than_panicking() {
    // A degenerate or inverted window is a normal thing for a tiled walk to ask about, and
    // `i64::clamp` panics when its bounds are the wrong way round. A review found it through the
    // spacing rule, which is the second public door to the same clamp.
    let r = boolean_oct(&[diamond(10)], &[], BoolOp::Or).unwrap();

    for window in [
        Rect {
            min: Point::new(-5, 20),
            max: Point::new(20, -5),
        },
        Rect {
            min: Point::new(5, 5),
            max: Point::new(5, 5),
        },
        Rect {
            min: Point::new(20, -5),
            max: Point::new(-5, 20),
        },
    ] {
        assert!(r.clipped(&window).is_empty(), "clipped to {window:?}");
        assert!(
            r.gaps_narrower_than(5, &window)
                .expect("a box inside the range")
                .is_empty(),
            "gaps inside {window:?}"
        );
    }
}

#[test]
fn the_whole_world_as_a_universe_is_answered_and_not_refused() {
    // `Rect { i64::MIN ..= i64::MAX }` is how a caller says "no edge", and refusing it because its
    // coordinates are past what the engine can hold doubled would be a regression rather than a
    // tightening: both engines answer it correctly, because the geometry is nowhere near the
    // bound. A first attempt at the fix above refused it, and a review caught that.
    //
    // The clamp is only visible within `space - 1` of a side it moved, so a region far from the
    // moved side is answered - and this one is as far as it is possible to be.
    let pair = [rect_poly(0, 0, 10, 10), rect_poly(13, 0, 23, 10)];
    let oct = boolean_oct(&pair, &[], BoolOp::Or).unwrap();
    let flat = boolean(&pair, &[], BoolOp::Or).unwrap();
    let no_edge = Rect {
        min: Point::new(i64::MIN, i64::MIN),
        max: Point::new(i64::MAX, i64::MAX),
    };

    let found = oct
        .gaps_narrower_than(4, &no_edge)
        .expect("the whole world is a question, not an error");

    // The gap of three between the two squares is narrower than four, and it is the only one: the
    // world beyond them is infinite in every direction.
    assert_eq!(
        found.area_eighths(),
        flat.gaps_narrower_than(4, no_edge).area() * 8
    );
    assert!(!found.is_empty(), "the gap of three should be reported");
    // And a rule of three does not report a gap of three.
    assert!(
        oct.gaps_narrower_than(3, &no_edge)
            .expect("the whole world again")
            .is_empty()
    );
}

#[test]
fn a_universe_thinner_than_the_rule_is_refused_however_far_the_region_is_from_the_clamp() {
    // The hole in the first version of the clamp's condition, which a review found. Clearing every
    // moved side by `space - 1` makes the strip beside it pure gap - but whether a box of side
    // `space - 1` *fits* in that strip is a question about the universe's extent in the
    // *perpendicular* axis, which the region's position says nothing about. A universe thinner
    // than the rule is narrow everywhere, so the strip is reported in both universes, and the two
    // reports differ exactly where the universes do.
    //
    // Here the region clears the moved side by about 2^60 and the window is three units across in
    // `y`, against a rule of five. The first condition accepted the clamp; seven eighths of the
    // reported violation went with it.
    let r = boolean_oct(&[rect_poly(-1_000, 0, -500, 3)], &[], BoolOp::Or).unwrap();
    let thin = Rect {
        min: Point::new(-2_000, 0),
        max: Point::new(i64::MAX, 3),
    };

    assert_eq!(r.gaps_narrower_than(5, &thin), None);

    // The same window, wide enough in `y`: the strip beside the clamped side is wider than the
    // rule in both universes, so it is reported in neither and the clamp is invisible.
    let wide = Rect {
        min: Point::new(-2_000, 0),
        max: Point::new(i64::MAX, 40),
    };
    let flat = boolean(&[rect_poly(-1_000, 0, -500, 3)], &[], BoolOp::Or).unwrap();
    assert_eq!(
        r.gaps_narrower_than(5, &wide)
            .expect("wide enough for the clamp to be invisible")
            .area_eighths(),
        flat.gaps_narrower_than(5, wide).area() * 8
    );
}

#[test]
fn the_clamps_two_conditions_are_tested_at_their_own_boundary() {
    // Both are `>=` comparisons against `space - 1`, so both are worth a case either side of it.
    // `space` is 5 here, so `space - 1` is 4.
    let region = rect_poly(-1_000, 0, -500, 100);
    let r = boolean_oct(&[region], &[], BoolOp::Or).unwrap();

    // (b), the universe's own extent: four across in `y` is exactly the rule and is accepted;
    // three is not. Both windows reach past the bound in `x`, so the clamp really does move a side.
    for (height, accepted) in [(4, true), (3, false)] {
        let window = Rect {
            min: Point::new(-2_000, 0),
            max: Point::new(i64::MAX, height),
        };
        assert_eq!(
            r.gaps_narrower_than(5, &window).is_some(),
            accepted,
            "a universe {height} across against a rule of five"
        );
    }

    // (a), the region's clearance from the moved side. The region's right edge is at -500, so a
    // window clamped to `MAX_OCT_COORD` clears it by far more than four; one clamped down to just
    // beside the region does not. The second window is built so the clamp lands four units past
    // the region, then three.
    for (gap, accepted) in [(4, true), (3, false)] {
        let r = boolean_oct(
            &[rect_poly(-1_000, 0, MAX_OCT_COORD - gap, 100)],
            &[],
            BoolOp::Or,
        )
        .unwrap();
        let window = Rect {
            min: Point::new(-2_000, 0),
            max: Point::new(i64::MAX, 100),
        };
        assert_eq!(
            r.gaps_narrower_than(5, &window).is_some(),
            accepted,
            "a region {gap} units clear of the moved side"
        );
    }
}

/// A bar at forty-five degrees, between `y = x` and `y = x + d`, over `span` of abscissa.
fn bar(d: i64, span: i64) -> Polygon {
    Polygon {
        points: vec![
            Point::new(0, 0),
            Point::new(span, span),
            Point::new(span, span + d),
            Point::new(0, d),
        ],
    }
}

#[test]
fn the_width_of_a_bar_at_forty_five_degrees_is_a_derived_number_and_not_a_remembered_one() {
    // A review showed that the width rule on octilinear geometry rested on *one* hand-computed
    // case: every other test of it either goes through the rectilinear oracle, where the engine is
    // not being asked the new question, or asserts a property that the identity satisfies. It
    // proved that by replacing `at_least_wide`'s body with `self.clone()`, which left the forty
    // case property test passing in full.
    //
    // So here is a second known answer, derived rather than remembered. For a square
    // `[a, a+s] x [b, b+s]`, the quantity `y - x` ranges over `[b-a-s, b-a+s]`, a span of `2s`.
    // The bar constrains `y - x` to `[0, d]`. So a square fits at all when `2s <= d`, and fits
    // with room to move - a set of positions with area, which is what the rule needs - when
    // `2s < d`. `at_least_wide(w)` uses a box of side `w - 1`, so it is non-empty exactly when
    // `2 * (w - 1) < d`.
    //
    // Note `d` is the *vertical* offset of the bar and not its perpendicular width, which is
    // smaller by a factor of root two. Confusing the two is what makes this easy to get wrong by
    // hand, and is why the prediction below is computed from the derivation rather than written
    // out as a list of numbers.
    for d in [4i64, 5, 6, 8, 10, 11] {
        let b = boolean_oct(&[bar(d, 400)], &[], BoolOp::Or).unwrap();

        let widest = (1..40u64)
            .filter(|&w| !b.at_least_wide(w).is_empty())
            .max()
            .expect("a bar admits some box");
        let predicted = (1..40u64)
            .filter(|&w| 2 * (i64::from(w as u32) - 1) < d)
            .max()
            .expect("the derivation admits some width");

        assert_eq!(
            widest, predicted,
            "a bar of vertical offset {d} admits a box of side {widest} - 1, not {predicted} - 1"
        );
        // And the rule one wider finds the whole bar too narrow, rather than part of it.
        let too_wide = b.narrower_than(widest + 1);
        assert_eq!(
            too_wide.area_eighths(),
            b.area_eighths(),
            "a bar that admits no box should be narrow all over"
        );
        assert!(b.at_least_wide(widest + 1).is_empty());
    }
}

#[test]
fn a_rule_wider_than_the_coordinate_range_fails_both_conditions_rather_than_saturating() {
    // The clamp's two conditions compare against `space - 1`, which is a **threshold**, and
    // saturating a threshold makes the test weaker rather than safer: a universe narrower than the
    // rule could satisfy it and the clamp would be accepted where it lies. A review pointed that
    // out about the helper this used to borrow, which saturates for good reasons of its own - it
    // guards an offset against overflow, where saturating is the safe direction.
    //
    // A rule this wide is satisfied nowhere, so the whole gap is narrow and the clamp always
    // matters. The answer is a refusal, by the conditions rather than by luck.
    let r = boolean_oct(&[rect_poly(0, 0, 100, 100)], &[], BoolOp::Or).unwrap();
    let whole_world = Rect {
        min: Point::new(i64::MIN, i64::MIN),
        max: Point::new(i64::MAX, i64::MAX),
    };

    // The clamped universe is the engine's whole range, 2^61 units across. A rule wider than
    // *that* is satisfied nowhere in it, so the whole gap is narrow, so the clamp changes the
    // answer and the question is refused. A saturating threshold would have passed condition (b)
    // here, because it would have compared the universe against a number smaller than the rule.
    for space in [1u64 << 62, u64::MAX] {
        assert_eq!(
            r.gaps_narrower_than(space, &whole_world),
            None,
            "a rule {space} wide is satisfied nowhere, so the clamp changes the answer"
        );
    }

    // The case that shows the exact threshold is load-bearing and not merely tidier. Only
    // `max.x` is past the bound, so only that side moves, and the region sits against the
    // opposite side - so its clearance from the moved side is the whole width and condition (a)
    // passes. A *saturating* threshold then passes condition (b) as well, lets the question
    // through, and the sweep **overflows** on the universe it is handed. The exact threshold
    // refuses first. A saturated threshold is a weaker test, and this is what weaker costs.
    let lo = -MAX_OCT_COORD;
    let cornered = boolean_oct(&[rect_poly(lo, lo, lo + 100, lo + 100)], &[], BoolOp::Or).unwrap();
    let one_side = Rect {
        min: Point::new(lo, lo),
        max: Point::new(i64::MAX, MAX_OCT_COORD),
    };
    for space in [1u64 << 62, u64::MAX] {
        assert_eq!(
            cornered.gaps_narrower_than(space, &one_side),
            None,
            "a rule {space} wide, with one side moved and the region clear of it"
        );
    }

    // And a rule that is wide but still fits the clamped universe is answered, because it is
    // satisfied there and the gap is therefore not narrow. The conditions are as tight as they
    // should be rather than merely safe: this one would be a regression if refused.
    let flat = boolean(&[rect_poly(0, 0, 100, 100)], &[], BoolOp::Or).unwrap();
    let wide_rule = 1u64 << 45;
    assert_eq!(
        r.gaps_narrower_than(wide_rule, &whole_world)
            .expect("a rule that fits the universe is answered")
            .area_eighths(),
        flat.gaps_narrower_than(wide_rule, whole_world).area() * 8
    );
}

/// An orthogonal transform of an octilinear region is the region of the transformed operands.
///
/// The property rather than a handful of expected trapezoids, because it is the whole of what the
/// operation means and it is exact: a quarter turn, a mirror and a whole magnification carry a
/// forty-five degree edge onto a forty-five degree edge and a half unit onto a half unit, so
/// transforming the answer and answering about the transformed input must agree exactly. A looser
/// test - that the area survives - would pass for a transform that turned the shape the wrong way.
///
/// This is also why it cannot be done trapezoid by trapezoid. The representation is trapezoids
/// with **vertical** sides, and a quarter turn makes those horizontal, so the result has to be
/// decomposed again. Eight orientations and three magnifications over a shape with no symmetry to
/// hide a mistake behind.
#[test]
fn an_orthogonal_transform_of_a_region_is_the_region_of_the_transformed_polygons() {
    use rectilis_geom::Transform;

    // Asymmetric under every one of the eight orientations: a wedge, a square off to one side and
    // a diamond that overlaps neither.
    let input = vec![
        wedge(0, 0, 40),
        rect_poly(60, 10, 90, 20),
        diamond(15),
        rect_poly(-30, -50, -10, -45),
    ];
    let whole = boolean_oct(&input, &[], BoolOp::Or).unwrap();
    assert!(
        whole.trapezoids().len() > 4,
        "the fixture must be worth turning: {:?}",
        whole.trapezoids().len()
    );

    for mirror_x in [false, true] {
        for rotation_deg in [0.0, 90.0, 180.0, 270.0] {
            for magnification in [1.0, 2.0, 3.0] {
                let t = Transform {
                    mirror_x,
                    rotation_deg,
                    magnification,
                    dx: 1_000.0,
                    dy: -2_000.0,
                };
                let moved = whole
                    .transformed(&t)
                    .expect("an orthogonal transform is taken");
                let apart: Vec<Polygon> = input.iter().map(|p| p.transformed(&t)).collect();
                let rebuilt = boolean_oct(&apart, &[], BoolOp::Or).unwrap();
                assert_eq!(
                    moved.trapezoids(),
                    rebuilt.trapezoids(),
                    "mirror {mirror_x}, {rotation_deg} degrees, magnification {magnification}"
                );
                // And the area follows the magnification exactly, which the trapezoid comparison
                // would also catch but which says what the caller gets.
                let m = magnification as u128;
                assert_eq!(moved.area_eighths(), whole.area_eighths() * m * m);
            }
        }
    }
}

/// An arbitrary angle is refused rather than turned approximately, as the engine refuses it on the
/// way in.
#[test]
fn a_transform_the_grid_cannot_hold_is_refused() {
    use rectilis_geom::Transform;

    let whole = boolean_oct(&[diamond(20)], &[], BoolOp::Or).unwrap();
    for bad in [
        Transform {
            rotation_deg: 30.0,
            ..Transform::IDENTITY
        },
        // Half of a database unit per unit: a vertex at a half unit would go to a quarter.
        Transform {
            magnification: 0.5,
            ..Transform::IDENTITY
        },
        Transform {
            magnification: 1.5,
            ..Transform::IDENTITY
        },
        Transform {
            dx: 0.5,
            ..Transform::IDENTITY
        },
        // Nothing is left of a region magnified to nothing, so it is refused rather than emptied.
        Transform {
            magnification: 0.0,
            ..Transform::IDENTITY
        },
    ] {
        assert!(whole.transformed(&bad).is_none(), "{bad:?} was not refused");
    }

    // And a magnification that carries a legal region past the engine's bound is refused, for the
    // reason `translated` records: a region past the bound makes the next operation order a slab
    // wrongly and report a wrong area without failing, so it must not be manufactured here.
    let far = MAX_OCT_COORD / 2;
    let big = boolean_oct(&[diamond(far)], &[], BoolOp::Or).unwrap();
    assert!(
        !big.is_empty(),
        "the fixture must hold geometry to carry out of range"
    );
    assert!(
        big.transformed(&Transform {
            magnification: 1.0,
            ..Transform::IDENTITY
        })
        .is_some(),
        "it is inside the bound before being magnified"
    );
    assert!(
        big.transformed(&Transform {
            magnification: 3.0,
            ..Transform::IDENTITY
        })
        .is_none(),
        "three times it is outside, and clamping would move geometry to where it is not"
    );
}

/// Whether `ring` contains `(x, y)`, by the crossing count, for a polygon of any angles.
///
/// The oracle for the rounded pair, and it is deliberately not the engine: the rounded outline is
/// no longer octilinear, so `boolean_oct` would refuse it and could not be asked whether one
/// region contains another. A dozen lines of ray casting is independent of everything under test.
/// Points are offset by a half so no sample lands on an edge, where containment is a convention
/// rather than a fact.
fn ring_holds(ring: &Polygon, scale: i64, x2: i64, y2: i64) -> bool {
    // `scale` brings the ring into half units, which is what the samples are in: 1 for the
    // engine's own `rings`, which are already in halves, and 2 for a rounded polygon, which is in
    // whole units. Getting this wrong is how the first run of this test failed - it doubled both,
    // so the exact region was compared against a rounded one four times its size.
    let pts = &ring.points;
    let mut inside = false;
    for i in 0..pts.len() {
        let (ax, ay) = (pts[i].x * scale, pts[i].y * scale);
        let b = pts[(i + 1) % pts.len()];
        let (bx, by) = (b.x * scale, b.y * scale);
        if (ay > y2) != (by > y2) {
            // The x where the edge crosses the sample's row, compared without dividing.
            let t = i128::from(y2 - ay) * i128::from(bx - ax);
            let d = i128::from(by - ay);
            let cross = i128::from(ax) + t / d;
            if i128::from(x2) < cross {
                inside = !inside;
            }
        }
    }
    inside
}

/// Even-odd over a set of rings, which is how a region with holes answers.
fn any_holds(rings: &[Polygon], x2: i64, y2: i64) -> bool {
    rings.iter().filter(|r| ring_holds(r, 1, x2, y2)).count() % 2 == 1
}

/// Covered by at least one polygon, which is how a set of overlapping polygons answers.
fn outer_or_inner_holds(polys: &[Polygon], x2: i64, y2: i64) -> bool {
    polys.iter().any(|p| ring_holds(p, 2, x2, y2))
}

/// The rounded pair brackets the exact region: whatever the inner holds, the region holds, and
/// whatever the region holds, the outer holds.
///
/// Sampled on the whole-unit grid at half-unit offsets, which is every cell of the grid the file
/// is written on. The exact region is asked through its own `rings`, in halves, so the comparison
/// is between three answers about the same points and not between an area and a claim.
#[test]
fn the_rounded_pair_brackets_the_region_it_came_from() {
    for (name, a, b) in [
        ("diamonds offset by one", diamond(20), {
            let mut d = diamond(20);
            for p in &mut d.points {
                p.x += 1;
            }
            d
        }),
        // Two hypotenuses of **opposite** slope whose intercepts differ in parity: `y = x` and
        // `y = -x + 31` cross at (15.5, 15.5). A wedge against a *square* was the first fixture
        // here and it reaches nothing - a diagonal meeting an axis-aligned edge crosses at a whole
        // unit - which the assertion above caught before this test could pretend to cover the case.
        // Small enough that rounding inward collapses parts of it altogether, which is the only
        // way to reach the guard that drops them: a mutation keeping a collapsed part survived
        // every fixture above, because none of them had one.
        ("diamonds two units across, offset by one", diamond(2), {
            let mut d = diamond(2);
            for p in &mut d.points {
                p.x += 1;
            }
            d
        }),
        (
            "two wedges whose hypotenuses cross at a half unit",
            wedge(0, 0, 30),
            Polygon {
                points: vec![Point::new(31, 0), Point::new(31, 31), Point::new(0, 31)],
            },
        ),
    ] {
        let exact = boolean_oct(&[a], &[b], BoolOp::Xor).unwrap();
        assert!(!exact.is_empty(), "{name}: the fixture must hold geometry");
        // The fixture has to **reach** the case, or the pair would bracket a region that needed no
        // rounding and the test would be about nothing. A region whose bounds are all even rounds
        // to itself, which the other test holds on purpose.
        let odd = exact
            .trapezoids()
            .iter()
            .flat_map(|t| [t.x0, t.x1, t.lo0, t.hi0, t.lo1, t.hi1])
            .filter(|v| v.rem_euclid(2) != 0)
            .count();
        assert!(
            odd > 0,
            "{name}: no bound sits on a half unit, so nothing is rounded"
        );
        let outer = exact.rounded(Rounding::Outward);
        let inner = exact.rounded(Rounding::Inward);
        let exact_rings = exact.rings();
        let box_halves = exact.bbox_halves().unwrap();

        let (mut in_count, mut out_count, mut exact_count) = (0u32, 0u32, 0u32);
        // One sample at the centre of each whole-unit cell the box touches, in halves: a cell
        // centre is at an odd half unit, which is exactly where an edge never runs.
        let (x0, x1) = (box_halves.min.x / 2 - 2, box_halves.max.x / 2 + 2);
        let (y0, y1) = (box_halves.min.y / 2 - 2, box_halves.max.y / 2 + 2);
        for cx in x0..=x1 {
            for cy in y0..=y1 {
                // The cell's centre, in halves.
                let (sx, sy) = (cx * 2 + 1, cy * 2 + 1);
                // Even-odd for the exact rings, which carry holes wound the other way; "any of them"
                // for the rounded sets, whose outward polygons overlap where they grew into each
                // other. Even-odd over an overlap would report a doubly covered point as outside.
                let is_inner = outer_or_inner_holds(&inner, sx, sy);
                let is_exact = any_holds(&exact_rings, sx, sy);
                let is_outer = outer_or_inner_holds(&outer, sx, sy);
                assert!(
                    !is_inner || is_exact,
                    "{name}: the inner holds ({cx}, {cy}) and the region does not"
                );
                assert!(
                    !is_exact || is_outer,
                    "{name}: the region holds ({cx}, {cy}) and the outer does not"
                );
                in_count += u32::from(is_inner);
                exact_count += u32::from(is_exact);
                out_count += u32::from(is_outer);
            }
        }
        // The sampling has to reach the region, or three empty answers would agree about nothing.
        assert!(
            exact_count > 2,
            "{name}: only {exact_count} samples were inside"
        );
        assert!(
            out_count >= exact_count,
            "{name}: {out_count} against {exact_count}"
        );
        assert!(
            in_count <= exact_count,
            "{name}: {in_count} against {exact_count}"
        );
    }
}

/// Where the region is already on whole units the pair is the region: no band, nothing to warn
/// about, and a file that is what it is today.
///
/// Three such cases, and the third is the one a reader would not guess: a difference made by
/// moving a chamfered edge has no half-unit vertex at all, because a half unit needs two diagonals
/// of **opposite** slope to cross and two parallel ones never meet.
#[test]
fn a_region_already_on_whole_units_rounds_to_itself() {
    let shifted_chamfer = |d: i64| Polygon {
        points: vec![
            Point::new(d, 0),
            Point::new(500 + d, 0),
            Point::new(520 + d, 20),
            Point::new(520 + d, 40),
            Point::new(d, 40),
        ],
    };
    let cases: Vec<(&str, OctRegion)> = vec![
        (
            "rectilinear input",
            boolean_oct(
                &[rect_poly(0, 0, 50, 30)],
                &[rect_poly(20, 10, 70, 20)],
                BoolOp::Xor,
            )
            .unwrap(),
        ),
        ("diamonds offset by two, an even displacement", {
            let mut d = diamond(20);
            for p in &mut d.points {
                p.x += 2;
            }
            boolean_oct(&[diamond(20)], &[d], BoolOp::Xor).unwrap()
        }),
        (
            "a chamfered edge moved, so the diagonals stay parallel",
            boolean_oct(&[shifted_chamfer(0)], &[shifted_chamfer(1)], BoolOp::Xor).unwrap(),
        ),
    ];
    for (name, exact) in cases {
        assert!(!exact.is_empty(), "{name}: the fixture must hold geometry");
        let odd = exact
            .trapezoids()
            .iter()
            .flat_map(|t| [t.x0, t.x1, t.lo0, t.hi0, t.lo1, t.hi1])
            .filter(|v| v.rem_euclid(2) != 0)
            .count();
        assert_eq!(odd, 0, "{name}: {odd} bounds sit on a half unit");
        assert_eq!(
            exact.rounded(Rounding::Outward),
            exact.rounded(Rounding::Inward),
            "{name}"
        );
    }
}

/// Every rounded part holds area, and no part has a repeated vertex.
///
/// Both are requirements about what goes into a **file** rather than about the geometry, and
/// neither is visible to the containment oracle: a zero-width polygon covers no point, so a
/// mutation that kept the parts the guard drops changed no containment answer at all, and ray
/// casting steps over a repeated vertex without noticing. Measured on the diamond fixtures, four
/// of ten parts collapse when the rounding is inward, so the guard is reached rather than
/// decorative.
#[test]
fn every_rounded_part_holds_area_and_repeats_no_vertex() {
    let shifted = |r: i64, by: i64| {
        let mut d = diamond(r);
        for p in &mut d.points {
            p.x += by;
        }
        d
    };
    for r in [2i64, 3, 20] {
        let exact = boolean_oct(&[diamond(r)], &[shifted(r, 1)], BoolOp::Xor).unwrap();
        for how in [Rounding::Outward, Rounding::Inward] {
            let parts = exact.rounded(how);
            assert!(!parts.is_empty(), "r {r}, {how:?}: nothing was written");
            for part in &parts {
                // Twice the signed area by the shoelace formula, which must be strictly positive:
                // zero means a degenerate polygon and negative means one wound the wrong way.
                let pts = &part.points;
                let mut twice: i128 = 0;
                for i in 0..pts.len() {
                    let a = pts[i];
                    let b = pts[(i + 1) % pts.len()];
                    twice += i128::from(a.x) * i128::from(b.y) - i128::from(b.x) * i128::from(a.y);
                    assert_ne!(a, b, "r {r}, {how:?}: a repeated vertex in {pts:?}");
                }
                assert!(
                    twice > 0,
                    "r {r}, {how:?}: twice the area is {twice} for {pts:?}"
                );
            }
        }
    }
}

/// A rounded part with a degenerate side is a triangle, not a quadrilateral with a point written
/// twice.
///
/// Asserted on its own because the containment oracle cannot see it: ray casting steps over a
/// repeated vertex without noticing, so a mutation that always wrote four points survived the
/// bracket test. This is a requirement about what goes into a **file** rather than about the
/// geometry, and it has to be stated where it can fail.
#[test]
fn a_rounded_part_with_a_degenerate_side_is_a_triangle() {
    // A wedge is one trapezoid with one side degenerate, which another test here holds.
    let exact = boolean_oct(&[wedge(0, 0, 40)], &[], BoolOp::Or).unwrap();
    assert_eq!(exact.trapezoids().len(), 1);
    for how in [Rounding::Outward, Rounding::Inward] {
        let parts = exact.rounded(how);
        assert_eq!(parts.len(), 1, "{how:?}");
        assert_eq!(parts[0].points.len(), 3, "{how:?}: {:?}", parts[0].points);
        // And no two points of any part coincide, whatever its shape.
        for p in &parts {
            for i in 0..p.points.len() {
                let next = p.points[(i + 1) % p.points.len()];
                assert_ne!(p.points[i], next, "{how:?}: a repeated vertex");
            }
        }
    }
}

/// The rounded pair is **octilinear**, so the engine itself confirms the bracket exactly.
///
/// This is the test the sampling one could not be. Rounding each of the six bounds on its own
/// breaks every slope - a side's two ends move by different amounts - and the answer is then at
/// angles no engine here accepts, so it could only be sampled. Moving the supporting *lines*
/// instead keeps the slopes, `boolean_oct` takes the answer back, and set containment is then an
/// exact question: `exact \ outer` empty means the outer holds all of it, and `inner \ exact`
/// empty means the inner holds none of what it should not.
///
/// The sampling test stays. It does not trust the engine, and two mechanisms that agree are worth
/// more than one that cannot be checked.
#[test]
fn the_engine_reads_the_rounded_pair_back_and_confirms_the_bracket() {
    let shifted = |r: i64, by: i64| {
        let mut d = diamond(r);
        for p in &mut d.points {
            p.x += by;
        }
        d
    };
    let anti = Polygon {
        points: vec![Point::new(31, 0), Point::new(31, 31), Point::new(0, 31)],
    };
    let cases: Vec<(&str, OctRegion)> = vec![
        (
            "diamonds offset by one",
            boolean_oct(&[diamond(20)], &[shifted(20, 1)], BoolOp::Xor).unwrap(),
        ),
        (
            "tiny diamonds offset by one",
            boolean_oct(&[diamond(2)], &[shifted(2, 1)], BoolOp::Xor).unwrap(),
        ),
        (
            "two wedges crossing at a half unit",
            boolean_oct(&[wedge(0, 0, 30)], &[anti], BoolOp::Xor).unwrap(),
        ),
    ];
    for (name, exact) in cases {
        let out_polys = exact.rounded(Rounding::Outward);
        let in_polys = exact.rounded(Rounding::Inward);
        // The engine accepting them at all is the point: it refuses any angle that is not a
        // multiple of forty-five, so this would fail outright for a rounding that bent an edge.
        let outer = boolean_oct(&out_polys, &[], BoolOp::Or)
            .unwrap_or_else(|e| panic!("{name}: the outer is not octilinear: {e}"));
        let inner = boolean_oct(&in_polys, &[], BoolOp::Or)
            .unwrap_or_else(|e| panic!("{name}: the inner is not octilinear: {e}"));
        assert!(
            exact.without(&outer).is_empty(),
            "{name}: the outer misses part of the region"
        );
        assert!(
            inner.without(&exact).is_empty(),
            "{name}: the inner reaches outside the region"
        );
        assert!(outer.area_eighths() >= exact.area_eighths(), "{name}");
        assert!(inner.area_eighths() <= exact.area_eighths(), "{name}");
    }
}

/// The outward rounding costs the **perimeter**, not a share of the area.
///
/// The test a review asked for, and it would have failed the first two versions of this. A part
/// that narrows to an apex cannot simply be widened - the lines cross - and the first fix wrote the
/// whole part's bounding box instead. That is a superset, and on a wedge a thousand units long it
/// is **twice** the area: `crossed` says the apex is within half a unit of the end and says nothing
/// about how wide the part is, so the box can be arbitrarily too big. The comment claiming it gave
/// up only "the apex's shape, below a unit across" was false.
///
/// So the assertion is on the shape of the error rather than on a ratio: the excess must not grow
/// with the fixture. A wedge scaled by ten has ten times the perimeter and a hundred times the
/// area, so an error at the ends stays near 1.0 while an error in proportion to the area does not
/// move at all. Measured here: 1.17, 1.02, 1.00 against 1.91, 1.99, 2.00 before.
#[test]
fn the_outward_rounding_costs_the_perimeter_and_not_a_share_of_the_area() {
    let mut ratios = Vec::new();
    for k in [1i64, 10, 100] {
        let big = 10 * k;
        // The intersection of `y >= x` and `y <= -x + 1`: a wedge as wide as the operands whose
        // apex sits at (0.5, 0.5), which is the only part of it that needs rounding at all.
        let above = Polygon {
            points: vec![
                Point::new(-big, -big),
                Point::new(big, big),
                Point::new(-big, big),
            ],
        };
        let below = Polygon {
            points: vec![
                Point::new(-big, 1 + big),
                Point::new(1 + big, -big),
                Point::new(-big, -big),
            ],
        };
        let exact = boolean_oct(&[above], &[below], BoolOp::And).unwrap();
        assert!(!exact.is_empty(), "k {k}: the fixture must hold geometry");
        let outer = boolean_oct(&exact.rounded(Rounding::Outward), &[], BoolOp::Or).unwrap();
        assert!(
            exact.without(&outer).is_empty(),
            "k {k}: the outer misses part of the wedge"
        );
        let ratio = outer.area_eighths() as f64 / exact.area_eighths() as f64;
        ratios.push(ratio);
        assert!(ratio >= 1.0, "k {k}: {ratio} is not a superset by area");
    }
    // Ten times the size must bring the excess down by about ten, which an error at the ends does
    // and an error in proportion to the area does not.
    assert!(
        ratios[2] < 1.01 && ratios[1] < 1.1,
        "the excess does not fall with the fixture's size: {ratios:?}"
    );
}

// ---------------------------------------------------------------------------------------
// The connected pieces of an octilinear region.
// ---------------------------------------------------------------------------------------

/// A region of the polygons given, by the octilinear engine.
fn oct_of(polys: &[Polygon]) -> OctRegion {
    boolean_oct(polys, &[], BoolOp::Or).expect("octilinear operands")
}

/// Two shapes apart are two pieces, and their areas add up to the region's.
///
/// This is what turns a rule's answer into a count of violations, and the rectilinear engine has
/// had it since the spacing rule was built. Without it an octilinear check could find a violation
/// and have no way to say how many there were.
#[test]
fn two_diamonds_apart_are_two_pieces() {
    let r = oct_of(&[diamond(10), translated(&diamond(10), 100, 0)]);

    let pieces = r.components();

    assert_eq!(pieces.len(), 2);
    assert_eq!(
        pieces.iter().map(OctRegion::area_eighths).sum::<u128>(),
        r.area_eighths()
    );
    // And each piece is a region in its own right, with its own trapezoids.
    assert!(pieces.iter().all(|p| !p.trapezoids().is_empty()));
}

/// A diamond is one piece although it is two trapezoids: they share a sloped edge.
///
/// The rectilinear search joins two rectangles by a shared vertical side or a shared horizontal
/// one. Neither is what holds a diamond together - its two trapezoids meet along the vertical
/// line through its widest point, where one's right side is the other's left - so a search
/// written for rectangles would report a diamond as two violations.
#[test]
fn a_diamond_is_one_piece_though_it_is_two_trapezoids() {
    let r = oct_of(&[diamond(10)]);
    assert_eq!(r.trapezoids().len(), 2, "two trapezoids, one shape");

    assert_eq!(r.components().len(), 1);
    assert_eq!(r.components()[0].area_eighths(), r.area_eighths());
}

/// Two shapes meeting at a single corner are one piece, as they are in the rectilinear engine:
/// connected as closed sets.
#[test]
fn shapes_meeting_at_a_point_are_one_piece() {
    // Two diamonds whose tips touch at (10, 0).
    let r = oct_of(&[diamond(10), translated(&diamond(10), 20, 0)]);

    assert_eq!(r.components().len(), 1, "they touch, so they are one piece");
}

/// A wedge abutting a square along a vertical line is one piece, which is the join a sloped edge
/// makes against a straight one.
#[test]
fn a_wedge_against_a_square_is_one_piece() {
    let r = oct_of(&[rect_poly(0, 0, 10, 10), wedge(10, 0, 10)]);

    assert_eq!(r.components().len(), 1);
}

/// An empty region has no pieces rather than one empty piece.
#[test]
fn an_empty_octilinear_region_has_no_pieces() {
    let empty = oct_of(&[]);

    assert!(empty.components().is_empty());
}

/// The pieces agree with the rectilinear engine's on rectilinear input, which is the only oracle
/// there is for this: the two searches share no code.
#[test]
fn the_pieces_agree_with_the_rectilinear_engine_on_rectilinear_input() {
    let cases: Vec<Vec<Polygon>> = vec![
        vec![rect_poly(0, 0, 10, 10)],
        vec![rect_poly(0, 0, 10, 10), rect_poly(100, 0, 110, 10)],
        vec![rect_poly(0, 0, 10, 10), rect_poly(10, 0, 20, 10)],
        vec![rect_poly(0, 0, 10, 10), rect_poly(10, 10, 20, 20)],
        // A comb: one spine and three teeth, which is one piece of seven rectangles.
        vec![
            rect_poly(0, 0, 100, 10),
            rect_poly(0, 10, 10, 40),
            rect_poly(40, 10, 50, 40),
            rect_poly(90, 10, 100, 40),
        ],
        // Two combs apart.
        vec![
            rect_poly(0, 0, 100, 10),
            rect_poly(0, 10, 10, 40),
            rect_poly(200, 0, 300, 10),
            rect_poly(200, 10, 210, 40),
        ],
    ];
    for (i, polys) in cases.iter().enumerate() {
        let flat = boolean(polys, &[], BoolOp::Or).expect("rectilinear");
        let oct = oct_of(polys);

        let mut by_flat: Vec<u128> = flat.components().iter().map(|p| p.area() * 8).collect();
        let mut by_oct: Vec<u128> = oct
            .components()
            .iter()
            .map(OctRegion::area_eighths)
            .collect();
        by_flat.sort_unstable();
        by_oct.sort_unstable();
        assert_eq!(by_oct, by_flat, "case {i}");
    }
}

/// A triangle with the right angle at `(x, y)` and legs of `s`, its hypotenuse **falling** to the
/// right: the mirror of [`wedge`].
fn falling_wedge(x: i64, y: i64, s: i64) -> Polygon {
    Polygon {
        points: vec![Point::new(x, y), Point::new(x + s, y), Point::new(x, y + s)],
    }
}

/// A sloped boundary meeting a flat one at the **right** end of the range they share is a join.
///
/// This is the case the rectilinear engine cannot stand in for. Two rectangles have horizontal
/// boundaries, so the two ends of a shared range always answer alike and either one would do;
/// here the triangle's top rises from the strip's far side to touch it at one point, so a search
/// that evaluated only the left end would report one shape as two.
#[test]
fn a_rising_boundary_that_meets_a_flat_one_at_the_right_end_is_a_join() {
    // The triangle spans y 0 to x over x 0 to 10, so it reaches y = 10 only at x = 10, where the
    // strip above begins.
    let r = oct_of(&[wedge(0, 0, 10), rect_poly(0, 10, 10, 20)]);

    assert!(r.trapezoids().len() >= 2, "{:?}", r.trapezoids());
    assert_eq!(r.components().len(), 1, "they touch at (10, 10)");
    assert_eq!(r.components()[0].area_eighths(), r.area_eighths());
}

/// The mirror: meeting at the **left** end of the shared range is a join too, so neither end can
/// be the only one looked at.
#[test]
fn a_falling_boundary_that_meets_a_flat_one_at_the_left_end_is_a_join() {
    let r = oct_of(&[falling_wedge(0, 0, 10), rect_poly(0, 10, 10, 20)]);

    assert!(r.trapezoids().len() >= 2, "{:?}", r.trapezoids());
    assert_eq!(r.components().len(), 1, "they touch at (0, 10)");
}

/// And a sloped boundary that stays clear of a flat one all along is not a join, which is what
/// says the two above are measuring the slope rather than joining everything that overlaps in x.
#[test]
fn a_sloped_boundary_that_never_reaches_a_flat_one_is_not_a_join() {
    // The triangle reaches y = 10 at x = 10; the strip starts at y = 11, so they never meet.
    let r = oct_of(&[wedge(0, 0, 10), rect_poly(0, 11, 10, 20)]);

    assert_eq!(r.components().len(), 2, "a unit of clearance all along");
}
