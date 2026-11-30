// SPDX-License-Identifier: MIT OR Apache-2.0
//! Exact distances from a point: to another point, and to the nearest point of a segment.
use crate::Point;

/// The squared distance between two points, or `None` past `i128`.
pub fn distance2(a: Point, b: Point) -> Option<i128> {
    let dx = i128::from(a.x) - i128::from(b.x);
    let dy = i128::from(a.y) - i128::from(b.y);
    dx.checked_mul(dx)?.checked_add(dy.checked_mul(dy)?)
}

/// `n / d` rounded to the nearest integer (halves up), for `d > 0`.
fn div_round(n: i128, d: i128) -> i128 {
    let q = n.div_euclid(d);
    let r = n.rem_euclid(d);
    if r >= d - r { q + 1 } else { q }
}

fn to_i64(v: i128) -> i64 {
    v.clamp(i128::from(i64::MIN), i128::from(i64::MAX)) as i64
}

/// The point of the segment `a`-`b` nearest `p`, to the nearest database unit (halves up). Exact
/// in `i128`; where the products would pass it (edges of about 2^42 database units and more), the
/// same in `f64`. A segment of one point is that point.
pub fn nearest_on_segment(p: Point, a: Point, b: Point) -> Point {
    let (ax, ay) = (i128::from(a.x), i128::from(a.y));
    let (dx, dy) = (i128::from(b.x) - ax, i128::from(b.y) - ay);
    let (wx, wy) = (i128::from(p.x) - ax, i128::from(p.y) - ay);
    let exact = || -> Option<Point> {
        let len2 = dx.checked_mul(dx)?.checked_add(dy.checked_mul(dy)?)?;
        if len2 == 0 {
            return Some(a);
        }
        let t = wx.checked_mul(dx)?.checked_add(wy.checked_mul(dy)?)?;
        if t <= 0 {
            return Some(a);
        }
        if t >= len2 {
            return Some(b);
        }
        let x = ax.checked_add(div_round(dx.checked_mul(t)?, len2))?;
        let y = ay.checked_add(div_round(dy.checked_mul(t)?, len2))?;
        Some(Point::new(to_i64(x), to_i64(y)))
    };
    exact().unwrap_or_else(|| {
        let (dxf, dyf) = (dx as f64, dy as f64);
        let len2 = dxf * dxf + dyf * dyf;
        let t = if len2 > 0.0 {
            ((wx as f64 * dxf + wy as f64 * dyf) / len2).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let at = |o: i128, d: f64| to_i64(o.saturating_add((d * t).round() as i128));
        Point::new(at(ax, dxf), at(ay, dyf))
    })
}
