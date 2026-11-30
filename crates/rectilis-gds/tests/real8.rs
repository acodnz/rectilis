// SPDX-License-Identifier: MIT OR Apache-2.0
use rectilis_gds::{decode_real8, encode_real8};

fn hex(s: &str) -> [u8; 8] {
    u64::from_str_radix(s, 16).unwrap().to_be_bytes()
}

#[test]
fn known_encodings() {
    for (v, h) in [
        (1.0, "4110000000000000"),
        (0.001, "3E4189374BC6A7F0"),
        (1e-9, "3944B82FA09B5A54"),
        (2.5e-10, "39112E0BE826D695"),
        (0.5, "4080000000000000"),
        (-2.0, "C120000000000000"),
        (90.0, "425A000000000000"),
        (0.0, "0000000000000000"),
    ] {
        assert_eq!(encode_real8(v), hex(h), "encode {v}");
        assert!(
            (decode_real8(hex(h)) - v).abs() <= v.abs() * 1e-15,
            "decode {h}"
        );
    }
}

#[test]
fn truncated_mantissa_from_other_writers_still_decodes() {
    // Many writers emit ...A7EF (truncated) rather than ...A7F0 (rounded) for 0.001.
    assert!((decode_real8(hex("3E4189374BC6A7EF")) - 0.001).abs() < 1e-17);
}
