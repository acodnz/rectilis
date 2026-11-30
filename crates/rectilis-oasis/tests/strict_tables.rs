// SPDX-License-Identifier: MIT OR Apache-2.0
//! `probe` and `read_strict_tables`. The sweep over the fixture libraries lives in
//! `crates/rectilis-fixtures/tests/oasis_stream.rs`.
mod common;

use common::*;
use rectilis_geom::Point;
use rectilis_oasis::{
    Cell, Element, NameMode, NameRef, OasisError, OasisLibrary, Placement, ReadOptions, Rectangle,
    Validation, WriteOptions, parse_oasis, probe, read_strict_tables, write_oasis,
};

fn rect(x: i64) -> Element {
    Element::Rectangle(Rectangle {
        layer: 1,
        datatype: 0,
        at: Point::new(x, 0),
        width: 10,
        height: 10,
        repetition: None,
        properties: vec![],
    })
}

fn place(name: &str) -> Element {
    Element::Placement(Placement {
        cell: NameRef::Name(name.into()),
        at: Point::new(0, 0),
        flip: false,
        magnification: 1.0,
        angle_deg: 0.0,
        repetition: None,
        properties: vec![],
    })
}

/// TOP places SUB (defined here) and EXT (defined nowhere).
fn small_lib() -> OasisLibrary {
    let cell = |name: &str, elements| Cell {
        name: name.into(),
        elements,
        properties: vec![],
        name_properties: vec![],
    };
    OasisLibrary {
        version: "1.0".into(),
        unit: 1000.0,
        cells: vec![
            cell("TOP", vec![rect(0), place("SUB"), place("EXT")]),
            cell("SUB", vec![rect(20)]),
        ],
        layer_names: vec![],
        properties: vec![],
        name_table_properties: vec![],
        table_offsets: None,
        was_gzipped: false,
    }
}

fn write(strict: bool, cblocks: bool, in_end: bool) -> Vec<u8> {
    let opts = WriteOptions {
        names: NameMode::ImplicitNumbers,
        strict,
        cblocks,
        validation: Validation::Crc32,
        table_offsets_in_end: in_end,
        use_modal: false,
    };
    let mut out = Vec::new();
    write_oasis(&small_lib(), &opts, &mut out).unwrap();
    out
}

#[test]
fn probe_reports_strict_and_gzip() {
    let opts = ReadOptions::default();
    let strict = probe(&write(true, false, false), &opts).unwrap();
    assert!(strict.strict && !strict.gzip);
    assert_eq!(strict.version, "1.0");
    assert_eq!(strict.unit, 1000.0);
    assert_eq!(strict.validation_scheme, 1);
    assert!(!strict.offsets_in_end);
    assert!(strict.table_offsets.is_some());

    let loose = probe(&write(false, false, false), &opts).unwrap();
    assert!(!loose.strict && !loose.gzip);

    let zipped = probe(&gzip(&write(true, false, false)), &opts).unwrap();
    assert!(zipped.gzip && !zipped.strict);
}

#[test]
fn probe_on_gzip_reads_only_a_bounded_prefix() {
    // 4 MiB of PAD records after START: far over the 1 MiB inflation cap, so inflating the whole
    // file fails, while START sits in the first bytes.
    let mut records = cell("TOP");
    records.extend(vec![0u8; 4 << 20]);
    let zipped = gzip(&file(&records, Scheme::Crc32));
    let opts = ReadOptions {
        max_inflated_bytes: 1 << 20,
        ..ReadOptions::default()
    };
    assert!(parse_oasis(&zipped, &opts).is_err());
    let f = probe(&zipped, &opts).unwrap();
    assert!(f.gzip && !f.strict);
    assert_eq!((f.version.as_str(), f.unit), ("1.0", 1000.0));
    // A gzip file that is not OASIS is still an error.
    assert!(probe(&gzip(&[7u8; 100]), &opts).is_err());
    assert!(probe(&[0x1F, 0x8B, 1, 2, 3], &opts).is_err());
}

#[test]
fn read_strict_tables_on_non_strict_is_error() {
    let opts = ReadOptions::default();
    let bytes = write(false, false, false);
    let f = probe(&bytes, &opts).unwrap();
    assert!(matches!(
        read_strict_tables(&bytes, &f, &opts),
        Err(OasisError::NotStrict)
    ));
    let zipped = gzip(&write(true, false, false));
    let f = probe(&zipped, &opts).unwrap();
    assert!(matches!(
        read_strict_tables(&zipped, &f, &opts),
        Err(OasisError::NotStrict)
    ));
}

#[test]
fn strict_tables_give_cell_offsets_that_find_the_cells() {
    let opts = ReadOptions::default();
    for cblocks in [false, true] {
        let bytes = write(true, cblocks, false);
        let f = probe(&bytes, &opts).unwrap();
        let tables = read_strict_tables(&bytes, &f, &opts).unwrap();
        let mut offsets = tables.cell_offsets().unwrap();
        offsets.sort();
        let parsed = parse_oasis(&bytes, &opts).unwrap();
        assert_eq!(offsets.len(), 3);
        for (name, at) in &offsets {
            match at {
                Some(at) => {
                    assert!(parsed.cells.iter().any(|c| &c.name == name));
                    let mut s = rectilis_oasis::OasisStream::cell_at_named(
                        &bytes, *at, name, &tables, &opts,
                    )
                    .unwrap();
                    assert!(s.next().unwrap().is_some());
                }
                None => assert!(!parsed.cells.iter().any(|c| &c.name == name), "{name}"),
            }
        }
        assert_eq!(offsets.iter().filter(|(_, o)| o.is_none()).count(), 1);
    }
}

#[test]
fn tables_in_end_record() {
    let opts = ReadOptions::default();
    let bytes = write(true, false, true);
    let f = probe(&bytes, &opts).unwrap();
    assert!(f.offsets_in_end && f.strict);
    let tables = read_strict_tables(&bytes, &f, &opts).unwrap();
    assert_eq!(tables.cell_offsets().unwrap().len(), 3);
}

/// A file whose START holds `offsets` (as a function of where the tables begin) and whose
/// records are `table` then `tail`. The offsets change START's own length, so iterate.
fn file_with_tables(
    table: &[u8],
    tail: &[u8],
    offsets_at: impl Fn(u64) -> Offsets,
) -> (Vec<u8>, u64) {
    let mut at = 0x40;
    loop {
        let mut body = start("1.0", 1000, Some(&offsets_at(at)));
        let real = (MAGIC.len() + body.len()) as u64;
        if real == at {
            body.extend_from_slice(table);
            body.extend_from_slice(tail);
            let end = end(&body, Scheme::Crc32, None);
            let mut out = MAGIC.to_vec();
            out.extend_from_slice(&body);
            out.extend_from_slice(&end);
            return (out, at);
        }
        at = real;
    }
}

fn textstring(s: &str) -> Vec<u8> {
    let mut out = vec![5];
    astring(&mut out, s);
    out
}

#[test]
fn table_ends_at_first_foreign_record() {
    let opts = ReadOptions::default();
    let cn = cat(&[cellname("A"), cellname("B")]);
    let ts = textstring("T");
    let table = cat(&[cn.clone(), ts.clone()]);
    let tail = cat(&[cell("A")]);

    // Only the cellname table is declared: the read stops at the TEXTSTRING after it.
    let (bytes, _) = file_with_tables(&table, &tail, |at| {
        [(1, at), (0, 0), (0, 0), (0, 0), (0, 0), (0, 0)]
    });
    let f = probe(&bytes, &opts).unwrap();
    let t = read_strict_tables(&bytes, &f, &opts).unwrap();
    assert_eq!(t.text_strings().count(), 0);
    assert_eq!(t.cell_name(&NameRef::Number(1), 0).unwrap(), "B");
    assert!(t.cell_name(&NameRef::Number(2), 0).is_err());

    // Both are declared: each is read from its own offset.
    let (bytes, _) = file_with_tables(&table, &tail, |at| {
        [
            (1, at),
            (1, at + cn.len() as u64),
            (0, 0),
            (0, 0),
            (0, 0),
            (0, 0),
        ]
    });
    let f = probe(&bytes, &opts).unwrap();
    let t = read_strict_tables(&bytes, &f, &opts).unwrap();
    assert_eq!(t.text_strings().collect::<Vec<_>>(), [(0, "T")]);
    assert_eq!(t.cell_name(&NameRef::Number(1), 0).unwrap(), "B");
}

#[test]
fn table_offset_not_at_a_table_record_is_invalid() {
    let opts = ReadOptions::default();
    let table = cat(&[cellname("A")]);
    let tail = cat(&[cell("A"), cellname("Z")]);
    let (bytes, at) = file_with_tables(&table, &tail, |at| {
        [(1, at), (0, 0), (0, 0), (0, 0), (0, 0), (0, 0)]
    });
    let f = probe(&bytes, &opts).unwrap();
    assert!(read_strict_tables(&bytes, &f, &opts).is_ok());

    let mut g = f.clone();
    // At the CELL record that follows the table, and at END: not a name record.
    for bad in [at + table.len() as u64, (bytes.len() - 256) as u64] {
        g.table_offsets.as_mut().unwrap().cellname.1 = bad;
        assert!(
            matches!(
                read_strict_tables(&bytes, &g, &opts),
                Err(OasisError::InvalidValue {
                    what: "strict table not at its offset",
                    ..
                })
            ),
            "offset {bad}"
        );
    }
    // In the middle of a record, and past the end of the file.
    for bad in [at + 1, bytes.len() as u64 + 5] {
        g.table_offsets.as_mut().unwrap().cellname.1 = bad;
        assert!(
            matches!(
                read_strict_tables(&bytes, &g, &opts),
                Err(OasisError::InvalidValue { .. })
            ),
            "offset {bad}"
        );
    }
}

fn cat(parts: &[Vec<u8>]) -> Vec<u8> {
    parts.concat()
}
