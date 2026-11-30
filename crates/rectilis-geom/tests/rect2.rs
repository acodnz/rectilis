// SPDX-License-Identifier: MIT OR Apache-2.0
use rectilis_geom::{Point, Rect};

fn r(x0: i64, y0: i64, x1: i64, y1: i64) -> Rect {
    Rect::from_points(Point::new(x0, y0), Point::new(x1, y1))
}

#[test]
fn intersection_touching_edges() {
    assert_eq!(
        r(0, 0, 10, 10).intersection(&r(10, 10, 20, 20)),
        Some(r(10, 10, 10, 10))
    );
}

#[test]
fn intersection_disjoint_is_none() {
    assert_eq!(r(0, 0, 10, 10).intersection(&r(11, 0, 20, 10)), None);
}

#[test]
fn width_of_full_range_saturates() {
    let full = r(i64::MIN, 0, i64::MAX, 0);
    assert_eq!(full.width(), u64::MAX);
    assert_eq!(full.height(), 0);
    assert_eq!(full.max_side(), u64::MAX);
}

#[test]
fn area_of_full_range() {
    let full = r(i64::MIN, i64::MIN, i64::MAX, i64::MAX);
    assert_eq!(full.area(), u128::from(u64::MAX) * u128::from(u64::MAX));
}

#[test]
fn centre_of_odd_span_floors() {
    assert_eq!(r(0, 0, 5, 5).centre(), Point::new(2, 2));
    assert_eq!(r(-5, -5, 0, 0).centre(), Point::new(-3, -3));
}

#[test]
fn translate_is_checked() {
    assert_eq!(r(0, 0, 1, 1).translate(2, -3), Some(r(2, -3, 3, -2)));
    assert_eq!(r(0, 0, i64::MAX, 1).translate(1, 0), None);
}
