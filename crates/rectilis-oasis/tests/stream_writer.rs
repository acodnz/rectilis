// SPDX-License-Identifier: MIT OR Apache-2.0
//! `OasisStreamWriter`: cells written one at a time are read back by the whole-file reader and
//! the strict random-access API, CBLOCKs stay bounded, and END validates.

use rectilis_fixtures::oasis_cases;
use rectilis_geom::Point;
use rectilis_oasis::{
    Cell, Cursor, Element, LayerName, NameRef, OasisLibrary, OasisStream, OasisStreamWriter,
    Placement, PropValue, Property, ReadOptions, Rectangle, StreamItem, StreamWriteOptions,
    Validation, parse_oasis, probe, read_strict_tables,
};

fn rect(x: i64, y: i64) -> Element {
    Element::Rectangle(Rectangle {
        layer: 1,
        datatype: 0,
        at: Point::new(x, y),
        width: 10,
        height: 20,
        repetition: None,
        properties: vec![],
    })
}

fn place(name: &str) -> Element {
    Element::Placement(Placement {
        cell: NameRef::Name(name.into()),
        at: Point::new(5, 5),
        flip: false,
        magnification: 1.0,
        angle_deg: 0.0,
        repetition: None,
        properties: vec![],
    })
}

fn cell(name: &str, elements: Vec<Element>) -> Cell {
    Cell {
        name: name.into(),
        elements,
        properties: vec![],
        name_properties: vec![],
    }
}

fn s_cell_offset(p: &Property) -> bool {
    matches!(&p.name, NameRef::Name(n) if n == "S_CELL_OFFSET")
}

/// The library through the streaming writer, one `write_cell` per cell.
fn stream_bytes(lib: &OasisLibrary, opts: StreamWriteOptions) -> Vec<u8> {
    let mut w = OasisStreamWriter::new(Vec::new(), &lib.version, lib.unit, opts).unwrap();
    for p in &lib.properties {
        w.file_property(p).unwrap();
    }
    for l in &lib.layer_names {
        w.layer_name(l).unwrap();
    }
    for c in &lib.cells {
        w.write_cell(c).unwrap();
    }
    w.finish().unwrap()
}

fn strip_cell_offsets(mut lib: OasisLibrary) -> OasisLibrary {
    for c in &mut lib.cells {
        c.name_properties.retain(|p| !s_cell_offset(p));
    }
    lib
}

fn small_lib() -> OasisLibrary {
    OasisLibrary {
        version: "1.0".into(),
        unit: 1000.0,
        cells: vec![
            cell("TOP", vec![rect(0, 0), place("SUB"), place("EXT")]),
            cell("SUB", vec![rect(20, 0)]),
        ],
        layer_names: vec![],
        properties: vec![],
        name_table_properties: vec![],
        table_offsets: None,
        was_gzipped: false,
    }
}

#[test]
fn cells_written_one_at_a_time_parse_back() {
    for case in oasis_cases() {
        let lib = &case.library;
        for cblocks in [false, true] {
            for use_modal in [false, true] {
                let opts = StreamWriteOptions {
                    cblocks,
                    use_modal,
                    ..StreamWriteOptions::default()
                };
                let bytes = stream_bytes(lib, opts);
                let back = parse_oasis(&bytes, &ReadOptions::default())
                    .unwrap_or_else(|e| panic!("{}: {e}", case.name));
                let back = strip_cell_offsets(back);
                let want = strip_cell_offsets(lib.clone());
                assert_eq!(back.cells, want.cells, "{} cells", case.name);
                assert_eq!(back.properties, want.properties, "{} props", case.name);
                assert_eq!(back.layer_names, want.layer_names, "{} layers", case.name);
                assert_eq!(back.unit, want.unit, "{}", case.name);
            }
        }
    }
}

#[test]
fn elements_written_one_at_a_time_match_write_cell() {
    for case in oasis_cases() {
        let lib = &case.library;
        let whole = stream_bytes(lib, StreamWriteOptions::default());
        let mut w = OasisStreamWriter::new(
            Vec::new(),
            &lib.version,
            lib.unit,
            StreamWriteOptions::default(),
        )
        .unwrap();
        for p in &lib.properties {
            w.file_property(p).unwrap();
        }
        for l in &lib.layer_names {
            w.layer_name(l).unwrap();
        }
        for c in &lib.cells {
            let props: Vec<Property> = c.properties.clone();
            let at = w.begin_cell(&c.name, &props).unwrap();
            assert!(at > 0);
            for e in &c.elements {
                w.element(e).unwrap();
            }
            w.end_cell().unwrap();
        }
        let piecewise = w.finish().unwrap();
        // `write_cell` also records the cell's name properties, which this path has no way to
        // give, so compare only libraries without any.
        if lib.cells.iter().all(|c| c.name_properties.is_empty()) {
            assert_eq!(whole, piecewise, "{}", case.name);
        }
    }
}

/// The top-level records of a streamed file: the declared raw size of each CBLOCK, the offsets
/// of CELL records, and the offset of END.
struct Layout {
    cblocks: Vec<u64>,
    cells: Vec<u64>,
    end: u64,
}

fn layout(bytes: &[u8]) -> Layout {
    let mut c = Cursor::new(&bytes[13..], 13);
    assert_eq!(c.uint().unwrap(), 1);
    c.astring().unwrap();
    c.real().unwrap();
    let flag = c.uint().unwrap();
    assert_eq!(flag, 1, "START carries no offsets");
    let mut l = Layout {
        cblocks: vec![],
        cells: vec![],
        end: 0,
    };
    loop {
        let at = c.offset();
        match c.uint().unwrap() {
            2 => {
                l.end = at;
                return l;
            }
            13 => {
                l.cells.push(at);
                c.uint().unwrap();
            }
            34 => {
                assert_eq!(c.uint().unwrap(), 0, "deflate");
                let raw = c.uint().unwrap();
                let packed = c.uint().unwrap();
                c.bytes(packed).unwrap();
                l.cblocks.push(raw);
            }
            id => panic!("unexpected top-level record {id} at {at}"),
        }
    }
}

#[test]
fn cblocks_are_bounded() {
    // Rectangles of about ten bytes each without modal omission: over 10 MiB in one cell.
    let opts = StreamWriteOptions {
        use_modal: false,
        ..StreamWriteOptions::default()
    };
    let mut w = OasisStreamWriter::new(Vec::new(), "1.0", 1000.0, opts).unwrap();
    w.begin_cell("TOP", &[]).unwrap();
    let n = 1_100_000;
    for i in 0..n {
        w.element(&rect(i % 100_000, i / 100_000)).unwrap();
    }
    w.end_cell().unwrap();
    let bytes = w.finish().unwrap();

    let l = layout(&bytes);
    assert!(
        l.cblocks.iter().all(|&raw| raw <= 1 << 20),
        "{:?}",
        l.cblocks
    );
    assert!(l.cblocks.len() >= 10, "{} cblocks", l.cblocks.len());
    assert!(l.cblocks.iter().sum::<u64>() >= 10 << 20);

    let lib = parse_oasis(&bytes, &ReadOptions::default()).unwrap();
    assert_eq!(lib.cells.len(), 1);
    assert_eq!(lib.cells[0].elements.len(), n as usize);
    for (i, e) in lib.cells[0].elements.iter().enumerate() {
        assert_eq!(e, &rect(i as i64 % 100_000, i as i64 / 100_000));
    }
}

#[test]
fn modal_state_carries_across_cblock_boundaries() {
    // A tiny limit forces a CBLOCK per element; modal omission still reads back.
    let opts = StreamWriteOptions {
        cblock_raw_limit: 1,
        ..StreamWriteOptions::default()
    };
    let lib = small_lib();
    let bytes = stream_bytes(&lib, opts);
    let l = layout(&bytes);
    assert!(l.cblocks.len() >= 4);
    let back = strip_cell_offsets(parse_oasis(&bytes, &ReadOptions::default()).unwrap());
    assert_eq!(back.cells, lib.cells);
}

#[test]
fn output_is_strict() {
    let lib = small_lib();
    let bytes = stream_bytes(&lib, StreamWriteOptions::default());
    let opts = ReadOptions::default();
    let features = probe(&bytes, &opts).unwrap();
    assert!(features.strict && !features.gzip);
    assert!(features.offsets_in_end);
    assert_eq!(features.validation_scheme, 1);
    let tables = read_strict_tables(&bytes, &features, &opts).unwrap();
    let offsets = tables.cell_offsets().unwrap();
    let names: Vec<&str> = offsets.iter().map(|(n, _)| n.as_str()).collect();
    assert_eq!(names, ["TOP", "SUB", "EXT"]);
    let l = layout(&bytes);
    let found: Vec<u64> = offsets.iter().filter_map(|(_, o)| *o).collect();
    assert_eq!(found, l.cells);
    for (name, off) in &offsets {
        let Some(off) = *off else { continue };
        assert_eq!(bytes[off as usize], 13, "{name}");
        let mut s = OasisStream::cell_at_named(&bytes, off, name, &tables, &opts).unwrap();
        assert!(matches!(
            s.next().unwrap(),
            Some(StreamItem::CellStart { .. })
        ));
    }
}

#[test]
fn begin_cell_returns_the_cell_record_offset() {
    let mut w =
        OasisStreamWriter::new(Vec::new(), "1.0", 1000.0, StreamWriteOptions::default()).unwrap();
    let a = w.begin_cell("A", &[]).unwrap();
    w.element(&rect(0, 0)).unwrap();
    w.end_cell().unwrap();
    let b = w.begin_cell("B", &[]).unwrap();
    w.end_cell().unwrap();
    let bytes = w.finish().unwrap();
    assert_eq!(layout(&bytes).cells, [a, b]);
    assert!(a < b);
}

#[test]
fn referenced_unwritten_cell_has_offset_zero() {
    let bytes = stream_bytes(&small_lib(), StreamWriteOptions::default());
    let opts = ReadOptions::default();
    let features = probe(&bytes, &opts).unwrap();
    let tables = read_strict_tables(&bytes, &features, &opts).unwrap();
    let offsets = tables.cell_offsets().unwrap();
    assert_eq!(offsets.last().unwrap(), &("EXT".to_string(), None));
    assert!(offsets[0].1.is_some() && offsets[1].1.is_some());
}

#[test]
fn crc32_validates() {
    let bytes = stream_bytes(&small_lib(), StreamWriteOptions::default());
    let opts = ReadOptions {
        verify_validation: true,
        ..ReadOptions::default()
    };
    parse_oasis(&bytes, &opts).unwrap();
    // A flipped bit anywhere between START and the signature is caught.
    let mut bad = bytes.clone();
    let mid = bad.len() / 2;
    bad[mid] ^= 0x04;
    assert!(parse_oasis(&bad, &opts).is_err());
    // The other schemes validate too.
    for validation in [Validation::None, Validation::Checksum32] {
        let o = StreamWriteOptions {
            validation,
            ..StreamWriteOptions::default()
        };
        parse_oasis(&stream_bytes(&small_lib(), o), &opts).unwrap();
    }
}

#[test]
fn property_after_first_cell_is_invalid() {
    let mut w =
        OasisStreamWriter::new(Vec::new(), "1.0", 1000.0, StreamWriteOptions::default()).unwrap();
    let p = Property {
        name: NameRef::Name("P".into()),
        values: vec![PropValue::UInt(1)],
        standard: false,
    };
    w.file_property(&p).unwrap();
    w.begin_cell("A", &[]).unwrap();
    let e = w.file_property(&p).unwrap_err();
    assert_eq!(e.kind(), std::io::ErrorKind::InvalidInput);
    // A fresh writer: the error above poisoned the first.
    let mut w =
        OasisStreamWriter::new(Vec::new(), "1.0", 1000.0, StreamWriteOptions::default()).unwrap();
    w.begin_cell("A", &[]).unwrap();
    w.end_cell().unwrap();
    let e = w.file_property(&p).unwrap_err();
    assert_eq!(e.kind(), std::io::ErrorKind::InvalidInput);
}

#[test]
fn misuse_is_invalid_input() {
    let kind = |r: std::io::Result<()>| r.unwrap_err().kind();
    let new = || {
        OasisStreamWriter::new(Vec::new(), "1.0", 1000.0, StreamWriteOptions::default()).unwrap()
    };
    let invalid = std::io::ErrorKind::InvalidInput;
    // An element outside a cell, and ending a cell that is not open.
    let mut w = new();
    assert_eq!(kind(w.element(&rect(0, 0))), invalid);
    let mut w = new();
    assert_eq!(kind(w.end_cell()), invalid);
    // A cell begun inside a cell.
    let mut w = new();
    w.begin_cell("A", &[]).unwrap();
    assert_eq!(kind(w.begin_cell("B", &[]).map(|_| ())), invalid);
    // A name begun twice.
    let mut w = new();
    w.begin_cell("A", &[]).unwrap();
    w.end_cell().unwrap();
    assert_eq!(kind(w.begin_cell("A", &[]).map(|_| ())), invalid);
    // Finishing with a cell open.
    let mut w = new();
    w.begin_cell("A", &[]).unwrap();
    assert_eq!(kind(w.finish().map(|_| ())), invalid);
}

#[test]
fn writer_is_unusable_after_an_error() {
    let new = || {
        OasisStreamWriter::new(Vec::new(), "1.0", 1000.0, StreamWriteOptions::default()).unwrap()
    };
    let mut w = new();
    w.begin_cell("A", &[]).unwrap();
    w.element(&rect(0, 0)).unwrap();
    // The layer would be changed in the modal state before the position is found unwritable.
    let mut bad = rect(i64::MIN, 0);
    if let Element::Rectangle(r) = &mut bad {
        r.layer = 5;
    }
    assert!(w.element(&bad).is_err());
    assert!(w.element(&rect(10, 0)).is_err());
    assert!(w.end_cell().is_err());
    assert!(w.begin_cell("B", &[]).is_err());
    assert!(
        w.file_property(&Property {
            name: NameRef::Name("P".into()),
            values: vec![],
            standard: false,
        })
        .is_err()
    );
    assert!(w.finish().is_err());
}

#[test]
fn cell_name_properties_stream_and_round_trip() {
    let keep = Property {
        name: NameRef::Name("KEEP".into()),
        values: vec![PropValue::AString("hello".into()), PropValue::UInt(7)],
        standard: false,
    };
    let stale = Property {
        name: NameRef::Name("S_CELL_OFFSET".into()),
        values: vec![PropValue::UInt(123)],
        standard: true,
    };
    let mut w =
        OasisStreamWriter::new(Vec::new(), "1.0", 1000.0, StreamWriteOptions::default()).unwrap();
    let a = w.begin_cell("A", &[]).unwrap();
    // Between begin_cell and end_cell, and for a name that is only referenced.
    w.cell_name_properties("A", &[stale.clone(), keep.clone()])
        .unwrap();
    w.element(&place("EXT")).unwrap();
    w.end_cell().unwrap();
    w.cell_name_properties("EXT", std::slice::from_ref(&keep))
        .unwrap();
    let bytes = w.finish().unwrap();

    let opts = ReadOptions::default();
    let lib = parse_oasis(&bytes, &opts).unwrap();
    let props = &lib.cells[0].name_properties;
    assert_eq!(props.len(), 2);
    assert!(s_cell_offset(&props[0]));
    assert_eq!(props[0].values, vec![PropValue::UInt(a)]);
    assert_eq!(props[1], keep);

    let features = probe(&bytes, &opts).unwrap();
    let tables = read_strict_tables(&bytes, &features, &opts).unwrap();
    assert_eq!(
        tables.cell_offsets().unwrap(),
        vec![("A".to_string(), Some(a)), ("EXT".to_string(), None)]
    );
}

#[test]
fn write_cell_regenerates_s_cell_offset() {
    let mut c = cell("TOP", vec![rect(0, 0)]);
    c.name_properties = vec![
        Property {
            name: NameRef::Name("S_CELL_OFFSET".into()),
            values: vec![PropValue::UInt(99_999)],
            standard: true,
        },
        Property {
            name: NameRef::Name("KEEP".into()),
            values: vec![PropValue::UInt(7)],
            standard: false,
        },
    ];
    let mut lib = small_lib();
    lib.cells = vec![c];
    let bytes = stream_bytes(&lib, StreamWriteOptions::default());
    let back = parse_oasis(&bytes, &ReadOptions::default()).unwrap();
    let props = &back.cells[0].name_properties;
    assert_eq!(props.len(), 2);
    assert!(s_cell_offset(&props[0]));
    assert_ne!(props[0].values, vec![PropValue::UInt(99_999)]);
    assert_eq!(props[1].name, NameRef::Name("KEEP".into()));
}

#[test]
fn layer_names_are_written_in_the_table() {
    let mut lib = small_lib();
    lib.layer_names = vec![LayerName {
        name: "metal1".into(),
        text: false,
        layers: (1, 1),
        types: (0, u64::MAX),
    }];
    let bytes = stream_bytes(&lib, StreamWriteOptions::default());
    let opts = ReadOptions::default();
    let features = probe(&bytes, &opts).unwrap();
    let tables = read_strict_tables(&bytes, &features, &opts).unwrap();
    assert_eq!(tables.layer_names(), &lib.layer_names[..]);
}

#[test]
fn deterministic() {
    for case in oasis_cases() {
        let a = stream_bytes(&case.library, StreamWriteOptions::default());
        let b = stream_bytes(&case.library, StreamWriteOptions::default());
        assert_eq!(a, b, "{}", case.name);
    }
}
