// SPDX-License-Identifier: MIT OR Apache-2.0
//! Integer geometry primitives: points, rectangles, transforms and polygons, plus polygon
//! clipping, path outlining and boolean operations.
//!
//! Everything is exact: coordinates are integers, areas are computed in `u128` and nothing is
//! rounded, so two computations of the same area agree to the unit.
//!
//! Every public item carries its own documentation, which the crate root denies going
//! without: the generated reference is the only reference this library has.
#![deny(missing_docs)]

mod boolean;
mod clip;
mod facing;
mod oct;
mod path;
mod point;
mod polygon;
mod rect;
mod segment;
mod transform;

pub use boolean::{BoolOp, BooleanError, Region, boolean, merge};
pub use clip::clip_polygon_to_rect;
pub use facing::{Facing, Stopped};
pub use oct::{Half, MAX_OCT_COORD, OctRegion, Perimeter, Rounding, Trapezoid, boolean_oct};
pub use path::{MAX_ROUND_SEGMENTS, PathError, PathSpec, outline_path, round_points};
pub use point::{Coord, Point};
pub use polygon::{Polygon, ring_contains};
pub use rect::Rect;
pub use segment::{distance2, nearest_on_segment};
pub use transform::Transform;
