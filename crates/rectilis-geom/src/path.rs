// SPDX-License-Identifier: MIT OR Apache-2.0
//! Outlining a width-bearing centreline into a polygon, shared by the GDSII and OASIS readers.

use crate::Point;

/// A miter longer than this many half-widths, measured from the centreline vertex, is replaced
/// by a bevel. A pure miter on a near-reversal would otherwise spike arbitrarily far away. This is
/// our own choice; a reference implementation may differ slightly on very sharp bends.
const MITER_LIMIT: f64 = 10.0;

/// The most segments per full circle a round end may use. Larger requests are clamped to this, so
/// a caller cannot ask for an absurd polygonisation: each round end then adds at most 511
/// vertices.
pub const MAX_ROUND_SEGMENTS: u32 = 1024;

/// A centreline with its width and end treatment, all in database units.
#[derive(Clone, Copy, Debug)]
pub struct PathSpec<'a> {
    /// The centreline's vertices in order.
    pub points: &'a [Point],
    /// Half the path's width: how far the outline runs from the centreline on each side.
    pub half_width: f64,
    /// Extension of the first end along the path; negative shortens.
    pub bgn_ext: f64,
    /// Extension of the last end along the path; negative shortens.
    pub end_ext: f64,
    /// `Some(n)` rounds both ends with `n / 2` segments per semicircle; `None` leaves them square.
    pub round_segments: Option<u32>,
}

/// Why a centreline cannot be outlined.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PathError {
    /// The half-width is zero.
    ZeroWidth,
    /// Fewer than two distinct centreline points remain after dropping repeats.
    TooFewPoints,
    /// A negative extension is at least as long as the segment at its end.
    ExtensionConsumesSegment,
}

impl std::fmt::Display for PathError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            PathError::ZeroWidth => "zero width",
            PathError::TooFewPoints => "fewer than two distinct points",
            PathError::ExtensionConsumesSegment => "negative extension consumes the end segment",
        })
    }
}

impl std::error::Error for PathError {}

type V = (f64, f64);

fn sub(a: V, b: V) -> V {
    (a.0 - b.0, a.1 - b.1)
}
fn add(a: V, b: V) -> V {
    (a.0 + b.0, a.1 + b.1)
}
fn scale(a: V, k: f64) -> V {
    (a.0 * k, a.1 * k)
}
fn dot(a: V, b: V) -> f64 {
    a.0 * b.0 + a.1 * b.1
}
fn cross(a: V, b: V) -> f64 {
    a.0 * b.1 - a.1 * b.0
}
fn unit(a: V) -> V {
    scale(a, 1.0 / dot(a, a).sqrt())
}
/// The left-hand normal of a unit direction.
fn left(d: V) -> V {
    (-d.1, d.0)
}

/// The outline vertices in `f64`, before rounding.
///
/// Zero-length segments and straight-through (collinear, same-direction) vertices are dropped
/// first. Joins are mitred, falling back to a bevel when the miter would exceed ten half-widths.
/// Round ends add a semicircle of `round_segments / 2` segments (at least one), with
/// `round_segments` clamped to [`MAX_ROUND_SEGMENTS`].
///
/// Fails if the half-width is zero, fewer than two distinct points remain, or a negative
/// extension is at least as long as its end segment (for a two-point path, both extensions
/// together against the single segment).
pub fn outline_path(spec: &PathSpec) -> Result<Vec<V>, PathError> {
    let hw = spec.half_width.abs();
    if hw == 0.0 {
        return Err(PathError::ZeroWidth);
    }
    let mut c = centreline(spec.points);
    if c.len() < 2 {
        return Err(PathError::TooFewPoints);
    }
    let n = c.len();
    let d_first = unit(sub(c[1], c[0]));
    let d_last = unit(sub(c[n - 1], c[n - 2]));
    let (bgn, end) = (spec.bgn_ext, spec.end_ext);
    // A negative extension that eats its whole end segment would reverse the end.
    let first_len = dot(sub(c[1], c[0]), sub(c[1], c[0])).sqrt();
    let last_len = dot(sub(c[n - 1], c[n - 2]), sub(c[n - 1], c[n - 2])).sqrt();
    let too_short = if n == 2 {
        first_len + bgn + end <= 0.0
    } else {
        first_len + bgn <= 0.0 || last_len + end <= 0.0
    };
    if too_short {
        return Err(PathError::ExtensionConsumesSegment);
    }
    c[0] = sub(c[0], scale(d_first, bgn));
    c[n - 1] = add(c[n - 1], scale(d_last, end));

    let left_side = offset_side(&c, hw);
    let rev: Vec<V> = c.iter().rev().copied().collect();
    let right_side = offset_side(&rev, hw);

    let arc = |centre: V, d: V| -> Vec<V> {
        let Some(segments) = spec.round_segments else {
            return Vec::new();
        };
        // From the left offset clockwise round the direction `d` to the right offset.
        let k = (segments.min(MAX_ROUND_SEGMENTS) / 2).max(1);
        let start = left(d).1.atan2(left(d).0);
        (1..k)
            .map(|i| {
                let a = start - std::f64::consts::PI * f64::from(i) / f64::from(k);
                (centre.0 + hw * a.cos(), centre.1 + hw * a.sin())
            })
            .collect()
    };

    let mut out = left_side;
    out.extend(arc(c[n - 1], d_last));
    out.extend(right_side);
    out.extend(arc(c[0], scale(d_first, -1.0)));
    Ok(out)
}

/// Rounds half away from zero and removes consecutive duplicates, including across the
/// implicit closing edge.
pub fn round_points(pts: impl Iterator<Item = (f64, f64)>) -> Vec<Point> {
    let mut out: Vec<Point> = Vec::new();
    for (x, y) in pts {
        let q = Point::new(x.round() as i64, y.round() as i64);
        if out.last() != Some(&q) {
            out.push(q);
        }
    }
    while out.len() > 1 && out.first() == out.last() {
        out.pop();
    }
    out
}

/// Centreline points with zero-length segments and straight-through vertices removed.
fn centreline(points: &[Point]) -> Vec<V> {
    let mut c: Vec<V> = Vec::with_capacity(points.len());
    for p in points {
        let v = (p.x as f64, p.y as f64);
        if c.last() == Some(&v) {
            continue;
        }
        if c.len() >= 2 {
            let a = c[c.len() - 2];
            let b = c[c.len() - 1];
            let (d1, d2) = (sub(b, a), sub(v, b));
            if cross(d1, d2) == 0.0 && dot(d1, d2) > 0.0 {
                c.pop();
            }
        }
        c.push(v);
    }
    c
}

/// The offset polyline on the left of `c` at distance `hw`, with mitred (or bevelled) joins.
fn offset_side(c: &[V], hw: f64) -> Vec<V> {
    let n = c.len();
    let mut out = Vec::with_capacity(n + 2);
    out.push(add(c[0], scale(left(unit(sub(c[1], c[0]))), hw)));
    for i in 1..n - 1 {
        let n1 = left(unit(sub(c[i], c[i - 1])));
        let n2 = left(unit(sub(c[i + 1], c[i])));
        let denom = 1.0 + dot(n1, n2);
        // |miter| = 1 / cos(half the turn) = sqrt(2 / denom).
        if denom * MITER_LIMIT * MITER_LIMIT > 2.0 {
            out.push(add(c[i], scale(add(n1, n2), hw / denom)));
        } else {
            out.push(add(c[i], scale(n1, hw)));
            out.push(add(c[i], scale(n2, hw)));
        }
    }
    out.push(add(
        c[n - 1],
        scale(left(unit(sub(c[n - 1], c[n - 2]))), hw),
    ));
    out
}
