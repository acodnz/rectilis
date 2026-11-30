// SPDX-License-Identifier: MIT OR Apache-2.0
//! `OasisStream` on hand-assembled files. The sweeps over the fixture libraries live in
//! `crates/rectilis-fixtures/tests/oasis_stream.rs`.
mod common;

use common::*;
use rectilis_oasis::{
    CellRef, Element, NameRef, NameTable, NameTables, OasisError, OasisStream, PropValue,
    ReadOptions, StreamItem,
};

fn cat(parts: &[Vec<u8>]) -> Vec<u8> {
    parts.concat()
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
fn prop_u(name: &str, v: u64) -> Vec<u8> {
    let mut out = vec![28, 0x10 | 0x04];
    astring(&mut out, name);
    uint(&mut out, 8);
    uint(&mut out, v);
    out
}

/// XELEMENT (record 32) and XNAME (record 30) with a three-byte string.
fn xelement() -> Vec<u8> {
    let mut out = vec![32];
    uint(&mut out, 7);
    bstring(&mut out, b"xyz");
    out
}

fn xname() -> Vec<u8> {
    let mut out = vec![30];
    uint(&mut out, 7);
    bstring(&mut out, b"xyz");
    out
}

/// Where the records of `file(records)` start.
fn records_at() -> u64 {
    (MAGIC.len() + start("1.0", 1000, Some(&[(0, 0); 6])).len()) as u64
}

fn items(bytes: &[u8], opts: &ReadOptions) -> Result<Vec<StreamItem>, OasisError> {
    let (mut s, _) = OasisStream::open(bytes, opts)?;
    let mut out = Vec::new();
    while let Some(item) = s.next()? {
        out.push(item);
    }
    Ok(out)
}

fn props_of(e: &Element) -> Vec<(&NameRef, &Vec<PropValue>)> {
    e.properties()
        .iter()
        .map(|p| (&p.name, &p.values))
        .collect()
}

#[test]
fn element_properties_follow_their_element() {
    let bytes = file(
        &cat(&[
            cell("TOP"),
            rect(0, 0),
            prop_u("A", 1),
            prop_u("B", 2),
            rect(5, 5),
            // XYRELATIVE between an element and its property does not detach it.
            rec(16, &[]),
            prop_u("C", 3),
            rect(9, 9),
        ]),
        Scheme::Crc32,
    );
    let list = items(&bytes, &ReadOptions::default()).unwrap();
    let elements: Vec<&Element> = list
        .iter()
        .filter_map(|i| match i {
            StreamItem::Element(e) => Some(e),
            _ => None,
        })
        .collect();
    assert_eq!(elements.len(), 3);
    let names =
        |e: &Element| -> Vec<NameRef> { e.properties().iter().map(|p| p.name.clone()).collect() };
    assert_eq!(
        names(elements[0]),
        [NameRef::Name("A".into()), NameRef::Name("B".into())]
    );
    assert_eq!(props_of(elements[0])[1].1, &vec![PropValue::UInt(2)]);
    assert_eq!(names(elements[1]), [NameRef::Name("C".into())]);
    assert!(names(elements[2]).is_empty());
    assert!(matches!(list.first(), Some(StreamItem::CellStart { .. })));
    assert!(matches!(
        list[list.len() - 2],
        StreamItem::CellEnd { end } if end == (bytes.len() - 256) as u64
    ));
    assert!(matches!(list.last(), Some(StreamItem::End { .. })));
}

#[test]
fn properties_after_start_and_cell_are_their_own_items() {
    let bytes = file(
        &cat(&[prop_u("F", 1), cell("TOP"), prop_u("C", 2), rect(0, 0)]),
        Scheme::None,
    );
    let list = items(&bytes, &ReadOptions::default()).unwrap();
    assert!(matches!(&list[0], StreamItem::FileProperty(p) if p.name == NameRef::Name("F".into())));
    assert!(matches!(&list[1], StreamItem::CellStart { cell: CellRef::Name(n), .. } if n == "TOP"));
    assert!(matches!(&list[2], StreamItem::CellProperty(p) if p.name == NameRef::Name("C".into())));
    assert!(matches!(&list[3], StreamItem::Element(_)));
}

#[test]
fn name_records_carry_their_properties() {
    let bytes = file(
        &cat(&[cell("TOP"), rect(0, 0), cellname("X"), prop_u("S", 9)]),
        Scheme::None,
    );
    let list = items(&bytes, &ReadOptions::default()).unwrap();
    let Some(StreamItem::Name(e)) = list.iter().find(|i| matches!(i, StreamItem::Name(_))) else {
        panic!("no name item in {list:?}");
    };
    assert_eq!(e.table, NameTable::CellName);
    assert_eq!(e.bytes, b"X");
    assert_eq!(e.properties.len(), 1);
    // The cell ended before the name record.
    let end_at = list
        .iter()
        .position(|i| matches!(i, StreamItem::CellEnd { .. }))
        .unwrap();
    let name_at = list
        .iter()
        .position(|i| matches!(i, StreamItem::Name(_)))
        .unwrap();
    assert!(end_at < name_at);
}

#[test]
fn xname_records_are_reported_as_extensions() {
    // The property after the XELEMENT belongs to it and is dropped.
    let bytes = file(
        &cat(&[
            cell("TOP"),
            rect(0, 0),
            xelement(),
            prop_u("DROPPED", 1),
            xname(),
            prop_u("ALSO", 2),
        ]),
        Scheme::None,
    );
    let list = items(&bytes, &ReadOptions::default()).unwrap();
    let ext: Vec<(bool, u64)> = list
        .iter()
        .filter_map(|i| match i {
            StreamItem::Extension { xname, offset } => Some((*xname, *offset)),
            _ => None,
        })
        .collect();
    let first = records_at() + (cell("TOP").len() + rect(0, 0).len()) as u64;
    let second = first + (xelement().len() + prop_u("DROPPED", 1).len()) as u64;
    assert_eq!(ext, [(false, first), (true, second)]);
    assert!(
        !list
            .iter()
            .any(|i| matches!(i, StreamItem::CellProperty(_) | StreamItem::FileProperty(_)))
    );
}

#[test]
fn cell_at_stops_before_next_cell() {
    let (a, b, c) = (
        cat(&[cell("A"), rect(0, 0), prop_u("P", 1)]),
        cat(&[cell("B"), rect(1, 1), rect(2, 2)]),
        cat(&[cell("C"), rect(3, 3)]),
    );
    let bytes = file(&cat(&[a.clone(), b.clone(), c]), Scheme::Crc32);
    let at_b = records_at() + a.len() as u64;
    let at_c = at_b + b.len() as u64;
    let mut s = OasisStream::cell_at(&bytes, at_b, &ReadOptions::default()).unwrap();
    let mut seen = Vec::new();
    while let Some(i) = s.next().unwrap() {
        seen.push(i);
    }
    assert!(
        matches!(&seen[0], StreamItem::CellStart { cell: CellRef::Name(n), offset } if n == "B" && *offset == at_b)
    );
    assert_eq!(
        seen.iter()
            .filter(|i| matches!(i, StreamItem::Element(_)))
            .count(),
        2
    );
    assert!(matches!(seen.last(), Some(StreamItem::CellEnd { end }) if *end == at_c));
    assert!(s.next().unwrap().is_none());

    // The last cell ends at END.
    let mut s = OasisStream::cell_at(&bytes, at_c, &ReadOptions::default()).unwrap();
    let mut last = None;
    while let Some(i) = s.next().unwrap() {
        last = Some(i);
    }
    assert!(matches!(last, Some(StreamItem::CellEnd { end }) if end == (bytes.len() - 256) as u64));
}

#[test]
fn cell_at_on_gzip_is_no_random_access() {
    let bytes = gzip(&file(&cat(&[cell("A"), rect(0, 0)]), Scheme::Crc32));
    let r = OasisStream::cell_at(&bytes, records_at(), &ReadOptions::default());
    assert!(matches!(r, Err(OasisError::NoRandomAccess)));
}

#[test]
fn cell_at_a_wrong_offset_is_an_error() {
    let a = cat(&[cell("A"), rect(0, 0)]);
    let bytes = file(&cat(&[a.clone(), cellname("A"), cell("B")]), Scheme::Crc32);
    let opts = ReadOptions::default();
    let first = |offset: u64| -> Result<(), OasisError> {
        let mut s = OasisStream::cell_at(&bytes, offset, &opts)?;
        s.next()?;
        Ok(())
    };
    let at_a = records_at();
    assert!(first(at_a).is_ok());
    // 0 is an external cell; the magic bytes, an element, a CELLNAME and END are not CELLs.
    for bad in [
        0,
        5,
        at_a + cell("A").len() as u64,
        at_a + a.len() as u64,
        (bytes.len() - 256) as u64,
        bytes.len() as u64 + 10,
    ] {
        assert!(
            matches!(first(bad), Err(OasisError::InvalidValue { .. })),
            "offset {bad}: {:?}",
            first(bad)
        );
    }
}

#[test]
fn cell_at_named_checks_the_name() {
    let a = cat(&[cell("A"), rect(0, 0)]);
    let bytes = file(&cat(&[a, cell("B"), rect(1, 1)]), Scheme::Crc32);
    let opts = ReadOptions::default();
    let tables = NameTables::new();
    let at_a = records_at();
    let mut s = OasisStream::cell_at_named(&bytes, at_a, "A", &tables, &opts).unwrap();
    // The first item is still delivered.
    assert!(matches!(
        s.next().unwrap(),
        Some(StreamItem::CellStart { .. })
    ));
    assert!(matches!(s.next().unwrap(), Some(StreamItem::Element(_))));
    let wrong = OasisStream::cell_at_named(&bytes, at_a, "B", &tables, &opts);
    assert!(matches!(
        wrong,
        Err(OasisError::InvalidValue {
            what: "cell at offset has another name",
            ..
        })
    ));
}

/// A cell of `n` rectangles whose body is one CBLOCK, with the tail of the deflate data cut off.
fn truncated_cblock_file(n: i64) -> Vec<u8> {
    let mut body = Vec::new();
    for i in 0..n {
        body.extend(rect(i * 37 % 1001, i * i % 997));
    }
    let comp = deflate(&body);
    let cut = &comp[..comp.len() - 6];
    file(
        &cat(&[cell("TOP"), cblock_raw(0, body.len() as u64, cut)]),
        Scheme::None,
    )
}

#[test]
fn a_deflate_error_late_in_a_cblock_comes_after_the_earlier_elements() {
    let bytes = truncated_cblock_file(300);
    // A small window makes the inflater work in pieces, so the start of the CBLOCK is
    // delivered before the stream reaches the bad end.
    let opts = ReadOptions {
        max_record_bytes: 64,
        ..ReadOptions::default()
    };
    let (mut s, _) = OasisStream::open(&bytes, &opts).unwrap();
    let mut elements = 0;
    let err = loop {
        match s.next() {
            Ok(Some(StreamItem::Element(_))) => elements += 1,
            Ok(Some(_)) => {}
            Ok(None) => panic!("the truncated CBLOCK was accepted"),
            Err(e) => break e,
        }
    };
    assert!(elements > 0 && elements < 300, "{elements} elements");
    assert!(
        matches!(
            err,
            OasisError::InvalidValue { .. } | OasisError::CblockLength { .. }
        ),
        "{err:?}"
    );
    // The stream is finished after an error.
    assert!(s.next().unwrap().is_none());
}

#[test]
fn model_budget_bounds_one_element_not_the_file() {
    // Many reused big names would trip a file-wide budget; per item it never does.
    let mut records = cell("TOP");
    for i in 0..2000 {
        records.extend(rect(i, i));
    }
    let bytes = file(&records, Scheme::None);
    let opts = ReadOptions {
        max_model_bytes: 64,
        model_bytes_per_input_byte: 0,
        ..ReadOptions::default()
    };
    let list = items(&bytes, &opts).unwrap();
    assert_eq!(
        list.iter()
            .filter(|i| matches!(i, StreamItem::Element(_)))
            .count(),
        2000
    );
}

#[test]
fn many_xnames_hit_the_model_budget_in_the_public_stream() {
    // The stream keeps an XNAME table for the numbering checks; it is charged like the other
    // name tables, although the per-item budget resets.
    let mut records = Vec::new();
    for _ in 0..5000 {
        records.extend(xname());
    }
    let bytes = file(&records, Scheme::None);
    let opts = ReadOptions {
        max_model_bytes: 64 << 10,
        model_bytes_per_input_byte: 0,
        ..ReadOptions::default()
    };
    assert!(matches!(
        items(&bytes, &opts),
        Err(OasisError::ModelTooLarge { .. })
    ));
    // With the default budget the same file is fine.
    assert!(items(&bytes, &ReadOptions::default()).is_ok());
}
