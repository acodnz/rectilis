// SPDX-License-Identifier: MIT OR Apache-2.0
use rectilis_gds::{Element, GdsError, PathType, RecordType, parse_library};
use rectilis_geom::Point;

mod common;
use common::*;

fn square() -> Vec<u8> {
    cat(&[
        nodata(0x08),
        i16s(0x0D, &[1]),
        i16s(0x0E, &[0]),
        xy(&[(0, 0), (10, 0), (10, 10), (0, 10), (0, 0)]),
        nodata(0x11),
    ])
}

fn only_element(bytes: &[u8]) -> Element {
    let lib = parse_library(bytes).unwrap();
    assert_eq!(lib.structures.len(), 1);
    assert_eq!(lib.structures[0].elements.len(), 1);
    lib.structures[0].elements[0].clone()
}

#[test]
fn minimal_library() {
    let lib = parse_library(&lib_with(&[square()])).unwrap();
    assert_eq!(lib.name, "TEST");
    assert!((lib.meters_per_dbu - 1e-9).abs() < 1e-15);
    assert!((lib.user_units_per_dbu - 0.001).abs() < 1e-12);
    assert_eq!(lib.structures[0].name, "TOP");
    let Element::Boundary(b) = &lib.structures[0].elements[0] else {
        panic!("not a boundary");
    };
    assert_eq!((b.layer, b.datatype), (1, 0));
    assert_eq!(b.points.len(), 4);
    assert_eq!(b.points[2], Point::new(10, 10));
}

#[test]
fn layer_above_32767_is_unsigned() {
    let e = cat(&[
        nodata(0x08),
        rec(0x0D, 2, &[0xFF, 0xFE]),
        i16s(0x0E, &[0]),
        xy(&[(0, 0), (1, 0), (1, 1), (0, 0)]),
        nodata(0x11),
    ]);
    let Element::Boundary(b) = only_element(&lib_with(&[e])) else {
        panic!()
    };
    assert_eq!(b.layer, 65534);
}

fn path_elem(width: i32) -> Vec<u8> {
    cat(&[
        nodata(0x09),
        i16s(0x0D, &[2]),
        i16s(0x0E, &[0]),
        i16s(0x21, &[4]),
        i32s(0x0F, &[width]),
        i32s(0x30, &[5]),
        i32s(0x31, &[-3]),
        xy(&[(0, 0), (100, 0)]),
        nodata(0x11),
    ])
}

#[test]
fn path_with_extensions() {
    let Element::Path(p) = only_element(&lib_with(&[path_elem(20)])) else {
        panic!()
    };
    assert_eq!(p.pathtype, PathType::Custom);
    assert_eq!((p.width, p.bgn_extn, p.end_extn), (20, 5, -3));
    assert_eq!(p.points.len(), 2);
}

#[test]
fn negative_width_is_kept() {
    let Element::Path(p) = only_element(&lib_with(&[path_elem(-40)])) else {
        panic!()
    };
    assert_eq!(p.width, -40);
}

#[test]
fn sref_with_strans() {
    let e = cat(&[
        nodata(0x0A),
        ascii(0x12, "CHILD"),
        rec(0x1A, 1, &[0x80, 0x00]),
        real8(0x1B, &[2.0]),
        real8(0x1C, &[90.0]),
        xy(&[(5, 6)]),
        nodata(0x11),
    ]);
    let Element::Sref(s) = only_element(&lib_with(&[e])) else {
        panic!()
    };
    assert_eq!(s.sname, "CHILD");
    assert!(s.strans.reflect_x);
    assert!(!s.strans.abs_mag && !s.strans.abs_angle);
    assert_eq!(s.strans.mag, 2.0);
    assert_eq!(s.strans.angle_deg, 90.0);
    assert_eq!(s.origin, Point::new(5, 6));
}

fn aref(cols: i16, rows: i16) -> Vec<u8> {
    cat(&[
        nodata(0x0B),
        ascii(0x12, "CELL"),
        i16s(0x13, &[cols, rows]),
        xy(&[(0, 0), (300, 0), (0, 200)]),
        nodata(0x11),
    ])
}

#[test]
fn aref_points_and_counts() {
    let Element::Aref(a) = only_element(&lib_with(&[aref(3, 2)])) else {
        panic!()
    };
    assert_eq!((a.cols, a.rows), (3, 2));
    assert_eq!(a.origin, Point::new(0, 0));
    assert_eq!(a.col_point, Point::new(300, 0));
    assert_eq!(a.row_point, Point::new(0, 200));
    assert_eq!(a.strans.mag, 1.0);
}

#[test]
fn aref_with_zero_columns_is_an_error() {
    let e = parse_library(&lib_with(&[aref(0, 2)])).unwrap_err();
    assert!(matches!(e, GdsError::InvalidValue { .. }), "{e:?}");
}

#[test]
fn boundary_with_8191_points() {
    let mut pts: Vec<(i32, i32)> = (0..8190).map(|i| (i, i * 2)).collect();
    pts.push(pts[0]);
    assert_eq!(pts.len(), 8191);
    let xyrec = xy(&pts);
    assert_eq!(xyrec.len(), 65_532);
    let e = cat(&[
        nodata(0x08),
        i16s(0x0D, &[1]),
        i16s(0x0E, &[0]),
        xyrec,
        nodata(0x11),
    ]);
    let Element::Boundary(b) = only_element(&lib_with(&[e])) else {
        panic!()
    };
    assert_eq!(b.points.len(), 8190);
}

#[test]
fn boundary_split_over_two_xy_records() {
    let e = cat(&[
        nodata(0x08),
        i16s(0x0D, &[1]),
        i16s(0x0E, &[0]),
        xy(&[(0, 0), (10, 0)]),
        xy(&[(10, 10), (0, 10), (0, 0)]),
        nodata(0x11),
    ]);
    let Element::Boundary(b) = only_element(&lib_with(&[e])) else {
        panic!()
    };
    assert_eq!(b.points.len(), 4);
    assert_eq!(b.points[3], Point::new(0, 10));
}

#[test]
fn properties_attach_to_element() {
    let e = cat(&[
        nodata(0x08),
        i16s(0x0D, &[1]),
        i16s(0x0E, &[0]),
        xy(&[(0, 0), (10, 0), (10, 10), (0, 0)]),
        i16s(0x2B, &[1]),
        ascii(0x2C, "net_a"),
        nodata(0x11),
    ]);
    let Element::Boundary(b) = only_element(&lib_with(&[e])) else {
        panic!()
    };
    assert_eq!(b.properties.len(), 1);
    assert_eq!(b.properties[0].attr, 1);
    assert_eq!(b.properties[0].value, "net_a");
}

#[test]
fn elflags_plex_and_unknown_records_are_skipped() {
    let e = cat(&[
        nodata(0x08),
        rec(0x26, 1, &[0, 0]),
        i32s(0x2F, &[7]),
        rec(0x3B, 2, &[0, 1]),
        i16s(0x0D, &[1]),
        i16s(0x0E, &[0]),
        xy(&[(0, 0), (10, 0), (10, 10), (0, 0)]),
        nodata(0x11),
    ]);
    let Element::Boundary(b) = only_element(&lib_with(&[e])) else {
        panic!()
    };
    assert_eq!(b.points.len(), 3);
}

#[test]
fn missing_endlib_is_an_error() {
    let mut b = lib_with(&[square()]);
    b.truncate(b.len() - 4);
    let e = parse_library(&b).unwrap_err();
    assert!(
        matches!(
            e,
            GdsError::MissingRecord {
                expected: RecordType::EndLib,
                ..
            }
        ),
        "{e:?}"
    );
}

#[test]
fn nul_padding_after_endlib_is_ignored() {
    let mut b = lib_with(&[square()]);
    b.extend(std::iter::repeat_n(0u8, 2048 - b.len() % 2048));
    let lib = parse_library(&b).unwrap();
    assert_eq!(lib.structures.len(), 1);
}

#[test]
fn text_presentation_and_string() {
    let e = cat(&[
        nodata(0x0C),
        i16s(0x0D, &[3]),
        i16s(0x16, &[4]),
        rec(0x17, 1, &[0x00, 0x05]),
        ascii(0x19, "VDD"),
        xy(&[(7, 8)]),
        nodata(0x11),
    ]);
    let Element::Text(t) = only_element(&lib_with(&[e])) else {
        panic!()
    };
    assert_eq!((t.layer, t.texttype, t.presentation), (3, 4, 5));
    assert_eq!(t.string, "VDD");
    assert_eq!(t.origin, Point::new(7, 8));
}

fn err_of(elem: Vec<u8>) -> GdsError {
    parse_library(&lib_with(&[elem])).unwrap_err()
}

fn assert_missing(e: GdsError, expected: RecordType) {
    match e {
        GdsError::MissingRecord { expected: x, .. } => assert_eq!(x, expected),
        other => panic!("{other:?}"),
    }
}

#[test]
fn missing_endel_is_an_error() {
    let mut b = lib_head();
    b.extend(i16s(0x05, &[0; 12]));
    b.extend(ascii(0x06, "TOP"));
    b.extend(nodata(0x08));
    b.extend(i16s(0x0D, &[1]));
    assert_missing(parse_library(&b).unwrap_err(), RecordType::EndEl);
}

#[test]
fn missing_endstr_is_an_error() {
    let mut b = lib_head();
    b.extend(i16s(0x05, &[0; 12]));
    b.extend(ascii(0x06, "TOP"));
    b.extend(square());
    assert_missing(parse_library(&b).unwrap_err(), RecordType::EndStr);
}

#[test]
fn xy_with_odd_coordinate_count_is_an_error() {
    let e = cat(&[
        nodata(0x08),
        i16s(0x0D, &[1]),
        i16s(0x0E, &[0]),
        i32s(0x10, &[0, 0, 5]),
        nodata(0x11),
    ]);
    assert!(matches!(err_of(e), GdsError::InvalidValue { .. }));
}

#[test]
fn sref_with_two_points_is_an_error() {
    let e = cat(&[
        nodata(0x0A),
        ascii(0x12, "C"),
        xy(&[(0, 0), (1, 1)]),
        nodata(0x11),
    ]);
    assert!(matches!(err_of(e), GdsError::InvalidValue { .. }));
}

#[test]
fn aref_with_two_points_is_an_error() {
    let e = cat(&[
        nodata(0x0B),
        ascii(0x12, "C"),
        i16s(0x13, &[2, 2]),
        xy(&[(0, 0), (1, 1)]),
        nodata(0x11),
    ]);
    assert!(matches!(err_of(e), GdsError::InvalidValue { .. }));
}

#[test]
fn pathtype_3_is_an_error() {
    let e = cat(&[
        nodata(0x09),
        i16s(0x0D, &[1]),
        i16s(0x0E, &[0]),
        i16s(0x21, &[3]),
        xy(&[(0, 0), (1, 1)]),
        nodata(0x11),
    ]);
    assert!(matches!(err_of(e), GdsError::InvalidValue { .. }));
}

#[test]
fn boundary_without_layer_is_an_error() {
    let e = cat(&[
        nodata(0x08),
        i16s(0x0E, &[0]),
        xy(&[(0, 0), (1, 0), (0, 0)]),
        nodata(0x11),
    ]);
    assert_missing(err_of(e), RecordType::Layer);
}

#[test]
fn boundary_without_datatype_is_an_error() {
    let e = cat(&[
        nodata(0x08),
        i16s(0x0D, &[1]),
        xy(&[(0, 0), (1, 0), (0, 0)]),
        nodata(0x11),
    ]);
    assert_missing(err_of(e), RecordType::Datatype);
}

#[test]
fn boundary_without_xy_is_an_error() {
    let e = cat(&[
        nodata(0x08),
        i16s(0x0D, &[1]),
        i16s(0x0E, &[0]),
        nodata(0x11),
    ]);
    assert_missing(err_of(e), RecordType::Xy);
}

#[test]
fn text_without_string_is_an_error() {
    let e = cat(&[
        nodata(0x0C),
        i16s(0x0D, &[1]),
        i16s(0x16, &[0]),
        xy(&[(0, 0)]),
        nodata(0x11),
    ]);
    assert_missing(err_of(e), RecordType::String);
}

#[test]
fn aref_without_colrow_is_an_error() {
    let e = cat(&[
        nodata(0x0B),
        ascii(0x12, "C"),
        xy(&[(0, 0), (1, 0), (0, 1)]),
        nodata(0x11),
    ]);
    assert_missing(err_of(e), RecordType::ColRow);
}

#[test]
fn sref_without_sname_is_an_error() {
    let e = cat(&[nodata(0x0A), xy(&[(0, 0)]), nodata(0x11)]);
    assert_missing(err_of(e), RecordType::SName);
}

#[test]
fn box_and_node_require_their_type_records() {
    let b = cat(&[nodata(0x2D), i16s(0x0D, &[1]), xy(&[(0, 0)]), nodata(0x11)]);
    assert_missing(err_of(b), RecordType::BoxType);
    let n = cat(&[nodata(0x15), i16s(0x0D, &[1]), xy(&[(0, 0)]), nodata(0x11)]);
    assert_missing(err_of(n), RecordType::NodeType);
}

#[test]
fn box_and_node_keep_their_properties() {
    let boxed = cat(&[
        nodata(0x2D),
        i16s(0x0D, &[2]),
        i16s(0x2E, &[7]),
        xy(&[(0, 0), (10, 0), (10, 10), (0, 10), (0, 0)]),
        i16s(0x2B, &[3]),
        ascii(0x2C, "box_prop"),
        nodata(0x11),
    ]);
    let Element::Box(b) = only_element(&lib_with(&[boxed])) else {
        panic!("not a box")
    };
    assert_eq!(b.properties.len(), 1);
    assert_eq!(
        (b.properties[0].attr, b.properties[0].value.as_str()),
        (3, "box_prop")
    );

    let node = cat(&[
        nodata(0x15),
        i16s(0x0D, &[4]),
        i16s(0x2A, &[1]),
        xy(&[(0, 0)]),
        i16s(0x2B, &[8]),
        ascii(0x2C, "node_prop"),
        nodata(0x11),
    ]);
    let Element::Node(n) = only_element(&lib_with(&[node])) else {
        panic!("not a node")
    };
    assert_eq!(n.properties.len(), 1);
    assert_eq!(
        (n.properties[0].attr, n.properties[0].value.as_str()),
        (8, "node_prop")
    );
}
