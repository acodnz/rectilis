// SPDX-License-Identifier: MIT OR Apache-2.0
use crate::cursor::Cursor;
use crate::error::{OasisError, Result};
use crate::modal::ModelBudget;
use rectilis_geom::Point;

/// A repetition in normalised form (§7.6). Counts are stored as read (dimension plus two) and
/// never expanded, so a huge matrix costs nothing to decode.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Repetition {
    /// `cols` by `rows` elements; element (i, j) sits at `i * col_step + j * row_step`
    /// (types 1 and 8).
    Grid {
        /// How many columns, counting the original.
        cols: u64,
        /// How many rows, counting the original.
        rows: u64,
        /// One step along the column axis.
        col_step: Point,
        /// One step along the row axis.
        row_step: Point,
    },
    /// `count` elements; element k sits at `k * step` (types 2, 3 and 9).
    Line {
        /// How many elements, counting the original.
        count: u64,
        /// One step along the line.
        step: Point,
    },
    /// Cumulative offsets from (0,0), the first being (0,0) itself (types 4-7, 10 and 11, with
    /// the grid multiplier already applied).
    Explicit {
        /// Each copy's offset from the element's own position, the first
        /// being (0,0).
        offsets: Vec<Point>,
    },
}

impl Repetition {
    /// Number of elements, saturating at `u64::MAX`.
    pub fn count(&self) -> u64 {
        match self {
            Repetition::Grid { cols, rows, .. } => cols.saturating_mul(*rows),
            Repetition::Line { count, .. } => *count,
            Repetition::Explicit { offsets } => offsets.len() as u64,
        }
    }
}

/// What a repetition field holds: the modal repetition again (type 0), or a new one.
#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)] // public only for integration tests
pub enum RepetitionField {
    Reuse,
    New(Repetition),
}

/// Reads a repetition (§7.6). Types above 11 are `InvalidValue` at the type number.
#[doc(hidden)] // public only for integration tests
pub fn read_repetition(c: &mut Cursor) -> Result<RepetitionField> {
    read_repetition_within(c, &ModelBudget::new(u64::MAX, 0, 0))
}

/// As `read_repetition`, but an explicit list is checked against what is left of `budget`
/// before it is allocated.
pub(crate) fn read_repetition_within(
    c: &mut Cursor,
    budget: &ModelBudget,
) -> Result<RepetitionField> {
    let start = c.offset();
    let kind = c.uint()?;
    let rep = match kind {
        0 => return Ok(RepetitionField::Reuse),
        1 => {
            let cols = dimension(c)?;
            let rows = dimension(c)?;
            let xs = space(c)?;
            let ys = space(c)?;
            Repetition::Grid {
                cols,
                rows,
                col_step: Point::new(xs, 0),
                row_step: Point::new(0, ys),
            }
        }
        2 => {
            let count = dimension(c)?;
            Repetition::Line {
                count,
                step: Point::new(space(c)?, 0),
            }
        }
        3 => {
            let count = dimension(c)?;
            Repetition::Line {
                count,
                step: Point::new(0, space(c)?),
            }
        }
        4..=7 => {
            let horizontal = kind <= 5;
            let count = dimension(c)?;
            let grid = if kind == 5 || kind == 7 {
                Some(read_grid(c)?)
            } else {
                None
            };
            explicit(c, budget, count, grid, |c| {
                let v = space(c)?;
                Ok(if horizontal {
                    Point::new(v, 0)
                } else {
                    Point::new(0, v)
                })
            })?
        }
        8 => {
            let cols = dimension(c)?;
            let rows = dimension(c)?;
            let n = displacement(c)?;
            let m = displacement(c)?;
            Repetition::Grid {
                cols,
                rows,
                col_step: n,
                row_step: m,
            }
        }
        9 => {
            let count = dimension(c)?;
            Repetition::Line {
                count,
                step: displacement(c)?,
            }
        }
        10 | 11 => {
            let count = dimension(c)?;
            let grid = if kind == 11 {
                Some(read_grid(c)?)
            } else {
                None
            };
            explicit(c, budget, count, grid, displacement)?
        }
        _ => {
            return Err(OasisError::InvalidValue {
                offset: start,
                what: "repetition type",
            });
        }
    };
    Ok(RepetitionField::New(rep))
}

/// The grid multiplier of types 5, 7 and 11; must fit a coordinate, else the error points at it.
fn read_grid(c: &mut Cursor) -> Result<i64> {
    space(c)
}

/// A stored dimension is the element count minus two (§7.6.3); returns the count.
fn dimension(c: &mut Cursor) -> Result<u64> {
    let at = c.offset();
    c.uint()?
        .checked_add(2)
        .ok_or(OasisError::IntegerOverflow { offset: at })
}

/// An unsigned spacing, which must fit a coordinate.
fn space(c: &mut Cursor) -> Result<i64> {
    let at = c.offset();
    i64::try_from(c.uint()?).map_err(|_| OasisError::IntegerOverflow { offset: at })
}

fn displacement(c: &mut Cursor) -> Result<Point> {
    let (x, y) = c.gdelta()?;
    Ok(Point::new(x, y))
}

/// Reads `count - 1` steps and accumulates them into `count` offsets starting at (0,0),
/// scaling each step by `grid` when given. The list is checked against the budget before it is allocated.
fn explicit(
    c: &mut Cursor,
    budget: &ModelBudget,
    count: u64,
    grid: Option<i64>,
    mut step: impl FnMut(&mut Cursor) -> Result<Point>,
) -> Result<Repetition> {
    // Each step takes at least one byte, so the count cannot exceed what is left plus one.
    c.clone().bytes(count.saturating_sub(1))?;
    budget.check(
        count.saturating_mul(std::mem::size_of::<Point>() as u64),
        c.offset(),
    )?;
    let capacity = count;
    let mut offsets = Vec::with_capacity(capacity as usize);
    let mut cur = Point::new(0, 0);
    offsets.push(cur);
    for _ in 1..count {
        let at = c.offset();
        let mut s = step(c)?;
        if let Some(g) = grid {
            s = Point::new(
                s.x.checked_mul(g)
                    .ok_or(OasisError::IntegerOverflow { offset: at })?,
                s.y.checked_mul(g)
                    .ok_or(OasisError::IntegerOverflow { offset: at })?,
            );
        }
        cur = Point::new(
            cur.x
                .checked_add(s.x)
                .ok_or(OasisError::IntegerOverflow { offset: at })?,
            cur.y
                .checked_add(s.y)
                .ok_or(OasisError::IntegerOverflow { offset: at })?,
        );
        offsets.push(cur);
    }
    Ok(Repetition::Explicit { offsets })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(limit: u64) -> Result<RepetitionField> {
        // Type 10, count 4: three displacements.
        let bytes = [10, 2, 0, 0, 0];
        read_repetition_within(&mut Cursor::new(&bytes, 0), &ModelBudget::new(limit, 0, 0))
    }

    #[test]
    fn an_explicit_list_that_exactly_fits_reads_and_one_byte_less_does_not() {
        match read(4 * 16).expect("fits") {
            RepetitionField::New(Repetition::Explicit { offsets }) => assert_eq!(offsets.len(), 4),
            other => panic!("{other:?}"),
        }
        let err = read(4 * 16 - 1).expect_err("one byte over");
        assert!(matches!(err, OasisError::ModelTooLarge { .. }), "{err:?}");
    }
}
