// SPDX-License-Identifier: MIT OR Apache-2.0
use rectilis_gds::*;
use rectilis_geom::Point;

mod common;

fn p(x: i64, y: i64) -> Point {
    Point::new(x, y)
}

fn write(lib: &Library) -> Vec<u8> {
    let mut v = Vec::new();
    write_library(lib, &mut v).unwrap();
    v
}

fn lib_of(elements: Vec<Element>) -> Library {
    Library {
        name: "ABC".into(),
        user_units_per_dbu: 0.001,
        meters_per_dbu: 1e-9,
        structures: vec![Structure {
            name: "TOP".into(),
            elements,
        }],
    }
}

fn prop(attr: i16, v: &str) -> Property {
    Property {
        attr,
        value: v.into(),
    }
}

#[test]
fn roundtrip_preserves_model() {
    let strans = Strans {
        reflect_x: true,
        abs_mag: true,
        abs_angle: true,
        mag: 2.5,
        angle_deg: 90.0,
    };
    let mut lib = lib_of(vec![
        Element::Boundary(Boundary {
            layer: 1,
            datatype: 2,
            points: vec![p(0, 0), p(100, 0), p(100, 50), p(0, 50)],
            properties: vec![prop(1, "a"), prop(7, "second"), prop(3, "z")],
        }),
        Element::Path(Path {
            layer: 3,
            datatype: 0,
            pathtype: PathType::Custom,
            width: -40,
            bgn_extn: 5,
            end_extn: 9,
            points: vec![p(0, 0), p(-1000, 2000), p(5, 5)],
            properties: vec![prop(2, "p")],
        }),
        Element::Path(Path {
            layer: 3,
            datatype: 1,
            pathtype: PathType::Round,
            width: 20,
            bgn_extn: 0,
            end_extn: 0,
            points: vec![p(0, 0), p(10, 0)],
            properties: vec![],
        }),
        Element::Sref(Sref {
            sname: "CHILD".into(),
            strans,
            origin: p(10, -20),
            properties: vec![prop(4, "s")],
        }),
        Element::Aref(Aref {
            sname: "CHILD".into(),
            strans: Strans::default(),
            cols: 4,
            rows: 3,
            origin: p(0, 0),
            col_point: p(400, 0),
            row_point: p(0, 300),
            properties: vec![],
        }),
        Element::Text(Text {
            layer: 5,
            texttype: 6,
            string: "hello".into(),
            origin: p(7, 8),
            strans,
            presentation: 0x0005,
            properties: vec![prop(9, "t")],
        }),
        Element::Box(GdsBox {
            layer: 8,
            boxtype: 1,
            points: vec![p(0, 0), p(10, 0), p(10, 10), p(0, 10), p(0, 0)],
            properties: vec![prop(4, "box")],
        }),
        Element::Node(Node {
            layer: 9,
            nodetype: 2,
            points: vec![p(1, 1), p(2, 2)],
            properties: vec![prop(5, "node"), prop(6, "n2")],
        }),
    ]);
    lib.structures.push(Structure {
        name: "CHILD".into(),
        elements: vec![],
    });
    let parsed = parse_library(&write(&lib)).unwrap();
    assert_eq!(parsed, lib);
}

#[test]
fn boundary_written_closed() {
    let lib = lib_of(vec![Element::Boundary(Boundary {
        layer: 1,
        datatype: 0,
        points: vec![p(0, 0), p(10, 0), p(10, 10), p(0, 10)],
        properties: vec![],
    })]);
    let bytes = write(&lib);
    let xys: Vec<_> = records(&bytes)
        .map(Result::unwrap)
        .filter(|r| r.rtype == RecordType::Xy)
        .collect();
    assert_eq!(xys.len(), 1);
    let v = xys[0].i32s().unwrap();
    assert_eq!(v.len(), 10);
    assert_eq!(v[..2], v[8..]);
}

#[test]
fn large_boundary_splits_xy_records() {
    let points: Vec<Point> = (0..20_000).map(|i| p(i, i * 2)).collect();
    let lib = lib_of(vec![Element::Boundary(Boundary {
        layer: 1,
        datatype: 0,
        points,
        properties: vec![],
    })]);
    let bytes = write(&lib);
    let counts: Vec<usize> = records(&bytes)
        .map(Result::unwrap)
        .filter(|r| r.rtype == RecordType::Xy)
        .map(|r| r.i32s().unwrap().len() / 2)
        .collect();
    assert!(counts.len() > 1);
    assert!(counts.iter().all(|&n| n <= 8191));
    assert_eq!(counts.iter().sum::<usize>(), 20_001);
    assert_eq!(parse_library(&bytes).unwrap(), lib);
}

#[test]
fn strings_are_padded_to_even_length() {
    let bytes = write(&lib_of(vec![]));
    let r = records(&bytes)
        .map(Result::unwrap)
        .find(|r| r.rtype == RecordType::LibName)
        .unwrap();
    assert_eq!(r.data, b"ABC\0");
}

#[test]
fn out_of_range_coordinate_is_an_error() {
    let lib = lib_of(vec![Element::Node(Node {
        layer: 0,
        nodetype: 0,
        points: vec![p(i64::from(i32::MAX) + 1, 0)],
        properties: vec![],
    })]);
    assert!(write_library(&lib, &mut Vec::new()).is_err());
}

fn boundary_of(n: i64) -> Library {
    lib_of(vec![Element::Boundary(Boundary {
        layer: 1,
        datatype: 0,
        points: (0..n).map(|i| p(i, i * 3)).collect(),
        properties: vec![],
    })])
}

#[test]
fn xy_split_edges_roundtrip() {
    for n in [8_190, 8_191] {
        let lib = boundary_of(n);
        let bytes = write(&lib);
        let counts: Vec<usize> = records(&bytes)
            .map(Result::unwrap)
            .filter(|r| r.rtype == RecordType::Xy)
            .map(|r| r.i32s().unwrap().len() / 2)
            .collect();
        assert!(counts.iter().all(|&c| c <= 8191));
        assert_eq!(counts.iter().sum::<usize>(), n as usize + 1);
        assert_eq!(parse_library(&bytes).unwrap(), lib);
    }
}

#[test]
fn magnification_only_strans_roundtrips() {
    let lib = lib_of(vec![Element::Sref(Sref {
        sname: "C".into(),
        strans: Strans {
            mag: 0.5,
            ..Strans::default()
        },
        origin: p(1, 2),
        properties: vec![],
    })]);
    assert_eq!(parse_library(&write(&lib)).unwrap(), lib);
}

fn with_property_value(len: usize) -> Library {
    lib_of(vec![Element::Boundary(Boundary {
        layer: 1,
        datatype: 0,
        points: vec![p(0, 0), p(1, 0), p(1, 1)],
        properties: vec![prop(1, &"a".repeat(len))],
    })])
}

#[test]
fn record_length_limit_is_enforced() {
    for len in [65_531, 65_532, 70_000] {
        let e = write_library(&with_property_value(len), &mut Vec::new()).unwrap_err();
        assert_eq!(e.kind(), std::io::ErrorKind::InvalidInput);
    }
    let lib = with_property_value(65_530);
    assert_eq!(parse_library(&write(&lib)).unwrap(), lib);
}

#[test]
fn extensions_are_written_only_for_custom_paths() {
    let path = |pathtype| {
        lib_of(vec![Element::Path(Path {
            layer: 1,
            datatype: 0,
            pathtype,
            width: 10,
            bgn_extn: 3,
            end_extn: 4,
            points: vec![p(0, 0), p(10, 0)],
            properties: vec![],
        })])
    };
    let has_extn = |lib: &Library| {
        records(&write(lib))
            .map(Result::unwrap)
            .any(|r| matches!(r.rtype, RecordType::BgnExtn | RecordType::EndExtn))
    };
    assert!(!has_extn(&path(PathType::Flush)));
    assert!(!has_extn(&path(PathType::Round)));
    assert!(has_extn(&path(PathType::Custom)));
}

#[test]
fn latin1_names_roundtrip_byte_identically() {
    // Write ASCII placeholders, then patch each name to hold bytes at and above 0x80.
    let mut lib = lib_of(vec![Element::Sref(Sref {
        sname: "CELLA".into(),
        strans: Strans::default(),
        origin: p(0, 0),
        properties: vec![prop(1, "VALUE")],
    })]);
    lib.structures.push(Structure {
        name: "CELLA".into(),
        elements: vec![],
    });
    lib.structures.push(Structure {
        name: "CELLB".into(),
        elements: vec![],
    });
    let mut bytes = write(&lib);
    let mut patch = |from: &[u8], to: &[u8]| {
        let mut i = 0;
        while let Some(at) = bytes[i..].windows(from.len()).position(|w| w == from) {
            bytes[i + at..i + at + from.len()].copy_from_slice(to);
            i += at + from.len();
        }
    };
    patch(b"CELLA", b"CELL\x80");
    patch(b"CELLB", b"CELL\x81");
    patch(b"VALUE", b"VAL\xFF\xE9");
    let parsed = parse_library(&bytes).unwrap();
    assert_eq!(parsed.structures[1].name, "CELL\u{80}");
    assert_eq!(parsed.structures[2].name, "CELL\u{81}");
    assert_ne!(parsed.structures[1].name, parsed.structures[2].name);
    assert_eq!(write(&parsed), bytes);
}

#[test]
fn chars_above_latin1_are_rejected() {
    let mut lib = lib_of(vec![]);
    lib.structures[0].name = "CELL\u{100}".into();
    let err = write_library(&lib, &mut Vec::new()).unwrap_err();
    assert_eq!(err.kind(), std::io::ErrorKind::InvalidInput);
}

#[test]
fn latin1_chars_are_written_as_single_bytes() {
    let mut lib = lib_of(vec![]);
    lib.name = "\u{E9}\u{FF}".into();
    let bytes = write(&lib);
    let r = records(&bytes)
        .map(Result::unwrap)
        .find(|r| r.rtype == RecordType::LibName)
        .unwrap();
    assert_eq!(r.data, b"\xE9\xFF");
}
