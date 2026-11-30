// SPDX-License-Identifier: MIT OR Apache-2.0
use rectilis_geom::{Point, Rect};

#[test]
fn bounding_of_points() {
    let r = Rect::bounding([Point::new(0, 0), Point::new(5, -2), Point::new(3, 9)]).unwrap();
    assert_eq!(r.min, Point::new(0, -2));
    assert_eq!(r.max, Point::new(5, 9));
}

#[test]
fn bounding_of_nothing_is_none() {
    assert_eq!(Rect::bounding(std::iter::empty()), None);
}

#[test]
fn touching_rects_intersect() {
    let a = Rect::from_points(Point::new(0, 0), Point::new(10, 10));
    let b = Rect::from_points(Point::new(10, 0), Point::new(20, 10));
    assert!(a.intersects(&b));
    let c = Rect::from_points(Point::new(11, 0), Point::new(20, 10));
    assert!(!a.intersects(&c));
}

#[test]
fn contains_is_inclusive_on_edges() {
    let r = Rect::from_points(Point::new(0, 0), Point::new(10, 10));
    assert!(r.contains(Point::new(0, 5)));
    assert!(r.contains(Point::new(10, 10)));
    assert!(!r.contains(Point::new(11, 5)));
}

#[test]
fn from_points_normalises_and_union_covers_both() {
    let a = Rect::from_points(Point::new(10, 10), Point::new(0, 0));
    assert_eq!(a.min, Point::new(0, 0));
    let b = Rect::from_points(Point::new(-5, 3), Point::new(2, 20));
    let u = a.union(&b);
    assert_eq!(u.min, Point::new(-5, 0));
    assert_eq!(u.max, Point::new(10, 20));
}
