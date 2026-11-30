// SPDX-License-Identifier: MIT OR Apache-2.0
use rectilis_geom::{PathError, PathSpec, Point, Polygon, Rect, outline_path};

fn p(x: i64, y: i64) -> Point {
    Point::new(x, y)
}

#[test]
fn polygon_as_rect() {
    let r = |v: &[(i64, i64)]| Polygon {
        points: v.iter().map(|&(x, y)| p(x, y)).collect(),
    };
    let want = Some(Rect::from_points(p(0, 0), p(10, 5)));
    assert_eq!(
        r(&[(0, 0), (10, 0), (10, 5), (0, 5)]).as_axis_aligned_rect(),
        want
    );
    assert_eq!(
        r(&[(0, 0), (0, 5), (10, 5), (10, 0)]).as_axis_aligned_rect(),
        want
    );
    assert_eq!(
        r(&[(0, 0), (10, 0), (10, 5), (0, 5), (0, 0)]).as_axis_aligned_rect(),
        want
    );
    assert_eq!(r(&[(0, 0), (10, 0), (0, 5)]).as_axis_aligned_rect(), None);
    assert_eq!(
        r(&[(0, 0), (10, 5), (10, 0), (0, 5)]).as_axis_aligned_rect(),
        None
    );
    assert_eq!(
        r(&[(0, 0), (10, 0), (10, 0), (0, 5)]).as_axis_aligned_rect(),
        None
    );
    // Four collinear points: every edge is axis-aligned, but they do not alternate.
    assert_eq!(
        r(&[(0, 0), (10, 0), (2, 0), (8, 0)]).as_axis_aligned_rect(),
        None
    );
}

#[test]
fn perimeter2_of_unit_square_is_4() {
    let sq = Polygon {
        points: vec![p(0, 0), p(1, 0), p(1, 1), p(0, 1)],
    };
    assert_eq!(sq.perimeter2(), 4);
    assert_eq!(sq.area2(), 2);
}

#[test]
fn long_miter_below_the_limit_is_kept() {
    // A turn of about 163.5 degrees: the miter is about seven half-widths long, under the
    // limit of ten, so the join spikes well past the vertex instead of bevelling.
    let pts = [p(0, 0), p(1000, 0), p(41, 284)];
    let spec = PathSpec {
        points: &pts,
        half_width: 10.0,
        bgn_ext: 0.0,
        end_ext: 0.0,
        round_segments: None,
    };
    let max_x = outline_path(&spec)
        .unwrap()
        .iter()
        .map(|v| v.0)
        .fold(f64::MIN, f64::max);
    assert!(max_x >= 1050.0, "{max_x}");
}

#[test]
fn degenerate_specs_report_why() {
    let spec = |pts: &'static [Point], half_width, ext| PathSpec {
        points: pts,
        half_width,
        bgn_ext: ext,
        end_ext: 0.0,
        round_segments: None,
    };
    const TWO: [Point; 2] = [Point::new(0, 0), Point::new(10, 0)];
    assert_eq!(
        outline_path(&spec(&TWO, 0.0, 0.0)),
        Err(PathError::ZeroWidth)
    );
    assert_eq!(
        outline_path(&spec(&TWO[..1], 5.0, 0.0)),
        Err(PathError::TooFewPoints)
    );
    assert_eq!(
        outline_path(&spec(&TWO, 5.0, -10.0)),
        Err(PathError::ExtensionConsumesSegment)
    );
    assert!(PathError::ZeroWidth.to_string().contains("width"));
}

#[test]
fn area2_is_exact_when_partial_sums_overflow() {
    let (a, b, c, d) = (
        p(i64::MIN, i64::MIN),
        p(i64::MAX, i64::MIN),
        p(i64::MAX, i64::MAX),
        p(i64::MIN, i64::MAX),
    );
    // Out along three sides and straight back: every term cancels, but the running sum of the
    // first three terms is beyond i128.
    let there_and_back = Polygon {
        points: vec![a, b, c, d, c, b],
    };
    assert_eq!(there_and_back.area2(), 0);
    // The true value (about 2^129) does not fit, so the result clamps to the range.
    let square = Polygon {
        points: vec![a, b, c, d],
    };
    assert_eq!(square.area2(), i128::MAX);
    let reversed = Polygon {
        points: vec![d, c, b, a],
    };
    assert_eq!(reversed.area2(), i128::MIN);
}
