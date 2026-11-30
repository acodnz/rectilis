// SPDX-License-Identifier: MIT OR Apache-2.0
//! The width and the gap at a point, held to the width and spacing rules they answer.
use rectilis_geom::{
    Facing, Point, Polygon, Rect, Region, Stopped, distance2, merge, nearest_on_segment,
};

fn rect(x0: i64, y0: i64, x1: i64, y1: i64) -> Rect {
    Rect::from_points(Point::new(x0, y0), Point::new(x1, y1))
}

fn poly(r: Rect) -> Polygon {
    Polygon {
        points: vec![
            r.min,
            Point::new(r.max.x, r.min.y),
            r.max,
            Point::new(r.min.x, r.max.y),
        ],
    }
}

fn region(rects: &[Rect]) -> Region {
    merge(&rects.iter().copied().map(poly).collect::<Vec<_>>()).unwrap()
}

/// Whether the unit cell whose lower left corner is `at` lies in `r`.
fn holds(r: &Region, at: Point) -> bool {
    r.rects()
        .iter()
        .any(|q| q.min.x <= at.x && at.x < q.max.x && q.min.y <= at.y && at.y < q.max.y)
}

fn p(x: i64, y: i64) -> Point {
    Point::new(x, y)
}

#[test]
fn a_bar_is_as_wide_as_its_short_side() {
    let bar = region(&[rect(0, 0, 100, 10)]);
    let world = rect(-50, -50, 150, 60);
    let f = bar.width_at(p(40, 3), world).unwrap();
    assert_eq!(f.distance, 10);
    assert_eq!(f.first, [p(0, 0), p(100, 0)]);
    assert_eq!(f.second, [p(0, 10), p(100, 10)]);
    assert!(f.square.min.x <= 40 && 41 <= f.square.max.x);
    assert_eq!(f.square.max.x - f.square.min.x, 10);
}

#[test]
fn two_bars_face_across_their_gap() {
    let bars = region(&[rect(0, 0, 10, 100), rect(40, 0, 50, 100)]);
    let world = rect(-100, -100, 150, 200);
    let f = bars.gap_at(p(20, 50), world).unwrap();
    assert_eq!(f.distance, 30);
    assert_eq!(f.first, [p(10, 0), p(10, 100)]);
    assert_eq!(f.second, [p(40, 0), p(40, 100)]);
}

#[test]
fn a_point_is_measured_only_on_its_own_side() {
    let bar = region(&[rect(0, 0, 100, 10)]);
    let world = rect(-50, -50, 150, 60);
    assert_eq!(bar.width_at(p(40, 20), world), None);
    assert_eq!(bar.gap_at(p(40, 3), world), None);
    // The cell at the right edge lies outside: a cell is the unit square up and right of the
    // point.
    assert_eq!(bar.width_at(p(100, 3), world), None);
    assert!(bar.width_at(p(99, 3), world).is_some());
    // Outside the box measured in, nothing is known.
    assert_eq!(bar.width_at(p(40, 3), rect(50, -50, 150, 60)), None);
}

#[test]
fn the_inner_corner_of_an_l_holds_the_width_of_its_arm() {
    let l = region(&[rect(0, 0, 40, 10), rect(0, 0, 10, 40)]);
    let world = rect(-50, -50, 100, 100);
    let f = l.width_at(p(5, 5), world).unwrap();
    assert_eq!(f.distance, 10);
    let apart = |f: &Facing| {
        let (a, b) = (f.first, f.second);
        if a[0].x == a[1].x {
            b[0].x - a[0].x
        } else {
            b[0].y - a[0].y
        }
    };
    assert_eq!(apart(&f), 10);
}

#[test]
fn the_box_measured_in_bounds_a_gap() {
    let bar = region(&[rect(0, 0, 10, 10)]);
    let f = bar.gap_at(p(20, 5), rect(-5, -5, 30, 15)).unwrap();
    assert_eq!(f.distance, 20);
    assert_eq!(f.first, [p(10, 0), p(10, 10)]);
    assert_eq!(f.second, [p(30, -5), p(30, 15)]);
}

/// A small deterministic generator, so a failure names its case.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        self.0 >> 33
    }

    fn below(&mut self, n: i64) -> i64 {
        (self.next() % n as u64) as i64
    }
}

fn random_region(rng: &mut Rng) -> Region {
    let n = 1 + rng.below(6);
    let rects: Vec<Rect> = (0..n)
        .map(|_| {
            let (x, y) = (rng.below(40), rng.below(40));
            rect(x, y, x + 1 + rng.below(25), y + 1 + rng.below(25))
        })
        .collect();
    region(&rects)
}

/// Every measured width `d` is the rule's own: the cell is narrower than `d + 1` and not
/// narrower than `d`. The same for gaps against the spacing rule: 12,000 cells of 300 regions,
/// each in a region or in its gaps.
#[test]
fn every_width_and_gap_is_where_the_rules_put_it() {
    let mut rng = Rng(0x0F4_F4CE);
    let within = rect(-4, -4, 70, 70);
    let (mut widths, mut gaps) = (0, 0);
    for case in 0..300 {
        let r = random_region(&mut rng);
        for _ in 0..40 {
            let at = p(within.min.x + rng.below(74), within.min.y + rng.below(74));
            if holds(&r, at) {
                let f = r.width_at(at, within).unwrap();
                let d = f.distance;
                assert!(
                    holds(&r.narrower_than(d + 1), at),
                    "case {case}: {at:?} is wider than {d}"
                );
                assert!(
                    !holds(&r.narrower_than(d), at),
                    "case {case}: {at:?} is narrower than {d}"
                );
                assert_eq!(r.gap_at(at, within), None);
                widths += 1;
            } else {
                let f = r.gap_at(at, within).unwrap();
                let d = f.distance;
                assert!(
                    holds(&r.gaps_narrower_than(d + 1, within), at),
                    "case {case}: the gap at {at:?} is wider than {d}"
                );
                assert!(
                    !holds(&r.gaps_narrower_than(d, within), at),
                    "case {case}: the gap at {at:?} is narrower than {d}"
                );
                assert_eq!(r.width_at(at, within), None);
                gaps += 1;
            }
        }
    }
    assert!(
        widths > 1_000 && gaps > 1_000,
        "{widths} widths, {gaps} gaps"
    );
}

/// The two edges are `distance` apart, run the same way, and both touch the square; and each is
/// a real edge all along its length: of the two unit cells either side of every unit of it, the
/// one on the square's side is in what was measured (the region for a width, its gaps for a gap,
/// inside the box measured in) and the other is not.
#[test]
fn the_edges_face_each_other_across_the_square() {
    let mut rng = Rng(0xED6E);
    let within = rect(-4, -4, 70, 70);
    for _ in 0..300 {
        let r = random_region(&mut rng);
        for _ in 0..20 {
            let at = p(within.min.x + rng.below(74), within.min.y + rng.below(74));
            let (f, width) = match r.width_at(at, within) {
                Some(f) => (f, true),
                None => match r.gap_at(at, within) {
                    Some(f) => (f, false),
                    None => panic!("{at:?} is on neither side"),
                },
            };
            let measured = |c: Point| {
                let inside = within.min.x <= c.x
                    && c.x < within.max.x
                    && within.min.y <= c.y
                    && c.y < within.max.y;
                inside && holds(&r, c) == width
            };
            // `first` has the square above or right of it, `second` below or left.
            for (edge, square_side) in [(f.first, 0), (f.second, -1)] {
                let [e0, e1] = edge;
                let vertical = e0.x == e1.x;
                let (from, to) = if vertical { (e0.y, e1.y) } else { (e0.x, e1.x) };
                for t in from..to {
                    let (on, off) = if vertical {
                        let near = e0.x + square_side;
                        let far = e0.x - 1 - square_side;
                        (p(near, t), p(far, t))
                    } else {
                        let near = e0.y + square_side;
                        let far = e0.y - 1 - square_side;
                        (p(t, near), p(t, far))
                    };
                    assert!(
                        measured(on) && !measured(off),
                        "{f:?} at {at:?}: {on:?} and {off:?} are not either side of an edge"
                    );
                }
            }
            let s = f.square;
            let d = i64::try_from(f.distance).unwrap();
            assert_eq!((s.max.x - s.min.x, s.max.y - s.min.y), (d, d));
            let [a0, a1] = f.first;
            let [b0, b1] = f.second;
            if a0.x == a1.x {
                assert!(b0.x == b1.x && a0.x == s.min.x && b0.x == s.max.x, "{f:?}");
                assert!(a0.y <= s.max.y && s.min.y <= a1.y && a0.y < a1.y, "{f:?}");
                assert!(b0.y <= s.max.y && s.min.y <= b1.y && b0.y < b1.y, "{f:?}");
            } else {
                assert!(a0.y == a1.y && b0.y == b1.y, "{f:?}");
                assert!(a0.y == s.min.y && b0.y == s.max.y, "{f:?}");
                assert!(a0.x <= s.max.x && s.min.x <= a1.x && a0.x < a1.x, "{f:?}");
                assert!(b0.x <= s.max.x && s.min.x <= b1.x && b0.x < b1.x, "{f:?}");
            }
        }
    }
}

/// The search asks to stop between its steps: told to, it ends with `Stopped`; never told, it
/// gives what `width_at` and `gap_at` give.
#[test]
fn a_search_stops_between_its_steps_when_asked() {
    let bar = region(&[rect(0, 0, 1_000, 10)]);
    let world = rect(-5_000, -5_000, 5_000, 5_000);
    let mut asked = 0;
    let mut never = || {
        asked += 1;
        false
    };
    assert_eq!(
        bar.width_at_or_stop(p(40, 3), world, &mut never),
        Ok(bar.width_at(p(40, 3), world))
    );
    // A bisection over 10,000 takes more than a few steps.
    assert!(asked > 5, "asked {asked} times");
    let mut left = 3;
    let mut soon = || {
        left -= 1;
        left < 0
    };
    assert_eq!(
        bar.width_at_or_stop(p(40, 3), world, &mut soon),
        Err(Stopped)
    );
    assert_eq!(
        bar.gap_at_or_stop(p(40, 30), world, &mut || true),
        Err(Stopped)
    );
    assert_eq!(
        bar.gap_at_or_stop(p(40, 30), world, &mut || false),
        Ok(bar.gap_at(p(40, 30), world))
    );
}

#[test]
fn the_nearest_point_of_a_segment_is_exact() {
    let (a, b) = (p(0, 0), p(10, 0));
    assert_eq!(nearest_on_segment(p(4, 7), a, b), p(4, 0));
    assert_eq!(nearest_on_segment(p(-3, 2), a, b), a);
    assert_eq!(nearest_on_segment(p(30, -2), a, b), b);
    // A diagonal: the foot of (0, 10) on (0, 0)-(10, 10) is (5, 5).
    assert_eq!(nearest_on_segment(p(0, 10), a, p(10, 10)), p(5, 5));
    // A point segment is its own nearest point.
    assert_eq!(nearest_on_segment(p(3, 3), p(1, 1), p(1, 1)), p(1, 1));
    // Past `i128` the same in floating point, never a panic.
    let far = p(i64::MAX, i64::MAX);
    let _ = nearest_on_segment(p(0, 0), p(i64::MIN, i64::MIN), far);
}

#[test]
fn distance2_is_exact_and_refuses_an_overflow() {
    assert_eq!(distance2(p(0, 0), p(3, 4)), Some(25));
    assert_eq!(
        distance2(p(0, 0), p(i64::MAX, i64::MAX)),
        Some(2 * (i64::MAX as i128) * (i64::MAX as i128))
    );
    assert_eq!(
        distance2(p(i64::MIN, i64::MIN), p(i64::MAX, i64::MAX)),
        None
    );
}
