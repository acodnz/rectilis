// SPDX-License-Identifier: MIT OR Apache-2.0
//! `path_outline` against the shared `rectilis_geom::outline_path` it delegates to.
use rectilis_gds::{Path, PathType, path_outline};
use rectilis_geom::{PathSpec, Point, outline_path, round_points};

fn p(x: i64, y: i64) -> Point {
    Point::new(x, y)
}

fn gds_path(pathtype: PathType, width: i32, bgn: i32, end: i32, points: Vec<Point>) -> Path {
    Path {
        layer: 1,
        datatype: 0,
        pathtype,
        width,
        bgn_extn: bgn,
        end_extn: end,
        points,
        properties: vec![],
    }
}

#[test]
fn path_outline_matches_outline_path() {
    let cases = [
        gds_path(PathType::Flush, 20, 0, 0, vec![p(0, 0), p(100, 0)]),
        gds_path(
            PathType::Flush,
            20,
            0,
            0,
            vec![p(0, 0), p(100, 0), p(100, 100)],
        ),
        gds_path(PathType::HalfWidth, 20, 0, 0, vec![p(0, 0), p(100, 0)]),
        gds_path(PathType::Round, 20, 0, 0, vec![p(0, 0), p(100, 0)]),
        gds_path(PathType::Round, 2_000_000, 0, 0, vec![p(0, 0), p(100, 0)]),
        gds_path(
            PathType::Flush,
            20,
            0,
            0,
            vec![p(0, 0), p(1000, 0), p(0, 10)],
        ),
        gds_path(
            PathType::Flush,
            -20,
            0,
            0,
            vec![p(0, 0), p(0, 0), p(50, 0), p(100, 0)],
        ),
        gds_path(PathType::Custom, 20, 5, 7, vec![p(0, 0), p(100, 0)]),
        gds_path(
            PathType::Custom,
            20,
            -30,
            20,
            vec![p(0, 0), p(100, 0), p(100, 50)],
        ),
        // Extensions are ignored for non-Custom types.
        gds_path(PathType::Flush, 20, 5, 7, vec![p(0, 0), p(100, 0)]),
    ];
    for pa in cases {
        let half_width = f64::from(pa.width).abs() / 2.0;
        let (bgn_ext, end_ext) = match pa.pathtype {
            PathType::HalfWidth => (half_width, half_width),
            PathType::Custom => (f64::from(pa.bgn_extn), f64::from(pa.end_extn)),
            _ => (0.0, 0.0),
        };
        let spec = PathSpec {
            points: &pa.points,
            half_width,
            bgn_ext,
            end_ext,
            round_segments: (pa.pathtype == PathType::Round).then_some(8),
        };
        let got = round_points(outline_path(&spec).unwrap().into_iter());
        assert_eq!(got, path_outline(&pa, 8).unwrap().points, "{pa:?}");
    }
}
