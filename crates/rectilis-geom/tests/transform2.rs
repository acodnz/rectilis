// SPDX-License-Identifier: MIT OR Apache-2.0
use rectilis_geom::{Point, Rect, Transform};

fn t(mirror_x: bool, rotation_deg: f64, magnification: f64, dx: f64, dy: f64) -> Transform {
    Transform {
        mirror_x,
        rotation_deg,
        magnification,
        dx,
        dy,
    }
}

#[test]
fn inverse_round_trips() {
    let a = t(true, 30.0, 2.0, 7.0, -3.0);
    let b = t(false, 90.0, 1.5, 100.0, 50.0);
    for tr in [a, b, a.then(&b), b.then(&a), Transform::IDENTITY] {
        let inv = tr.inverse().unwrap();
        let (sx, sy) = inv.apply_f64(13.0, 7.0);
        let (x, y) = tr.apply_f64(sx, sy);
        assert!((x - 13.0).abs() < 1e-9 && (y - 7.0).abs() < 1e-9, "{tr:?}");
        let (sx, sy) = tr.apply_f64(13.0, 7.0);
        let (x, y) = inv.apply_f64(sx, sy);
        assert!((x - 13.0).abs() < 1e-9 && (y - 7.0).abs() < 1e-9, "{tr:?}");
        assert_eq!(inv.then(&tr).apply(Point::new(13, 7)), Point::new(13, 7));
    }
}

#[test]
fn inverse_of_zero_magnification_is_none() {
    assert!(t(false, 0.0, 0.0, 1.0, 1.0).inverse().is_none());
}

#[test]
fn apply_rect_rotated_45() {
    let r = Rect::from_points(Point::new(0, 0), Point::new(10, 10));
    let out = t(false, 45.0, 1.0, 0.0, 0.0).apply_rect(&r).unwrap();
    assert_eq!(out, Rect::from_points(Point::new(-7, 0), Point::new(7, 14)));
}

#[test]
fn apply_rect_overflow_is_none() {
    let r = Rect::from_points(Point::new(i64::MAX / 2, 0), Point::new(i64::MAX / 2, 0));
    assert!(t(false, 0.0, 1e12, 0.0, 0.0).apply_rect(&r).is_none());
}

#[test]
fn inverse_of_non_finite_or_subnormal_magnification_is_none() {
    for m in [f64::INFINITY, f64::NAN, 1e-310] {
        assert!(t(false, 0.0, m, 0.0, 0.0).inverse().is_none(), "{m}");
    }
}

#[test]
fn apply_rect_orthogonal_is_exact_near_the_i64_limits() {
    let big = Rect::from_points(Point::new(i64::MAX - 10, -5), Point::new(i64::MAX, 5));
    assert_eq!(Transform::IDENTITY.apply_rect(&big), Some(big));
    let shifted = t(false, 0.0, 1.0, -10.0, 3.0).apply_rect(&big).unwrap();
    assert_eq!(shifted.max, Point::new(i64::MAX - 10, 8));
    let full = Rect::from_points(Point::new(i64::MIN, 0), Point::new(i64::MAX, 1));
    let rot = t(false, 180.0, 1.0, 0.0, 0.0).apply_rect(&full);
    // -i64::MIN does not fit.
    assert_eq!(rot, None);
    let rot = t(true, 90.0, 1.0, 0.0, 0.0)
        .apply_rect(&Rect::from_points(Point::new(1, 2), Point::new(3, 4)))
        .unwrap();
    // Mirror (x, y) -> (x, -y), then rotate 90: (x, y) -> (y', x) = (-y, x).
    assert_eq!(rot, Rect::from_points(Point::new(2, 1), Point::new(4, 3)));
}
