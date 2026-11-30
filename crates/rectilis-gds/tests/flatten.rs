// SPDX-License-Identifier: MIT OR Apache-2.0
use rectilis_gds::*;
use rectilis_geom::{Point, Polygon, Rect};

fn p(x: i64, y: i64) -> Point {
    Point::new(x, y)
}

fn lib(structures: Vec<Structure>) -> Library {
    Library {
        name: "LIB".into(),
        user_units_per_dbu: 0.001,
        meters_per_dbu: 1e-9,
        structures,
    }
}

fn cell(name: &str, elements: Vec<Element>) -> Structure {
    Structure {
        name: name.into(),
        elements,
    }
}

fn rect(x0: i64, y0: i64, x1: i64, y1: i64) -> Element {
    Element::Boundary(Boundary {
        layer: 1,
        datatype: 0,
        points: vec![p(x0, y0), p(x1, y0), p(x1, y1), p(x0, y1)],
        properties: vec![],
    })
}

fn sref(name: &str, origin: Point, strans: Strans) -> Element {
    Element::Sref(Sref {
        sname: name.into(),
        strans,
        origin,
        properties: vec![],
    })
}

fn bboxes(polys: &[Polygon]) -> Vec<(Point, Point)> {
    let mut v: Vec<(Point, Point)> = polys
        .iter()
        .map(|poly| {
            let Rect { min, max } = poly.bbox().unwrap();
            (min, max)
        })
        .collect();
    v.sort();
    v
}

fn layer1(flat: &FlatLayout) -> &[Polygon] {
    flat.shapes.get(&(1, 0)).map(Vec::as_slice).unwrap_or(&[])
}

#[test]
fn sref_rotation_places_child() {
    let l = lib(vec![
        cell("CHILD", vec![rect(0, 0, 10, 5)]),
        cell(
            "TOP",
            vec![sref(
                "CHILD",
                p(100, 0),
                Strans {
                    angle_deg: 90.0,
                    ..Strans::default()
                },
            )],
        ),
    ]);
    let flat = flatten(&l, "TOP", &FlattenOptions::default()).unwrap();
    assert_eq!(bboxes(layer1(&flat)), vec![(p(95, 0), p(100, 10))]);
}

#[test]
fn aref_produces_cols_times_rows_instances() {
    let l = lib(vec![
        cell("CHILD", vec![rect(0, 0, 10, 10)]),
        cell(
            "TOP",
            vec![Element::Aref(Aref {
                sname: "CHILD".into(),
                strans: Strans::default(),
                cols: 3,
                rows: 2,
                origin: p(0, 0),
                col_point: p(300, 0),
                row_point: p(0, 200),
                properties: vec![],
            })],
        ),
    ]);
    let flat = flatten(&l, "TOP", &FlattenOptions::default()).unwrap();
    let mut expected = vec![];
    for c in 0..3 {
        for r in 0..2 {
            expected.push((p(c * 100, r * 100), p(c * 100 + 10, r * 100 + 10)));
        }
    }
    expected.sort();
    assert_eq!(bboxes(layer1(&flat)), expected);
}

#[test]
fn self_reference_is_a_cycle() {
    let l = lib(vec![cell("A", vec![sref("A", p(0, 0), Strans::default())])]);
    let err = flatten(&l, "A", &FlattenOptions::default()).unwrap_err();
    assert!(
        matches!(err, GdsError::CycleDetected(ref n) if n == "A"),
        "{err:?}"
    );
}

#[test]
fn indirect_cycle() {
    let l = lib(vec![
        cell("A", vec![sref("B", p(0, 0), Strans::default())]),
        cell("B", vec![sref("A", p(0, 0), Strans::default())]),
    ]);
    let err = flatten(&l, "A", &FlattenOptions::default()).unwrap_err();
    assert!(
        matches!(err, GdsError::CycleDetected(ref n) if n == "A"),
        "{err:?}"
    );
}

#[test]
fn missing_child_is_unknown_structure() {
    let l = lib(vec![cell(
        "A",
        vec![sref("NOPE", p(0, 0), Strans::default())],
    )]);
    let err = flatten(&l, "A", &FlattenOptions::default()).unwrap_err();
    assert!(
        matches!(err, GdsError::UnknownStructure(ref n) if n == "NOPE"),
        "{err:?}"
    );
}

#[test]
fn missing_top_is_unknown_structure() {
    let l = lib(vec![cell("A", vec![])]);
    let err = flatten(&l, "B", &FlattenOptions::default()).unwrap_err();
    assert!(
        matches!(err, GdsError::UnknownStructure(ref n) if n == "B"),
        "{err:?}"
    );
}

/// A chain `C0 -> C1 -> ... -> C(levels - 1)` with a box in the last cell.
fn chain(levels: usize) -> Library {
    let mut cells = vec![];
    for i in 0..levels {
        let elems = if i + 1 < levels {
            vec![sref(&format!("C{}", i + 1), p(0, 0), Strans::default())]
        } else {
            vec![rect(0, 0, 1, 1)]
        };
        cells.push(cell(&format!("C{i}"), elems));
    }
    lib(cells)
}

#[test]
fn depth_at_limit_is_allowed() {
    // The deepest cell sits at depth 64 below the top.
    let flat = flatten(&chain(65), "C0", &FlattenOptions::default()).unwrap();
    assert_eq!(layer1(&flat).len(), 1);
}

#[test]
fn depth_limit() {
    let err = flatten(&chain(70), "C0", &FlattenOptions::default()).unwrap_err();
    assert!(
        matches!(err, GdsError::DepthExceeded { limit: 64 }),
        "{err:?}"
    );
}

#[test]
fn multiple_tops_sorted() {
    let l = lib(vec![
        cell("Z", vec![sref("LEAF", p(0, 0), Strans::default())]),
        cell("LEAF", vec![rect(0, 0, 1, 1)]),
        cell("A", vec![]),
    ]);
    assert_eq!(top_structures(&l), vec!["A".to_string(), "Z".to_string()]);
}

#[test]
fn aref_children_are_not_tops() {
    let l = lib(vec![
        cell("LEAF", vec![]),
        cell(
            "TOP",
            vec![Element::Aref(Aref {
                sname: "LEAF".into(),
                strans: Strans::default(),
                cols: 1,
                rows: 1,
                origin: p(0, 0),
                col_point: p(1, 0),
                row_point: p(0, 1),
                properties: vec![],
            })],
        ),
    ]);
    assert_eq!(top_structures(&l), vec!["TOP".to_string()]);
}

fn mag_chain(abs_mag: bool) -> Library {
    lib(vec![
        cell("LEAF", vec![rect(0, 0, 1, 1)]),
        cell(
            "MID",
            vec![sref(
                "LEAF",
                p(10, 0),
                Strans {
                    abs_mag,
                    mag: 3.0,
                    ..Strans::default()
                },
            )],
        ),
        cell(
            "TOP",
            vec![sref(
                "MID",
                p(0, 0),
                Strans {
                    mag: 2.0,
                    ..Strans::default()
                },
            )],
        ),
    ])
}

#[test]
fn abs_mag_ignores_parent_magnification() {
    let opts = FlattenOptions::default();
    let rel = flatten(&mag_chain(false), "TOP", &opts).unwrap();
    assert_eq!(bboxes(layer1(&rel)), vec![(p(20, 0), p(26, 6))]);
    // The placement point is still magnified by the parent; the size is not.
    let abs = flatten(&mag_chain(true), "TOP", &opts).unwrap();
    assert_eq!(bboxes(layer1(&abs)), vec![(p(20, 0), p(23, 3))]);
}

#[test]
fn abs_angle_ignores_parent_rotation() {
    let make = |abs_angle: bool| {
        lib(vec![
            cell("LEAF", vec![rect(0, 0, 10, 5)]),
            cell(
                "MID",
                vec![sref(
                    "LEAF",
                    p(100, 0),
                    Strans {
                        abs_angle,
                        ..Strans::default()
                    },
                )],
            ),
            cell(
                "TOP",
                vec![sref(
                    "MID",
                    p(0, 0),
                    Strans {
                        angle_deg: 90.0,
                        ..Strans::default()
                    },
                )],
            ),
        ])
    };
    let opts = FlattenOptions::default();
    let rel = flatten(&make(false), "TOP", &opts).unwrap();
    assert_eq!(bboxes(layer1(&rel)), vec![(p(-5, 100), p(0, 110))]);
    let abs = flatten(&make(true), "TOP", &opts).unwrap();
    assert_eq!(bboxes(layer1(&abs)), vec![(p(0, 100), p(10, 105))]);
}

#[test]
fn degenerate_boundary_is_skipped() {
    let l = lib(vec![cell(
        "TOP",
        vec![Element::Boundary(Boundary {
            layer: 1,
            datatype: 0,
            points: vec![p(0, 0), p(10, 0), p(0, 0)],
            properties: vec![],
        })],
    )]);
    let flat = flatten(&l, "TOP", &FlattenOptions::default()).unwrap();
    assert!(flat.shapes.is_empty());
}

#[test]
fn box_becomes_polygon_on_boxtype() {
    let l = lib(vec![cell(
        "TOP",
        vec![Element::Box(GdsBox {
            layer: 2,
            boxtype: 7,
            points: vec![p(0, 0), p(10, 0), p(10, 10), p(0, 10), p(0, 0)],
            properties: vec![],
        })],
    )]);
    let flat = flatten(&l, "TOP", &FlattenOptions::default()).unwrap();
    let polys = &flat.shapes[&(2, 7)];
    assert_eq!(polys.len(), 1);
    assert_eq!(polys[0].points.len(), 4);
}

#[test]
fn degenerate_box_is_skipped() {
    let l = lib(vec![cell(
        "TOP",
        vec![Element::Box(GdsBox {
            layer: 2,
            boxtype: 7,
            points: vec![p(0, 0), p(10, 0), p(0, 0)],
            properties: vec![],
        })],
    )]);
    let flat = flatten(&l, "TOP", &FlattenOptions::default()).unwrap();
    assert!(flat.shapes.is_empty());
}

#[test]
fn degenerate_path_is_skipped() {
    let l = lib(vec![cell(
        "TOP",
        vec![Element::Path(Path {
            layer: 1,
            datatype: 0,
            pathtype: PathType::Flush,
            width: 10,
            bgn_extn: 0,
            end_extn: 0,
            points: vec![p(5, 5), p(5, 5)],
            properties: vec![],
        })],
    )]);
    let flat = flatten(&l, "TOP", &FlattenOptions::default()).unwrap();
    assert!(flat.shapes.is_empty());
}

#[test]
fn path_is_outlined_then_transformed() {
    let l = lib(vec![
        cell(
            "CHILD",
            vec![Element::Path(Path {
                layer: 1,
                datatype: 0,
                pathtype: PathType::Flush,
                width: 20,
                bgn_extn: 0,
                end_extn: 0,
                points: vec![p(0, 0), p(100, 0)],
                properties: vec![],
            })],
        ),
        cell(
            "TOP",
            vec![sref(
                "CHILD",
                p(0, 0),
                Strans {
                    angle_deg: 90.0,
                    ..Strans::default()
                },
            )],
        ),
    ]);
    let flat = flatten(&l, "TOP", &FlattenOptions::default()).unwrap();
    assert_eq!(bboxes(layer1(&flat)), vec![(p(-10, 0), p(10, 100))]);
}

#[test]
fn text_origin_is_transformed_and_own_strans_ignored() {
    let l = lib(vec![
        cell(
            "CHILD",
            vec![
                Element::Text(Text {
                    layer: 3,
                    texttype: 1,
                    string: "VDD".into(),
                    origin: p(10, 0),
                    strans: Strans {
                        angle_deg: 45.0,
                        mag: 5.0,
                        ..Strans::default()
                    },
                    presentation: 0,
                    properties: vec![],
                }),
                Element::Node(Node {
                    layer: 4,
                    nodetype: 0,
                    points: vec![p(0, 0)],
                    properties: vec![],
                }),
            ],
        ),
        cell(
            "TOP",
            vec![sref(
                "CHILD",
                p(100, 0),
                Strans {
                    angle_deg: 90.0,
                    ..Strans::default()
                },
            )],
        ),
    ]);
    let flat = flatten(&l, "TOP", &FlattenOptions::default()).unwrap();
    assert_eq!(
        flat.texts,
        vec![FlatText {
            layer: 3,
            texttype: 1,
            string: "VDD".into(),
            origin: p(100, 10),
        }]
    );
    assert!(flat.shapes.is_empty(), "NODE must be ignored");
}

#[cfg(feature = "json")]
#[test]
fn flat_json_shape() {
    let l = lib(vec![cell("TOP", vec![rect(0, 0, 10, 5)])]);
    let flat = flatten(&l, "TOP", &FlattenOptions::default()).unwrap();
    let v = flat_to_json(&l, "TOP", &flat);
    assert_eq!(v["meters_per_dbu"], 1e-9);
    assert_eq!(v["top"], "TOP");
    assert_eq!(v["layers"][0]["layer"], 1);
    assert_eq!(v["layers"][0]["datatype"], 0);
    assert_eq!(
        v["layers"][0]["polygons"][0],
        serde_json::json!([[0, 0], [10, 0], [10, 5], [0, 5]])
    );
    assert_eq!(v["texts"], serde_json::json!([]));
}

fn aref(name: &str, strans: Strans, cols: u16, rows: u16, col: Point, row: Point) -> Element {
    Element::Aref(Aref {
        sname: name.into(),
        strans,
        cols,
        rows,
        origin: p(0, 0),
        col_point: col,
        row_point: row,
        properties: vec![],
    })
}

#[test]
fn rotated_mirrored_aref_places_instances() {
    // Reflect then rotate 90: the child box (0,0)-(10,5) becomes (0,0)-(5,10).
    let st = Strans {
        reflect_x: true,
        angle_deg: 90.0,
        ..Strans::default()
    };
    let l = lib(vec![
        cell("CHILD", vec![rect(0, 0, 10, 5)]),
        cell("TOP", vec![aref("CHILD", st, 2, 2, p(0, 200), p(-200, 0))]),
    ]);
    let flat = flatten(&l, "TOP", &FlattenOptions::default()).unwrap();
    let mut expected: Vec<(Point, Point)> = [(0, 0), (0, 100), (-100, 0), (-100, 100)]
        .iter()
        .map(|&(x, y)| (p(x, y), p(x + 5, y + 10)))
        .collect();
    expected.sort();
    assert_eq!(bboxes(layer1(&flat)), expected);
}

#[test]
fn empty_aref_still_reports_missing_child() {
    let l = lib(vec![cell(
        "TOP",
        vec![aref("NOPE", Strans::default(), 0, 5, p(0, 0), p(0, 10))],
    )]);
    let err = flatten(&l, "TOP", &FlattenOptions::default()).unwrap_err();
    assert!(
        matches!(err, GdsError::UnknownStructure(ref n) if n == "NOPE"),
        "{err:?}"
    );
}

#[test]
fn large_aref_is_walked_lazily() {
    let n = 1000u16;
    let l = lib(vec![
        cell("CHILD", vec![rect(0, 0, 1, 1)]),
        cell(
            "TOP",
            vec![aref(
                "CHILD",
                Strans::default(),
                n,
                n,
                p(i64::from(n) * 10, 0),
                p(0, i64::from(n) * 10),
            )],
        ),
    ]);
    let flat = flatten(&l, "TOP", &FlattenOptions::default()).unwrap();
    assert_eq!(layer1(&flat).len(), usize::from(n) * usize::from(n));
}

#[test]
fn abs_angle_tiny_negative_normalises_below_360() {
    let l = lib(vec![
        cell("CHILD", vec![rect(0, 0, 10, 5)]),
        cell(
            "TOP",
            vec![sref(
                "CHILD",
                p(0, 0),
                Strans {
                    abs_angle: true,
                    angle_deg: -1e-300,
                    ..Strans::default()
                },
            )],
        ),
    ]);
    let flat = flatten(&l, "TOP", &FlattenOptions::default()).unwrap();
    assert_eq!(bboxes(layer1(&flat)), vec![(p(0, 0), p(10, 5))]);
}

fn big_aref() -> Library {
    lib(vec![
        cell("CHILD", vec![rect(0, 0, 10, 10)]),
        cell(
            "TOP",
            vec![Element::Aref(Aref {
                sname: "CHILD".into(),
                strans: Strans::default(),
                cols: 1000,
                rows: 1000,
                origin: p(0, 0),
                col_point: p(100_000, 0),
                row_point: p(0, 100_000),
                properties: vec![],
            })],
        ),
    ])
}

#[test]
fn shape_limit_stops_a_huge_array() {
    let opts = FlattenOptions {
        max_shapes: 10_000,
        ..FlattenOptions::default()
    };
    let err = flatten(&big_aref(), "TOP", &opts).unwrap_err();
    assert!(
        matches!(err, GdsError::TooManyShapes { limit: 10_000 }),
        "{err:?}"
    );
}

#[test]
fn default_shape_limit_allows_a_million_instances() {
    let flat = flatten(&big_aref(), "TOP", &FlattenOptions::default()).unwrap();
    assert_eq!(layer1(&flat).len(), 1_000_000);
}

#[test]
fn shape_limit_counts_texts() {
    let text = Element::Text(Text {
        layer: 1,
        texttype: 0,
        string: "T".into(),
        origin: p(0, 0),
        strans: Strans::default(),
        presentation: 0,
        properties: vec![],
    });
    let l = lib(vec![cell("TOP", vec![text.clone(), text])]);
    let opts = FlattenOptions {
        max_shapes: 1,
        ..FlattenOptions::default()
    };
    let err = flatten(&l, "TOP", &opts).unwrap_err();
    assert!(
        matches!(err, GdsError::TooManyShapes { limit: 1 }),
        "{err:?}"
    );
}

fn aref_of(name: &str, cols: u16, rows: u16) -> Element {
    Element::Aref(Aref {
        sname: name.into(),
        strans: Strans::default(),
        cols,
        rows,
        origin: p(0, 0),
        col_point: p(i64::from(cols), 0),
        row_point: p(0, i64::from(rows)),
        properties: vec![],
    })
}

fn text_el() -> Element {
    Element::Text(Text {
        layer: 1,
        texttype: 0,
        string: "T".into(),
        origin: p(0, 0),
        strans: Strans::default(),
        presentation: 0,
        properties: vec![],
    })
}

#[test]
fn huge_array_of_empty_cell_is_skipped_quickly() {
    let l = lib(vec![
        cell("EMPTY", vec![]),
        cell("TOP", vec![aref_of("EMPTY", 65535, 65535)]),
    ]);
    let opts = FlattenOptions {
        max_instances: u64::MAX,
        ..FlattenOptions::default()
    };
    let flat = flatten(&l, "TOP", &opts).unwrap();
    assert!(flat.shapes.is_empty() && flat.texts.is_empty());
}

#[test]
fn nested_huge_arrays_of_empty_cell_are_skipped_quickly() {
    let l = lib(vec![
        cell("EMPTY", vec![]),
        cell("MID", vec![aref_of("EMPTY", 65535, 65535)]),
        cell("TOP", vec![aref_of("MID", 65535, 65535)]),
    ]);
    let opts = FlattenOptions {
        max_instances: u64::MAX,
        ..FlattenOptions::default()
    };
    let flat = flatten(&l, "TOP", &opts).unwrap();
    assert!(flat.shapes.is_empty() && flat.texts.is_empty());
}

#[test]
fn default_instance_limit_stops_huge_empty_arrays() {
    let l = lib(vec![
        cell("EMPTY", vec![]),
        cell("TOP", vec![aref_of("EMPTY", 65535, 65535)]),
    ]);
    let err = flatten(&l, "TOP", &FlattenOptions::default()).unwrap_err();
    assert!(
        matches!(err, GdsError::TooManyInstances { limit: 200_000_000 }),
        "{err:?}"
    );
}

fn k_srefs_times_m(k: usize, m: u16) -> Library {
    let srefs = (0..k)
        .map(|_| sref("EMPTY", p(0, 0), Strans::default()))
        .collect();
    lib(vec![
        cell("EMPTY", vec![]),
        cell("GROUP", srefs),
        cell("TOP", vec![aref_of("GROUP", m, 1)]),
    ])
}

#[test]
fn instance_limit_counts_nested_instances_of_skipped_arrays() {
    // Visits: M GROUP instances, each with K SREFs, so M + K * M.
    let (k, m) = (100usize, 100u16);
    let total = u64::try_from(k).unwrap() * u64::from(m) + u64::from(m);
    let at = |limit| FlattenOptions {
        max_instances: limit,
        ..FlattenOptions::default()
    };
    flatten(&k_srefs_times_m(k, m), "TOP", &at(total)).unwrap();
    let err = flatten(&k_srefs_times_m(k, m), "TOP", &at(total - 1)).unwrap_err();
    assert!(matches!(err, GdsError::TooManyInstances { .. }), "{err:?}");
}

#[test]
fn shape_limit_is_exact() {
    let l = lib(vec![cell("TOP", vec![text_el(), text_el()])]);
    let at = |limit| FlattenOptions {
        max_shapes: limit,
        ..FlattenOptions::default()
    };
    assert_eq!(flatten(&l, "TOP", &at(2)).unwrap().texts.len(), 2);
    let l3 = lib(vec![cell("TOP", vec![text_el(), text_el(), text_el()])]);
    assert!(matches!(
        flatten(&l3, "TOP", &at(2)).unwrap_err(),
        GdsError::TooManyShapes { limit: 2 }
    ));
}

#[test]
fn instance_limit_is_exact() {
    let l = lib(vec![
        cell("EMPTY", vec![]),
        cell(
            "TOP",
            vec![
                sref("EMPTY", p(0, 0), Strans::default()),
                sref("EMPTY", p(0, 0), Strans::default()),
            ],
        ),
    ]);
    let at = |limit| FlattenOptions {
        max_instances: limit,
        ..FlattenOptions::default()
    };
    flatten(&l, "TOP", &at(2)).unwrap();
    assert!(matches!(
        flatten(&l, "TOP", &at(1)).unwrap_err(),
        GdsError::TooManyInstances { limit: 1 }
    ));
}

fn wire(points: Vec<Point>) -> Element {
    Element::Path(Path {
        layer: 1,
        datatype: 0,
        pathtype: PathType::Flush,
        width: 10,
        bgn_extn: 0,
        end_extn: 0,
        points,
        properties: vec![],
    })
}

fn with_max_points(max_points: u64) -> FlattenOptions {
    FlattenOptions {
        max_points,
        ..FlattenOptions::default()
    }
}

#[test]
fn point_limit_is_exact_at_the_boundary() {
    // Two rectangles and a straight path: 4 + 4 + 4 vertices. A degenerate boundary and a text
    // add none.
    let l = lib(vec![cell(
        "TOP",
        vec![
            rect(0, 0, 10, 10),
            rect(20, 0, 30, 10),
            wire(vec![p(0, 50), p(100, 50)]),
            Element::Boundary(Boundary {
                layer: 1,
                datatype: 0,
                points: vec![p(0, 0), p(5, 5)],
                properties: vec![],
            }),
            text_el(),
        ],
    )]);
    flatten(&l, "TOP", &with_max_points(12)).unwrap();
    let err = flatten(&l, "TOP", &with_max_points(11)).unwrap_err();
    assert!(
        matches!(err, GdsError::TooManyPoints { limit: 11 }),
        "{err:?}"
    );
}

#[test]
fn point_limit_stops_an_array_of_a_big_polygon() {
    // An 8,000-point polygon repeated 10,000 times would hold 80 million vertices.
    let k = 7_998;
    let mut points = vec![p(0, 0), p(2 * (k - 1), 0)];
    points.extend((0..k).rev().map(|i| p(2 * i, 100 + 10 * (i % 2))));
    assert_eq!(points.len(), 8_000);
    let big = Element::Boundary(Boundary {
        layer: 1,
        datatype: 0,
        points,
        properties: vec![],
    });
    let l = lib(vec![
        cell("UNIT", vec![big]),
        cell("TOP", vec![aref_of("UNIT", 100, 100)]),
    ]);
    let err = flatten(&l, "TOP", &with_max_points(100_000)).unwrap_err();
    assert!(
        matches!(err, GdsError::TooManyPoints { limit: 100_000 }),
        "{err:?}"
    );
}

#[test]
fn default_point_limit_is_200_million() {
    assert_eq!(FlattenOptions::default().max_points, 200_000_000);
}
