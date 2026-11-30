// SPDX-License-Identifier: MIT OR Apache-2.0
use rectilis_gds as gds;
use rectilis_geom::Point;
use rectilis_oasis::{
    CTrapezoid, Cell, Circle, ConvertOptions, Element, NameRef, OasisError, OasisLibrary, Path,
    Placement, Polygon, Rectangle, Repetition, Text, Trapezoid, XGeometry, to_gds_library,
};

fn p(x: i64, y: i64) -> Point {
    Point::new(x, y)
}

fn lib_of(elements: Vec<Element>) -> OasisLibrary {
    OasisLibrary {
        version: "1.0".into(),
        unit: 1000.0,
        cells: vec![Cell {
            name: "TOP".into(),
            elements,
            properties: vec![],
            name_properties: vec![],
        }],
        layer_names: vec![],
        properties: vec![],
        name_table_properties: vec![],
        table_offsets: None,
        was_gzipped: false,
    }
}

fn convert(elements: Vec<Element>) -> Vec<gds::Element> {
    convert_with(elements, &ConvertOptions::default()).unwrap()
}

fn convert_with(
    elements: Vec<Element>,
    opts: &ConvertOptions,
) -> Result<Vec<gds::Element>, OasisError> {
    let mut g = to_gds_library(&lib_of(elements), opts)?;
    Ok(g.structures.remove(0).elements)
}

fn rect(at: Point, w: u64, h: u64, rep: Option<Repetition>) -> Element {
    Element::Rectangle(Rectangle {
        layer: 1,
        datatype: 2,
        at,
        width: w,
        height: h,
        repetition: rep,
        properties: vec![],
    })
}

fn pts(e: &gds::Element) -> &[Point] {
    match e {
        gds::Element::Boundary(b) => &b.points,
        other => panic!("not a boundary: {other:?}"),
    }
}

fn trap(at: Point, w: u64, h: u64, vertical: bool, da: i64, db: i64) -> Element {
    Element::Trapezoid(Trapezoid {
        layer: 1,
        datatype: 0,
        at,
        width: w,
        height: h,
        vertical,
        delta_a: da,
        delta_b: db,
        repetition: None,
        properties: vec![],
    })
}

fn ctrap(ctype: u8, w: u64, h: u64) -> Element {
    Element::CTrapezoid(CTrapezoid {
        layer: 1,
        datatype: 0,
        at: p(100, 200),
        ctype,
        width: w,
        height: h,
        repetition: None,
        properties: vec![],
    })
}

#[test]
fn units_convert() {
    let g = to_gds_library(&lib_of(vec![]), &ConvertOptions::default()).unwrap();
    assert_eq!(g.name, "OASIS");
    assert_eq!(g.meters_per_dbu, 1e-6 / 1000.0);
    assert_eq!(g.user_units_per_dbu, 1.0 / 1000.0);
    assert_eq!(g.structures[0].name, "TOP");
}

#[test]
fn rectangle_and_polygon() {
    let out = convert(vec![
        rect(p(10, 20), 5, 7, None),
        Element::Polygon(Polygon {
            layer: 3,
            datatype: 4,
            points: vec![p(0, 0), p(4, 0), p(0, 4)],
            repetition: None,
            properties: vec![],
        }),
    ]);
    assert_eq!(pts(&out[0]), [p(10, 20), p(15, 20), p(15, 27), p(10, 27)]);
    match &out[0] {
        gds::Element::Boundary(b) => assert_eq!((b.layer, b.datatype), (1, 2)),
        _ => unreachable!(),
    }
    assert_eq!(pts(&out[1]), [p(0, 0), p(4, 0), p(0, 4)]);
}

#[test]
fn degenerate_shapes_are_skipped() {
    let out = convert(vec![
        rect(p(0, 0), 0, 5, None),
        rect(p(0, 0), 5, 0, None),
        trap(p(0, 0), 0, 5, false, 0, 0),
        ctrap(24, 0, 5),
        Element::Circle(Circle {
            layer: 1,
            datatype: 0,
            centre: p(0, 0),
            radius: 0,
            repetition: None,
            properties: vec![],
        }),
        Element::XGeometry(XGeometry {
            layer: 1,
            datatype: 0,
            attribute: 0,
            data: vec![1],
            at: p(0, 0),
            repetition: None,
            properties: vec![],
        }),
    ]);
    assert!(out.is_empty());
}

#[test]
fn trapezoids_both_orientations() {
    // Horizontal: delta-a = xP - xR, delta-b = xQ - xS (§28.6).
    let out = convert(vec![
        trap(p(0, 0), 10, 4, false, 3, 0),
        trap(p(0, 0), 10, 4, false, -2, -3),
        trap(p(0, 0), 10, 4, true, 3, 0),
        trap(p(0, 0), 10, 4, true, -2, -3),
        // Triangle: the bottom collapses to a point.
        trap(p(0, 0), 10, 4, false, 0, 10),
    ]);
    assert_eq!(pts(&out[0]), [p(0, 0), p(10, 0), p(10, 4), p(3, 4)]);
    assert_eq!(pts(&out[1]), [p(2, 0), p(10, 0), p(7, 4), p(0, 4)]);
    // Vertical: delta-a = yP - yR, delta-b = yQ - yS (§28.7).
    assert_eq!(pts(&out[2]), [p(0, 3), p(10, 0), p(10, 4), p(0, 4)]);
    assert_eq!(pts(&out[3]), [p(0, 0), p(10, 2), p(10, 4), p(0, 1)]);
    assert_eq!(pts(&out[4]), [p(0, 0), p(10, 4), p(0, 4)]);
}

#[test]
fn invalid_trapezoids_are_errors() {
    for (v, da, db) in [
        (false, 11, 0),  // P outside the box
        (false, 0, -11), // Q outside the box
        (false, -8, 8),  // sides cross: R right of S
        (true, -3, 3),   // sides cross: R above S
        (true, 20, 0),
    ] {
        let err = convert_with(
            vec![trap(p(0, 0), 10, 4, v, da, db)],
            &ConvertOptions::default(),
        )
        .unwrap_err();
        assert!(
            matches!(err, OasisError::InvalidValue { .. }),
            "{v} {da} {db}: {err:?}"
        );
    }
}

#[test]
fn every_ctrapezoid_type() {
    let o = |v: &[(i64, i64)]| {
        v.iter()
            .map(|&(x, y)| p(100 + x, 200 + y))
            .collect::<Vec<_>>()
    };
    // (type, w, h, vertices relative to the lower-left corner), §29.5 Figure 29-1.
    type Case = (u8, u64, u64, Vec<(i64, i64)>);
    let cases: Vec<Case> = vec![
        (0, 10, 4, vec![(0, 0), (10, 0), (6, 4), (0, 4)]),
        (1, 10, 4, vec![(0, 0), (6, 0), (10, 4), (0, 4)]),
        (2, 10, 4, vec![(0, 0), (10, 0), (10, 4), (4, 4)]),
        (3, 10, 4, vec![(4, 0), (10, 0), (10, 4), (0, 4)]),
        (4, 10, 4, vec![(0, 0), (10, 0), (6, 4), (4, 4)]),
        (5, 10, 4, vec![(4, 0), (6, 0), (10, 4), (0, 4)]),
        (6, 10, 4, vec![(0, 0), (6, 0), (10, 4), (4, 4)]),
        (7, 10, 4, vec![(4, 0), (10, 0), (6, 4), (0, 4)]),
        (8, 4, 10, vec![(0, 0), (4, 0), (4, 6), (0, 10)]),
        (9, 4, 10, vec![(0, 0), (4, 0), (4, 10), (0, 6)]),
        (10, 4, 10, vec![(0, 0), (4, 4), (4, 10), (0, 10)]),
        (11, 4, 10, vec![(0, 4), (4, 0), (4, 10), (0, 10)]),
        (12, 4, 10, vec![(0, 0), (4, 4), (4, 6), (0, 10)]),
        (13, 4, 10, vec![(0, 4), (4, 0), (4, 10), (0, 6)]),
        (14, 4, 10, vec![(0, 0), (4, 4), (4, 10), (0, 6)]),
        (15, 4, 10, vec![(0, 4), (4, 0), (4, 6), (0, 10)]),
        (16, 5, 5, vec![(0, 0), (5, 0), (0, 5)]),
        (17, 5, 5, vec![(0, 0), (5, 5), (0, 5)]),
        (18, 5, 5, vec![(0, 0), (5, 0), (5, 5)]),
        (19, 5, 5, vec![(5, 0), (5, 5), (0, 5)]),
        (20, 8, 4, vec![(0, 0), (8, 0), (4, 4)]),
        (21, 8, 4, vec![(4, 0), (8, 4), (0, 4)]),
        (22, 4, 8, vec![(0, 0), (4, 4), (0, 8)]),
        (23, 4, 8, vec![(4, 0), (4, 8), (0, 4)]),
        (24, 6, 3, vec![(0, 0), (6, 0), (6, 3), (0, 3)]),
        (25, 5, 5, vec![(0, 0), (5, 0), (5, 5), (0, 5)]),
    ];
    for (t, w, h, v) in cases {
        let out = convert(vec![ctrap(t, w, h)]);
        assert_eq!(pts(&out[0]), o(&v), "ctype {t}");
    }
}

#[test]
fn path_extension_mapping() {
    let mk = |hw, s, e| {
        Element::Path(Path {
            layer: 5,
            datatype: 6,
            half_width: hw,
            start_extension: s,
            end_extension: e,
            points: vec![p(0, 0), p(10, 0)],
            repetition: None,
            properties: vec![],
        })
    };
    let out = convert(vec![mk(3, 3, 3), mk(3, 0, 0), mk(3, 1, 2)]);
    let get = |i: usize| match &out[i] {
        gds::Element::Path(p) => p.clone(),
        _ => panic!(),
    };
    assert_eq!(
        (get(0).pathtype, get(0).width),
        (gds::PathType::HalfWidth, 6)
    );
    assert_eq!(get(1).pathtype, gds::PathType::Flush);
    let c = get(2);
    assert_eq!(
        (c.pathtype, c.bgn_extn, c.end_extn),
        (gds::PathType::Custom, 1, 2)
    );
    let err = convert_with(vec![mk(1 << 31, 0, 0)], &ConvertOptions::default()).unwrap_err();
    assert!(matches!(
        err,
        OasisError::InvalidValue {
            what: "path width",
            ..
        }
    ));
}

#[test]
fn tiny_circle_has_no_repeated_vertices() {
    // At radius 1 the 64 rounded vertices collapse onto a few grid points; the polygon must not
    // keep the repeats (watch item from the OASIS oracle).
    for radius in [1, 2, 3] {
        let c = Element::Circle(Circle {
            layer: 1,
            datatype: 0,
            centre: p(100, 100),
            radius,
            repetition: None,
            properties: vec![],
        });
        let out = convert(vec![c]);
        let v = pts(&out[0]);
        assert!(v.len() >= 3, "radius {radius}: {v:?}");
        for (i, q) in v.iter().enumerate() {
            assert_ne!(*q, v[(i + 1) % v.len()], "radius {radius}: repeat in {v:?}");
        }
    }
}

#[test]
fn circle_vertices_round_half_away() {
    let opts = ConvertOptions {
        circle_segments: 8,
        ..Default::default()
    };
    let c = Element::Circle(Circle {
        layer: 1,
        datatype: 0,
        centre: p(100, 100),
        radius: 10,
        repetition: None,
        properties: vec![],
    });
    let out = convert_with(vec![c], &opts).unwrap();
    // 10 * cos(45 degrees) = 7.07 rounds to 7.
    assert_eq!(
        pts(&out[0]),
        [
            p(110, 100),
            p(107, 107),
            p(100, 110),
            p(93, 107),
            p(90, 100),
            p(93, 93),
            p(100, 90),
            p(107, 93)
        ]
    );
}

#[test]
fn geometry_repetition_expands() {
    let out = convert(vec![rect(
        p(0, 0),
        2,
        2,
        Some(Repetition::Grid {
            cols: 2,
            rows: 2,
            col_step: p(10, 0),
            row_step: p(0, 20),
        }),
    )]);
    assert_eq!(out.len(), 4);
    let origins: Vec<_> = out.iter().map(|e| pts(e)[0]).collect();
    assert!(origins.contains(&p(10, 20)) && origins.contains(&p(0, 20)));
}

#[test]
fn text_repetition_and_conversion() {
    let out = convert(vec![Element::Text(Text {
        string: NameRef::Name("hi".into()),
        layer: 7,
        texttype: 8,
        at: p(5, 5),
        repetition: Some(Repetition::Explicit {
            offsets: vec![p(0, 0), p(3, 4)],
        }),
        properties: vec![],
    })]);
    match (&out[0], &out[1]) {
        (gds::Element::Text(a), gds::Element::Text(b)) => {
            assert_eq!((a.string.as_str(), a.layer, a.texttype), ("hi", 7, 8));
            assert_eq!((a.origin, b.origin), (p(5, 5), p(8, 9)));
        }
        _ => panic!(),
    }
}

fn placement(rep: Option<Repetition>) -> Element {
    Element::Placement(Placement {
        cell: NameRef::Name("SUB".into()),
        at: p(100, 200),
        flip: true,
        magnification: 2.0,
        angle_deg: 90.0,
        repetition: rep,
        properties: vec![],
    })
}

#[test]
fn single_placement_maps_transform() {
    let out = convert(vec![placement(None)]);
    match &out[0] {
        gds::Element::Sref(s) => {
            assert_eq!(s.sname, "SUB");
            assert_eq!(s.origin, p(100, 200));
            assert!(s.strans.reflect_x && !s.strans.abs_mag && !s.strans.abs_angle);
            assert_eq!((s.strans.mag, s.strans.angle_deg), (2.0, 90.0));
        }
        _ => panic!(),
    }
}

#[test]
fn grid_placement_becomes_aref() {
    let out = convert(vec![placement(Some(Repetition::Grid {
        cols: 3,
        rows: 4,
        col_step: p(10, 1),
        row_step: p(-2, 20),
    }))]);
    assert_eq!(out.len(), 1);
    match &out[0] {
        gds::Element::Aref(a) => {
            assert_eq!((a.cols, a.rows, a.origin), (3, 4, p(100, 200)));
            assert_eq!(a.col_point, p(130, 203));
            assert_eq!(a.row_point, p(92, 280));
        }
        _ => panic!(),
    }
}

#[test]
fn line_placement_becomes_one_row_aref_and_flattens() {
    let top = lib_of(vec![Element::Placement(Placement {
        cell: NameRef::Name("SUB".into()),
        at: p(0, 0),
        flip: false,
        magnification: 1.0,
        angle_deg: 0.0,
        repetition: Some(Repetition::Line {
            count: 3,
            step: p(10, 10),
        }),
        properties: vec![],
    })]);
    let mut lib = top;
    lib.cells.push(Cell {
        name: "SUB".into(),
        elements: vec![rect(p(0, 0), 2, 2, None)],
        properties: vec![],
        name_properties: vec![],
    });
    let g = to_gds_library(&lib, &ConvertOptions::default()).unwrap();
    match &g.structures[0].elements[0] {
        gds::Element::Aref(a) => {
            assert_eq!((a.cols, a.rows), (3, 1));
            assert_eq!(a.col_point, p(30, 30));
            // The row vector is non-degenerate: a quarter turn of the column vector.
            assert_eq!(a.row_point, p(-10, 10));
        }
        _ => panic!(),
    }
    let flat = gds::flatten(&g, "TOP", &gds::FlattenOptions::default()).unwrap();
    let polys = &flat.shapes[&(1, 2)];
    assert_eq!(polys.len(), 3);
    let mut firsts: Vec<_> = polys
        .iter()
        .map(|q| q.points.iter().min().copied().unwrap())
        .collect();
    firsts.sort();
    assert_eq!(firsts, [p(0, 0), p(10, 10), p(20, 20)]);
}

#[test]
fn explicit_placement_becomes_srefs() {
    let out = convert(vec![placement(Some(Repetition::Explicit {
        offsets: vec![p(0, 0), p(5, 6), p(7, 8)],
    }))]);
    assert_eq!(out.len(), 3);
    let origins: Vec<_> = out
        .iter()
        .map(|e| match e {
            gds::Element::Sref(s) => s.origin,
            _ => panic!(),
        })
        .collect();
    assert_eq!(origins, [p(100, 200), p(105, 206), p(107, 208)]);
}

#[test]
fn oversized_grid_placement_becomes_srefs() {
    let out = convert(vec![placement(Some(Repetition::Grid {
        cols: 65_536,
        rows: 2,
        col_step: p(1, 0),
        row_step: p(0, 1),
    }))]);
    assert_eq!(out.len(), 131_072);
    assert!(out.iter().all(|e| matches!(e, gds::Element::Sref(_))));
}

#[test]
fn huge_repetition_hits_max_elements() {
    let rep = Some(Repetition::Grid {
        cols: 1 << 40,
        rows: 1 << 40,
        col_step: p(1, 0),
        row_step: p(0, 1),
    });
    let err = convert_with(vec![rect(p(0, 0), 1, 1, rep)], &ConvertOptions::default()).unwrap_err();
    assert!(matches!(
        err,
        OasisError::TooManyElements { limit: 50_000_000 }
    ));
}

#[test]
fn many_points_hit_max_points() {
    let opts = ConvertOptions {
        max_points: 100,
        ..Default::default()
    };
    let rep = Some(Repetition::Line {
        count: 30,
        step: p(5, 0),
    });
    let err = convert_with(vec![rect(p(0, 0), 1, 1, rep)], &opts).unwrap_err();
    assert!(matches!(err, OasisError::TooManyPoints { limit: 100 }));
    // 25 rectangles of four vertices fit exactly.
    let rep = Some(Repetition::Line {
        count: 25,
        step: p(5, 0),
    });
    assert_eq!(
        convert_with(vec![rect(p(0, 0), 1, 1, rep)], &opts)
            .unwrap()
            .len(),
        25
    );
}

#[test]
fn layer_above_65535_is_error() {
    let mut r = rect(p(0, 0), 1, 1, None);
    if let Element::Rectangle(x) = &mut r {
        x.layer = 65_536;
    }
    let err = convert_with(vec![r], &ConvertOptions::default()).unwrap_err();
    assert!(matches!(
        err,
        OasisError::LayerOutOfRange { value: 65_536, .. }
    ));
    let mut r = rect(p(0, 0), 1, 1, None);
    if let Element::Rectangle(x) = &mut r {
        x.layer = 65_535;
        x.datatype = 65_535;
    }
    assert_eq!(convert(vec![r]).len(), 1);
}

#[test]
fn placement_transform_follows_the_section_23_matrix() {
    // §23.1 with F=1, angle 90, magnification 2: (p, q) maps to (2q, 2p), then translates.
    let mut lib = lib_of(vec![placement(None)]);
    lib.cells.push(Cell {
        name: "SUB".into(),
        elements: vec![rect(p(0, 0), 1, 1, None)],
        properties: vec![],
        name_properties: vec![],
    });
    let g = to_gds_library(&lib, &ConvertOptions::default()).unwrap();
    let flat = gds::flatten(&g, "TOP", &gds::FlattenOptions::default()).unwrap();
    let mut got = flat.shapes[&(1, 2)][0].points.clone();
    got.sort();
    assert_eq!(got, [p(100, 200), p(100, 202), p(102, 200), p(102, 202)]);
    // The corner (1, 0) lands at (100, 202): the flip happens before the rotation.
    assert!(flat.shapes[&(1, 2)][0].points.contains(&p(100, 202)));
}

fn aref_of(out: &[gds::Element]) -> &gds::Aref {
    match &out[0] {
        gds::Element::Aref(a) => a,
        other => panic!("not an aref: {other:?}"),
    }
}

fn cross(a: &gds::Aref) -> i128 {
    let (cx, cy) = (a.col_point.x - a.origin.x, a.col_point.y - a.origin.y);
    let (rx, ry) = (a.row_point.x - a.origin.x, a.row_point.y - a.origin.y);
    i128::from(cx) * i128::from(ry) - i128::from(cy) * i128::from(rx)
}

#[test]
fn single_row_and_column_grids_keep_a_non_degenerate_lattice() {
    // One row whose file step is zero.
    let out = convert(vec![placement(Some(Repetition::Grid {
        cols: 3,
        rows: 1,
        col_step: p(10, 0),
        row_step: p(0, 0),
    }))]);
    assert_ne!(cross(aref_of(&out)), 0);
    // One column whose file step is zero.
    let out = convert(vec![placement(Some(Repetition::Grid {
        cols: 1,
        rows: 3,
        col_step: p(0, 0),
        row_step: p(0, 10),
    }))]);
    assert_ne!(cross(aref_of(&out)), 0);
    // A non-zero file step on the singleton dimension is kept as given.
    let out = convert(vec![placement(Some(Repetition::Grid {
        cols: 3,
        rows: 1,
        col_step: p(10, 0),
        row_step: p(0, 7),
    }))]);
    assert_eq!(aref_of(&out).row_point, p(100, 207));
}

#[test]
fn collinear_lattice_becomes_srefs() {
    let out = convert(vec![placement(Some(Repetition::Line {
        count: 3,
        step: p(0, 0),
    }))]);
    assert_eq!(out.len(), 3);
    assert!(out.iter().all(|e| matches!(e, gds::Element::Sref(_))));
    let out = convert(vec![placement(Some(Repetition::Grid {
        cols: 2,
        rows: 2,
        col_step: p(10, 0),
        row_step: p(20, 0),
    }))]);
    assert_eq!(out.len(), 4);
    assert!(out.iter().all(|e| matches!(e, gds::Element::Sref(_))));
}

#[test]
fn inconsistent_ctrapezoid_dimensions_are_errors() {
    // §29.8: types 0-3 need w >= h, 4-7 w >= 2h, 8-11 h >= w, 12-15 h >= 2w.
    for (t, w, h) in [(0, 3, 4), (3, 3, 4), (4, 7, 4), (8, 5, 4), (12, 4, 7)] {
        let err = convert_with(vec![ctrap(t, w, h)], &ConvertOptions::default()).unwrap_err();
        assert!(matches!(err, OasisError::InvalidValue { .. }), "type {t}");
    }
    // The boundary values are fine.
    assert_eq!(convert(vec![ctrap(4, 8, 4)]).len(), 1);
    assert_eq!(convert(vec![ctrap(12, 4, 8)]).len(), 1);
}

#[test]
fn huge_circle_segments_fail_before_allocating() {
    let c = Element::Circle(Circle {
        layer: 1,
        datatype: 0,
        centre: p(0, 0),
        radius: 10,
        repetition: None,
        properties: vec![],
    });
    let opts = ConvertOptions {
        circle_segments: u32::MAX,
        ..Default::default()
    };
    let err = convert_with(vec![c], &opts).unwrap_err();
    assert!(matches!(
        err,
        OasisError::TooManyPoints { limit: 200_000_000 }
    ));
}

fn text_of(string: &str, rep: Option<Repetition>) -> Element {
    Element::Text(Text {
        string: NameRef::Name(string.into()),
        layer: 1,
        texttype: 0,
        at: p(0, 0),
        repetition: rep,
        properties: vec![],
    })
}

fn line(count: u64) -> Option<Repetition> {
    Some(Repetition::Line {
        count,
        step: p(5, 0),
    })
}

#[test]
fn repeated_text_is_charged_per_instance_string_bytes() {
    let opts = ConvertOptions {
        max_string_bytes: 10_000,
        ..Default::default()
    };
    let s = "T".repeat(1000);
    // Only the copies beyond the first are charged: eleven instances cost ten copies of 1000
    // bytes and fit exactly; twelve do not.
    assert_eq!(
        convert_with(vec![text_of(&s, line(11))], &opts)
            .unwrap()
            .len(),
        11
    );
    let err = convert_with(vec![text_of(&s, line(12))], &opts).unwrap_err();
    assert!(matches!(err, OasisError::TooManyBytes { limit: 10_000 }));
}

#[test]
fn huge_text_repetition_fails_before_allocating() {
    // 64 KB times a 7000 by 7000 grid is 3 TB; the default limits must refuse it up front.
    let s = "T".repeat(64 << 10);
    let rep = Some(Repetition::Grid {
        cols: 7000,
        rows: 7000,
        col_step: p(1, 0),
        row_step: p(0, 1),
    });
    let err = convert_with(vec![text_of(&s, rep)], &ConvertOptions::default()).unwrap_err();
    assert!(matches!(err, OasisError::TooManyBytes { .. }));
}

#[test]
fn expanded_placement_is_charged_per_instance_cell_name_bytes() {
    let opts = ConvertOptions {
        max_string_bytes: 5_000,
        ..Default::default()
    };
    let place = |count: u64| {
        // An explicit repetition cannot be an Aref, so every instance is an Sref.
        let offsets = (0..count).map(|k| p(k as i64 * 10, 0)).collect();
        Element::Placement(Placement {
            cell: NameRef::Name("C".repeat(1000)),
            at: p(0, 0),
            flip: false,
            magnification: 1.0,
            angle_deg: 0.0,
            repetition: Some(Repetition::Explicit { offsets }),
            properties: vec![],
        })
    };
    assert_eq!(convert_with(vec![place(6)], &opts).unwrap().len(), 6);
    let err = convert_with(vec![place(7)], &opts).unwrap_err();
    assert!(matches!(err, OasisError::TooManyBytes { limit: 5_000 }));
}

#[test]
fn an_aref_and_a_single_text_charge_nothing() {
    let opts = ConvertOptions {
        max_string_bytes: 0,
        ..Default::default()
    };
    let e = Element::Placement(Placement {
        cell: NameRef::Name("C".repeat(1000)),
        at: p(0, 0),
        flip: false,
        magnification: 1.0,
        angle_deg: 0.0,
        repetition: Some(Repetition::Grid {
            cols: 100,
            rows: 100,
            col_step: p(10, 0),
            row_step: p(0, 10),
        }),
        properties: vec![],
    });
    let out = convert_with(vec![e], &opts).unwrap();
    assert!(matches!(out[0], gds::Element::Aref(_)));
    let one = convert_with(vec![text_of(&"T".repeat(5000), None)], &opts).unwrap();
    assert_eq!(one.len(), 1);
}

fn layered(layer: u64, datatype: u64, w: u64, h: u64) -> Element {
    Element::Rectangle(Rectangle {
        layer,
        datatype,
        at: p(0, 0),
        width: w,
        height: h,
        repetition: None,
        properties: vec![],
    })
}

#[test]
fn zero_area_rectangle_still_checks_layer_and_datatype() {
    for (layer, datatype) in [(65_536, 0), (0, 65_536)] {
        for (w, h) in [(0, 5), (5, 0), (0, 0), (5, 5)] {
            let err = convert_with(vec![layered(layer, datatype, w, h)], &Default::default())
                .unwrap_err();
            assert!(
                matches!(err, OasisError::LayerOutOfRange { value: 65_536, .. }),
                "layer {layer} datatype {datatype} size {w}x{h}: {err:?}"
            );
        }
    }
    // The limit itself is fine, also for a zero-area rectangle, which is then skipped.
    assert!(
        convert(vec![layered(65_535, 65_535, 0, 5)]).is_empty(),
        "zero-area rectangle is skipped"
    );
}

#[test]
fn texttype_and_text_layer_above_65535_are_errors() {
    let text = |layer, texttype| {
        Element::Text(Text {
            string: NameRef::Name("T".into()),
            layer,
            texttype,
            at: p(0, 0),
            repetition: None,
            properties: vec![],
        })
    };
    for (layer, texttype) in [(65_536, 0), (0, 65_536)] {
        let err = convert_with(vec![text(layer, texttype)], &Default::default()).unwrap_err();
        assert!(matches!(
            err,
            OasisError::LayerOutOfRange { value: 65_536, .. }
        ));
    }
}

#[test]
fn conversion_errors_for_layers_carry_offset_zero() {
    let err = convert_with(vec![layered(70_000, 0, 5, 5)], &Default::default()).unwrap_err();
    assert!(matches!(
        err,
        OasisError::LayerOutOfRange {
            offset: 0,
            value: 70_000
        }
    ));
}

#[test]
fn an_empty_grid_converts_to_nothing_without_looping() {
    // A hand-built grid with no rows has no instances; the outer loop must not spin over its
    // 2^64 - 1 columns.
    for (cols, rows) in [(u64::MAX, 0), (0, u64::MAX), (0, 0)] {
        let rep = Some(Repetition::Grid {
            cols,
            rows,
            col_step: p(1, 0),
            row_step: p(0, 1),
        });
        assert!(convert(vec![rect(p(0, 0), 1, 1, rep)]).is_empty());
    }
}

// Overflow regressions: the degeneracy check once summed shoelace terms in one i128, which
// panics in debug builds for vertices near the i64 limits.

fn circle_of(radius: u64) -> Element {
    Element::Circle(Circle {
        layer: 1,
        datatype: 0,
        centre: p(0, 0),
        radius,
        repetition: None,
        properties: vec![],
    })
}

#[test]
fn circle_of_maximum_radius_does_not_overflow() {
    // Either a polygon or an error is acceptable; a panic is not.
    let _ = convert_with(vec![circle_of(i64::MAX as u64)], &ConvertOptions::default());
    let _ = convert_with(vec![circle_of(u64::MAX)], &ConvertOptions::default());
}

#[test]
fn trapezoid_at_the_i64_corner_does_not_overflow() {
    let t = trap(p(i64::MIN, i64::MIN), u64::MAX, u64::MAX, false, 0, 0);
    let out = convert_with(vec![t], &ConvertOptions::default()).unwrap();
    assert_eq!(out.len(), 1);
    let v = pts(&out[0]);
    assert_eq!(v.len(), 4);
    assert_eq!(v[0], p(i64::MIN, i64::MIN));
}

#[test]
fn ctrapezoid_at_the_i64_corner_does_not_overflow() {
    let c = Element::CTrapezoid(CTrapezoid {
        layer: 1,
        datatype: 0,
        at: p(i64::MIN, i64::MIN),
        ctype: 0,
        width: u64::MAX,
        height: u64::MAX,
        repetition: None,
        properties: vec![],
    });
    let out = convert_with(vec![c], &ConvertOptions::default()).unwrap();
    assert_eq!(out.len(), 1);
}

#[test]
fn collinear_extreme_vertices_still_count_as_degenerate() {
    // A zero-width trapezoid spanning the whole i64 range has no area, however large the terms.
    let t = trap(p(i64::MIN, i64::MIN), 0, u64::MAX, true, 0, 0);
    assert!(convert(vec![t]).is_empty());
}

#[test]
fn lattice_offsets_that_overflow_are_errors() {
    let rep = Repetition::Grid {
        cols: 3,
        rows: 3,
        col_step: p(i64::MAX, 0),
        row_step: p(i64::MAX, 0),
    };
    let err = convert_with(
        vec![rect(p(0, 0), 1, 1, Some(rep))],
        &ConvertOptions::default(),
    );
    assert!(err.is_err());
}

#[test]
fn maximum_radius_circle_file_converts_without_panicking() {
    use rectilis_oasis::{
        NameMode, ReadOptions, Validation, WriteOptions, parse_oasis, write_oasis,
    };
    let opts = WriteOptions {
        names: NameMode::Inline,
        strict: false,
        cblocks: false,
        validation: Validation::None,
        table_offsets_in_end: false,
        use_modal: true,
    };
    let mut bytes = Vec::new();
    write_oasis(&lib_of(vec![circle_of(i64::MAX as u64)]), &opts, &mut bytes).unwrap();
    let lib = parse_oasis(&bytes, &ReadOptions::default()).unwrap();
    let _ = to_gds_library(&lib, &ConvertOptions::default());
}

// Deferred minors from the reader plan.

#[test]
fn aref_corner_overflow_falls_back_to_srefs_when_every_instance_fits() {
    // The far point is origin + 2 * step = 2 * (i64::MAX / 2 + 1), which is out of range, while
    // the instances at 0 and step fit.
    let step = i64::MAX / 2 + 1;
    let rep = Repetition::Line {
        count: 2,
        step: p(step, 0),
    };
    let out = convert(vec![placement(Some(rep))]);
    assert_eq!(out.len(), 2);
    let origins: Vec<_> = out
        .iter()
        .map(|e| match e {
            gds::Element::Sref(s) => s.origin,
            other => panic!("not an sref: {other:?}"),
        })
        .collect();
    assert_eq!(origins, vec![p(100, 200), p(100 + step, 200)]);
}

#[test]
fn aref_corner_overflow_still_errors_when_an_instance_overflows() {
    let rep = Repetition::Line {
        count: 3,
        step: p(i64::MAX / 2 + 1, 0),
    };
    // The third instance sits at 2 * step, out of range.
    let err = convert_with(vec![placement(Some(rep))], &ConvertOptions::default());
    assert!(matches!(
        err,
        Err(OasisError::InvalidValue {
            what: "coordinate overflow",
            ..
        })
    ));
}

#[test]
fn circle_radius_is_exact_up_to_two_to_the_53() {
    let limit = 1u64 << 53;
    let out = convert(vec![circle_of(limit)]);
    assert_eq!(out.len(), 1);
    assert!(pts(&out[0]).contains(&p(limit as i64, 0)));
    let err = convert_with(vec![circle_of(limit + 1)], &ConvertOptions::default());
    assert!(matches!(
        err,
        Err(OasisError::InvalidValue {
            what: "circle radius above 2^53",
            ..
        })
    ));
}

fn grid_2x2() -> Option<Repetition> {
    Some(Repetition::Grid {
        cols: 2,
        rows: 2,
        col_step: p(100, 0),
        row_step: p(0, 100),
    })
}

#[test]
fn path_repetition_expands_through_convert() {
    let path = Element::Path(Path {
        layer: 1,
        datatype: 0,
        half_width: 5,
        start_extension: 0,
        end_extension: 0,
        points: vec![p(0, 0), p(50, 0)],
        repetition: grid_2x2(),
        properties: vec![],
    });
    let out = convert(vec![path]);
    assert_eq!(out.len(), 4);
    let mut starts: Vec<_> = out
        .iter()
        .map(|e| match e {
            gds::Element::Path(q) => (q.width, q.points[0]),
            other => panic!("not a path: {other:?}"),
        })
        .collect();
    starts.sort_by_key(|(_, q)| (q.x, q.y));
    assert_eq!(
        starts,
        vec![
            (10, p(0, 0)),
            (10, p(0, 100)),
            (10, p(100, 0)),
            (10, p(100, 100))
        ]
    );
}

#[test]
fn polygon_repetition_expands_through_convert() {
    let poly = Element::Polygon(Polygon {
        layer: 1,
        datatype: 0,
        points: vec![p(0, 0), p(10, 0), p(0, 10)],
        repetition: grid_2x2(),
        properties: vec![],
    });
    let out = convert(vec![poly]);
    assert_eq!(out.len(), 4);
    let mut firsts: Vec<_> = out.iter().map(|e| pts(e)[0]).collect();
    firsts.sort_by_key(|q| (q.x, q.y));
    assert_eq!(firsts, vec![p(0, 0), p(0, 100), p(100, 0), p(100, 100)]);
}

#[test]
fn circle_repetition_expands_through_convert() {
    let circle = Element::Circle(Circle {
        layer: 1,
        datatype: 0,
        centre: p(0, 0),
        radius: 10,
        repetition: Some(Repetition::Explicit {
            offsets: vec![p(0, 0), p(1000, 0)],
        }),
        properties: vec![],
    });
    let out = convert(vec![circle]);
    assert_eq!(out.len(), 2);
    assert!(pts(&out[0]).contains(&p(10, 0)));
    assert!(pts(&out[1]).contains(&p(1010, 0)));
}
