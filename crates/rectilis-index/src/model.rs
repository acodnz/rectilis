// SPDX-License-Identifier: MIT OR Apache-2.0
//! The decoded form of what the index stores.
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError, Weak};

use rectilis_geom::{Point, Rect, Transform};

pub use crate::properties::PropertyRef;

/// Whether a decoder callback wants more.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Control {
    /// Keep going.
    Continue,
    /// Stop here; the decoder returns without an error.
    Stop,
}

/// A signal to end a query or a build early. Clones share one flag: any holder can cancel, and a
/// query given the flag (see [`crate::query::QueryContext`]) notices it between tile parts,
/// instance blocks and raster builds, and every few thousand repetition offsets tested. A build
/// given it (see [`crate::IndexOptions::cancel`]) notices it inside every phase, and a worker that
/// waits for the build's memory share is woken by it.
#[derive(Clone, Default)]
pub struct CancelFlag(Arc<CancelState>);

#[derive(Default)]
struct CancelState {
    flag: AtomicBool,
    /// What `cancel` calls after it sets the flag: wake-ups for threads that wait on a condition.
    hooks: Mutex<Vec<Weak<dyn Fn() + Send + Sync>>>,
}

impl std::fmt::Debug for CancelFlag {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("CancelFlag")
            .field(&self.is_cancelled())
            .finish()
    }
}

impl CancelFlag {
    /// A flag that has not been cancelled.
    pub fn new() -> CancelFlag {
        CancelFlag::default()
    }

    /// Cancels, and wakes whatever registered a hook. Cancelling twice is harmless.
    pub fn cancel(&self) {
        self.0.flag.store(true, Ordering::Release);
        // The hooks run outside the lock, so that one may register another.
        let live: Vec<Arc<dyn Fn() + Send + Sync>> = self
            .0
            .hooks
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .filter_map(Weak::upgrade)
            .collect();
        for hook in live {
            hook();
        }
    }

    /// Whether anything has cancelled.
    pub fn is_cancelled(&self) -> bool {
        self.0.flag.load(Ordering::Acquire)
    }

    /// Calls `hook` whenever (and, if it is set already, now) the flag is cancelled, for as long
    /// as the caller keeps the `Arc`. The hook must set up its wake-up so that a waiter that
    /// checks the flag under the lock it waits on cannot miss it.
    pub(crate) fn on_cancel(&self, hook: &Arc<dyn Fn() + Send + Sync>) {
        {
            let mut hooks = self.0.hooks.lock().unwrap_or_else(PoisonError::into_inner);
            hooks.retain(|h| h.strong_count() > 0);
            hooks.push(Arc::downgrade(hook));
        }
        if self.is_cancelled() {
            hook();
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
/// A layer and datatype pair, which is what the engine means by a layer.
pub struct LayerKey {
    /// The layer number.
    pub layer: u64,
    /// The datatype number.
    pub datatype: u64,
}

#[derive(Clone, Copy, Eq, Hash, PartialEq, Ord, PartialOrd, Debug)]
/// A cell's position in the index's cell table, which is how every other record names it.
pub struct CellId(pub u32);

/// A repetition: copy `(i, j)` of a grid sits at `i * col_step + j * row_step`.
#[derive(Clone, Debug, PartialEq)]
pub enum Rep {
    /// A grid of copies.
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
    /// An offset per copy, the first being (0,0).
    Explicit(Vec<Point>),
}

impl Rep {
    /// The number of copies, saturating.
    pub fn count(&self) -> u64 {
        match self {
            Rep::Grid { cols, rows, .. } => cols.saturating_mul(*rows),
            Rep::Explicit(offsets) => offsets.len() as u64,
        }
    }
}

impl From<&rectilis_oasis::Repetition> for Rep {
    fn from(r: &rectilis_oasis::Repetition) -> Rep {
        match r {
            rectilis_oasis::Repetition::Grid {
                cols,
                rows,
                col_step,
                row_step,
            } => Rep::Grid {
                cols: *cols,
                rows: *rows,
                col_step: *col_step,
                row_step: *row_step,
            },
            rectilis_oasis::Repetition::Line { count, step } => Rep::Grid {
                cols: *count,
                rows: 1,
                col_step: *step,
                row_step: Point::new(0, 0),
            },
            rectilis_oasis::Repetition::Explicit { offsets } => Rep::Explicit(offsets.clone()),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
/// Where and how a child cell sits in its parent.
pub struct Placement {
    /// Where the child's origin lands.
    pub at: Point,
    /// Mirror about the x axis, applied before the rotation.
    pub mirror_x: bool,
    /// The counter-clockwise rotation, in degrees.
    pub angle_deg: f64,
    /// The magnification about `at`.
    pub magnification: f64,
}

impl Placement {
    /// The transform of this placement with its origin moved by `offset` (a repetition offset).
    pub fn transform(&self, offset: Point) -> Transform {
        Transform {
            mirror_x: self.mirror_x,
            rotation_deg: self.angle_deg,
            magnification: self.magnification,
            dx: (i128::from(self.at.x) + i128::from(offset.x)) as f64,
            dy: (i128::from(self.at.y) + i128::from(offset.y)) as f64,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
/// A shape's outline, kept as a rectangle where it is one.
pub enum Geometry {
    /// An axis-aligned rectangle, which most shapes are and which costs four numbers.
    Rect(Rect),
    /// The vertices in order, with no repeated closing point.
    Polygon(Vec<Point>),
}

impl Geometry {
    /// The bounding box; an empty polygon has the degenerate box at the origin.
    pub fn bbox(&self) -> Rect {
        match self {
            Geometry::Rect(r) => *r,
            Geometry::Polygon(points) => Rect::bounding(points.iter().copied()).unwrap_or(Rect {
                min: Point::new(0, 0),
                max: Point::new(0, 0),
            }),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
/// One shape of one layer, with the repetition that copies it.
pub struct Shape {
    /// Which layer and datatype it is on.
    pub key: LayerKey,
    /// Its outline.
    pub geometry: Geometry,
    /// The repetition that copies it, if it has one.
    pub rep: Option<Rep>,
    /// Where its properties are, when it has any.
    pub properties: Option<PropertyRef>,
}

#[derive(Clone, Debug, PartialEq)]
/// One text label, with the repetition that copies it.
pub struct TextItem {
    /// Which layer and texttype it is on.
    pub key: LayerKey,
    /// The text itself.
    pub string: String,
    /// Where it sits.
    pub at: Point,
    /// The repetition that copies it, if it has one.
    pub rep: Option<Rep>,
    /// Where its properties are, when it has any.
    pub properties: Option<PropertyRef>,
}

/// An instance as read from a source, naming its child.
#[derive(Clone, Debug, PartialEq)]
pub struct InstanceRef {
    /// The placed cell's name, since this form is read before the cell table exists.
    pub child: String,
    /// Where and how it sits.
    pub placement: Placement,
    /// The repetition that copies it, if it has one.
    pub rep: Option<Rep>,
    /// Where its properties are, when it has any.
    pub properties: Option<PropertyRef>,
}

/// The decoded on-disk instance.
#[derive(Clone, Debug, PartialEq)]
pub struct Instance {
    /// The placed cell.
    pub child: CellId,
    /// Where and how it sits.
    pub placement: Placement,
    /// The repetition that copies it, if it has one.
    pub rep: Option<Rep>,
    /// This is a piece of an explicit repetition the build cut up, and not the first: the one
    /// before it in the cell's order has the same child and placement and the offsets that came
    /// before. A summary puts the pieces back into one box. Never set by a source.
    pub continues: bool,
    /// Where its properties are, when it has any.
    pub properties: Option<PropertyRef>,
}

#[derive(Clone, Debug, PartialEq)]
/// A cell as it was read from the source, before the build gives its children ids.
pub struct CellContent {
    /// The cell's name.
    pub name: String,
    /// Its shapes.
    pub shapes: Vec<Shape>,
    /// Its text labels.
    pub texts: Vec<TextItem>,
    /// The cells it places.
    pub instances: Vec<InstanceRef>,
}

/// The union of `base` over every offset of `rep`; `None` when a coordinate leaves `i64`.
/// A grid with no columns or rows is treated as a single copy, although `Rep::count` is 0.
/// A grid's extreme offsets are at `0`, `(cols - 1) * col_step`, `(rows - 1) * row_step` and their
/// sum, so only those four are tried.
pub fn rep_bbox(base: &Rect, rep: Option<&Rep>) -> Option<Rect> {
    let Some(rep) = rep else {
        return Some(*base);
    };
    let mut lo = (0i128, 0i128);
    let mut hi = (0i128, 0i128);
    let mut take = |ox: i128, oy: i128| {
        lo = (lo.0.min(ox), lo.1.min(oy));
        hi = (hi.0.max(ox), hi.1.max(oy));
    };
    match rep {
        Rep::Grid {
            cols,
            rows,
            col_step,
            row_step,
        } => {
            let c = i128::from(cols.saturating_sub(1));
            let r = i128::from(rows.saturating_sub(1));
            let cx = c * i128::from(col_step.x);
            let cy = c * i128::from(col_step.y);
            let rx = r * i128::from(row_step.x);
            let ry = r * i128::from(row_step.y);
            take(cx, cy);
            take(rx, ry);
            take(cx.checked_add(rx)?, cy.checked_add(ry)?);
        }
        Rep::Explicit(offsets) => {
            for o in offsets {
                take(i128::from(o.x), i128::from(o.y));
            }
        }
    }
    let edge = |base: i64, offset: i128| i64::try_from(i128::from(base).checked_add(offset)?).ok();
    Some(Rect {
        min: Point::new(edge(base.min.x, lo.0)?, edge(base.min.y, lo.1)?),
        max: Point::new(edge(base.max.x, hi.0)?, edge(base.max.y, hi.1)?),
    })
}
