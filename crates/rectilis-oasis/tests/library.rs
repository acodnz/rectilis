// SPDX-License-Identifier: MIT OR Apache-2.0
mod common;

use common::*;
use rectilis_oasis::{
    Cell, Element, LayerName, NameRef, OasisError, OasisLibrary, PropValue, ReadOptions,
    parse_oasis,
};

fn parse(records: &[u8]) -> Result<OasisLibrary, OasisError> {
    parse_oasis(&file(records, Scheme::Crc32), &ReadOptions::default())
}

fn lib(records: &[u8]) -> OasisLibrary {
    parse(records).unwrap()
}

fn numbered(id: u64, s: &str, n: u64) -> Vec<u8> {
    let mut out = vec![id as u8];
    astring(&mut out, s);
    uint(&mut out, n);
    out
}

fn cell_by_number(n: u64) -> Vec<u8> {
    let mut out = vec![13];
    uint(&mut out, n);
    out
}

/// PLACEMENT (record 17) of a cell by number, at (x, y).
fn place_n(n: u64, x: i64, y: i64) -> Vec<u8> {
    let mut out = vec![17, 0b1111_0000];
    uint(&mut out, n);
    sint(&mut out, x);
    sint(&mut out, y);
    out
}

/// PLACEMENT (record 17) of a cell by name, at (x, y).
fn place_s(name: &str, x: i64, y: i64) -> Vec<u8> {
    let mut out = vec![17, 0b1011_0000];
    astring(&mut out, name);
    sint(&mut out, x);
    sint(&mut out, y);
    out
}

/// RECTANGLE with every field present: layer 1, datatype 0, 10 by 20 at (x, y).
fn rect(x: i64, y: i64) -> Vec<u8> {
    let mut out = vec![20, 0b0111_1011];
    for v in [1u64, 0, 10, 20] {
        uint(&mut out, v);
    }
    sint(&mut out, x);
    sint(&mut out, y);
    out
}

/// PROPERTY with an inline name and one unsigned-integer value.
fn prop_u(name: &str, v: u64, standard: bool) -> Vec<u8> {
    let mut out = vec![28, 0x10 | 0x04 | u8::from(standard)];
    astring(&mut out, name);
    uint(&mut out, 8);
    uint(&mut out, v);
    out
}

fn cat(parts: &[Vec<u8>]) -> Vec<u8> {
    parts.concat()
}

fn names(l: &OasisLibrary) -> Vec<&str> {
    l.cells.iter().map(|c| c.name.as_str()).collect()
}

fn placed(c: &Cell) -> Vec<&NameRef> {
    c.elements
        .iter()
        .filter_map(|e| match e {
            Element::Placement(p) => Some(&p.cell),
            _ => None,
        })
        .collect()
}

#[test]
fn non_strict_forward_references_resolve() {
    let l = lib(&cat(&[
        cell("TOP"),
        place_n(1, 5, 6),
        cellname("A"),
        cellname("B"),
    ]));
    assert_eq!(names(&l), ["TOP"]);
    assert_eq!(placed(&l.cells[0]), [&NameRef::Name("B".into())]);
    assert_eq!(l.version, "1.0");
    assert_eq!(l.unit, 1000.0);
    assert!((l.meters_per_dbu() - 1e-9).abs() < 1e-18);
    assert!(!l.was_gzipped);
}

/// Builds a strict file whose START carries the table offsets, given as a function of those
/// offsets. Offsets change START's own length, so iterate until they settle.
fn strict_file(inline_name: bool, stray: bool) -> Vec<u8> {
    let build = |off: (u64, u64)| -> (Vec<u8>, (u64, u64)) {
        let offsets: Offsets = [(1, off.0), (0, 0), (1, off.1), (0, 0), (0, 0), (0, 0)];
        let head = start("1.0", 1000, Some(&offsets));
        let mut out = MAGIC.to_vec();
        out.extend_from_slice(&head);
        let cn = out.len() as u64;
        out.extend(cellname("TOP"));
        out.extend(cellname("SUB"));
        let pn = out.len() as u64;
        let mut p = vec![7];
        astring(&mut p, "NOTE");
        out.extend(p);
        out.extend(cell_by_number(0));
        out.extend(if inline_name {
            place_s("SUB", 1, 2)
        } else {
            place_n(1, 1, 2)
        });
        let mut prop = vec![28, 0x10 | 0x04 | 0x02];
        uint(&mut prop, 0);
        uint(&mut prop, 8);
        uint(&mut prop, 7);
        out.extend(prop);
        if stray {
            out.extend(cellname("LATE"));
        }
        let covered = out[MAGIC.len()..].to_vec();
        out.extend(end(&covered, Scheme::Crc32, None));
        (out, (cn, pn))
    };
    let mut off = (0x80, 0x80);
    loop {
        let (bytes, real) = build(off);
        if real == off {
            return bytes;
        }
        off = real;
    }
}

#[test]
fn strict_tables_with_offsets() {
    let bytes = strict_file(false, false);
    let l = parse_oasis(&bytes, &ReadOptions::default()).unwrap();
    assert_eq!(names(&l), ["TOP"]);
    assert_eq!(placed(&l.cells[0]), [&NameRef::Name("SUB".into())]);
    let t = l.table_offsets.unwrap();
    assert!(t.cellname.0 && t.propname.0);
    assert!(t.cellname.1 > 0 && t.propname.1 > t.cellname.1);
    let Element::Placement(p) = &l.cells[0].elements[0] else {
        panic!()
    };
    assert_eq!(p.properties.len(), 1);
    assert_eq!(p.properties[0].name, NameRef::Name("NOTE".into()));
    assert_eq!(p.properties[0].values, vec![PropValue::UInt(7)]);
}

#[test]
fn strict_violations_are_errors() {
    let opts = ReadOptions::default();
    let r = parse_oasis(&strict_file(true, false), &opts);
    assert!(matches!(
        r,
        Err(OasisError::InvalidValue {
            what: "name stored in place under a strict table",
            ..
        })
    ));
    let r = parse_oasis(&strict_file(false, true), &opts);
    assert!(matches!(
        r,
        Err(OasisError::InvalidValue {
            what: "stray record of a strict table",
            ..
        })
    ));
    // An offset that does not point at the first record of the table.
    let mut body = start(
        "1.0",
        1000,
        Some(&[(1, 5), (0, 0), (0, 0), (0, 0), (0, 0), (0, 0)]),
    );
    body.extend(cellname("A"));
    let tail = end(&body, Scheme::None, None);
    let mut bytes = MAGIC.to_vec();
    bytes.extend(body);
    bytes.extend(tail);
    assert!(matches!(
        parse_oasis(&bytes, &ReadOptions::default()),
        Err(OasisError::InvalidValue {
            what: "strict table not at its offset",
            ..
        })
    ));
}

#[test]
fn table_offsets_in_end_record() {
    let offsets: Offsets = [(0, 20), (0, 0), (0, 40), (0, 0), (0, 0), (0, 0)];
    let mut body = start("1.0", 2000, None);
    body.extend(cell("TOP"));
    body.extend(rect(0, 0));
    let mut bytes = MAGIC.to_vec();
    bytes.extend(&body);
    bytes.extend(end(&body, Scheme::Crc32, Some(&offsets)));
    let l = parse_oasis(&bytes, &ReadOptions::default()).unwrap();
    let t = l.table_offsets.unwrap();
    assert_eq!(t.cellname, (false, 20));
    assert_eq!(t.propname, (false, 40));
    assert_eq!(l.unit, 2000.0);
}

#[test]
fn mixed_implicit_explicit_is_error() {
    let r = parse(&cat(&[cellname("A"), numbered(4, "B", 1)]));
    assert!(matches!(
        r,
        Err(OasisError::MixedNumbering {
            table: "cellname",
            ..
        })
    ));
    let r = parse(&cat(&[
        numbered(6, "T", 0),
        rec(5, &{
            let mut b = Vec::new();
            astring(&mut b, "U");
            b
        }),
    ]));
    assert!(matches!(
        r,
        Err(OasisError::MixedNumbering {
            table: "textstring",
            ..
        })
    ));
}

#[test]
fn conflicting_name_numbers_is_error() {
    // One number, two names.
    let r = parse(&cat(&[numbered(4, "A", 0), numbered(4, "B", 0)]));
    assert!(matches!(
        r,
        Err(OasisError::ConflictingName {
            table: "cellname",
            ..
        })
    ));
    // One name, two numbers.
    let r = parse(&cat(&[numbered(4, "A", 0), numbered(4, "A", 1)]));
    assert!(matches!(
        r,
        Err(OasisError::ConflictingName {
            table: "cellname",
            ..
        })
    ));
    // The same definition twice is harmless.
    let l = lib(&cat(&[
        numbered(4, "A", 3),
        numbered(4, "A", 3),
        cell_by_number(3),
    ]));
    assert_eq!(names(&l), ["A"]);
}

#[test]
fn unknown_cell_number_is_error() {
    let r = parse(&cat(&[cellname("A"), cell_by_number(5)]));
    assert!(matches!(
        r,
        Err(OasisError::UnknownReference {
            table: "cellname",
            number: 5,
            ..
        })
    ));
    let r = parse(&cat(&[cell("T"), place_n(2, 0, 0), cellname("A")]));
    assert!(matches!(
        r,
        Err(OasisError::UnknownReference {
            table: "cellname",
            number: 2,
            ..
        })
    ));
}

#[test]
fn cell_by_inline_name_and_by_number() {
    let l = lib(&cat(&[
        cell("INLINE"),
        rect(0, 0),
        cell_by_number(1),
        place_s("INLINE", 3, 4),
        cellname("X"),
        cellname("NUMBERED"),
    ]));
    assert_eq!(names(&l), ["INLINE", "NUMBERED"]);
    assert_eq!(l.cells[0].elements.len(), 1);
    assert_eq!(placed(&l.cells[1]), [&NameRef::Name("INLINE".into())]);
}

#[test]
fn duplicate_cells_are_an_error() {
    let r = parse(&cat(&[cell("A"), cell("A")]));
    assert!(matches!(
        r,
        Err(OasisError::ConflictingName { table: "cell", .. })
    ));
    let r = parse(&cat(&[cell("A"), cell_by_number(0), cellname("A")]));
    assert!(matches!(
        r,
        Err(OasisError::ConflictingName { table: "cell", .. })
    ));
}

#[test]
fn properties_attach_to_cell_element_and_file() {
    let l = lib(&cat(&[
        prop_u("FILE", 1, false),
        cell("A"),
        prop_u("CELL", 2, false),
        rect(0, 0),
        prop_u("RECT", 3, false),
        rec(29, &[]),
        place_s("A", 1, 1),
        prop_u("PLACE", 4, true),
    ]));
    let name = |p: &rectilis_oasis::Property| match &p.name {
        NameRef::Name(n) => n.clone(),
        other => panic!("{other:?}"),
    };
    assert_eq!(l.properties.len(), 1);
    assert_eq!(name(&l.properties[0]), "FILE");
    let c = &l.cells[0];
    assert_eq!(c.properties.len(), 1);
    assert_eq!(name(&c.properties[0]), "CELL");
    let rp = c.elements[0].properties();
    assert_eq!(rp.len(), 2);
    assert_eq!(rp[0], rp[1]);
    assert_eq!(name(&rp[0]), "RECT");
    let pp = c.elements[1].properties();
    assert_eq!(pp.len(), 1);
    assert!(pp[0].standard);
}

#[test]
fn layername_intervals() {
    fn ln(id: u8, name: &str, a: &[u64], b: &[u64]) -> Vec<u8> {
        let mut out = vec![id];
        astring(&mut out, name);
        for v in a.iter().chain(b) {
            uint(&mut out, *v);
        }
        out
    }
    let l = lib(&cat(&[
        ln(11, "all", &[0], &[0]),
        ln(11, "upto", &[1, 5], &[2, 7]),
        ln(11, "exact", &[3, 9], &[4, 1, 3]),
        ln(12, "text", &[2, 4], &[3, 6]),
        ln(11, "all", &[3, 1], &[3, 2]),
    ]));
    let want = |name: &str, text, layers, types| LayerName {
        name: name.into(),
        text,
        layers,
        types,
    };
    assert_eq!(
        l.layer_names,
        vec![
            want("all", false, (0, u64::MAX), (0, u64::MAX)),
            want("upto", false, (0, 5), (7, u64::MAX)),
            want("exact", false, (9, 9), (1, 3)),
            want("text", true, (4, u64::MAX), (6, 6)),
            want("all", false, (1, 1), (2, 2)),
        ]
    );
    // Inverted range.
    let r = parse(&ln(11, "bad", &[4, 5, 2], &[0]));
    assert!(matches!(r, Err(OasisError::InvalidValue { .. })));
}

#[test]
fn s_cell_offset_property_is_kept() {
    let l = lib(&cat(&[
        cell("TOP"),
        rect(0, 0),
        cellname("TOP"),
        prop_u("S_CELL_OFFSET", 14, true),
        cellname("EXT"),
        prop_u("S_CELL_OFFSET", 0, true),
    ]));
    let c = &l.cells[0];
    assert!(c.properties.is_empty());
    assert_eq!(c.name_properties.len(), 1);
    let p = &c.name_properties[0];
    assert_eq!(p.name, NameRef::Name("S_CELL_OFFSET".into()));
    assert!(p.standard);
    assert_eq!(p.values, vec![PropValue::UInt(14)]);
    // EXT has no CELL record, so its properties are kept in the library.
    assert_eq!(l.name_table_properties.len(), 1);
    assert_eq!(l.name_table_properties[0].table, "cellname");
    assert_eq!(l.name_table_properties[0].name, "EXT");
    // Two of the same standard property after one CELLNAME is fatal (§15.5).
    let r = parse(&cat(&[
        cellname("T"),
        prop_u("S_CELL_OFFSET", 1, true),
        prop_u("S_CELL_OFFSET", 2, true),
    ]));
    assert!(matches!(r, Err(OasisError::InvalidValue { .. })));
}

#[test]
fn other_name_record_properties_are_kept() {
    let mut ps = vec![9];
    astring(&mut ps, "text");
    let l = lib(&cat(&[
        ps,
        prop_u("ON_STRING", 1, false),
        {
            let mut v = vec![11];
            astring(&mut v, "M1");
            uint(&mut v, 0);
            uint(&mut v, 0);
            v
        },
        prop_u("ON_LAYER", 2, false),
    ]));
    let tables: Vec<_> = l
        .name_table_properties
        .iter()
        .map(|t| (t.table, t.name.as_str()))
        .collect();
    assert_eq!(tables, [("propstring", "text"), ("layername", "M1")]);
}

#[test]
fn elements_outside_a_cell_are_errors() {
    let bad = |r: Result<OasisLibrary, OasisError>| {
        assert!(
            matches!(r, Err(OasisError::InvalidValue { what, .. }) if what == "record outside a cell"),
            "{r:?}"
        )
    };
    bad(parse(&rect(0, 0)));
    bad(parse(&rec(16, &[])));
    bad(parse(&rec(15, &[])));
    // A name record ends the cell (§20.3).
    bad(parse(&cat(&[cell("A"), cellname("N"), rect(0, 0)])));
    bad(parse(&cat(&[cell("A"), cellname("N"), rec(16, &[])])));
    // A new CELL opens it again.
    lib(&cat(&[cell("A"), cellname("N"), cell("B"), rect(0, 0)]));
}

#[test]
fn property_after_name_record_has_no_modal_state() {
    let unset = |r: Result<OasisLibrary, OasisError>, v: &str| {
        assert!(
            matches!(r, Err(OasisError::ModalUnset { variable, .. }) if variable == v),
            "{r:?}"
        )
    };
    // C=0, V=0: the name is missing.
    let c0 = {
        let mut b = vec![28, 0x10];
        uint(&mut b, 8);
        uint(&mut b, 1);
        b
    };
    // C=1 inline name, V=1: the value list is missing.
    let v1 = {
        let mut b = vec![28, 0x08 | 0x04];
        astring(&mut b, "P");
        b
    };
    let seed = cat(&[cell("A"), prop_u("P", 1, false)]);
    unset(
        parse(&cat(&[seed.clone(), cellname("N"), c0])),
        "last-property-name",
    );
    unset(
        parse(&cat(&[seed.clone(), cellname("N"), v1])),
        "last-value-list",
    );
    unset(
        parse(&cat(&[seed, cellname("N"), rec(29, &[])])),
        "last-property-name",
    );
    // The same properties work with no name record in between.
    lib(&cat(&[cell("A"), prop_u("P", 1, false), rec(29, &[])]));
}

#[test]
fn modal_state_resets_at_each_cell() {
    // Layer set in A is gone in B.
    // Width, height, x and y present; layer and datatype are not.
    let no_layer = {
        let mut b = vec![20, 0b0011_1100];
        uint(&mut b, 1);
        uint(&mut b, 1);
        sint(&mut b, 0);
        sint(&mut b, 0);
        b
    };
    assert!(matches!(
        parse(&cat(&[cell("A"), rect(0, 0), cell("B"), no_layer])),
        Err(OasisError::ModalUnset { .. })
    ));
}

#[test]
fn xy_relative_applies_and_resets() {
    let rel = |dx: i64| {
        // Only X present, with the modal layer, datatype, width and height.
        let mut b = vec![20, 0b0001_0000];
        sint(&mut b, dx);
        b
    };
    let l = lib(&cat(&[
        cell("A"),
        rect(100, 7),
        rec(16, &[]),
        rel(5),
        rel(5),
        cell("B"),
        rect(1, 1),
        rel(5),
    ]));
    let xs = |c: &Cell| -> Vec<i64> {
        c.elements
            .iter()
            .map(|e| match e {
                Element::Rectangle(r) => r.at.x,
                _ => panic!(),
            })
            .collect()
    };
    assert_eq!(xs(&l.cells[0]), [100, 105, 110]);
    // B starts absolute again, so the last X is 5, not 6.
    assert_eq!(xs(&l.cells[1]), [1, 5]);
}

#[test]
fn string_references_in_properties_resolve() {
    let mut pn = vec![8];
    astring(&mut pn, "NAMED");
    uint(&mut pn, 4);
    let mut ps = vec![10];
    bstring(&mut ps, b"hello");
    uint(&mut ps, 2);
    // PROPERTY by name number 4, one value: a-string reference 2.
    let mut prop = vec![28, 0x10 | 0x04 | 0x02];
    uint(&mut prop, 4);
    uint(&mut prop, 13);
    uint(&mut prop, 2);
    // Same, as a b-string and an n-string reference, two values.
    let mut prop2 = vec![28, 0x20 | 0x04 | 0x02];
    uint(&mut prop2, 4);
    uint(&mut prop2, 14);
    uint(&mut prop2, 2);
    uint(&mut prop2, 15);
    uint(&mut prop2, 2);
    let l = lib(&cat(&[prop, prop2, pn, ps]));
    assert_eq!(l.properties[0].name, NameRef::Name("NAMED".into()));
    assert_eq!(
        l.properties[0].values,
        vec![PropValue::AString("hello".into())]
    );
    assert_eq!(
        l.properties[1].values,
        vec![
            PropValue::BString(b"hello".to_vec()),
            PropValue::NString("hello".into())
        ]
    );
    // A missing property string names its table.
    let mut bad = vec![28, 0x10 | 0x04];
    astring(&mut bad, "P");
    uint(&mut bad, 13);
    uint(&mut bad, 9);
    assert!(matches!(
        parse(&bad),
        Err(OasisError::UnknownReference {
            table: "propstring",
            number: 9,
            ..
        })
    ));
}

#[test]
fn text_strings_resolve() {
    // TEXT info byte 0CNXYRTL: C=1 N=1 X=1 Y=1 R=0 T=1 L=1, so the bit pattern is 0111_1011.
    let mut text = vec![19, 0b0111_1011];
    uint(&mut text, 1); // text string number
    uint(&mut text, 5); // textlayer
    uint(&mut text, 6); // texttype
    sint(&mut text, 10);
    sint(&mut text, 20);
    let mut t0 = vec![5];
    astring(&mut t0, "zero");
    let mut t1 = vec![5];
    astring(&mut t1, "one");
    let l = lib(&cat(&[cell("A"), text, t0, t1]));
    let Element::Text(t) = &l.cells[0].elements[0] else {
        panic!()
    };
    assert_eq!(t.string, NameRef::Name("one".into()));
    assert_eq!((t.layer, t.texttype), (5, 6));
}

#[test]
fn gzip_is_flagged() {
    let bytes = gzip(&file(&cat(&[cell("A"), rect(0, 0)]), Scheme::Crc32));
    let l = parse_oasis(&bytes, &ReadOptions::default()).unwrap();
    assert!(l.was_gzipped);
    assert_eq!(names(&l), ["A"]);
}

#[test]
fn xyabsolute_ids_are_not_element_records() {
    use rectilis_oasis::{Cursor, ModalState, read_element};
    let mut c = Cursor::new(&[], 0);
    let mut m = ModalState::new();
    for id in [15, 16] {
        assert!(matches!(
            read_element(id, 0, &mut c, &mut m),
            Err(OasisError::UnknownRecord { .. })
        ));
    }
}

/// A file whose CELLNAME table is `table` (bytes placed right after START, the table offset
/// pointing at their first byte), followed by `tail`. The offset goes in START, or in END when
/// `in_end`.
fn strict_cn_file(table: &[u8], tail: &[u8], in_end: bool) -> Vec<u8> {
    let build = |off: u64| -> (Vec<u8>, u64) {
        let offsets: Offsets = [(1, off), (0, 0), (0, 0), (0, 0), (0, 0), (0, 0)];
        let head = if in_end {
            start("1.0", 1000, None)
        } else {
            start("1.0", 1000, Some(&offsets))
        };
        let mut out = MAGIC.to_vec();
        out.extend_from_slice(&head);
        let at = out.len() as u64;
        out.extend_from_slice(table);
        out.extend_from_slice(tail);
        let covered = out[MAGIC.len()..].to_vec();
        out.extend(end(
            &covered,
            Scheme::Crc32,
            if in_end { Some(&offsets) } else { None },
        ));
        (out, at)
    };
    let mut off = 0x80;
    loop {
        let (bytes, at) = build(off);
        if at == off {
            return bytes;
        }
        off = at;
    }
}

fn two_cell_tail() -> Vec<u8> {
    cat(&[cell_by_number(0), place_n(1, 0, 0)])
}

fn check_two_cells(bytes: &[u8]) {
    let l = parse_oasis(bytes, &ReadOptions::default()).unwrap();
    assert_eq!(names(&l), ["TOP"]);
    assert_eq!(placed(&l.cells[0]), [&NameRef::Name("SUB".into())]);
}

#[test]
fn strict_table_in_one_cblock() {
    let table = cblock(&cat(&[cellname("TOP"), cellname("SUB")]));
    check_two_cells(&strict_cn_file(&table, &two_cell_tail(), false));
}

#[test]
fn strict_table_split_across_two_cblocks() {
    let table = cat(&[cblock(&cellname("TOP")), cblock(&cellname("SUB"))]);
    check_two_cells(&strict_cn_file(&table, &two_cell_tail(), false));
}

#[test]
fn strict_table_with_pad_records() {
    // PAD ahead of the first record (the offset points at it) and between records.
    let table = cat(&[vec![0, 0], cellname("TOP"), vec![0], cellname("SUB")]);
    check_two_cells(&strict_cn_file(&table, &two_cell_tail(), false));
}

#[test]
fn strict_flags_with_offsets_in_end() {
    let table = cat(&[cellname("TOP"), cellname("SUB")]);
    check_two_cells(&strict_cn_file(&table, &two_cell_tail(), true));
}

#[test]
fn strict_flag_with_empty_table_is_accepted() {
    // PROPSTRING and LAYERNAME, which have no inline form to forbid.
    let offsets: Offsets = [(0, 0), (0, 0), (0, 0), (1, 20), (1, 30), (0, 0)];
    let mut body = start("1.0", 1000, Some(&offsets));
    body.extend(cell("A"));
    body.extend(rect(0, 0));
    let mut bytes = MAGIC.to_vec();
    bytes.extend(&body);
    bytes.extend(end(&body, Scheme::Crc32, None));
    let l = parse_oasis(&bytes, &ReadOptions::default()).unwrap();
    assert_eq!(names(&l), ["A"]);
}

#[test]
fn strict_flag_with_empty_name_table_still_forbids_inline_names() {
    // The CELLNAME table is flagged strict but empty, and the cell is named in place (§13.8).
    let offsets: Offsets = [(1, 20), (0, 0), (0, 0), (0, 0), (0, 0), (0, 0)];
    let mut body = start("1.0", 1000, Some(&offsets));
    let inline_at = (MAGIC.len() + body.len()) as u64;
    body.extend(cell("A"));
    body.extend(rect(0, 0));
    let mut bytes = MAGIC.to_vec();
    bytes.extend(&body);
    bytes.extend(end(&body, Scheme::Crc32, None));
    let r = parse_oasis(&bytes, &ReadOptions::default());
    assert!(
        matches!(
            r,
            Err(OasisError::InvalidValue {
                offset,
                what: "name stored in place under a strict table",
            }) if offset == inline_at
        ),
        "{r:?}"
    );
}

#[test]
fn propstring_allows_one_string_under_two_numbers() {
    let mut p = vec![10];
    bstring(&mut p, b"same");
    uint(&mut p, 0);
    let mut q = vec![10];
    bstring(&mut q, b"same");
    uint(&mut q, 1);
    let mut prop = vec![28, 0x20 | 0x04];
    astring(&mut prop, "P");
    uint(&mut prop, 13);
    uint(&mut prop, 0);
    uint(&mut prop, 13);
    uint(&mut prop, 1);
    let l = lib(&cat(&[p, q, prop]));
    // The properties sit on the file (no name record precedes them) only if they come first.
    assert!(l.properties.is_empty());
    assert_eq!(l.name_table_properties[0].table, "propstring");
    assert_eq!(
        l.name_table_properties[0].properties[0].values,
        vec![PropValue::AString("same".into()); 2]
    );
}

#[test]
fn identical_cellname_repeats_do_not_trip_the_standard_property_check() {
    let l = lib(&cat(&[
        numbered(4, "A", 0),
        prop_u("S_CELL_OFFSET", 1, true),
        numbered(4, "A", 0),
        prop_u("S_CELL_OFFSET", 1, true),
        cell("A"),
    ]));
    assert_eq!(l.cells[0].name_properties.len(), 2);
}

#[test]
fn xname_numbering_and_conflicts() {
    let xn = |id: u8, attr: u64, v: &[u8], n: Option<u64>| {
        let mut b = vec![id];
        uint(&mut b, attr);
        bstring(&mut b, v);
        if let Some(n) = n {
            uint(&mut b, n);
        }
        b
    };
    lib(&cat(&[xn(30, 1, b"a", None), xn(30, 1, b"b", None)]));
    lib(&cat(&[xn(31, 1, b"a", Some(3)), xn(31, 1, b"a", Some(3))]));
    let r = parse(&cat(&[xn(30, 1, b"a", None), xn(31, 1, b"b", Some(1))]));
    assert!(matches!(
        r,
        Err(OasisError::MixedNumbering { table: "xname", .. })
    ));
    let r = parse(&cat(&[xn(31, 1, b"a", Some(1)), xn(31, 1, b"b", Some(1))]));
    assert!(matches!(
        r,
        Err(OasisError::ConflictingName { table: "xname", .. })
    ));
}

#[test]
fn property_after_xy_record_attaches_to_the_preceding_record() {
    let l = lib(&cat(&[
        cell("A"),
        prop_u("P", 1, false),
        rec(16, &[]),
        prop_u("CELL", 2, false),
        rect(0, 0),
        rec(15, &[]),
        prop_u("ELEM", 3, false),
    ]));
    let c = &l.cells[0];
    assert_eq!(c.properties.len(), 2);
    assert_eq!(c.elements[0].properties().len(), 1);
}

#[test]
fn strict_table_preceded_by_a_non_pad_record_is_an_error() {
    // The offset points at a PROPNAME record, which is not PAD, so the CELLNAME table does not
    // start there (§13.8). Only PAD records may sit between the offset and the first record.
    let mut propname = vec![7];
    astring(&mut propname, "X");
    let table = cat(&[propname, cellname("TOP"), cellname("SUB")]);
    let bytes = strict_cn_file(&table, &two_cell_tail(), false);
    assert!(matches!(
        parse_oasis(&bytes, &ReadOptions::default()),
        Err(OasisError::InvalidValue {
            what: "strict table not at its offset",
            ..
        })
    ));
}
