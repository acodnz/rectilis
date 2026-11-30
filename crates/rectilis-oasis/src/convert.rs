// SPDX-License-Identifier: MIT OR Apache-2.0
//! Conversion of an [`OasisLibrary`] into the GDSII model.
//!
//! Decisions worth knowing (section numbers refer to the OASIS draft):
//!
//! * Placement transform (§23.1): the matrix negates y when F is set, scales by the
//!   magnification, rotates counterclockwise and then translates. GDSII applies reflection about
//!   the x-axis, magnification, rotation in the same order, so the fields map one to one.
//! * Repeated placements (§23.2) become one `Aref` when a grid or line fits GDSII's 16-bit
//!   counts and spans a real lattice, otherwise one `Sref` per instance. A line is an `Aref` of
//!   `count` columns and one row; the unused row vector is a quarter turn of the column vector,
//!   so the lattice is never degenerate (see `array_lattice`).
//! * Consecutive equal circle vertices (a small radius rounds several onto one grid point) are
//!   merged.
//! * Degenerate shapes (a rectangle with a zero side, a trapezoid or ctrapezoid of zero area, a
//!   circle of radius 0) are skipped, as the GDS flattener skips degenerate boundaries. Their
//!   interpretation is application-dependent (§28.9, §29.8, §30.6).
//! * A ctrapezoid whose box is too small for its type is `InvalidValue` (§29.8).
//! * Trapezoid deltas that make the slanted sides cross, or that put a vertex outside the
//!   bounding box, are `InvalidValue` (§28.9).
//! * A circle radius above 2^53 is `InvalidValue` ("circle radius above 2^53"): the vertices are
//!   computed in f64, which holds integers exactly only up to that bound.
//! * A repeated placement whose `Aref` corner points overflow `i64` while every instance fits is
//!   expanded into `Sref`s instead.
//! * A path width or extension that does not fit GDSII's 32 bits is `InvalidValue`.
//! * Errors raised here have no stream position, so their `offset` is 0.
//! * Each emitted element counts against `max_elements` and each vertex against `max_points`
//!   before it is built; a repetition is charged for all its instances up front, so a huge one
//!   fails without iterating or allocating.
//! * Text strings and cell names copied into repeated elements are charged against
//!   `max_string_bytes` the same way: the copies beyond the first, up front.
//! * XGEOMETRY is skipped (§34, opaque), and properties are dropped.

use rectilis_gds as gds;
use rectilis_geom::Point;

use crate::error::{OasisError, Result};
use crate::library::OasisLibrary;
use crate::model::{Element, NameRef, Placement};
use crate::outline::{Outline, add, coord, invalid, outline_of};
use crate::repetition::Repetition;

/// Limits and tessellation for [`to_gds_library`].
#[derive(Clone, Copy, Debug)]
pub struct ConvertOptions {
    /// Most GDSII elements the conversion may emit.
    pub max_elements: u64,
    /// Vertices per circle polygon (at least 3).
    pub circle_segments: u32,
    /// Most vertices (boundary, path and box points) the conversion may emit.
    pub max_points: u64,
    /// Most bytes of text strings and cell names the conversion may copy beyond the first
    /// instance. Every instance of a repeated TEXT carries its own copy of the string, and every
    /// `Sref` of an expanded repeated placement carries its own copy of the cell name; the
    /// `instances - 1` extra copies are charged before the loop, so a large string in a large
    /// repetition fails without allocating. An unrepeated element and an `Aref` cost nothing. Exceeding it
    /// is `OasisError::TooManyBytes`.
    pub max_string_bytes: u64,
}

impl Default for ConvertOptions {
    fn default() -> Self {
        Self {
            max_elements: 50_000_000,
            circle_segments: 64,
            max_points: 200_000_000,
            max_string_bytes: 256 << 20,
        }
    }
}

fn id16(v: u64) -> Result<u16> {
    u16::try_from(v).map_err(|_| OasisError::LayerOutOfRange {
        offset: 0,
        value: v,
    })
}

fn i32_of(v: i128, what: &'static str) -> Result<i32> {
    i32::try_from(v).map_err(|_| invalid(what))
}

struct Budget {
    opts: ConvertOptions,
    elements: u64,
    points: u64,
    string_bytes: u64,
}

impl Budget {
    /// Fails when `points` more vertices would not fit, without charging them.
    fn check_points(&self, points: u64) -> Result<()> {
        if self.points.saturating_add(points) > self.opts.max_points {
            return Err(OasisError::TooManyPoints {
                limit: self.opts.max_points,
            });
        }
        Ok(())
    }

    /// Charges the copies beyond the first of a string of `len` bytes made for `instances`
    /// instances: the first copy is the library's own string, not an amplification.
    fn charge_strings(&mut self, instances: u64, len: usize) -> Result<()> {
        let extra = instances.saturating_sub(1);
        let total = self
            .string_bytes
            .saturating_add(extra.saturating_mul(len as u64));
        if total > self.opts.max_string_bytes {
            return Err(OasisError::TooManyBytes {
                limit: self.opts.max_string_bytes,
            });
        }
        self.string_bytes = total;
        Ok(())
    }

    fn charge(&mut self, elements: u64, points: u64) -> Result<()> {
        let e = self.elements.saturating_add(elements);
        if e > self.opts.max_elements {
            return Err(OasisError::TooManyElements {
                limit: self.opts.max_elements,
            });
        }
        let p = self.points.saturating_add(points);
        if p > self.opts.max_points {
            return Err(OasisError::TooManyPoints {
                limit: self.opts.max_points,
            });
        }
        self.elements = e;
        self.points = p;
        Ok(())
    }
}

/// Calls `f` with each instance offset of a repetition (§7.6, §23.2); one zero offset without
/// one. The caller has already charged the budget for `count()` instances.
fn for_each_offset(
    rep: Option<&Repetition>,
    mut f: impl FnMut(i64, i64) -> Result<()>,
) -> Result<()> {
    match rep {
        None => f(0, 0),
        Some(Repetition::Grid {
            cols,
            rows,
            col_step,
            row_step,
        }) => {
            // An empty grid has no instances, and a hand-built one can have 2^64 - 1 columns.
            if *cols == 0 || *rows == 0 {
                return Ok(());
            }
            for i in 0..*cols {
                for j in 0..*rows {
                    // Two u64-by-i64 products can together exceed i128, so the sum is checked.
                    let lattice = |a: i64, b: i64| -> Result<i64> {
                        let v = (i128::from(i) * i128::from(a))
                            .checked_add(i128::from(j) * i128::from(b))
                            .ok_or_else(|| invalid("coordinate overflow"))?;
                        coord(v)
                    };
                    f(
                        lattice(col_step.x, row_step.x)?,
                        lattice(col_step.y, row_step.y)?,
                    )?;
                }
            }
            Ok(())
        }
        Some(Repetition::Line { count, step }) => {
            for k in 0..*count {
                let dx = i128::from(k) * i128::from(step.x);
                let dy = i128::from(k) * i128::from(step.y);
                f(coord(dx)?, coord(dy)?)?;
            }
            Ok(())
        }
        Some(Repetition::Explicit { offsets }) => {
            for o in offsets {
                f(o.x, o.y)?;
            }
            Ok(())
        }
    }
}

fn rep_count(rep: Option<&Repetition>) -> u64 {
    rep.map_or(1, Repetition::count)
}

fn translated(points: &[Point], dx: i64, dy: i64) -> Result<Vec<Point>> {
    points.iter().map(|&p| add(p, dx, dy)).collect()
}

/// The array form of a placement repetition: (columns, rows, column step, row step), or `None`
/// when it must be expanded to one `Sref` per instance.
///
/// GDSII needs both lattice vectors to span the plane, and a single row or column has no step of
/// its own: a line, or a grid whose singleton dimension has a zero step, gets the other vector
/// turned a quarter turn counterclockwise, which cannot move any instance. A lattice that is
/// still degenerate (zero step, or both steps parallel) or whose counts do not fit 16 bits is
/// expanded.
fn array_lattice(rep: Option<&Repetition>) -> Option<(u64, u64, Point, Point)> {
    let max = u64::from(u16::MAX);
    let quarter_turn = |v: Point| Point::new(v.y.checked_neg().unwrap_or(i64::MAX), v.x);
    let (cols, rows, mut col_step, mut row_step) = match rep? {
        Repetition::Grid {
            cols,
            rows,
            col_step,
            row_step,
        } => (*cols, *rows, *col_step, *row_step),
        Repetition::Line { count, step } => (*count, 1, *step, Point::new(0, 0)),
        Repetition::Explicit { .. } => return None,
    };
    if !(1..=max).contains(&cols) || !(1..=max).contains(&rows) || cols * rows < 2 {
        return None;
    }
    let zero = Point::new(0, 0);
    if rows == 1 && row_step == zero {
        row_step = quarter_turn(col_step);
    }
    if cols == 1 && col_step == zero {
        col_step = quarter_turn(row_step);
    }
    let cross = i128::from(col_step.x) * i128::from(row_step.y)
        - i128::from(col_step.y) * i128::from(row_step.x);
    (cross != 0).then_some((cols, rows, col_step, row_step))
}

fn name_of(n: &NameRef, what: &'static str) -> Result<String> {
    match n {
        NameRef::Name(s) => Ok(s.clone()),
        NameRef::Number(_) => Err(invalid(what)),
    }
}

struct Converter {
    budget: Budget,
}

impl Converter {
    fn boundary(
        &mut self,
        out: &mut Vec<gds::Element>,
        layer: u16,
        datatype: u16,
        base: &[Point],
        rep: Option<&Repetition>,
    ) -> Result<()> {
        let n = rep_count(rep);
        self.budget.charge(n, n.saturating_mul(base.len() as u64))?;
        for_each_offset(rep, |dx, dy| {
            out.push(gds::Element::Boundary(gds::Boundary {
                layer,
                datatype,
                points: translated(base, dx, dy)?,
                properties: Vec::new(),
            }));
            Ok(())
        })
    }

    /// Emits the polygon outline of `e` (nothing for a degenerate shape) once per instance.
    fn polygon_outline(
        &mut self,
        out: &mut Vec<gds::Element>,
        e: &Element,
        layer: u16,
        datatype: u16,
        rep: Option<&Repetition>,
    ) -> Result<()> {
        match outline_of(e, self.budget.opts.circle_segments)? {
            Some(Outline::Polygon(base)) => self.boundary(out, layer, datatype, &base, rep),
            _ => Ok(()),
        }
    }

    fn element(&mut self, out: &mut Vec<gds::Element>, e: &Element) -> Result<()> {
        match e {
            Element::Rectangle(r) => {
                // The layer check comes first, so a degenerate rectangle cannot hide a number
                // the target model cannot hold.
                let (layer, datatype) = (id16(r.layer)?, id16(r.datatype)?);
                match outline_of(e, self.budget.opts.circle_segments)? {
                    Some(Outline::Rect(rect)) => {
                        let (lo, hi) = (rect.min, rect.max);
                        let base = [lo, Point::new(hi.x, lo.y), hi, Point::new(lo.x, hi.y)];
                        self.boundary(out, layer, datatype, &base, r.repetition.as_ref())
                    }
                    _ => Ok(()),
                }
            }
            Element::Polygon(p) => self.boundary(
                out,
                id16(p.layer)?,
                id16(p.datatype)?,
                &p.points,
                p.repetition.as_ref(),
            ),
            Element::Trapezoid(t) => {
                let (l, d) = (id16(t.layer)?, id16(t.datatype)?);
                self.polygon_outline(out, e, l, d, t.repetition.as_ref())
            }
            Element::CTrapezoid(t) => {
                let (l, d) = (id16(t.layer)?, id16(t.datatype)?);
                self.polygon_outline(out, e, l, d, t.repetition.as_ref())
            }
            Element::Circle(c) => {
                let (l, d) = (id16(c.layer)?, id16(c.datatype)?);
                let n = self.budget.opts.circle_segments;
                // Fail before the vertex list is allocated; the cases `outline_of` rejects or
                // skips come first, so they keep their own errors.
                if n >= 3 && c.radius != 0 && c.radius <= 1 << 53 {
                    self.budget.check_points(u64::from(n))?;
                }
                self.polygon_outline(out, e, l, d, c.repetition.as_ref())
            }
            Element::Path(p) => {
                let (l, d) = (id16(p.layer)?, id16(p.datatype)?);
                let width = i32_of(i128::from(p.half_width) * 2, "path width")?;
                let hw = i128::from(p.half_width);
                let (s, e) = (i128::from(p.start_extension), i128::from(p.end_extension));
                let (pathtype, bgn, end) = if s == hw && e == hw {
                    (gds::PathType::HalfWidth, 0, 0)
                } else if s == 0 && e == 0 {
                    (gds::PathType::Flush, 0, 0)
                } else {
                    (
                        gds::PathType::Custom,
                        i32_of(s, "path extension")?,
                        i32_of(e, "path extension")?,
                    )
                };
                let n = rep_count(p.repetition.as_ref());
                self.budget
                    .charge(n, n.saturating_mul(p.points.len() as u64))?;
                for_each_offset(p.repetition.as_ref(), |dx, dy| {
                    out.push(gds::Element::Path(gds::Path {
                        layer: l,
                        datatype: d,
                        pathtype,
                        width,
                        bgn_extn: bgn,
                        end_extn: end,
                        points: translated(&p.points, dx, dy)?,
                        properties: Vec::new(),
                    }));
                    Ok(())
                })
            }
            Element::Text(t) => {
                let (l, tt) = (id16(t.layer)?, id16(t.texttype)?);
                let string = name_of(&t.string, "unresolved text string reference")?;
                let n = rep_count(t.repetition.as_ref());
                self.budget.charge(n, 0)?;
                self.budget.charge_strings(n, string.len())?;
                for_each_offset(t.repetition.as_ref(), |dx, dy| {
                    out.push(gds::Element::Text(gds::Text {
                        layer: l,
                        texttype: tt,
                        string: string.clone(),
                        origin: add(t.at, dx, dy)?,
                        strans: gds::Strans::default(),
                        presentation: 0,
                        properties: Vec::new(),
                    }));
                    Ok(())
                })
            }
            Element::Placement(p) => self.placement(out, p),
            Element::XGeometry(_) => Ok(()),
        }
    }

    fn placement(&mut self, out: &mut Vec<gds::Element>, p: &Placement) -> Result<()> {
        let sname = name_of(&p.cell, "unresolved cell name reference")?;
        let strans = gds::Strans {
            reflect_x: p.flip,
            mag: p.magnification,
            angle_deg: p.angle_deg,
            ..gds::Strans::default()
        };
        let sref = |origin: Point| {
            gds::Element::Sref(gds::Sref {
                sname: sname.clone(),
                strans,
                origin,
                properties: Vec::new(),
            })
        };
        if let Some((cols, rows, col_step, row_step)) = array_lattice(p.repetition.as_ref()) {
            let far = |n: u64, s: Point| -> Result<Point> {
                add(
                    p.at,
                    coord(i128::from(n) * i128::from(s.x))?,
                    coord(i128::from(n) * i128::from(s.y))?,
                )
            };
            // The Aref corners lie one step beyond the last instance, so they can overflow while
            // every instance fits. Then the placement is expanded; an instance that overflows
            // still fails there.
            if let (Ok(col_point), Ok(row_point)) = (far(cols, col_step), far(rows, row_step)) {
                self.budget.charge(1, 0)?;
                self.budget.charge_strings(1, sname.len())?;
                out.push(gds::Element::Aref(gds::Aref {
                    sname,
                    strans,
                    cols: cols as u16,
                    rows: rows as u16,
                    origin: p.at,
                    col_point,
                    row_point,
                    properties: Vec::new(),
                }));
                return Ok(());
            }
        }
        let n = rep_count(p.repetition.as_ref());
        self.budget.charge(n, 0)?;
        self.budget.charge_strings(n, sname.len())?;
        for_each_offset(p.repetition.as_ref(), |dx, dy| {
            out.push(sref(add(p.at, dx, dy)?));
            Ok(())
        })
    }
}

/// Converts `lib` to the GDSII model. See the module docs for the mapping and its limits.
pub fn to_gds_library(lib: &OasisLibrary, opts: &ConvertOptions) -> Result<gds::Library> {
    let mut c = Converter {
        budget: Budget {
            opts: *opts,
            elements: 0,
            points: 0,
            string_bytes: 0,
        },
    };
    let mut structures = Vec::with_capacity(lib.cells.len());
    for cell in &lib.cells {
        let mut elements = Vec::new();
        for e in &cell.elements {
            c.element(&mut elements, e)?;
        }
        structures.push(gds::Structure {
            name: cell.name.clone(),
            elements,
        });
    }
    Ok(gds::Library {
        name: "OASIS".to_string(),
        user_units_per_dbu: 1.0 / lib.unit,
        meters_per_dbu: lib.meters_per_dbu(),
        structures,
    })
}
