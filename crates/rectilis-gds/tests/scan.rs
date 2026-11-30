// SPDX-License-Identifier: MIT OR Apache-2.0
use rectilis_gds::{
    Boundary, Element, GdsError, Library, RecordType, Sref, Strans, Structure, StructureSpan,
    parse_library, parse_structure, records, scan_structures, scan_structures_with, write_library,
};
use rectilis_geom::Point;

mod common;
use common::*;

fn square(layer: u16) -> Element {
    Element::Boundary(Boundary {
        layer,
        datatype: 0,
        points: vec![
            Point::new(0, 0),
            Point::new(10, 0),
            Point::new(10, 10),
            Point::new(0, 10),
        ],
        properties: vec![],
    })
}

fn three_structure_library() -> Library {
    Library {
        name: "SCAN".to_string(),
        user_units_per_dbu: 0.001,
        meters_per_dbu: 1e-9,
        structures: vec![
            Structure {
                name: "LEAF".to_string(),
                elements: vec![square(1), square(2)],
            },
            Structure {
                name: "EMPTY".to_string(),
                elements: vec![],
            },
            Structure {
                name: "TOP".to_string(),
                elements: vec![
                    square(3),
                    Element::Sref(Sref {
                        sname: "LEAF".to_string(),
                        strans: Strans::default(),
                        origin: Point::new(5, 5),
                        properties: vec![],
                    }),
                ],
            },
        ],
    }
}

fn written(lib: &Library) -> Vec<u8> {
    let mut bytes = Vec::new();
    write_library(lib, &mut bytes).unwrap();
    bytes
}

#[test]
fn spans_cover_each_structure() {
    let lib = three_structure_library();
    let bytes = written(&lib);
    let (header, spans) = scan_structures(&bytes).unwrap();
    assert_eq!(header.name, "SCAN");
    assert_eq!(header.user_units_per_dbu, lib.user_units_per_dbu);
    assert_eq!(header.meters_per_dbu, lib.meters_per_dbu);

    let names: Vec<&str> = spans.iter().map(|s| s.name.as_str()).collect();
    assert_eq!(names, ["LEAF", "EMPTY", "TOP"]);
    for pair in spans.windows(2) {
        assert!(pair[0].range.end <= pair[1].range.start);
    }
    for span in &spans {
        let slice = &bytes[span.range.start as usize..span.range.end as usize];
        let recs: Vec<_> = records(slice).map(|r| r.unwrap()).collect();
        assert_eq!(recs.first().unwrap().rtype, RecordType::BgnStr);
        assert_eq!(recs.last().unwrap().rtype, RecordType::EndStr);
    }
}

#[test]
fn parse_structure_matches_full_parse() {
    let bytes = written(&three_structure_library());
    let full = parse_library(&bytes).unwrap();
    let (_, spans) = scan_structures(&bytes).unwrap();
    assert_eq!(spans.len(), full.structures.len());
    for (span, expected) in spans.iter().zip(&full.structures) {
        assert_eq!(&parse_structure(&bytes, span).unwrap(), expected);
    }
}

fn odd_xy_library() -> Vec<u8> {
    // Six bytes of XY data is a coordinate pair and a half.
    let bad_xy = rec(0x10, 3, &[0, 0, 0, 1, 0, 0]);
    lib_with(&[cat(&[
        nodata(0x08),
        i16s(0x0D, &[1]),
        i16s(0x0E, &[0]),
        bad_xy,
        nodata(0x11),
    ])])
}

#[test]
fn scan_does_not_decode_elements() {
    let bytes = odd_xy_library();
    assert!(matches!(
        parse_library(&bytes),
        Err(GdsError::InvalidValue { .. })
    ));
    let (_, spans) = scan_structures(&bytes).unwrap();
    assert_eq!(spans.len(), 1);
    assert_eq!(spans[0].name, "TOP");
}

#[test]
fn trailing_padding_after_endlib_is_ignored() {
    let mut bytes = written(&three_structure_library());
    bytes.extend_from_slice(&[0; 100]);
    let (_, spans) = scan_structures(&bytes).unwrap();
    assert_eq!(spans.len(), 3);
}

#[test]
fn parse_structure_errors_carry_absolute_offsets() {
    // The second structure holds a BOUNDARY with no XY.
    let bad_el = cat(&[
        nodata(0x08),
        i16s(0x0D, &[1]),
        i16s(0x0E, &[0]),
        nodata(0x11),
    ]);
    let mut bytes = lib_head();
    bytes.extend(i16s(0x05, &[0; 12]));
    bytes.extend(ascii(0x06, "A"));
    bytes.extend(nodata(0x07));
    bytes.extend(i16s(0x05, &[0; 12]));
    bytes.extend(ascii(0x06, "B"));
    bytes.extend(bad_el);
    bytes.extend(nodata(0x07));
    bytes.extend(nodata(0x04));

    let (_, spans) = scan_structures(&bytes).unwrap();
    let err = parse_structure(&bytes, &spans[1]).unwrap_err();
    let GdsError::MissingRecord { offset, .. } = err else {
        panic!("unexpected error {err:?}");
    };
    assert!(
        spans[1].range.start <= offset && offset < spans[1].range.end,
        "offset {offset} outside {:?}",
        spans[1].range
    );
}

fn assert_same_error(bytes: &[u8]) {
    let parse_err = parse_library(bytes).unwrap_err();
    let scan_err = scan_structures(bytes).unwrap_err();
    let (
        GdsError::Unexpected {
            offset: po,
            record: pr,
            ..
        },
        GdsError::Unexpected {
            offset: so,
            record: sr,
            ..
        },
    ) = (&parse_err, &scan_err)
    else {
        panic!("expected Unexpected from both: {parse_err:?} vs {scan_err:?}");
    };
    assert_eq!((po, pr), (so, sr));
}

#[test]
fn missing_endstr_before_next_structure_matches_parser() {
    let mut bytes = lib_head();
    bytes.extend(i16s(0x05, &[0; 12]));
    bytes.extend(ascii(0x06, "A"));
    bytes.extend(i16s(0x05, &[0; 12]));
    bytes.extend(ascii(0x06, "B"));
    bytes.extend(nodata(0x07));
    bytes.extend(nodata(0x04));
    assert_same_error(&bytes);
}

#[test]
fn missing_endstr_before_endlib_matches_parser() {
    let mut bytes = lib_head();
    bytes.extend(i16s(0x05, &[0; 12]));
    bytes.extend(ascii(0x06, "A"));
    bytes.extend(nodata(0x04));
    bytes.extend_from_slice(&[0; 100]);
    assert_same_error(&bytes);
}

#[test]
fn parse_structure_rejects_bad_spans() {
    let bytes = written(&three_structure_library());
    let past_end = StructureSpan {
        name: "X".to_string(),
        range: 0..bytes.len() as u64 + 10,
    };
    assert!(matches!(
        parse_structure(&bytes, &past_end),
        Err(GdsError::InvalidValue { .. })
    ));
    let (start, end) = (10, 4);
    let reversed = StructureSpan {
        name: "X".to_string(),
        range: start..end,
    };
    assert!(matches!(
        parse_structure(&bytes, &reversed),
        Err(GdsError::InvalidValue { .. })
    ));
    let not_bgnstr = StructureSpan {
        name: "X".to_string(),
        range: 0..bytes.len() as u64,
    };
    assert!(matches!(
        parse_structure(&bytes, &not_bgnstr),
        Err(GdsError::Unexpected { .. })
    ));
    let empty = StructureSpan {
        name: "X".to_string(),
        range: 5..5,
    };
    assert!(matches!(
        parse_structure(&bytes, &empty),
        Err(GdsError::InvalidValue { .. })
    ));
}

#[test]
fn scan_structures_with_yields_what_scan_structures_returns() {
    let mut bytes = Vec::new();
    write_library(&three_structure_library(), &mut bytes).unwrap();
    let (header, spans) = scan_structures(&bytes).unwrap();
    let mut seen = Vec::new();
    let with = scan_structures_with(&bytes, |s| {
        seen.push(s);
        Ok(())
    })
    .unwrap();
    assert_eq!(with, header);
    assert_eq!(seen, spans);
    // An error from the visitor stops the scan and comes back.
    let mut n = 0;
    let r = scan_structures_with(&bytes, |s| {
        n += 1;
        Err(GdsError::InvalidValue {
            offset: s.range.start,
            what: "stop",
        })
    });
    assert!(matches!(
        r,
        Err(GdsError::InvalidValue { what: "stop", .. })
    ));
    assert_eq!(n, 1);
}
