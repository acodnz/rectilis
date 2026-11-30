// SPDX-License-Identifier: MIT OR Apache-2.0
use crate::Point;

/// An axis-aligned rectangle with inclusive edges; `min` <= `max` on both axes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rect {
    /// The corner with the smaller coordinate on both axes.
    pub min: Point,
    /// The corner with the greater coordinate on both axes, inside the
    /// rectangle rather than one past it.
    pub max: Point,
}

impl Rect {
    /// The rectangle spanned by two opposite corners, given in any order.
    pub fn from_points(a: Point, b: Point) -> Rect {
        Rect {
            min: Point::new(a.x.min(b.x), a.y.min(b.y)),
            max: Point::new(a.x.max(b.x), a.y.max(b.y)),
        }
    }

    /// The smallest rectangle containing every point, or `None` if there are none.
    pub fn bounding(points: impl IntoIterator<Item = Point>) -> Option<Rect> {
        let mut it = points.into_iter();
        let first = it.next()?;
        Some(it.fold(
            Rect {
                min: first,
                max: first,
            },
            |r, p| r.union(&Rect { min: p, max: p }),
        ))
    }

    /// The smallest rectangle containing both.
    pub fn union(&self, other: &Rect) -> Rect {
        Rect {
            min: Point::new(self.min.x.min(other.min.x), self.min.y.min(other.min.y)),
            max: Point::new(self.max.x.max(other.max.x), self.max.y.max(other.max.y)),
        }
    }

    /// True if the rectangles share any point; touching edges count.
    pub fn intersects(&self, other: &Rect) -> bool {
        self.min.x <= other.max.x
            && other.min.x <= self.max.x
            && self.min.y <= other.max.y
            && other.min.y <= self.max.y
    }

    /// True if the point lies inside or on the edge.
    pub fn contains(&self, p: Point) -> bool {
        self.min.x <= p.x && p.x <= self.max.x && self.min.y <= p.y && p.y <= self.max.y
    }

    /// The overlap of the two rectangles, edges inclusive, or `None` if they are disjoint.
    pub fn intersection(&self, o: &Rect) -> Option<Rect> {
        let both = Rect {
            min: Point::new(self.min.x.max(o.min.x), self.min.y.max(o.min.y)),
            max: Point::new(self.max.x.min(o.max.x), self.max.y.min(o.max.y)),
        };
        // `None` when the result is inverted, which it can be even though `intersects` said yes:
        // an *inverted* operand overlaps on both axes separately while enclosing nothing. A
        // touching pair still gives `Some` of a rectangle with no area, which is what callers
        // that filter on area expect.
        (both.min.x <= both.max.x && both.min.y <= both.max.y).then_some(both)
    }

    /// `max.x - min.x`, saturated to `u64`.
    pub fn width(&self) -> u64 {
        span(self.min.x, self.max.x)
    }

    /// `max.y - min.y`, saturated to `u64`.
    pub fn height(&self) -> u64 {
        span(self.min.y, self.max.y)
    }

    /// The longer of `width` and `height`.
    pub fn max_side(&self) -> u64 {
        self.width().max(self.height())
    }

    /// `width * height`; cannot overflow.
    pub fn area(&self) -> u128 {
        u128::from(self.width()) * u128::from(self.height())
    }

    /// Shifted by `(dx, dy)`, or `None` if a coordinate would leave `i64`.
    pub fn translate(&self, dx: i64, dy: i64) -> Option<Rect> {
        Some(Rect {
            min: Point::new(self.min.x.checked_add(dx)?, self.min.y.checked_add(dy)?),
            max: Point::new(self.max.x.checked_add(dx)?, self.max.y.checked_add(dy)?),
        })
    }

    /// The midpoint, floored on each axis.
    pub fn centre(&self) -> Point {
        let mid = |a: i64, b: i64| ((i128::from(a) + i128::from(b)) >> 1) as i64;
        Point::new(mid(self.min.x, self.max.x), mid(self.min.y, self.max.y))
    }
}

fn span(lo: i64, hi: i64) -> u64 {
    let extent = i128::from(hi) - i128::from(lo);
    if extent <= 0 {
        // A rectangle whose `max` is below its `min` encloses nothing, so its extent is nothing.
        // This used to saturate to `u64::MAX` along with the genuinely-too-large case, which made
        // `area` report about 1.8e20 for an inverted rectangle - a review found it reaching the
        // spacing rule, where it became a spacing violation that was not there.
        return 0;
    }
    u64::try_from(extent).unwrap_or(u64::MAX)
}
