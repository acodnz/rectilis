// SPDX-License-Identifier: MIT OR Apache-2.0
use rectilis_oasis::{Cursor, OasisError, PropValue, read_prop_value};

fn read(bytes: &[u8]) -> Result<PropValue, OasisError> {
    read_prop_value(&mut Cursor::new(bytes, 0))
}

#[test]
fn types_0_to_7_are_reals_of_that_type() {
    assert_eq!(read(&[0, 5]).unwrap(), PropValue::Real(5.0));
    assert_eq!(read(&[1, 5]).unwrap(), PropValue::Real(-5.0));
    assert_eq!(read(&[2, 4]).unwrap(), PropValue::Real(0.25));
    assert_eq!(read(&[3, 4]).unwrap(), PropValue::Real(-0.25));
    assert_eq!(read(&[4, 3, 4]).unwrap(), PropValue::Real(0.75));
    assert_eq!(read(&[5, 3, 4]).unwrap(), PropValue::Real(-0.75));
    let mut f32_bytes = vec![6];
    f32_bytes.extend_from_slice(&1.5f32.to_le_bytes());
    assert_eq!(read(&f32_bytes).unwrap(), PropValue::Real(1.5));
    let mut f64_bytes = vec![7];
    f64_bytes.extend_from_slice(&(-2.25f64).to_le_bytes());
    assert_eq!(read(&f64_bytes).unwrap(), PropValue::Real(-2.25));
}

#[test]
fn type_2_zero_denominator_is_an_error() {
    assert!(matches!(
        read(&[2, 0]),
        Err(OasisError::InvalidValue { offset: 0, .. })
    ));
}

#[test]
fn type_8_unsigned_integer() {
    assert_eq!(read(&[8, 0x80, 0x01]).unwrap(), PropValue::UInt(128));
}

#[test]
fn type_9_signed_integer() {
    assert_eq!(read(&[9, 0x05]).unwrap(), PropValue::SInt(-2));
}

#[test]
fn type_10_a_string() {
    assert_eq!(
        read(&[10, 2, b'h', b' ']).unwrap(),
        PropValue::AString("h ".into())
    );
}

#[test]
fn type_11_b_string() {
    assert_eq!(
        read(&[11, 3, 0, 0xFF, 7]).unwrap(),
        PropValue::BString(vec![0, 0xFF, 7])
    );
}

#[test]
fn type_12_n_string() {
    assert_eq!(
        read(&[12, 2, b'a', b'b']).unwrap(),
        PropValue::NString("ab".into())
    );
}

#[test]
fn types_13_to_15_are_string_references() {
    assert_eq!(read(&[13, 9]).unwrap(), PropValue::AStringRef(9));
    assert_eq!(read(&[14, 9]).unwrap(), PropValue::BStringRef(9));
    assert_eq!(read(&[15, 0x80, 0x01]).unwrap(), PropValue::NStringRef(128));
}

#[test]
fn type_16_is_an_error() {
    assert!(matches!(
        read(&[16]),
        Err(OasisError::InvalidValue { offset: 0, .. })
    ));
}

#[test]
fn truncated_value_is_an_error() {
    assert!(matches!(read(&[8]), Err(OasisError::Truncated { .. })));
    assert!(matches!(read(&[]), Err(OasisError::Truncated { .. })));
}
