// SPDX-License-Identifier: MIT OR Apache-2.0
//! Outlining a GDSII path into a polygon.

pub use rectilis_geom::MAX_ROUND_SEGMENTS;
use rectilis_geom::{PathError, PathSpec, Point, Polygon};

use crate::{GdsError, Path, PathType};

/// The outline of `path` as a polygon in the path's own coordinates.
///
/// The width is taken as `width.abs()`. Zero-length segments and straight-through (collinear,
/// same-direction) vertices are dropped first. Joins are mitred, falling back to a bevel when the
/// miter would exceed ten half-widths. Ends follow the path type: Flush adds nothing, HalfWidth
/// extends each end by half the width, Custom by `bgn_extn` / `end_extn`, and Round adds a
/// semicircle of `round_segments / 2` segments (at least one), with `round_segments` clamped to
/// [`MAX_ROUND_SEGMENTS`].
///
/// Returns [`GdsError::DegeneratePath`] if fewer than two distinct points remain, the width is
/// zero, or a negative Custom extension is at least as long as its end segment (for a two-point
/// path, both extensions together against the single segment).
pub fn path_outline(path: &Path, round_segments: u32) -> Result<Polygon, GdsError> {
    let pts = outline_f64(path, round_segments)?;
    Ok(Polygon {
        points: round_points(pts.into_iter()),
    })
}

/// Rounds half away from zero and removes consecutive duplicates, including across the
/// implicit closing edge.
pub(crate) fn round_points(pts: impl Iterator<Item = (f64, f64)>) -> Vec<Point> {
    rectilis_geom::round_points(pts)
}

/// The outline vertices in `f64`, before rounding.
pub(crate) fn outline_f64(path: &Path, round_segments: u32) -> Result<Vec<(f64, f64)>, GdsError> {
    let half_width = f64::from(path.width).abs() / 2.0;
    let (bgn_ext, end_ext) = match path.pathtype {
        PathType::Flush | PathType::Round => (0.0, 0.0),
        PathType::HalfWidth => (half_width, half_width),
        PathType::Custom => (f64::from(path.bgn_extn), f64::from(path.end_extn)),
    };
    let spec = PathSpec {
        points: &path.points,
        half_width,
        bgn_ext,
        end_ext,
        round_segments: (path.pathtype == PathType::Round).then_some(round_segments),
    };
    rectilis_geom::outline_path(&spec).map_err(|e| {
        GdsError::DegeneratePath(match e {
            PathError::ZeroWidth => "zero width",
            PathError::TooFewPoints => "fewer than two distinct points",
            PathError::ExtensionConsumesSegment => "negative extension consumes the end segment",
        })
    })
}
