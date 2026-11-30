// SPDX-License-Identifier: MIT OR Apache-2.0
//! Validity rules that the draft calls fatal and that the reader, the writer and the converter
//! must agree on. They live here so the three cannot drift apart.
//!
//! The rules only look at sizes, never at positions, so each takes the dimensions and deltas of
//! a record and says whether they are allowed.

/// §28.9: the slanted sides PR and QS of a trapezoid must neither cross nor leave the bounding
/// box. `width` and `height` are the box; `vertical` is the O bit (left and right sides parallel
/// to the y-axis); `delta_a` and `delta_b` are the record's deltas (0 when omitted).
///
/// Along the parallel sides the box spans `0..span`. The bottom or left pair (P, R) is shifted by
/// `delta_a` (P minus R) and the top or right pair (Q, S) by `delta_b` (Q minus S), §28.6 and
/// §28.7. The sides cross when R passes S or P passes Q, and a side leaves the box when any of
/// the four ends is outside `0..span`.
pub(crate) fn trapezoid_deltas_fit(
    width: u64,
    height: u64,
    vertical: bool,
    delta_a: i64,
    delta_b: i64,
) -> bool {
    let span = i128::from(if vertical { height } else { width });
    let (da, db) = (i128::from(delta_a), i128::from(delta_b));
    let (p, r) = (da.max(0), (-da).max(0));
    let (q, s) = (span - (-db).max(0), span - db.max(0));
    !(r > s || p > q || p > span || r > span || q < 0 || s < 0)
}

/// §29.8: for types 0 to 3 the box must be at least as wide as it is high, for types 4 to 7 at
/// least twice as wide, for types 8 to 11 at least as high as wide, and for types 12 to 15 at
/// least twice as high. Other types have no such rule here. The sums are done in `u128`, so
/// doubling cannot wrap.
pub(crate) fn ctrapezoid_fits(ctype: u8, width: u64, height: u64) -> bool {
    let (w, h) = (u128::from(width), u128::from(height));
    match ctype {
        0..=3 => w >= h,
        4..=7 => w >= 2 * h,
        8..=11 => h >= w,
        12..=15 => h >= 2 * w,
        _ => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trapezoid_rules() {
        assert!(trapezoid_deltas_fit(10, 4, false, 0, 0));
        assert!(trapezoid_deltas_fit(10, 4, false, 10, 0));
        assert!(trapezoid_deltas_fit(10, 4, false, -5, 5));
        assert!(!trapezoid_deltas_fit(10, 4, false, 11, 0));
        assert!(!trapezoid_deltas_fit(10, 4, false, 0, -11));
        assert!(!trapezoid_deltas_fit(10, 4, false, -8, 8));
        assert!(!trapezoid_deltas_fit(10, 4, true, -3, 3));
        // Extreme values are decided in i128 and cannot wrap.
        assert!(!trapezoid_deltas_fit(1, 1, false, i64::MAX, 0));
        assert!(trapezoid_deltas_fit(u64::MAX, 1, false, i64::MIN, 0));
    }

    #[test]
    fn ctrapezoid_rules() {
        assert!(ctrapezoid_fits(0, 4, 4));
        assert!(!ctrapezoid_fits(0, 3, 4));
        assert!(ctrapezoid_fits(4, 8, 4));
        assert!(!ctrapezoid_fits(4, 7, 4));
        assert!(ctrapezoid_fits(8, 4, 4));
        assert!(!ctrapezoid_fits(8, 4, 3));
        assert!(ctrapezoid_fits(12, 3, 6));
        assert!(!ctrapezoid_fits(12, 3, 5));
        assert!(ctrapezoid_fits(u8::MAX, 0, 0));
        assert!(ctrapezoid_fits(5, u64::MAX, 1));
    }
}
