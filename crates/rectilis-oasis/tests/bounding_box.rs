// SPDX-License-Identifier: MIT OR Apache-2.0
//! `S_BOUNDING_BOX` (§15.3): the property a cell's CELLNAME record may carry, read and written.
use rectilis_geom::{Point, Rect};
use rectilis_oasis::{
    NameRef, OasisStreamWriter, PropValue, Property, ReadOptions, SBoundingBox, StreamWriteOptions,
    parse_oasis, parse_s_bounding_box, probe, read_strict_tables, s_bounding_box,
};

fn rect(x0: i64, y0: i64, x1: i64, y1: i64) -> Rect {
    Rect {
        min: Point::new(x0, y0),
        max: Point::new(x1, y1),
    }
}

fn prop(values: Vec<PropValue>) -> Property {
    Property {
        name: NameRef::Name("S_BOUNDING_BOX".into()),
        values,
        standard: true,
    }
}

#[test]
fn bounding_box_round_trips() {
    for b in [
        SBoundingBox::Known(rect(-5, -6, 295, 394)),
        SBoundingBox::Known(rect(7, 7, 7, 7)),
        SBoundingBox::Empty,
        SBoundingBox::Unknown,
    ] {
        let p = s_bounding_box(&b);
        assert_eq!(p.name, NameRef::Name("S_BOUNDING_BOX".into()));
        assert!(p.standard);
        assert_eq!(parse_s_bounding_box(&p), Some(b));
    }
    // The values a known box gets: flags 0, then x, y (signed), width, height (unsigned), here
    // for a cell spanning (-5, -6) to (295, 394).
    assert_eq!(
        s_bounding_box(&SBoundingBox::Known(rect(-5, -6, 295, 394))).values,
        vec![
            PropValue::UInt(0),
            PropValue::SInt(-5),
            PropValue::SInt(-6),
            PropValue::UInt(300),
            PropValue::UInt(400),
        ]
    );
    // An empty cell is flags 2 with four zeros.
    assert_eq!(
        s_bounding_box(&SBoundingBox::Empty).values,
        vec![
            PropValue::UInt(2),
            PropValue::SInt(0),
            PropValue::SInt(0),
            PropValue::UInt(0),
            PropValue::UInt(0),
        ]
    );
}

#[test]
fn malformed_bounding_box_is_none() {
    let ok = vec![
        PropValue::UInt(0),
        PropValue::SInt(1),
        PropValue::SInt(2),
        PropValue::UInt(3),
        PropValue::UInt(4),
    ];
    assert!(parse_s_bounding_box(&prop(ok.clone())).is_some());
    // Wrong name.
    let mut other = prop(ok.clone());
    other.name = NameRef::Name("S_CELL_OFFSET".into());
    assert_eq!(parse_s_bounding_box(&other), None);
    // No values, too few, too many.
    assert_eq!(parse_s_bounding_box(&prop(vec![])), None);
    assert_eq!(parse_s_bounding_box(&prop(ok[..4].to_vec())), None);
    let mut long = ok.clone();
    long.push(PropValue::UInt(0));
    assert_eq!(parse_s_bounding_box(&prop(long)), None);
    // Reserved flag bits, and both state bits at once.
    for flags in [4u64, 8, 3] {
        let mut v = ok.clone();
        v[0] = PropValue::UInt(flags);
        assert_eq!(parse_s_bounding_box(&prop(v)), None, "flags {flags}");
    }
    // Wrong value types, a negative size, a box that overflows i64.
    let mut v = ok.clone();
    v[1] = PropValue::AString("x".into());
    assert_eq!(parse_s_bounding_box(&prop(v)), None);
    let mut v = ok.clone();
    v[3] = PropValue::SInt(-3);
    assert_eq!(parse_s_bounding_box(&prop(v)), None);
    let mut v = ok.clone();
    v[1] = PropValue::SInt(i64::MAX);
    v[3] = PropValue::UInt(5);
    assert_eq!(parse_s_bounding_box(&prop(v)), None);
    // An unsigned x is accepted as the same number.
    let mut v = ok;
    v[1] = PropValue::UInt(1);
    assert_eq!(
        parse_s_bounding_box(&prop(v)),
        Some(SBoundingBox::Known(rect(1, 2, 4, 6)))
    );
}

#[test]
fn strict_tables_carry_boxes() {
    let mut w =
        OasisStreamWriter::new(Vec::new(), "1.0", 1000.0, StreamWriteOptions::default()).unwrap();
    let boxes = [
        ("A", SBoundingBox::Known(rect(0, 0, 10, 20))),
        ("B", SBoundingBox::Empty),
        ("C", SBoundingBox::Unknown),
    ];
    for (name, b) in &boxes {
        w.begin_cell(name, &[]).unwrap();
        w.end_cell().unwrap();
        w.cell_name_properties(name, &[s_bounding_box(b)]).unwrap();
    }
    // D has no box, and E is only referenced.
    w.begin_cell("D", &[]).unwrap();
    w.end_cell().unwrap();
    w.cell_name_properties("E", &[]).unwrap();
    let bytes = w.finish().unwrap();

    let opts = ReadOptions::default();
    let features = probe(&bytes, &opts).unwrap();
    let tables = read_strict_tables(&bytes, &features, &opts).unwrap();
    let got = tables.cell_bounding_boxes();
    let mut want: Vec<(String, Option<SBoundingBox>)> = boxes
        .iter()
        .map(|(n, b)| (n.to_string(), Some(*b)))
        .collect();
    want.push(("D".into(), None));
    want.push(("E".into(), None));
    assert_eq!(got, want);

    // The same tables from a whole-file parse.
    let lib = parse_oasis(&bytes, &opts).unwrap();
    assert_eq!(
        lib.cells[0]
            .name_properties
            .iter()
            .filter_map(parse_s_bounding_box)
            .collect::<Vec<_>>(),
        vec![boxes[0].1]
    );
}
