// SPDX-License-Identifier: MIT OR Apache-2.0
use rectilis_gds::{GdsError, RecordType, records};

mod common;
use common::rec;

#[test]
fn records_yield_offsets_and_payloads() {
    let mut b = rec(0x00, 2, &600i16.to_be_bytes());
    b.extend(rec(0x01, 2, &[0u8; 24]));
    let r: Vec<_> = records(&b).collect::<Result<_, _>>().unwrap();
    assert_eq!(r.len(), 2);
    assert_eq!((r[0].offset, r[0].rtype), (0, RecordType::Header));
    assert_eq!(r[0].i16s().unwrap(), vec![600]);
    assert_eq!((r[1].offset, r[1].rtype), (6, RecordType::BgnLib));
    assert_eq!(r[1].i16s().unwrap(), vec![0; 12]);
}

#[test]
fn typed_accessors_decode_values() {
    let mut b = rec(0x10, 3, &[0, 0, 0, 1, 0xFF, 0xFF, 0xFF, 0xFF]);
    b.extend(rec(0x03, 5, &[0x41, 0x10, 0, 0, 0, 0, 0, 0]));
    b.extend(rec(0x1A, 1, &[0x80, 0x00]));
    let r: Vec<_> = records(&b).collect::<Result<_, _>>().unwrap();
    assert_eq!(r[0].i32s().unwrap(), vec![1, -1]);
    assert_eq!(r[1].real8s().unwrap(), vec![1.0]);
    assert_eq!(r[2].bits().unwrap(), 0x8000);
    assert!(matches!(
        r[0].i16s(),
        Err(GdsError::BadDataType { offset: 0, .. })
    ));
}

#[test]
fn ascii_strips_nul_padding() {
    let b = rec(0x02, 6, b"LIB\0");
    let r = records(&b).next().unwrap().unwrap();
    assert_eq!(r.ascii().unwrap(), "LIB");
}

#[test]
fn length_below_four_is_an_error() {
    let b = [0x00, 0x02, 0x00, 0x02];
    let e = records(&b).next().unwrap().unwrap_err();
    assert!(matches!(
        e,
        GdsError::BadRecordLength {
            offset: 0,
            length: 2
        }
    ));
}

#[test]
fn odd_length_is_an_error() {
    let b = [0x00, 0x05, 0x00, 0x02, 0x00];
    let e = records(&b).next().unwrap().unwrap_err();
    assert!(matches!(
        e,
        GdsError::BadRecordLength {
            offset: 0,
            length: 5
        }
    ));
}

#[test]
fn length_past_end_is_truncated() {
    let b = [0x00, 0x0A, 0x00, 0x02, 0x00, 0x01];
    let e = records(&b).next().unwrap().unwrap_err();
    assert!(matches!(e, GdsError::Truncated { offset: 0 }));
}

#[test]
fn iteration_stops_after_error() {
    let mut b = rec(0x00, 2, &600i16.to_be_bytes());
    b.extend([0x00, 0x02, 0x00, 0x02]);
    b.extend(rec(0x00, 2, &600i16.to_be_bytes()));
    let mut it = records(&b);
    assert!(it.next().unwrap().is_ok());
    assert!(it.next().unwrap().is_err());
    assert!(it.next().is_none());
}

#[test]
fn wrong_payload_size_for_type() {
    let b = rec(0x10, 3, &[0; 6]);
    let r = records(&b).next().unwrap().unwrap();
    assert!(matches!(r.i32s(), Err(GdsError::InvalidValue { .. })));
}

#[test]
fn record_type_byte_roundtrips() {
    for b in 0..=255u8 {
        assert_eq!(RecordType::from_u8(b).to_u8(), b);
    }
}

#[test]
fn ascii_decodes_each_byte_as_latin1() {
    let b = rec(0x06, 6, b"A\xE9");
    let r = records(&b).next().unwrap().unwrap();
    assert_eq!(r.ascii().unwrap(), "A\u{E9}");
}

#[test]
fn names_differing_only_in_a_high_byte_stay_distinct() {
    let mut b = rec(0x06, 6, b"C\x80");
    b.extend(rec(0x06, 6, b"C\x81"));
    let r: Vec<_> = records(&b).collect::<Result<_, _>>().unwrap();
    let (x, y) = (r[0].ascii().unwrap(), r[1].ascii().unwrap());
    assert_ne!(x, y);
    assert_eq!((x.as_str(), y.as_str()), ("C\u{80}", "C\u{81}"));
}
