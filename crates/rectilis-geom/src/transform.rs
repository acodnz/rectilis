// SPDX-License-Identifier: MIT OR Apache-2.0
use crate::{Point, Rect};

/// A GDSII-style placement transform: mirror about the x axis, then magnify, then rotate
/// counter-clockwise about the origin, then translate. The displacement stays `f64`; rounding
/// happens only when a final integer point is produced.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Transform {
    /// Mirror about the x axis, which happens first.
    pub mirror_x: bool,
    /// Counter-clockwise rotation about the origin, in degrees, after the magnification.
    pub rotation_deg: f64,
    /// Scale factor about the origin, after the mirror.
    pub magnification: f64,
    /// Displacement along x, which happens last.
    pub dx: f64,
    /// Displacement along y, which happens last.
    pub dy: f64,
}

/// Tolerance, in degrees, for treating a rotation as an exact multiple of 90.
const RIGHT_ANGLE_EPS: f64 = 1e-9;

impl Transform {
    /// No mirror, no rotation, unit magnification and no displacement: the
    /// transform that leaves every point where it is.
    pub const IDENTITY: Transform = Transform {
        mirror_x: false,
        rotation_deg: 0.0,
        magnification: 1.0,
        dx: 0.0,
        dy: 0.0,
    };

    /// Applies the transform and rounds half away from zero to a database-unit point.
    pub fn apply(&self, p: Point) -> Point {
        let (x, y) = self.apply_f64(p.x as f64, p.y as f64);
        Point::new(x.round() as i64, y.round() as i64)
    }

    /// The transform applied without rounding: what [`Transform::apply`] does before it puts
    /// the point back on the database grid. A caller that composes transforms wants this one,
    /// since rounding at every step accumulates.
    pub fn apply_f64(&self, x: f64, y: f64) -> (f64, f64) {
        let y = if self.mirror_x { -y } else { y };
        let (x, y) = (x * self.magnification, y * self.magnification);
        let (sin, cos) = sin_cos_deg(self.rotation_deg);
        (x * cos - y * sin + self.dx, x * sin + y * cos + self.dy)
    }

    /// The transform equivalent to applying `self` first and then `outer`.
    pub fn then(&self, outer: &Transform) -> Transform {
        let rotation = outer.rotation_deg
            + if outer.mirror_x {
                -self.rotation_deg
            } else {
                self.rotation_deg
            };
        let (dx, dy) = outer.apply_f64(self.dx, self.dy);
        Transform {
            mirror_x: self.mirror_x ^ outer.mirror_x,
            rotation_deg: normalise_deg(rotation),
            magnification: self.magnification * outer.magnification,
            dx,
            dy,
        }
    }

    /// The transform that undoes `self`, or `None` when the magnification is zero, subnormal or
    /// not finite (its reciprocal would not be a usable magnification).
    pub fn inverse(&self) -> Option<Transform> {
        if !self.magnification.is_normal() {
            return None;
        }
        // self(p) = R S F p + d, so the inverse is S^-1 F R^-1 (p - d). Since F R(-a) = R(a) F,
        // a mirrored transform keeps its angle and an unmirrored one negates it.
        let linear = Transform {
            mirror_x: self.mirror_x,
            rotation_deg: if self.mirror_x {
                self.rotation_deg
            } else {
                -self.rotation_deg
            },
            magnification: 1.0 / self.magnification,
            dx: 0.0,
            dy: 0.0,
        };
        let (dx, dy) = linear.apply_f64(self.dx, self.dy);
        Some(Transform {
            rotation_deg: normalise_deg(linear.rotation_deg),
            dx: -dx,
            dy: -dy,
            ..linear
        })
    }

    /// The bounding box of the four transformed, rounded corners, or `None` if any coordinate
    /// falls outside `i64`. Orthogonal transforms with unit magnification and whole-number
    /// displacement are computed in integers, so they are exact over the whole `i64` range; others
    /// go through `f64`, where a coordinate within 512 of `i64::MAX` yields `None` because
    /// `i64::MAX as f64` is `2^63`, one past the last value that fits.
    pub fn apply_rect(&self, r: &Rect) -> Option<Rect> {
        if let Some(exact) = self.apply_rect_exact(r) {
            return exact;
        }
        let corners = [
            (r.min.x, r.min.y),
            (r.max.x, r.min.y),
            (r.max.x, r.max.y),
            (r.min.x, r.max.y),
        ];
        let mut out: Option<Rect> = None;
        for (x, y) in corners {
            let (tx, ty) = self.apply_f64(x as f64, y as f64);
            let p = Point::new(round_to_i64(tx)?, round_to_i64(ty)?);
            let cell = Rect { min: p, max: p };
            out = Some(out.map_or(cell, |o| o.union(&cell)));
        }
        out
    }

    /// `Some(result)` when the transform is orthogonal with a whole-number displacement, else
    /// `None` to fall back to floating point.
    fn apply_rect_exact(&self, r: &Rect) -> Option<Option<Rect>> {
        let quadrant =
            right_angle_quadrant(self.rotation_deg).filter(|_| self.magnification == 1.0)?;
        let whole = |v: f64| (v.fract() == 0.0 && v.abs() < 1e30).then_some(v as i128);
        let (dx, dy) = (whole(self.dx)?, whole(self.dy)?);
        let mut out: Option<Rect> = None;
        for (x, y) in [
            (r.min.x, r.min.y),
            (r.max.x, r.min.y),
            (r.max.x, r.max.y),
            (r.min.x, r.max.y),
        ] {
            let (x, y) = (i128::from(x), i128::from(y));
            let y = if self.mirror_x { -y } else { y };
            let (x, y) = match quadrant {
                0 => (x, y),
                1 => (-y, x),
                2 => (-x, -y),
                _ => (y, -x),
            };
            let (Ok(px), Ok(py)) = (i64::try_from(x + dx), i64::try_from(y + dy)) else {
                return Some(None);
            };
            let cell = Rect {
                min: Point::new(px, py),
                max: Point::new(px, py),
            };
            out = Some(out.map_or(cell, |o| o.union(&cell)));
        }
        Some(out)
    }

    /// True if the rotation is a multiple of 90 degrees and the magnification is exactly 1.
    pub fn is_orthogonal(&self) -> bool {
        self.magnification == 1.0 && right_angle_quadrant(self.rotation_deg).is_some()
    }
}

fn normalise_deg(deg: f64) -> f64 {
    let r = deg.rem_euclid(360.0);
    // rem_euclid can return exactly 360.0 for tiny negative inputs.
    if r >= 360.0 { 0.0 } else { r }
}

/// The quadrant (0..4) if `deg` is a multiple of 90 within tolerance.
fn right_angle_quadrant(deg: f64) -> Option<u8> {
    let quarter = (deg / 90.0).round();
    if (deg - quarter * 90.0).abs() < RIGHT_ANGLE_EPS {
        Some(quarter.rem_euclid(4.0) as u8)
    } else {
        None
    }
}

fn sin_cos_deg(deg: f64) -> (f64, f64) {
    match right_angle_quadrant(deg) {
        Some(0) => (0.0, 1.0),
        Some(1) => (1.0, 0.0),
        Some(2) => (0.0, -1.0),
        Some(_) => (-1.0, 0.0),
        None => deg.to_radians().sin_cos(),
    }
}

/// `v` rounded half away from zero, or `None` if it is not finite or does not fit `i64`.
fn round_to_i64(v: f64) -> Option<i64> {
    let r = v.round();
    // -2^63 is exactly representable; 2^63 is the first value that does not fit.
    (-9_223_372_036_854_775_808.0..9_223_372_036_854_775_808.0)
        .contains(&r)
        .then_some(r as i64)
}
