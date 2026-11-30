// SPDX-License-Identifier: MIT OR Apache-2.0
/// Coordinate in database units.
pub type Coord = i64;

/// A point in database units.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Point {
    /// The coordinate along the x axis.
    pub x: Coord,
    /// The coordinate along the y axis.
    pub y: Coord,
}

impl Point {
    /// The point at `x`, `y`.
    pub const fn new(x: Coord, y: Coord) -> Point {
        Point { x, y }
    }
}
