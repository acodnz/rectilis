// SPDX-License-Identifier: MIT OR Apache-2.0
use crate::cursor::Cursor;
use crate::error::{OasisError, Result};
use crate::modal::ModelBudget;
use rectilis_geom::Point;

/// Reads a point list (§7.7) as vertices relative to the initial vertex, which is included as
/// `(0,0)`. For types 0 and 1 the implicit final vertex (§7.7.2, §7.7.3) is appended when
/// `for_polygon` is true; the §7.7.8 coincident-point and colinear-edge rule for types 0 and 1
/// is deliberately not enforced; the closing edge back to the start stays implicit, as for every type.
#[doc(hidden)] // public only for integration tests
pub fn read_point_list(c: &mut Cursor, for_polygon: bool) -> Result<Vec<Point>> {
    read_point_list_within(c, for_polygon, &ModelBudget::new(u64::MAX, 0, 0))
}

/// As `read_point_list`, but the list is checked against what is left of `budget` before it is
/// allocated. A count the input cannot hold stays `Truncated`; the check comes after it.
pub(crate) fn read_point_list_within(
    c: &mut Cursor,
    for_polygon: bool,
    budget: &ModelBudget,
) -> Result<Vec<Point>> {
    let start = c.offset();
    let kind = c.uint()?;
    if kind > 5 {
        return Err(OasisError::InvalidValue {
            offset: start,
            what: "point list type",
        });
    }
    let count_at = c.offset();
    let count = c.uint()?;
    if kind <= 1 && for_polygon && (count < 2 || count % 2 != 0) {
        // §7.7.8: the omitted closing pair needs an even count of at least two.
        return Err(OasisError::InvalidValue {
            offset: count_at,
            what: "polygon vertex count",
        });
    }
    // Every vertex takes at least one byte, so the count cannot exceed what is left.
    c.clone().bytes(count)?;
    // The start comes on top of the counted vertices, and so does the implicit closing vertex
    // of a polygon of type 0 or 1.
    let total = count
        .saturating_add(1)
        .saturating_add(u64::from(kind <= 1 && for_polygon));
    budget.check(
        total.saturating_mul(std::mem::size_of::<Point>() as u64),
        count_at,
    )?;
    let capacity = total;
    let mut points = Vec::with_capacity(capacity as usize);
    let mut cur = Point::new(0, 0);
    // Type 5 accumulates deltas into a displacement.
    let mut displacement = (0i64, 0i64);
    points.push(cur);
    for i in 0..count {
        let at = c.offset();
        let (dx, dy) = match kind {
            // Type 0 starts horizontal, type 1 vertical, alternating.
            0 | 1 => c.delta1((i % 2 == 0) == (kind == 0))?,
            2 => c.delta2()?,
            3 => c.delta3()?,
            4 => c.gdelta()?,
            _ => {
                let (ax, ay) = c.gdelta()?;
                displacement = (
                    displacement
                        .0
                        .checked_add(ax)
                        .ok_or(OasisError::IntegerOverflow { offset: at })?,
                    displacement
                        .1
                        .checked_add(ay)
                        .ok_or(OasisError::IntegerOverflow { offset: at })?,
                );
                displacement
            }
        };
        cur = Point::new(
            cur.x
                .checked_add(dx)
                .ok_or(OasisError::IntegerOverflow { offset: at })?,
            cur.y
                .checked_add(dy)
                .ok_or(OasisError::IntegerOverflow { offset: at })?,
        );
        points.push(cur);
    }
    if kind <= 1 && for_polygon {
        // The count is even, so the last explicit delta ran along y for type 0 and along x for
        // type 1. The first omitted delta returns that axis to the start's coordinate.
        points.push(if kind == 0 {
            Point::new(0, cur.y)
        } else {
            Point::new(cur.x, 0)
        });
    }
    if for_polygon && (kind == 2 || kind == 3) {
        // §7.7.8: the implied closing vector must be manhattan (type 2) or octangular (type 3).
        let (cx, cy) = (cur.x, cur.y);
        let ok = cx == 0 || cy == 0 || (kind == 3 && cx.unsigned_abs() == cy.unsigned_abs());
        if !ok {
            return Err(OasisError::InvalidValue {
                offset: start,
                what: "polygon closing vector",
            });
        }
    }
    Ok(points)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(bytes: &[u8], polygon: bool, limit: u64) -> Result<Vec<Point>> {
        read_point_list_within(
            &mut Cursor::new(bytes, 0),
            polygon,
            &ModelBudget::new(limit, 0, 0),
        )
    }

    #[test]
    fn a_polygon_list_that_exactly_fits_reads_and_one_byte_less_does_not() {
        // Type 0, four deltas: the start, four vertices and the implicit closing vertex.
        let bytes = [0, 4, 0, 0, 0, 0];
        assert_eq!(read(&bytes, true, 6 * 16).expect("fits").len(), 6);
        let err = read(&bytes, true, 6 * 16 - 1).expect_err("one byte over");
        assert!(matches!(err, OasisError::ModelTooLarge { .. }), "{err:?}");
    }

    #[test]
    fn a_path_list_charges_the_start_and_the_counted_vertices_only() {
        // Type 2, three deltas: four points, nothing implicit.
        let bytes = [2, 3, 0, 0, 0];
        assert_eq!(read(&bytes, false, 4 * 16).expect("fits").len(), 4);
        let err = read(&bytes, false, 4 * 16 - 1).expect_err("one byte over");
        assert!(matches!(err, OasisError::ModelTooLarge { .. }), "{err:?}");
    }
}
