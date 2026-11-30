// SPDX-License-Identifier: MIT OR Apache-2.0
use rectilis_geom::{Point, Polygon, Rect, Transform};

fn triangle() -> Polygon {
    Polygon {
        points: vec![Point::new(0, 0), Point::new(4, 0), Point::new(0, 2)],
    }
}

#[test]
fn transformed_moves_every_vertex() {
    let t = Transform {
        rotation_deg: 90.0,
        dx: 10.0,
        ..Transform::IDENTITY
    };
    let p = triangle().transformed(&t);
    assert_eq!(
        p.points,
        vec![Point::new(10, 0), Point::new(10, 4), Point::new(8, 0)]
    );
}

#[test]
fn bbox_covers_points_and_is_none_when_empty() {
    assert_eq!(
        triangle().bbox(),
        Some(Rect::from_points(Point::new(0, 0), Point::new(4, 2)))
    );
    assert_eq!(Polygon { points: vec![] }.bbox(), None);
}

fn ring(pts: &[(i64, i64)]) -> Polygon {
    Polygon {
        points: pts.iter().map(|&(x, y)| Point::new(x, y)).collect(),
    }
}

#[test]
fn contains_takes_the_inside_by_the_even_odd_rule_with_the_outline() {
    let square = ring(&[(0, 0), (10, 0), (10, 10), (0, 10)]);
    assert!(square.contains(Point::new(5, 5)));
    assert!(square.contains(Point::new(10, 5)), "on an edge");
    assert!(square.contains(Point::new(0, 0)), "on a vertex");
    assert!(!square.contains(Point::new(11, 5)));
    let twice = ring(&[(0, 0), (10, 0), (10, 10), (0, 10)].repeat(2));
    assert!(!twice.contains(Point::new(5, 5)), "a ring wound twice");
    assert!(twice.contains(Point::new(10, 5)));
    let star = ring(&[(50, 0), (80, 90), (0, 35), (100, 35), (20, 90)]);
    assert!(!star.contains(Point::new(50, 50)), "the star's middle");
    assert!(star.contains(Point::new(50, 10)), "a point of the star");
    let far = i64::MAX / 2;
    let huge = ring(&[(-far, -far), (far, -far), (far, far), (-far, far)]);
    assert!(huge.contains(Point::new(far - 1, 0)));
    assert!(!huge.contains(Point::new(far + 1, 0)));
}
