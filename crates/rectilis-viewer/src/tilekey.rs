// SPDX-License-Identifier: MIT OR Apache-2.0
//! Tile keys. Level `L` means `2^L` dbu per tile pixel, so a tile spans `2^(L + 8)` dbu on a side.
//! Below level -8 that is less than a dbu: those tiles are fractions of a dbu, and the rectangle
//! of one is the whole dbu it touches, so neighbours share it. All arithmetic is in `i128`.

use rectilis_geom::{Point, Rect};

/// Pixels along one side of a tile.
pub const TILE_PX: u32 = 256;
/// The finest level: 1/1024 dbu per pixel.
pub const LEVEL_MIN: i8 = -10;
/// The coarsest level: 2^56 dbu per pixel, a tile wider than the whole `i64` range.
pub const LEVEL_MAX: i8 = 56;

/// Where a tile is: a level and an index on each axis. Index 0 starts at the origin; indices grow
/// with the world coordinates (y up).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct TileKey {
    /// Which level: the power of two of database units a pixel covers.
    pub level: i8,
    /// The tile's index along x, counted from the origin.
    pub ix: i64,
    /// Its index along y, counted from the origin with y up.
    pub iy: i64,
}

/// The level whose pixels are no larger than `scale` dbu: the floor of the log2, clamped to
/// `[LEVEL_MIN, LEVEL_MAX]`. A scale that is not a number gives level 0.
pub fn level_for_scale(scale: f64) -> i8 {
    if scale.is_nan() {
        return 0;
    }
    if scale <= 0.0 {
        return LEVEL_MIN;
    }
    if scale.is_infinite() {
        return LEVEL_MAX;
    }
    // The exponent field is the floor of the log2 of a normal number, exactly. A subnormal is far
    // below the finest level.
    let exp = ((scale.to_bits() >> 52) & 0x7ff) as i32;
    if exp == 0 {
        return LEVEL_MIN;
    }
    (exp - 1023).clamp(i32::from(LEVEL_MIN), i32::from(LEVEL_MAX)) as i8
}

/// The smallest feature, in dbu, worth drawing at `level`: `max(1, 2^level)`.
pub fn min_feature(level: i8) -> u64 {
    if level <= 0 {
        1
    } else {
        1u64.checked_shl(u32::from(level.unsigned_abs()))
            .unwrap_or(u64::MAX)
    }
}

fn level_ok(level: i8) -> bool {
    (LEVEL_MIN..=LEVEL_MAX).contains(&level)
}

/// log2 of the tile span in dbu; from -2 to 64.
fn span_exp(level: i8) -> i32 {
    i32::from(level) + 8
}

/// The dbu a tile touches along one axis, inclusive, or `None` if that is outside `i64`. Where a
/// tile reaches past `i64`, only the part inside is kept.
fn axis_range(i: i64, e: i32) -> Option<(i64, i64)> {
    let i = i128::from(i);
    let (lo, hi) = if e >= 0 {
        (i.checked_mul(1 << e)?, (i + 1).checked_mul(1 << e)? - 1)
    } else {
        let s = -e;
        (i >> s, ((i + 1 + (1 << s) - 1) >> s) - 1)
    };
    let lo = lo.max(i128::from(i64::MIN));
    let hi = hi.min(i128::from(i64::MAX));
    (lo <= hi).then_some((lo as i64, hi as i64))
}

/// The rectangle of dbu a tile touches, edges inclusive. This is a clipped bounding box, not the
/// tile's origin: for a tile that reaches past `i64` (level 56, negative index, whose origin is
/// -2^64) or that is finer than a dbu, `min` is not where the tile's pixels start, so it must not be
/// used as the origin of tile-local vertices. Where a tile reaches past `i64` (the
/// coarsest levels) the part inside is returned; a tile wholly outside, or a level outside
/// `[LEVEL_MIN, LEVEL_MAX]`, has none.
pub fn tile_rect(key: TileKey) -> Option<Rect> {
    if !level_ok(key.level) {
        return None;
    }
    let e = span_exp(key.level);
    let (x0, x1) = axis_range(key.ix, e)?;
    let (y0, y1) = axis_range(key.iy, e)?;
    Some(Rect {
        min: Point::new(x0, y0),
        max: Point::new(x1, y1),
    })
}

/// The tile indices along one axis that touch `lo..=hi` dbu, limited to what an `i64` index holds.
fn index_range(lo: i64, hi: i64, e: i32) -> Option<(i64, i64)> {
    let (lo, hi) = (i128::from(lo), i128::from(hi));
    let (a, b) = if e >= 0 {
        (lo >> e, hi >> e)
    } else {
        (lo << -e, ((hi + 1) << -e) - 1)
    };
    let a = a.max(i128::from(i64::MIN));
    let b = b.min(i128::from(i64::MAX));
    (a <= b).then_some((a as i64, b as i64))
}

/// The tiles of `level` that touch `rect`, each once, row by row (`ix` fastest, `iy` ascending).
/// `level` is clamped to `[LEVEL_MIN, LEVEL_MAX]`. Indices saturate to the `i64` range: a box that
/// is partly addressable yields the tiles that fit, and never panics. The one limit is at levels
/// -10 and -9, where the index is 4x or 2x the coordinate: a tile beyond about +-2^61 (level -10)
/// or +-2^62 (level -9) dbu has no `i64` index and cannot be addressed, so a box wholly out there
/// gives no tiles. That matters only when zoomed in past one dbu per 256 pixels at the extreme edge
/// of the coordinate range.
pub fn tiles_covering(rect: Rect, level: i8) -> TileRange {
    let level = level.clamp(LEVEL_MIN, LEVEL_MAX);
    let e = span_exp(level);
    let xs = index_range(rect.min.x, rect.max.x, e);
    let ys = index_range(rect.min.y, rect.max.y, e);
    match (xs, ys) {
        (Some((x0, x1)), Some((y0, y1))) => TileRange {
            level,
            x0,
            x1,
            y1,
            cx: x0,
            cy: y0,
            done: false,
        },
        _ => TileRange {
            level,
            x0: 0,
            x1: 0,
            y1: 0,
            cx: 0,
            cy: 0,
            done: true,
        },
    }
}

/// The tiles from [`tiles_covering`].
#[derive(Clone, Debug)]
pub struct TileRange {
    level: i8,
    x0: i64,
    x1: i64,
    y1: i64,
    cx: i64,
    cy: i64,
    done: bool,
}

impl TileRange {
    /// How many tiles are still to come.
    pub fn count_tiles(&self) -> u128 {
        if self.done {
            return 0;
        }
        let width = (i128::from(self.x1) - i128::from(self.x0) + 1) as u128;
        let rows_after = (i128::from(self.y1) - i128::from(self.cy)) as u128;
        let in_row = (i128::from(self.x1) - i128::from(self.cx) + 1) as u128;
        rows_after * width + in_row
    }
}

impl Iterator for TileRange {
    type Item = TileKey;

    fn next(&mut self) -> Option<TileKey> {
        if self.done {
            return None;
        }
        let key = TileKey {
            level: self.level,
            ix: self.cx,
            iy: self.cy,
        };
        if self.cx < self.x1 {
            self.cx += 1;
        } else if self.cy < self.y1 {
            self.cx = self.x0;
            self.cy += 1;
        } else {
            self.done = true;
        }
        Some(key)
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        let n = self.count_tiles();
        match usize::try_from(n) {
            Ok(n) => (n, Some(n)),
            Err(_) => (usize::MAX, None),
        }
    }
}

/// The tile one level coarser that holds `key`, or `None` at the coarsest level.
pub fn parent(key: TileKey) -> Option<TileKey> {
    if !level_ok(key.level) || key.level >= LEVEL_MAX {
        return None;
    }
    Some(TileKey {
        level: key.level + 1,
        ix: key.ix.div_euclid(2),
        iy: key.iy.div_euclid(2),
    })
}

/// The four tiles one level finer that `key` holds, in the order (x0, y0), (x1, y0), (x0, y1),
/// (x1, y1); `None` at the finest level or when an index would not fit an `i64`.
pub fn children(key: TileKey) -> Option<[TileKey; 4]> {
    if !level_ok(key.level) || key.level <= LEVEL_MIN {
        return None;
    }
    let x0 = key.ix.checked_mul(2)?;
    let y0 = key.iy.checked_mul(2)?;
    let (x1, y1) = (x0.checked_add(1)?, y0.checked_add(1)?);
    let level = key.level - 1;
    let k = |ix, iy| TileKey { level, ix, iy };
    Some([k(x0, y0), k(x1, y0), k(x0, y1), k(x1, y1)])
}
