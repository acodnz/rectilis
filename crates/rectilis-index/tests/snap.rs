// SPDX-License-Identifier: MIT OR Apache-2.0
//! Snapping a point to the geometry near it: the search on polygons handed to it, and the same
//! search over an index through `snap_with`.
use std::fs;

use rectilis_fixtures::library_bytes;
use rectilis_gds::{Boundary, Element, Library, Structure};
use rectilis_geom::Point;
use rectilis_index::build::IndexOptions;
use rectilis_index::model::Control;
use rectilis_index::open_or_build;
use rectilis_index::pick::{SNAP_POLYGONS, Snap, SnapFinder, SnapKind, Snapped, snap_with};
use rectilis_index::query::{LayerFilter, QueryContext, QueryOptions};

/// The snap search: the nearest vertex within the radius, else the nearest point of an edge
/// within it, else the pointer's own dbu; ties are broken the same way whatever the order.
#[test]
fn snap_prefers_vertex_then_edge_then_dbu() {
    let square = [
        Point::new(0, 0),
        Point::new(100, 0),
        Point::new(100, 100),
        Point::new(0, 100),
    ];
    // Near a corner: the corner.
    let mut f = SnapFinder::new(Point::new(97, 104), 10.0);
    assert_eq!(f.polygon(&square), Control::Continue);
    assert_eq!(
        f.result(),
        Snapped {
            at: Point::new(100, 100),
            kind: SnapKind::Vertex
        }
    );
    // Near the middle of an edge, far from the corners: the nearest point of the edge.
    let mut f = SnapFinder::new(Point::new(48, 107), 10.0);
    f.polygon(&square);
    assert_eq!(
        f.result(),
        Snapped {
            at: Point::new(48, 100),
            kind: SnapKind::Edge
        }
    );
    // A slanted edge: the foot of the perpendicular, to the nearest dbu.
    let mut f = SnapFinder::new(Point::new(50, 0), 40.0);
    f.polygon(&[
        Point::new(0, 1),
        Point::new(100, 101),
        Point::new(100, 300),
        Point::new(0, 300),
    ]);
    let s = f.result();
    assert_eq!(s.kind, SnapKind::Edge);
    assert_eq!(s.at, Point::new(25, 26));
    // Nothing within the radius: the pointer's own dbu.
    let mut f = SnapFinder::new(Point::new(500, 500), 10.0);
    f.polygon(&square);
    assert_eq!(
        f.result(),
        Snapped {
            at: Point::new(500, 500),
            kind: SnapKind::Dbu
        }
    );
    // A vertex beats a nearer edge.
    let mut f = SnapFinder::new(Point::new(91, 101), 10.0);
    f.polygon(&square);
    assert_eq!(f.result().at, Point::new(100, 100));
    // Ties: the same answer in either order.
    let a = [Point::new(10, 0), Point::new(20, 0), Point::new(20, 5)];
    let b = [Point::new(-10, 0), Point::new(-20, 0), Point::new(-20, 5)];
    let mut f1 = SnapFinder::new(Point::new(0, 0), 15.0);
    f1.polygon(&a);
    f1.polygon(&b);
    let mut f2 = SnapFinder::new(Point::new(0, 0), 15.0);
    f2.polygon(&b);
    f2.polygon(&a);
    assert_eq!(f1.result(), f2.result());
    // Coordinates at the ends of the range neither overflow nor panic.
    let mut f = SnapFinder::new(Point::new(i64::MAX, i64::MAX), 1e30);
    f.polygon(&[
        Point::new(i64::MIN, i64::MIN),
        Point::new(i64::MAX, i64::MIN),
        Point::new(i64::MAX, i64::MAX - 3),
    ]);
    assert_eq!(f.result().at, Point::new(i64::MAX, i64::MAX - 3));
}

/// The search stops after SNAP_POLYGONS polygons and keeps the best of those it saw.
#[test]
fn snap_stops_after_ten_thousand_polygons() {
    let mut f = SnapFinder::new(Point::new(0, 0), 1e9);
    for i in 0..SNAP_POLYGONS {
        let x = 1000 + i as i64;
        let c = f.polygon(&[Point::new(x, 0), Point::new(x + 1, 0), Point::new(x, 1)]);
        assert_eq!(c, Control::Continue, "polygon {i} of the limit");
    }
    assert!(!f.truncated());
    assert_eq!(
        f.polygon(&[Point::new(1, 0), Point::new(2, 0)]),
        Control::Stop
    );
    assert!(f.truncated());
    assert_eq!(f.polygons(), SNAP_POLYGONS);
    assert_eq!(
        f.result().at,
        Point::new(1000, 0),
        "the past-limit polygon is not used"
    );
}

/// Over an index: the corner of the square near the point, and the point itself far from it.
#[test]
fn snap_with_reads_the_shapes_round_the_point() {
    let dir = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let src = dir.path().join("layout.gds");
    let lib = Library {
        name: "T".into(),
        user_units_per_dbu: 0.001,
        meters_per_dbu: 1e-9,
        structures: vec![Structure {
            name: "TOP".into(),
            elements: vec![Element::Boundary(Boundary {
                layer: 1,
                datatype: 0,
                points: vec![
                    Point::new(0, 0),
                    Point::new(100, 0),
                    Point::new(100, 100),
                    Point::new(0, 100),
                ],
                properties: vec![],
            })],
        }],
    };
    fs::write(&src, library_bytes(&lib).unwrap()).unwrap();
    let (idx, _) = open_or_build(&src, None, &IndexOptions::default(), &mut |_| {}).unwrap();
    let top = idx.cell_by_name("TOP").unwrap();
    let snap = |x: i64, y: i64| {
        let s = Snap {
            top,
            at: Point::new(x, y),
            radius: 10.0,
            layers: LayerFilter::All,
            depth: u32::MAX,
        };
        let opts = QueryOptions::default();
        snap_with(&s, &mut |q, sink| {
            idx.query_with(q, &opts, QueryContext::default(), sink)
        })
        .unwrap()
    };
    assert_eq!(
        snap(97, 104),
        (
            Snapped {
                at: Point::new(100, 100),
                kind: SnapKind::Vertex
            },
            false
        )
    );
    assert_eq!(snap(48, 95).0.kind, SnapKind::Edge);
    assert_eq!(snap(500, 500).0.kind, SnapKind::Dbu);
}
