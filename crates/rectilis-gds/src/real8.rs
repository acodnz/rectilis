// SPDX-License-Identifier: MIT OR Apache-2.0
//! GDSII 8-byte real: sign bit, 7-bit excess-64 base-16 exponent, 56-bit fraction.

const MANT_BITS: i32 = 56;

/// Decodes a GDSII 8-byte real.
pub fn decode_real8(b: [u8; 8]) -> f64 {
    let bits = u64::from_be_bytes(b);
    let mantissa = bits & ((1u64 << MANT_BITS) - 1);
    if mantissa == 0 {
        return 0.0;
    }
    let exp = ((bits >> MANT_BITS) & 0x7F) as i32 - 64;
    let v = mantissa as f64 / 2f64.powi(MANT_BITS) * 16f64.powi(exp);
    if bits >> 63 == 1 { -v } else { v }
}

/// Encodes a value as a GDSII 8-byte real, rounding the mantissa to nearest.
/// Non-finite values and values too small to represent encode as zero;
/// values too large saturate.
pub fn encode_real8(v: f64) -> [u8; 8] {
    if !v.is_finite() || v == 0.0 {
        return [0; 8];
    }
    let sign = u64::from(v < 0.0) << 63;
    let a = v.abs();
    // Choose exp so that a / 16^exp lies in [1/16, 1).
    let mut exp = 0i32;
    let mut frac = a;
    while frac >= 1.0 {
        frac /= 16.0;
        exp += 1;
    }
    while frac < 1.0 / 16.0 {
        frac *= 16.0;
        exp -= 1;
    }
    let mut mantissa = (frac * 2f64.powi(MANT_BITS)).round() as u64;
    if mantissa >> MANT_BITS != 0 {
        mantissa >>= 4;
        exp += 1;
    }
    let biased = exp + 64;
    if biased < 0 {
        return [0; 8];
    }
    if biased > 0x7F {
        return (sign | (0x7F << MANT_BITS) | ((1u64 << MANT_BITS) - 1)).to_be_bytes();
    }
    (sign | ((biased as u64) << MANT_BITS) | mantissa).to_be_bytes()
}
