// SPDX-License-Identifier: MIT OR Apache-2.0
use rectilis_gds::{
    Element, GdsError, Library, RecordType, parse_structure, scan_structures, structure_elements,
    write_library,
};

mod common;
use common::*;

fn bytes_of(lib: &Library) -> Vec<u8> {
    let mut v = Vec::new();
    write_library(lib, &mut v).unwrap();
    v
}

fn libraries() -> Vec<(String, Library)> {
    let mut libs: Vec<(String, Library)> = rectilis_fixtures::cases()
        .into_iter()
        .map(|c| (c.name.to_string(), c.library))
        .collect();
    libs.extend((0..20).map(|seed| {
        (
            format!("random {seed}"),
            rectilis_fixtures::random_library(seed),
        )
    }));
    libs
}

#[test]
fn iterator_matches_parse_structure() {
    for (name, lib) in libraries() {
        let bytes = bytes_of(&lib);
        let (_, spans) = scan_structures(&bytes).unwrap();
        for span in &spans {
            let expected = parse_structure(&bytes, span).unwrap();
            let (sname, iter) = structure_elements(&bytes, span).unwrap();
            assert_eq!(sname, expected.name, "{name}");
            let got: Vec<Element> = iter.collect::<Result<_, _>>().unwrap();
            assert_eq!(got, expected.elements, "{name}: {}", span.name);
        }
    }
}

/// Returns the bytes and the offset of the BOUNDARY (in the second structure) that has no XY.
fn truncated_second_structure() -> (Vec<u8>, u64) {
    let good = cat(&[
        nodata(0x08),
        i16s(0x0D, &[1]),
        i16s(0x0E, &[0]),
        xy(&[(0, 0), (10, 0), (10, 10), (0, 0)]),
        nodata(0x11),
    ]);
    // A BOUNDARY with no XY, followed by a good one.
    let bad = cat(&[
        nodata(0x08),
        i16s(0x0D, &[1]),
        i16s(0x0E, &[0]),
        nodata(0x11),
    ]);
    let mut bytes = lib_head();
    bytes.extend(i16s(0x05, &[0; 12]));
    bytes.extend(ascii(0x06, "A"));
    bytes.extend(good.clone());
    bytes.extend(nodata(0x07));
    bytes.extend(i16s(0x05, &[0; 12]));
    bytes.extend(ascii(0x06, "B"));
    bytes.extend(good.clone());
    let bad_offset = bytes.len() as u64;
    bytes.extend(bad);
    bytes.extend(good);
    bytes.extend(nodata(0x07));
    bytes.extend(nodata(0x04));
    (bytes, bad_offset)
}

#[test]
fn error_offset_is_absolute() {
    let (bytes, bad_offset) = truncated_second_structure();
    let (_, spans) = scan_structures(&bytes).unwrap();
    let (name, iter) = structure_elements(&bytes, &spans[1]).unwrap();
    assert_eq!(name, "B");
    let err = iter.filter_map(Result::err).next().unwrap();
    let GdsError::MissingRecord { offset, expected } = err else {
        panic!("unexpected error {err:?}");
    };
    assert_eq!(offset, bad_offset);
    assert_eq!(expected, RecordType::Xy);
}

#[test]
fn stops_after_first_error() {
    let (bytes, _) = truncated_second_structure();
    let (_, spans) = scan_structures(&bytes).unwrap();
    let (_, mut iter) = structure_elements(&bytes, &spans[1]).unwrap();
    assert!(iter.next().unwrap().is_ok());
    assert!(iter.next().unwrap().is_err());
    assert!(iter.next().is_none());
    assert!(iter.next().is_none());
}

#[test]
fn ends_at_endstr() {
    let bytes = bytes_of(&rectilis_fixtures::cases()[0].library);
    let (_, spans) = scan_structures(&bytes).unwrap();
    let (_, mut iter) = structure_elements(&bytes, &spans[0]).unwrap();
    while iter.next().is_some() {}
    assert!(iter.next().is_none());
}
