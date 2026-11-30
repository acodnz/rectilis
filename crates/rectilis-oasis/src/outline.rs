// SPDX-License-Identifier: MIT OR Apache-2.0
//! The outline an element draws (§25 to §30), shared by the GDSII conversion and any consumer
//! that needs an element's geometry without its repetition. The vertex rules are those of
//! `to_gds_library`; see its module documentation for the decisions behind them.

use rectilis_geom::{Point, Rect};

use crate::error::{OasisError, Result};
use crate::model::Element;
use crate::validity::{ctrapezoid_fits, trapezoid_deltas_fit};

/// What one instance of an element covers, before its repetition is applied.
#[derive(Clone, Debug, PartialEq)]
pub enum Outline {
    /// A RECTANGLE (§25) with both sides above zero.
    Rect(Rect),
    /// A POLYGON, TRAPEZOID, CTRAPEZOID or CIRCLE as counterclockwise vertices (the polygon's
    /// own order for POLYGON), the closing edge implicit.
    Polygon(Vec<Point>),
    /// A PATH (§27): the centreline and its resolved extents, as stored.
    Path {
        /// The absolute centreline vertices.
        points: Vec<Point>,
        /// Half the path's width.
        half_width: u64,
        /// How far the first end runs past its vertex.
        start_extension: i64,
        /// How far the last end runs past its vertex.
        end_extension: i64,
    },
}

pub(crate) fn invalid(what: &'static str) -> OasisError {
    OasisError::InvalidValue { offset: 0, what }
}

pub(crate) fn coord(v: i128) -> Result<i64> {
    i64::try_from(v).map_err(|_| invalid("coordinate overflow"))
}

pub(crate) fn add(p: Point, dx: i64, dy: i64) -> Result<Point> {
    Ok(Point::new(
        coord(i128::from(p.x) + i128::from(dx))?,
        coord(i128::from(p.y) + i128::from(dy))?,
    ))
}

fn dedup(mut v: Vec<Point>) -> Vec<Point> {
    v.dedup();
    while v.len() > 1 && v.first() == v.last() {
        v.pop();
    }
    v
}

/// True when the polygon has zero area. The shoelace sum is accumulated in 256 bits (a high
/// `i128` and a low `u128` word). Each product of two `i64` values fits `i128`, but the running
/// sum of a few of them need not, so it is never held in one `i128`.
fn area_is_zero(v: &[Point]) -> bool {
    let (mut hi, mut lo) = (0i128, 0u128);
    let mut add_term = |t: i128| {
        let (l, carry) = lo.overflowing_add(t as u128);
        lo = l;
        // Sign extension of `t` into the high word, then the carry out of the low word.
        hi = hi
            .wrapping_add(if t < 0 { -1 } else { 0 })
            .wrapping_add(i128::from(carry));
    };
    for i in 0..v.len() {
        let (a, b) = (v[i], v[(i + 1) % v.len()]);
        add_term(i128::from(a.x) * i128::from(b.y));
        add_term(-(i128::from(b.x) * i128::from(a.y)));
    }
    hi == 0 && lo == 0
}

/// Vertices of a trapezoid (§28), counterclockwise. `None` when it has no area.
fn trapezoid_vertices(
    at: Point,
    w: u64,
    h: u64,
    vertical: bool,
    da: i64,
    db: i64,
) -> Result<Option<Vec<Point>>> {
    // §28.9, shared with the reader and the writer; a hand-built library is checked here.
    if !trapezoid_deltas_fit(w, h, vertical, da, db) {
        return Err(invalid("trapezoid deltas"));
    }
    let (x0, y0) = (i128::from(at.x), i128::from(at.y));
    let (w, h) = (i128::from(w), i128::from(h));
    let (da, db) = (i128::from(da), i128::from(db));
    // Along the parallel sides: `lo`..`hi` is the bounding extent. Bottom/left pair (P, R) is
    // shifted by `da` (P minus R), top/right pair (Q, S) by `db` (Q minus S), §28.6 and §28.7.
    let (lo, span) = if vertical { (y0, h) } else { (x0, w) };
    let (p, r) = (lo + da.max(0), lo + (-da).max(0));
    let (q, s) = (lo + span - (-db).max(0), lo + span - db.max(0));
    let raw = if vertical {
        let (xa, xb) = (x0, x0 + w);
        vec![(xa, p), (xb, r), (xb, s), (xa, q)]
    } else {
        let (ya, yb) = (y0, y0 + h);
        vec![(r, ya), (s, ya), (q, yb), (p, yb)]
    };
    let mut pts = Vec::with_capacity(4);
    for (x, y) in raw {
        pts.push(Point::new(coord(x)?, coord(y)?));
    }
    let pts = dedup(pts);
    if pts.len() < 3 || area_is_zero(&pts) {
        return Ok(None);
    }
    Ok(Some(pts))
}

/// Vertices of a ctrapezoid (§29.5, Figure 29-1), counterclockwise. `w` and `h` are the full
/// bounding box (types 16 to 23 have the implied side already filled in).
fn ctrapezoid_vertices(at: Point, ctype: u8, w: u64, h: u64) -> Result<Option<Vec<Point>>> {
    // §29.8: the slanted sides must fit the box. The reader checks this too; a hand-built
    // library is checked here.
    let fits = ctrapezoid_fits(ctype, w, h);
    if !fits {
        return Err(invalid("ctrapezoid dimensions for its type"));
    }
    let (w, h) = (i128::from(w), i128::from(h));
    let v: Vec<(i128, i128)> = match ctype {
        0 => vec![(0, 0), (w, 0), (w - h, h), (0, h)],
        1 => vec![(0, 0), (w - h, 0), (w, h), (0, h)],
        2 => vec![(0, 0), (w, 0), (w, h), (h, h)],
        3 => vec![(h, 0), (w, 0), (w, h), (0, h)],
        4 => vec![(0, 0), (w, 0), (w - h, h), (h, h)],
        5 => vec![(h, 0), (w - h, 0), (w, h), (0, h)],
        6 => vec![(0, 0), (w - h, 0), (w, h), (h, h)],
        7 => vec![(h, 0), (w, 0), (w - h, h), (0, h)],
        8 => vec![(0, 0), (w, 0), (w, h - w), (0, h)],
        9 => vec![(0, 0), (w, 0), (w, h), (0, h - w)],
        10 => vec![(0, 0), (w, w), (w, h), (0, h)],
        11 => vec![(0, w), (w, 0), (w, h), (0, h)],
        12 => vec![(0, 0), (w, w), (w, h - w), (0, h)],
        13 => vec![(0, w), (w, 0), (w, h), (0, h - w)],
        14 => vec![(0, 0), (w, w), (w, h), (0, h - w)],
        15 => vec![(0, w), (w, 0), (w, h - w), (0, h)],
        16 => vec![(0, 0), (w, 0), (0, w)],
        17 => vec![(0, 0), (w, w), (0, w)],
        18 => vec![(0, 0), (w, 0), (w, w)],
        19 => vec![(w, 0), (w, w), (0, w)],
        20 => vec![(0, 0), (h * 2, 0), (h, h)],
        21 => vec![(h, 0), (h * 2, h), (0, h)],
        22 => vec![(0, 0), (w, w), (0, w * 2)],
        23 => vec![(w, 0), (w, w * 2), (0, w)],
        24 | 25 => vec![(0, 0), (w, 0), (w, h), (0, h)],
        _ => return Err(invalid("ctrapezoid type")),
    };
    let mut pts = Vec::with_capacity(v.len());
    for (x, y) in v {
        pts.push(Point::new(
            coord(i128::from(at.x) + x)?,
            coord(i128::from(at.y) + y)?,
        ));
    }
    let pts = dedup(pts);
    if pts.len() < 3 || area_is_zero(&pts) {
        return Ok(None);
    }
    Ok(Some(pts))
}

/// The outline of one instance of `e`. `None` for a shape with no area (a rectangle with a zero
/// side, a trapezoid or ctrapezoid of zero area, a circle of radius 0 or one whose vertices
/// collapse) and for elements that draw nothing: PLACEMENT, TEXT and XGEOMETRY. A circle is a
/// polygon of `circle_segments` vertices (at least 3). Errors have no stream position, so their
/// `offset` is 0. A circle allocates `circle_segments` points, so a caller that takes the
/// number from untrusted input bounds it first.
pub fn outline_of(e: &Element, circle_segments: u32) -> Result<Option<Outline>> {
    Ok(match e {
        Element::Rectangle(r) => {
            if r.width == 0 || r.height == 0 {
                return Ok(None);
            }
            let (x, y) = (i128::from(r.at.x), i128::from(r.at.y));
            let (x2, y2) = (x + i128::from(r.width), y + i128::from(r.height));
            Some(Outline::Rect(Rect {
                min: Point::new(coord(x)?, coord(y)?),
                max: Point::new(coord(x2)?, coord(y2)?),
            }))
        }
        Element::Polygon(p) => Some(Outline::Polygon(p.points.clone())),
        Element::Trapezoid(t) => {
            trapezoid_vertices(t.at, t.width, t.height, t.vertical, t.delta_a, t.delta_b)?
                .map(Outline::Polygon)
        }
        Element::CTrapezoid(t) => {
            ctrapezoid_vertices(t.at, t.ctype, t.width, t.height)?.map(Outline::Polygon)
        }
        Element::Circle(c) => {
            if circle_segments < 3 {
                return Err(invalid("circle_segments"));
            }
            if c.radius == 0 {
                return Ok(None);
            }
            // Above 2^53 the radius no longer converts to f64 exactly.
            if c.radius > 1 << 53 {
                return Err(invalid("circle radius above 2^53"));
            }
            let n = circle_segments;
            let r = c.radius as f64;
            let mut base = Vec::with_capacity(n as usize);
            for k in 0..n {
                let a = std::f64::consts::TAU * f64::from(k) / f64::from(n);
                // f64::round is half away from zero.
                base.push(add(
                    c.centre,
                    (r * a.cos()).round() as i64,
                    (r * a.sin()).round() as i64,
                )?);
            }
            // A small radius collapses neighbouring vertices onto one grid point.
            let base = dedup(base);
            if base.len() < 3 || area_is_zero(&base) {
                return Ok(None);
            }
            Some(Outline::Polygon(base))
        }
        Element::Path(p) => Some(Outline::Path {
            points: p.points.clone(),
            half_width: p.half_width,
            start_extension: p.start_extension,
            end_extension: p.end_extension,
        }),
        Element::Placement(_) | Element::Text(_) | Element::XGeometry(_) => None,
    })
}
