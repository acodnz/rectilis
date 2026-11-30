// SPDX-License-Identifier: MIT OR Apache-2.0
//! Physical lengths as they are typed: decimal text scaled to femtometres without a float, and the
//! size of a file's database unit in femtometres. The command line's rules and the go-to of every
//! surface ([`crate::locate`]) read a length in nanometres or microns through these, so a length
//! means the same wherever it is written.

/// Femtometres in a nanometre.
pub const FEMTOMETRES_PER_NM: u128 = 1_000_000;

/// Femtometres in a micrometre.
pub const FEMTOMETRES_PER_UM: u128 = 1_000_000_000;

/// Femtometres in one metre, which is the unit every physical length here is held in.
///
/// Small enough that every form this accepts is a whole number of them - a nanometre is a million
/// and a micron a thousand million - and large enough that the squares stay inside 128 bits for
/// any area a layout can hold.
pub const FEMTOMETRES_PER_METRE: f64 = 1e15;

/// Femtometres in one database unit of this file, or `None` when that is not a whole number of
/// them.
///
/// The header carries the figure as a double, derived from the source's own declaration, so the
/// product is checked against the nearest whole number rather than assumed to land on one: a
/// nanometre grid is `1e-9` metres, which has no exact double, and multiplying it out gives a
/// million and a little. A real grid is a decimal fraction of a metre and the finest in use is
/// still thousands of femtometres, so anything that misses a whole number by more than the
/// double could have carried is a file this conversion cannot serve, and it says so instead of
/// rounding.
pub fn femtometres_per_dbu(meters_per_dbu: f64) -> Option<u128> {
    let fm = meters_per_dbu * FEMTOMETRES_PER_METRE;
    if !fm.is_finite() || fm < 1.0 || fm > 1e30 {
        return None;
    }
    let whole = fm.round();
    if (fm - whole).abs() > whole * 1e-9 {
        return None;
    }
    Some(whole as u128)
}

/// `<digits>[.<digits>]` scaled by `per_unit`, as a whole number, or `None` when the digits do not
/// land on one.
///
/// The digits are scaled as text and never through a float, which matters for an area and was
/// measured rather than assumed. A length scaled from microns to femtometres multiplies by a
/// thousand million, and the answer stays far enough under the 2^53 a double holds exactly that
/// the product rounds onto the whole number every time: a sweep of every one- to seven-place
/// decimal that lands on a whole database unit found a float path wrong in none of 3,292 cases.
/// An **area** scaled from square microns multiplies by 1e18, which is past that limit, and the
/// same sweep found a float path wrong in 21,525 of 331,212 - `0.14um2` comes out sixteen square
/// femtometres over, and the whole-number test a rule is held to would then refuse one that is exact. One
/// path for both, because a scaling that is right by luck is not a thing to keep two of.
pub fn scaled(digits: &str, per_unit: u128) -> Option<u128> {
    if digits.is_empty() {
        return None;
    }
    let (whole, frac) = match digits.split_once('.') {
        Some((w, f)) => (w, f),
        None => (digits, ""),
    };
    if whole.is_empty() && frac.is_empty() {
        return None;
    }
    if !whole.bytes().all(|b| b.is_ascii_digit()) || !frac.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let whole: u128 = if whole.is_empty() {
        0
    } else {
        whole.parse().ok()?
    };
    let mut value = whole.checked_mul(per_unit)?;
    if !frac.is_empty() {
        let places = u32::try_from(frac.len()).ok()?;
        let divisor = 10u128.checked_pow(places)?;
        let frac: u128 = frac.parse().ok()?;
        let numerator = frac.checked_mul(per_unit)?;
        if numerator % divisor != 0 {
            return None;
        }
        value = value.checked_add(numerator / divisor)?;
    }
    Some(value)
}

/// `v` database units in micrometres, for a file of `metres_per_dbu`. For showing a length; a
/// rule's length is held exact through [`scaled`] instead.
pub fn um(v: f64, metres_per_dbu: f64) -> f64 {
    v * metres_per_dbu * 1e6
}

/// `v` square database units in square micrometres, for a file of `metres_per_dbu`.
pub fn um2(v: f64, metres_per_dbu: f64) -> f64 {
    v * (metres_per_dbu * 1e6).powi(2)
}

/// A length as every surface shows it: micrometres to three places, `1.234 µm`.
pub fn um_text(v: f64, metres_per_dbu: f64) -> String {
    format!("{:.3} µm", um(v, metres_per_dbu))
}

/// An area as every surface shows it: square micrometres to six places, `0.123456 µm²`.
pub fn um2_text(v: f64, metres_per_dbu: f64) -> String {
    format!("{:.6} µm²", um2(v, metres_per_dbu))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_length_and_an_area_are_shown_in_microns() {
        assert_eq!(um_text(1234.0, 1e-9), "1.234 µm");
        assert_eq!(um_text(-5.0, 1e-9), "-0.005 µm");
        assert_eq!(um2_text(140.0 * 140.0, 1e-9), "0.019600 µm²");
        assert!((um(1.0, 1e-9) - 1e-3).abs() < 1e-15);
    }
}
