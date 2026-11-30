// SPDX-License-Identifier: MIT OR Apache-2.0
use rectilis_geom::{Point, Polygon, Rect, clip_polygon_to_rect};

fn p(x: i64, y: i64) -> Point {
    Point::new(x, y)
}

fn pts(v: &[(i64, i64)]) -> Vec<Point> {
    v.iter().map(|&(x, y)| p(x, y)).collect()
}

fn rect(x0: i64, y0: i64, x1: i64, y1: i64) -> Rect {
    Rect::from_points(p(x0, y0), p(x1, y1))
}

#[test]
fn rect_inside_is_unchanged() {
    let sq = pts(&[(2, 2), (8, 2), (8, 8), (2, 8)]);
    assert_eq!(clip_polygon_to_rect(&sq, &rect(0, 0, 10, 10)), Some(sq));
}

#[test]
fn rect_crossing_is_cut() {
    let sq = pts(&[(-5, -5), (5, -5), (5, 5), (-5, 5)]);
    assert_eq!(
        clip_polygon_to_rect(&sq, &rect(0, 0, 10, 10)),
        Some(pts(&[(0, 0), (5, 0), (5, 5), (0, 5)]))
    );
}

#[test]
fn triangle_diagonal_edge() {
    let tri = pts(&[(0, 0), (10, 0), (0, 10)]);
    assert_eq!(
        clip_polygon_to_rect(&tri, &rect(0, 0, 3, 10)),
        Some(pts(&[(0, 0), (3, 0), (3, 7), (0, 10)]))
    );
}

#[test]
fn half_intersection_rounds_away_from_zero() {
    let tri = pts(&[(0, 0), (10, 0), (0, 5)]);
    assert_eq!(
        clip_polygon_to_rect(&tri, &rect(0, 0, 3, 10)),
        Some(pts(&[(0, 0), (3, 0), (3, 4), (0, 5)]))
    );
    let mirrored = pts(&[(0, 0), (-10, 0), (0, -5)]);
    let out = clip_polygon_to_rect(&mirrored, &rect(-3, -10, 0, 0)).unwrap();
    assert!(out.contains(&p(-3, -4)), "{out:?}");
}

#[test]
fn polygon_outside_is_none() {
    let sq = pts(&[(20, 20), (30, 20), (30, 30), (20, 30)]);
    assert_eq!(clip_polygon_to_rect(&sq, &rect(0, 0, 10, 10)), None);
}

#[test]
fn zero_area_sliver_is_none() {
    let sq = pts(&[(-10, 0), (0, 0), (0, 10), (-10, 10)]);
    assert_eq!(clip_polygon_to_rect(&sq, &rect(0, 0, 10, 10)), None);
}

#[test]
fn vertex_on_edge_is_kept() {
    let tri = pts(&[(0, 0), (10, 0), (5, 10)]);
    let out = clip_polygon_to_rect(&tri, &rect(0, 0, 10, 10)).unwrap();
    assert_eq!(out, tri);
}

#[test]
fn concave_u_shape_area_is_preserved() {
    // A U of area 500: a 30 x 10 base with two 10 x 10 arms.
    let u = pts(&[
        (0, 0),
        (30, 0),
        (30, 20),
        (20, 20),
        (20, 10),
        (10, 10),
        (10, 20),
        (0, 20),
    ]);
    let out = clip_polygon_to_rect(&u, &rect(0, 0, 30, 15)).unwrap();
    // Base 300 plus two arms of 10 x 5.
    assert_eq!(Polygon { points: out }.area2(), 2 * 400);
}

#[test]
fn extreme_coordinates_do_not_overflow() {
    let tri = pts(&[
        (i64::MIN, i64::MIN),
        (i64::MAX, i64::MIN),
        (i64::MIN, i64::MAX),
    ]);
    let out = clip_polygon_to_rect(&tri, &rect(-1, -1, 1, 1));
    assert!(out.is_some());
}

#[test]
fn collinear_result_on_the_box_edge_is_none() {
    // Three distinct points survive, all on x = 0: zero area, so nothing is returned.
    let flat = pts(&[(0, 2), (0, 5), (0, 8), (-5, 5)]);
    assert_eq!(clip_polygon_to_rect(&flat, &rect(0, 0, 10, 10)), None);
}

#[test]
fn duplicate_from_a_vertex_on_the_edge_is_removed() {
    let tri = pts(&[(2, 0), (10, 5), (20, 0)]);
    assert_eq!(
        clip_polygon_to_rect(&tri, &rect(0, 0, 10, 10)),
        Some(pts(&[(10, 0), (2, 0), (10, 5)]))
    );
}

#[test]
fn positive_half_rounds_up_from_zero() {
    // The edge y = 1 - x/2 meets x = 1 at y = 0.5, which rounds to 1.
    let tri = pts(&[(0, 0), (2, 0), (0, 1)]);
    let out = clip_polygon_to_rect(&tri, &rect(0, 0, 1, 10)).unwrap();
    assert_eq!(out, pts(&[(0, 0), (1, 0), (1, 1), (0, 1)]));
}
