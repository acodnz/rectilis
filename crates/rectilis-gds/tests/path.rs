// SPDX-License-Identifier: MIT OR Apache-2.0
use rectilis_gds::*;
use rectilis_geom::Point;

fn p(x: i64, y: i64) -> Point {
    Point::new(x, y)
}

fn path(pathtype: PathType, width: i32, points: Vec<Point>) -> Path {
    Path {
        layer: 1,
        datatype: 0,
        pathtype,
        width,
        bgn_extn: 0,
        end_extn: 0,
        points,
        properties: vec![],
    }
}

fn sorted(mut v: Vec<Point>) -> Vec<Point> {
    v.sort();
    v
}

fn box_vertices(x0: i64, y0: i64, x1: i64, y1: i64) -> Vec<Point> {
    sorted(vec![p(x0, y0), p(x1, y0), p(x1, y1), p(x0, y1)])
}

#[test]
fn flush_horizontal_path() {
    let out = path_outline(&path(PathType::Flush, 20, vec![p(0, 0), p(100, 0)]), 64).unwrap();
    assert_eq!(sorted(out.points), box_vertices(0, -10, 100, 10));
}

#[test]
fn halfwidth_extension() {
    let out = path_outline(&path(PathType::HalfWidth, 20, vec![p(0, 0), p(100, 0)]), 64).unwrap();
    assert_eq!(sorted(out.points), box_vertices(-10, -10, 110, 10));
}

#[test]
fn custom_extension() {
    let mut pa = path(PathType::Custom, 20, vec![p(0, 0), p(100, 0)]);
    pa.bgn_extn = 5;
    pa.end_extn = 0;
    let out = path_outline(&pa, 64).unwrap();
    assert_eq!(sorted(out.points), box_vertices(-5, -10, 100, 10));
}

/// True if `a` is the same closed vertex cycle as `b`, from any start vertex, in either direction.
fn same_cycle(a: &[Point], b: &[Point]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut rev = b.to_vec();
    rev.reverse();
    [b.to_vec(), rev].iter().any(|cand| {
        (0..cand.len()).any(|k| (0..a.len()).all(|i| a[i] == cand[(i + k) % cand.len()]))
    })
}

#[test]
fn l_shaped_path_miter() {
    let out = path_outline(
        &path(PathType::Flush, 20, vec![p(0, 0), p(100, 0), p(100, 100)]),
        64,
    )
    .unwrap();
    let expected = [
        p(0, -10),
        p(110, -10),
        p(110, 100),
        p(90, 100),
        p(90, 10),
        p(0, 10),
    ];
    assert!(same_cycle(&out.points, &expected), "{:?}", out.points);
}

#[test]
fn negative_width_uses_absolute_value() {
    let out = path_outline(&path(PathType::Flush, -20, vec![p(0, 0), p(100, 0)]), 64).unwrap();
    assert_eq!(sorted(out.points), box_vertices(0, -10, 100, 10));
}

#[test]
fn collinear_and_zero_length_segments_are_dropped() {
    let out = path_outline(
        &path(
            PathType::Flush,
            20,
            vec![p(0, 0), p(0, 0), p(50, 0), p(100, 0), p(100, 0)],
        ),
        64,
    )
    .unwrap();
    assert_eq!(sorted(out.points), box_vertices(0, -10, 100, 10));
}

#[test]
fn round_ends_add_semicircles() {
    let out = path_outline(&path(PathType::Round, 20, vec![p(0, 0), p(100, 0)]), 8).unwrap();
    // 4 side vertices plus 3 intermediate vertices per 4-segment semicircle.
    assert_eq!(out.points.len(), 10);
    let bb = out.bbox().unwrap();
    assert_eq!((bb.min, bb.max), (p(-10, -10), p(110, 10)));
}

#[test]
fn sharp_turn_falls_back_to_bevel() {
    // A near-reversal: a pure miter would reach far beyond 10 half-widths.
    let out = path_outline(
        &path(PathType::Flush, 20, vec![p(0, 0), p(1000, 0), p(0, 10)]),
        64,
    )
    .unwrap();
    let bb = out.bbox().unwrap();
    assert!(bb.max.x <= 1000 + 10 * 10, "miter spike: {bb:?}");
}

#[test]
fn single_point_path_is_degenerate() {
    let err = path_outline(&path(PathType::Flush, 20, vec![p(5, 5), p(5, 5)]), 64).unwrap_err();
    assert!(matches!(err, GdsError::DegeneratePath(_)), "{err:?}");
}

fn custom(bgn: i32, end: i32, points: Vec<Point>) -> Path {
    let mut pa = path(PathType::Custom, 20, points);
    pa.bgn_extn = bgn;
    pa.end_extn = end;
    pa
}

#[test]
fn negative_extension_equal_to_segment_is_degenerate() {
    let err = path_outline(&custom(-100, 0, vec![p(0, 0), p(100, 0)]), 64).unwrap_err();
    assert!(matches!(err, GdsError::DegeneratePath(_)), "{err:?}");
    let err = path_outline(&custom(0, -100, vec![p(0, 0), p(50, 0), p(50, 100)]), 64).unwrap_err();
    assert!(matches!(err, GdsError::DegeneratePath(_)), "{err:?}");
}

#[test]
fn negative_extension_longer_than_segment_is_degenerate() {
    let err = path_outline(&custom(-150, 0, vec![p(0, 0), p(100, 0)]), 64).unwrap_err();
    assert!(matches!(err, GdsError::DegeneratePath(_)), "{err:?}");
    let err = path_outline(&custom(-60, -60, vec![p(0, 0), p(100, 0)]), 64).unwrap_err();
    assert!(matches!(err, GdsError::DegeneratePath(_)), "{err:?}");
}

#[test]
fn negative_extension_shorter_than_segment_shortens() {
    let out = path_outline(&custom(-30, -20, vec![p(0, 0), p(100, 0)]), 64).unwrap();
    assert_eq!(sorted(out.points), box_vertices(30, -10, 80, 10));
}

#[test]
fn round_segments_are_capped_at_1024() {
    let wide = path(PathType::Round, 2_000_000, vec![p(0, 0), p(100, 0)]);
    let capped = path_outline(&wide, 1024).unwrap();
    // 4 side vertices plus 511 intermediate vertices per 512-segment semicircle.
    assert_eq!(capped.points.len(), 4 + 2 * 511);
    assert_eq!(path_outline(&wide, u32::MAX).unwrap(), capped);
    assert_eq!(path_outline(&wide, 1025).unwrap(), capped);
}
