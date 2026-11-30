// SPDX-License-Identifier: MIT OR Apache-2.0
use rectilis_oasis::{Cursor, OasisError};

#[test]
fn unsigned_integers() {
    for (bytes, v) in [
        (&[0x00][..], 0u64),
        (&[0x7F], 127),
        (&[0x80, 0x01], 128),
        (&[0xFF, 0x7F], 16_383),
        (&[0x80, 0x80, 0x01], 16_384),
    ] {
        assert_eq!(Cursor::new(bytes, 0).uint().unwrap(), v);
    }
}

#[test]
fn unsigned_integer_max_and_redundant_zero_bytes() {
    let mut max = vec![0xFF; 9];
    max.push(0x01);
    assert_eq!(Cursor::new(&max, 0).uint().unwrap(), u64::MAX);
    assert_eq!(Cursor::new(&[0x81, 0x80, 0x00], 0).uint().unwrap(), 1);
}

#[test]
fn signed_integers_are_sign_magnitude_in_bit_zero() {
    for (bytes, v) in [
        (&[0x00][..], 0i64),
        (&[0x02], 1),
        (&[0x03], -1),
        (&[0x7E], 63),
        (&[0x7F], -63),
        (&[0x80, 0x01], 64),
        (&[0x81, 0x01], -64),
        (&[0xFE, 0x7F], 8_191),
        (&[0x81, 0x80, 0x01], -8_192),
    ] {
        assert_eq!(Cursor::new(bytes, 0).sint().unwrap(), v);
    }
}

#[test]
fn uint_past_64_bits_is_overflow() {
    let mut bytes = vec![0xFF; 11];
    bytes.push(0x01);
    assert!(matches!(
        Cursor::new(&bytes, 5).uint(),
        Err(OasisError::IntegerOverflow { offset: 5 })
    ));
    // The tenth byte may carry only one bit.
    let mut ten = vec![0x80; 9];
    ten.push(0x02);
    assert!(matches!(
        Cursor::new(&ten, 0).uint(),
        Err(OasisError::IntegerOverflow { offset: 0 })
    ));
}

#[test]
fn truncated_continuation() {
    assert!(matches!(
        Cursor::new(&[0x80], 0).uint(),
        Err(OasisError::Truncated { offset: 1 })
    ));
    assert!(matches!(
        Cursor::new(&[0x80], 100).uint(),
        Err(OasisError::Truncated { offset: 101 })
    ));
}

#[test]
fn bytes_checks_length_before_slicing() {
    let mut c = Cursor::new(&[1, 2, 3], 10);
    assert!(matches!(
        c.bytes(u64::MAX),
        Err(OasisError::Truncated { offset: 13 })
    ));
    assert_eq!(c.bytes(2).unwrap(), &[1, 2]);
    assert_eq!(c.offset(), 12);
    assert!(!c.is_empty());
    assert_eq!(c.u8().unwrap(), 3);
    assert!(c.is_empty());
}

#[test]
fn reals_all_eight_types() {
    let cases: [(&[u8], f64); 9] = [
        (&[0x00, 0x00], 0.0),
        (&[0x00, 0x01], 1.0),
        (&[0x01, 0x05], -5.0),
        (&[0x02, 0x03], 1.0 / 3.0),
        (&[0x03, 0x05], -0.2),
        (&[0x04, 0x05, 0x10], 0.3125),
        (&[0x05, 0x02, 0x0D], -2.0 / 13.0),
        (&[0x06, 0x00, 0x00, 0xA0, 0x3E], 0.3125),
        (&[0x06, 0xAB, 0xAA, 0xAA, 0x3E], f64::from(1.0f32 / 3.0)),
    ];
    for (bytes, v) in cases {
        assert_eq!(Cursor::new(bytes, 0).real().unwrap(), v, "{bytes:?}");
    }
    let mut ieee8 = vec![0x07];
    ieee8.extend_from_slice(&(-0.5f64).to_le_bytes());
    assert_eq!(Cursor::new(&ieee8, 0).real().unwrap(), -0.5);
    // Draft Table 7-4: -0.5 as a negative reciprocal.
    assert_eq!(Cursor::new(&[0x03, 0x02], 0).real().unwrap(), -0.5);
}

#[test]
fn real_zero_denominator_is_error() {
    for bytes in [
        &[0x02, 0x00][..],
        &[0x03, 0x00],
        &[0x04, 0x05, 0x00],
        &[0x05, 0x05, 0x00],
    ] {
        assert!(matches!(
            Cursor::new(bytes, 0).real(),
            Err(OasisError::InvalidValue { offset: 0, .. })
        ));
    }
}

#[test]
fn real_unknown_type_and_truncated_float() {
    assert!(matches!(
        Cursor::new(&[0x08, 0x00], 0).real(),
        Err(OasisError::InvalidValue { .. })
    ));
    assert!(matches!(
        Cursor::new(&[0x07, 0, 0, 0], 0).real(),
        Err(OasisError::Truncated { offset: 4 })
    ));
}

#[test]
fn strings_round_trip() {
    assert_eq!(
        Cursor::new(&[0x02, 0xFF, 0x00], 0).bstring().unwrap(),
        &[0xFF, 0x00]
    );
    assert_eq!(
        Cursor::new(&[0x03, b'a', b' ', b'~'], 0).astring().unwrap(),
        "a ~"
    );
    assert_eq!(Cursor::new(&[0x00], 0).astring().unwrap(), "");
    assert_eq!(
        Cursor::new(&[0x03, b'T', b'O', b'P'], 0).nstring().unwrap(),
        "TOP"
    );
}

#[test]
fn astring_rejects_control_bytes() {
    for bad in [0x1Fu8, 0x7F, 0x80, 0x09] {
        assert!(matches!(
            Cursor::new(&[0x02, b'a', bad], 7).astring(),
            Err(OasisError::InvalidValue { offset: 9, .. })
        ));
    }
}

#[test]
fn nstring_rejects_space_and_empty() {
    assert!(matches!(
        Cursor::new(&[0x03, b'a', b' ', b'b'], 0).nstring(),
        Err(OasisError::InvalidValue { offset: 2, .. })
    ));
    assert!(matches!(
        Cursor::new(&[0x00], 0).nstring(),
        Err(OasisError::InvalidValue { offset: 0, .. })
    ));
}

#[test]
fn string_length_beyond_input_is_truncated_without_allocating() {
    let mut bytes = vec![0xFF; 9];
    bytes.push(0x01);
    assert!(matches!(
        Cursor::new(&bytes, 0).bstring(),
        Err(OasisError::Truncated { .. })
    ));
}

#[test]
fn one_delta_matches_draft_table() {
    // Draft Table 7-5.
    let minus = [0xF9, 0x23];
    let plus = [0xF8, 0x23];
    assert_eq!(Cursor::new(&minus, 0).delta1(true).unwrap(), (-2300, 0));
    assert_eq!(Cursor::new(&plus, 0).delta1(true).unwrap(), (2300, 0));
    assert_eq!(Cursor::new(&minus, 0).delta1(false).unwrap(), (0, -2300));
}

#[test]
fn two_delta_directions() {
    // magnitude 5, directions east, north, west, south
    for (dir, want) in [(0u8, (5, 0)), (1, (0, 5)), (2, (-5, 0)), (3, (0, -5))] {
        assert_eq!(Cursor::new(&[5 << 2 | dir], 0).delta2().unwrap(), want);
    }
    // Draft Table 7-5.
    assert_eq!(Cursor::new(&[0x98, 0x2A], 0).delta2().unwrap(), (1350, 0));
    assert_eq!(Cursor::new(&[0x9B, 0x2A], 0).delta2().unwrap(), (0, -1350));
}

#[test]
fn three_delta_diagonals() {
    let want = [
        (7, 0),
        (0, 7),
        (-7, 0),
        (0, -7),
        (7, 7),
        (-7, 7),
        (-7, -7),
        (7, -7),
    ];
    for (dir, want) in want.into_iter().enumerate() {
        assert_eq!(
            Cursor::new(&[7 << 3 | dir as u8], 0).delta3().unwrap(),
            want
        );
    }
    // Draft Table 7-5.
    assert_eq!(Cursor::new(&[0xCD, 0x01], 0).delta3().unwrap(), (-25, 25));
    assert_eq!(Cursor::new(&[0xD7, 0x07], 0).delta3().unwrap(), (122, -122));
}

#[test]
fn gdelta_both_forms() {
    // Form 1 (45 degree), draft Table 7-5: dx = dy = -46.
    assert_eq!(Cursor::new(&[0xEC, 0x05], 0).gdelta().unwrap(), (-46, -46));
    // Form 1, plain east.
    assert_eq!(Cursor::new(&[3 << 4], 0).gdelta().unwrap(), (3, 0));
    // Form 2, positive x and y.
    assert_eq!(
        Cursor::new(&[0xE9, 0x03, 0x7A], 0).gdelta().unwrap(),
        (122, 61)
    );
    // Form 2 with negative x and negative y.
    assert_eq!(
        Cursor::new(&[0xBB, 0x01, 0xB7, 0x0F], 0).gdelta().unwrap(),
        (-46, -987)
    );
}

#[test]
fn truncated_second_half_of_gdelta() {
    assert!(matches!(
        Cursor::new(&[0x01], 0).gdelta(),
        Err(OasisError::Truncated { offset: 1 })
    ));
}

#[test]
fn pinned_cursor_reports_one_offset() {
    let mut c = Cursor::pinned(&[0x01, 0x02, 0x03, 0x41, 0x7F], 90);
    assert_eq!(c.u8().unwrap(), 1);
    assert_eq!(c.offset(), 90);
    assert_eq!(c.pos(), 1);
    // A bad string character is reported at the pinned offset, not at its own position.
    let mut s = Cursor::pinned(&[0x02, 0x41, 0x7F], 90);
    assert!(matches!(
        s.astring(),
        Err(OasisError::InvalidValue { offset: 90, .. })
    ));
    let mut t = Cursor::pinned(&[0x80], 90);
    assert!(matches!(
        t.uint(),
        Err(OasisError::Truncated { offset: 90 })
    ));
}

// Integer and real decoding gaps (§7.2, §7.3, §7.5).

fn overflowing_uint() -> Vec<u8> {
    // Needs 65 bits: the tenth byte carries a second bit.
    let mut bytes = vec![0xFF; 9];
    bytes.push(0x02);
    bytes
}

#[test]
fn signed_integer_extremes_and_overflow() {
    // The magnitude has at most 63 bits (§7.2.2), so the largest raw value is +-(2^63 - 1).
    let mut max = vec![0xFF; 9];
    max.push(0x01);
    assert_eq!(Cursor::new(&max, 0).sint().unwrap(), -i64::MAX);
    max[0] = 0xFE;
    assert_eq!(Cursor::new(&max, 0).sint().unwrap(), i64::MAX);
    assert!(matches!(
        Cursor::new(&overflowing_uint(), 7).sint(),
        Err(OasisError::IntegerOverflow { offset: 7 })
    ));
}

#[test]
fn both_zeros_of_a_signed_integer_are_equal() {
    // §7.2.2: +0 and -0 are numerically equivalent.
    assert_eq!(Cursor::new(&[0x00], 0).sint().unwrap(), 0);
    assert_eq!(Cursor::new(&[0x01], 0).sint().unwrap(), 0);
    assert_eq!(Cursor::new(&[0x81, 0x00], 0).sint().unwrap(), 0);
}

#[test]
fn every_delta_form_reports_integer_overflow() {
    let bytes = overflowing_uint();
    let overflow = |r: Result<(i64, i64), OasisError>| {
        matches!(r, Err(OasisError::IntegerOverflow { offset: 3 }))
    };
    assert!(overflow(Cursor::new(&bytes, 3).delta1(true)));
    assert!(overflow(Cursor::new(&bytes, 3).delta2()));
    assert!(overflow(Cursor::new(&bytes, 3).delta3()));
    assert!(overflow(Cursor::new(&bytes, 3).gdelta()));
    // The second integer of a form 2 g-delta overflows, at its own first byte.
    let mut second = vec![0x01];
    second.extend(overflowing_uint());
    assert!(matches!(
        Cursor::new(&second, 3).gdelta(),
        Err(OasisError::IntegerOverflow { offset: 4 })
    ));
}

#[test]
fn delta_magnitudes_at_the_largest_raw_values_do_not_overflow() {
    let mut max = vec![0xFF; 9];
    max.push(0x01);
    let m = (u64::MAX >> 2) as i64;
    assert_eq!(Cursor::new(&max, 0).delta2().unwrap(), (0, -m));
    let m3 = (u64::MAX >> 3) as i64;
    assert_eq!(Cursor::new(&max, 0).delta3().unwrap(), (m3, -m3));
    assert_eq!(Cursor::new(&max, 0).delta1(true).unwrap(), (-i64::MAX, 0));
}

#[test]
fn reals_keep_the_sign_of_zero() {
    // Type 1 (negative whole number) and type 5 (negative ratio) with a zero magnitude give -0.0;
    // the draft only says the two zeros compare equal (§7.2.2), and f64 comparison agrees.
    for bytes in [&[0x01, 0x00][..], &[0x05, 0x00, 0x07]] {
        let v = Cursor::new(bytes, 0).real().unwrap();
        assert_eq!(v, 0.0);
        assert!(v.is_sign_negative(), "{bytes:?}");
    }
    let v = Cursor::new(&[0x04, 0x00, 0x07], 0).real().unwrap();
    assert!(v.is_sign_positive());
    let mut ieee = vec![0x07];
    ieee.extend_from_slice(&(-0.0f64).to_le_bytes());
    assert!(Cursor::new(&ieee, 0).real().unwrap().is_sign_negative());
}

#[test]
fn every_row_of_the_real_type_table() {
    // Table 7-3 types 0 to 7 with the examples of Table 7-4 (§7.3.2), including the IEEE-4 forms
    // of 1/3 and -2/13 that the rational rows do not exercise.
    let cases: [(&[u8], f64); 8] = [
        (&[0x00, 0x7F], 127.0),
        (&[0x01, 0x80, 0x01], -128.0),
        (&[0x02, 0x80, 0x01], 1.0 / 128.0),
        (&[0x03, 0x04], -0.25),
        (&[0x04, 0x03, 0x04], 0.75),
        (&[0x05, 0x03, 0x04], -0.75),
        (&[0x06, 0xD9, 0x89, 0x1D, 0xBE], f64::from(-2.0f32 / 13.0)),
        (&[0x06, 0x00, 0x00, 0x80, 0x3F], 1.0),
    ];
    for (bytes, v) in cases {
        let mut c = Cursor::new(bytes, 0);
        assert_eq!(c.real().unwrap(), v, "{bytes:?}");
        assert!(c.is_empty(), "{bytes:?}");
    }
    let mut ieee8 = vec![0x07];
    ieee8.extend_from_slice(&1e300f64.to_le_bytes());
    assert_eq!(Cursor::new(&ieee8, 0).real().unwrap(), 1e300);
}

#[test]
fn real_integers_past_64_bits_are_overflow() {
    let wide = overflowing_uint();
    for kind in [0u8, 1, 2, 3] {
        let mut bytes = vec![kind];
        bytes.extend(&wide);
        assert!(
            matches!(
                Cursor::new(&bytes, 0).real(),
                Err(OasisError::IntegerOverflow { offset: 1 })
            ),
            "type {kind}"
        );
    }
    // Ratio: either integer can overflow.
    let mut denominator = vec![0x04, 0x01];
    denominator.extend(&wide);
    assert!(matches!(
        Cursor::new(&denominator, 0).real(),
        Err(OasisError::IntegerOverflow { offset: 2 })
    ));
    // The largest whole number is accepted and rounds to the nearest f64.
    let mut max = vec![0x00];
    max.extend([0xFF; 9]);
    max.push(0x01);
    assert_eq!(Cursor::new(&max, 0).real().unwrap(), u64::MAX as f64);
}
