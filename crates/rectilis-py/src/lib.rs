// SPDX-License-Identifier: MIT OR Apache-2.0
//! The rectilis query engine for Python.
//!
//! The same narrow surface the C ABI exposes, said the way Python says things: an object that
//! closes itself, exceptions instead of error codes, tuples and lists instead of out parameters.
//! Every docstring here is what `help(rectilis)` prints, so this file is the Python reference and
//! `tests/test_rectilis.py` holds it to being complete.
//!
//! Where Python and the engine disagree, Python wins at the surface and the engine wins
//! underneath: a region's polygons come back as a list, because that is what a caller will
//! iterate and index, and the region is the thing that bounds the memory - as it does everywhere
//! else in the engine.
use std::collections::VecDeque;
use std::path::PathBuf;

use pyo3::exceptions::{PyIOError, PyValueError};
use pyo3::prelude::*;
use pyo3::types::{PyBytes, PyDict, PyList};

use rectilis_geom::{
    BoolOp, OctRegion, Region, Transform, boolean, boolean_oct, merge as merge_polygons,
};
use rectilis_index::build::IndexOptions;
use rectilis_index::chunks::{ChunkError, ShapeChunks};
use rectilis_index::diff::{self, DiffOptions, Side};
use rectilis_index::error::boolean_code;
use rectilis_index::findings::{
    CheckError, Finding, Operand, Rule, Walk, WalkError, check, compare,
};
use rectilis_index::layout_ops::OpError;
use rectilis_index::layout_ops::apply::{apply, open_inputs};
use rectilis_index::layout_ops::recipe::Recipe;
use rectilis_index::locate::{Found, LocateError, go_to, place_window, point_span};
use rectilis_index::model::{CellId, Control};
use rectilis_index::pick::{MEASURE_REACH, MeasureAt, PairKind, Unmeasured, measure_bytes};
use rectilis_index::placements::{CellOrder, cell_rows};
use rectilis_index::properties::{Property, PropertyValue};
use rectilis_index::query::{LayerFilter, Query, QueryEvent, QueryOptions, ResultForm, ShapeBatch};
use rectilis_index::totals::expanded_totals;
use rectilis_index::view::{View, ViewEntry, ViewError, ViewList, portable_path};
use rectilis_index::{ErrorCode, Index as Inner, Limit, open_or_build};

/// A box in database units, as Python sees one: `(x1, y1, x2, y2)`.
type Box4 = (i64, i64, i64, i64);

/// A polygon as Python gives one: a list of `(x, y)`.
type Points = Vec<(i64, i64)>;

/// One polygon as Python receives it: `(layer, datatype, [(x, y), ...])`.
type PyPolygon = (u64, u64, Vec<(i64, i64)>);

fn rect_of(b: Box4) -> rectilis_geom::Rect {
    rectilis_geom::Rect::from_points(
        rectilis_geom::Point::new(b.0, b.1),
        rectilis_geom::Point::new(b.2, b.3),
    )
}

/// An area as the name of the key that carries it and the number in it: `area` for whole square
/// database units and `area_eighths` for eighths of one.
///
/// Two keys and not one with a unit beside it. A caller that reaches for `area` on an octilinear
/// result raises `KeyError`, which is the only way to keep it from quietly taking a figure eight
/// times the size it meant.
fn area_item(area: diff::Area) -> (&'static str, u128) {
    match area {
        diff::Area::Units(n) => ("area", n),
        diff::Area::Eighths(n) => ("area_eighths", n),
    }
}

/// A row the engine built for every surface, as Python values: an object is a `dict`, an array
/// a `tuple` (a box, as every other box here is), and a number an `int` where it is whole.
fn py_of_json<'py>(py: Python<'py>, v: &serde_json::Value) -> PyResult<Bound<'py, PyAny>> {
    use pyo3::IntoPyObjectExt;
    use serde_json::Value;
    match v {
        Value::Null => Ok(py.None().into_bound(py)),
        Value::Bool(b) => b.into_bound_py_any(py),
        Value::Number(n) => match (n.as_u64(), n.as_i64()) {
            (Some(u), _) => u.into_bound_py_any(py),
            (_, Some(i)) => i.into_bound_py_any(py),
            _ => n.as_f64().into_bound_py_any(py),
        },
        Value::String(s) => s.into_bound_py_any(py),
        Value::Array(items) => {
            let items = items
                .iter()
                .map(|x| py_of_json(py, x))
                .collect::<PyResult<Vec<_>>>()?;
            Ok(pyo3::types::PyTuple::new(py, items)?.into_any())
        }
        Value::Object(fields) => {
            let d = PyDict::new(py);
            for (k, x) in fields {
                d.set_item(k, py_of_json(py, x)?)?;
            }
            Ok(d.into_any())
        }
    }
}

fn box_of(r: rectilis_geom::Rect) -> Box4 {
    (r.min.x, r.min.y, r.max.x, r.max.y)
}

/// The exception for a failure, carrying what every surface carries: `code`, one row of the
/// engine's one table; `exit_code`, the number the command line exits with for it; and `limit`,
/// a dictionary when the failure is a limit and `None` otherwise.
///
/// Anything the engine refuses is a `ValueError`, except a file it could not read, which is an
/// `OSError`: a caller that mistyped a path and a caller that asked for something impossible
/// want different `except` clauses.
fn fail(code: ErrorCode, message: impl Into<String>, limit: Option<Limit>) -> PyErr {
    raise(code == ErrorCode::Io, code, message.into(), limit)
}

/// The exception for a failure of a call that has only ever raised `ValueError`, whatever went
/// wrong, so that a caller's `except ValueError` still catches a read that failed part way.
fn fail_value(code: ErrorCode, message: impl Into<String>, limit: Option<Limit>) -> PyErr {
    raise(false, code, message.into(), limit)
}

/// The only place an exception of this module is made, so none leaves without a code.
fn raise(os_error: bool, code: ErrorCode, message: String, limit: Option<Limit>) -> PyErr {
    let err = if os_error {
        PyIOError::new_err(message)
    } else {
        PyValueError::new_err(message)
    };
    Python::attach(|py| {
        let value = err.value(py);
        let described = (|| {
            value.setattr("code", code.as_str())?;
            value.setattr("exit_code", code.class().exit_code())?;
            let Some(limit) = limit else {
                return value.setattr("limit", py.None());
            };
            let d = PyDict::new(py);
            d.set_item("name", limit.name)?;
            d.set_item("limit", limit.limit)?;
            if let Some(need) = limit.need {
                d.set_item("need", need)?;
                d.set_item("need_at_least", limit.need_at_least)?;
            }
            if let Some(suggested) = limit.suggested {
                d.set_item("suggested", suggested)?;
            }
            value.setattr("limit", d)
        })();
        // Setting an attribute on a new exception fails only when memory has run out, and that
        // is the failure worth raising then.
        match described {
            Ok(()) => err,
            Err(e) => e,
        }
    })
}

/// A request that is wrong in a way only its message can say.
fn invalid(message: impl Into<String>) -> PyErr {
    fail(ErrorCode::InvalidArgument, message, None)
}

fn rounded_answer(message: String) -> PyErr {
    fail(ErrorCode::RoundedPlacement, message, None)
}

fn refuse(e: &rectilis_index::IndexError) -> PyErr {
    fail(e.code(), e.to_string(), e.limit())
}

fn polygons_of(polygons: Vec<Points>) -> Vec<rectilis_geom::Polygon> {
    polygons
        .into_iter()
        .map(|points| rectilis_geom::Polygon {
            points: points
                .into_iter()
                .map(|(x, y)| rectilis_geom::Point::new(x, y))
                .collect(),
        })
        .collect()
}

/// The boolean engine refuses geometry that is not rectilinear, and says which polygon.
/// A property as a dict of `name` and `values`: a real is a `float`, an integer an `int`, text a
/// `str` and anything else `bytes`.
fn property_dict(py: Python<'_>, p: &Property) -> PyResult<Py<PyDict>> {
    let d = PyDict::new(py);
    d.set_item("name", &p.name)?;
    let values = PyList::empty(py);
    for v in &p.values {
        match v {
            PropertyValue::Real(r) => values.append(r)?,
            PropertyValue::UInt(n) => values.append(n)?,
            PropertyValue::SInt(n) => values.append(n)?,
            PropertyValue::String(s) => values.append(s)?,
            PropertyValue::Bytes(b) => values.append(PyBytes::new(py, b))?,
        }
    }
    d.set_item("values", values)?;
    Ok(d.unbind())
}

fn property_dicts(py: Python<'_>, list: &[Property]) -> PyResult<Vec<Py<PyDict>>> {
    list.iter().map(|p| property_dict(py, p)).collect()
}

fn refuse_chunk(e: &ChunkError) -> PyErr {
    match e {
        ChunkError::Index(e) => refuse(e),
        // Said in Python's own words rather than by appending to the engine's, which names the
        // Rust call: the engine can answer this and only the walk in squares cannot, so a caller
        // needs the route and not just the refusal.
        ChunkError::Rounded => fail(
            e.code(),
            "a cell under this one is placed so the engine cannot put its geometry on the database \
             grid exactly - a turn that is not a quarter of a circle, a magnification that is not \
             whole, or a displacement that is not whole - so it rounds, and a walk in squares could \
             drop a polygon silently; use `polygons` for this cell, which asks for the whole region \
             in one query",
            None,
        ),
    }
}

/// A check that could not answer. Which exception it earns follows the other surfaces: geometry
/// this engine cannot take and a rule that cannot measure anything are both the caller's numbers,
/// so both are `ValueError`; a read that failed is the file's, so it keeps the index's own mapping.
fn refuse_check(e: CheckError) -> PyErr {
    match e {
        CheckError::Query(e)
        | CheckError::Walk {
            error: WalkError::Query(e),
            ..
        } => refuse(&e),
        other => fail(other.code(), other.to_string(), None),
    }
}

fn refuse_view(e: &ViewError) -> PyErr {
    fail(e.code(), e.to_string(), None)
}

fn refuse_locate(e: &LocateError) -> PyErr {
    fail(e.code(), e.to_string(), e.limit())
}

fn refuse_geometry(e: &rectilis_geom::BooleanError) -> PyErr {
    fail(
        boolean_code(e),
        format!("{e}; the engine takes rectilinear geometry only"),
        None,
    )
}

fn refuse_angle(e: &rectilis_geom::BooleanError) -> PyErr {
    fail(
        boolean_code(e),
        format!("{e}; the octilinear engine takes edges at multiples of forty-five degrees only"),
        None,
    )
}

/// An area of the plane whose edges may be at forty-five degrees, which `Region` cannot hold.
///
/// Held as trapezoids with vertical sides, and measured in halves and eighths rather than whole
/// units, which is what keeps it exact: a vertex where two diagonal edges cross sits at a half
/// database unit, and no whole-unit answer could place it. Area is in eighths of a square unit,
/// the outline is in halves, and the perimeter is a pair because one number cannot hold
/// `a + b * sqrt(2)`.
///
///     >>> diamond = [(10, 0), (0, 10), (-10, 0), (0, -10)]
///     >>> rectilis.boolean_oct([diamond], [], "or").area_eighths
///     1600
#[pyclass(module = "rectilis", name = "OctRegion", frozen)]
struct PyOctRegion {
    inner: OctRegion,
}

#[pymethods]
impl PyOctRegion {
    /// The area it covers, in **eighths** of a square database unit, exactly.
    #[getter]
    fn area_eighths(&self) -> u128 {
        self.inner.area_eighths()
    }

    /// True when it covers nothing.
    #[getter]
    fn is_empty(&self) -> bool {
        self.inner.is_empty()
    }

    /// The length of its boundary as `(orthogonal, diagonal)`, in **half** database units.
    ///
    /// Two numbers because one cannot hold it: the length is `orthogonal + diagonal * sqrt(2)`,
    /// and since 1 and the square root of two are linearly independent over the rationals the
    /// pair is unique and nothing is lost by keeping it apart.
    #[getter]
    fn perimeter(&self) -> (u128, u128) {
        let p = self.inner.perimeter();
        (p.orthogonal, p.diagonal)
    }

    /// The boundary length as one number, in half database units. The only approximation here,
    /// and it has to be asked for.
    #[getter]
    fn perimeter_approximately(&self) -> f64 {
        self.inner.perimeter().approximately()
    }

    /// The trapezoids it is held as, each `(x1, x2, lo1, hi1, lo2, hi2)` in half database units:
    /// vertical sides at `x1` and `x2`, running from `lo` to `hi` on each.
    fn trapezoids(&self, py: Python<'_>) -> Vec<(i64, i64, i64, i64, i64, i64)> {
        py.detach(|| self.inner.trapezoids())
            .iter()
            .map(|t| (t.x0, t.x1, t.lo0, t.hi0, t.lo1, t.hi1))
            .collect()
    }

    /// Its connected pieces, each a region of its own. The pieces' areas add up to
    /// `area_eighths`.
    ///
    /// Connected as closed sets, as `Region.components` is: two parts meeting at a single point
    /// are one piece. A piece is not a ring - a ring is a boundary, and two diamonds meeting at
    /// their tips are one piece with two of them.
    ///
    /// Without this an octilinear check could find a violation and have no way to say how many
    /// there were.
    fn components(&self, py: Python<'_>) -> Vec<PyOctRegion> {
        py.detach(|| self.inner.components())
            .into_iter()
            .map(|inner| PyOctRegion { inner })
            .collect()
    }

    /// The box it all fits in as `(x1, y1, x2, y2)` in **half** database units, or `None` when it
    /// covers nothing.
    ///
    /// In halves because the extreme point of such a region can be where two diagonal edges
    /// cross, which is at a half unit, so a box in whole units could only be loose or wrong. A
    /// caller that needs whole units rounds it outward - down for the lower corner and up for the
    /// upper one - which keeps it a box the region fits in. Rounding inward would not.
    #[getter]
    fn bbox_halves(&self) -> Option<Box4> {
        self.inner.bbox_halves().map(box_of)
    }

    /// Every point within `by` database units of it in both axes: it summed with a box of that
    /// reach on every side.
    fn grown(&self, py: Python<'_>, by: u64) -> PyOctRegion {
        PyOctRegion {
            inner: py.detach(|| self.inner.grown(by)),
        }
    }

    /// Its points at least `by` from anything outside it, in both axes.
    fn shrunk(&self, py: Python<'_>, by: u64) -> PyOctRegion {
        PyOctRegion {
            inner: py.detach(|| self.inner.shrunk(by)),
        }
    }

    /// Shrunk by `by` and grown back: what is more than `2 * by` across in both axes comes back
    /// and what is not is gone.
    ///
    /// Not the same as "comes back unchanged". A rectangle does, because shrinking and growing a
    /// box are inverse; a diamond does not, because its tips are genuinely thinner than the rule
    /// and removing what is thin is what the rule is for.
    fn opened(&self, py: Python<'_>, by: u64) -> PyOctRegion {
        PyOctRegion {
            inner: py.detach(|| self.inner.opened(by)),
        }
    }

    /// The part of it that can hold a `width` by `width` box: what is at least `width` across in
    /// both directions.
    ///
    /// A box and not a radius: a radius takes the same amount off each side, so it can only ever
    /// express an even width and cannot say "narrower than seven". 0 or 1 is no rule.
    fn at_least_wide(&self, py: Python<'_>, width: u64) -> PyOctRegion {
        PyOctRegion {
            inner: py.detach(|| self.inner.at_least_wide(width)),
        }
    }

    /// Where it is narrower than `width`, which is the width rule: the parts a `width` by `width`
    /// box does not fit in. Empty when the rule holds everywhere.
    ///
    /// This is the rule no rectilinear engine can answer on geometry at forty-five degrees, and
    /// the answer is not a surprise once seen: a diamond is narrow at its tips however wide it is
    /// across the middle, so a width rule finds four pieces there.
    fn narrower_than(&self, py: Python<'_>, width: u64) -> PyOctRegion {
        PyOctRegion {
            inner: py.detach(|| self.inner.narrower_than(width)),
        }
    }

    /// Where the gaps inside `within` are narrower than `space`, which is the spacing rule.
    ///
    /// `within` is in **whole** database units and says where the world ends, which the rule
    /// needs: outside any shape the gap is infinite and no spacing rule can be broken there.
    ///
    /// A box past what this engine can hold doubled is clamped to it, and raises `ValueError`
    /// only when that clamp can be *seen* - when the region comes within `space - 1` of a side the
    /// clamp moved. For this rule the box *is* the universe, so a moved side would otherwise
    /// invent a gap at the new one; beyond `space - 1` the gap is wider than the rule in both the
    /// box asked about and the box used, so the whole world - which is how you say there is no
    /// edge - is answered. A box of no area asks about nothing and gives an empty region.
    fn gaps_narrower_than(
        &self,
        py: Python<'_>,
        space: u64,
        within: Box4,
    ) -> PyResult<PyOctRegion> {
        let found = py
            .detach(|| self.inner.gaps_narrower_than(space, &rect_of(within)))
            .ok_or_else(|| {
                invalid(format!(
                    "the box has a coordinate past {}, which this engine cannot hold doubled; \
                     for this rule the box is the universe, so narrowing it would invent a gap \
                     at the new edge",
                    rectilis_geom::MAX_OCT_COORD
                ))
            })?;
        Ok(PyOctRegion { inner: found })
    }

    /// Where this is not covered by `other` with `by` to spare all round, which is the enclosure
    /// rule. Empty when every part of it is that far inside `other`.
    fn not_enclosed_by(&self, py: Python<'_>, other: &PyOctRegion, by: u64) -> PyOctRegion {
        PyOctRegion {
            inner: py.detach(|| self.inner.not_enclosed_by(&other.inner, by)),
        }
    }

    /// It moved by `(dx, dy)`, which changes no area and no boundary.
    ///
    /// The transform that needs no re-sweep: a move changes no trapezoid's shape. A quarter turn
    /// makes the vertical sides horizontal, so `turned` has to hand the outlines back to the
    /// engine; it does, and it is exact.
    ///
    /// Raises `ValueError` when the move would carry the region past what this engine can hold
    /// doubled. This is the one call that could manufacture geometry the engine refuses to be
    /// given, and clamping would put it somewhere it is not.
    fn translated(&self, py: Python<'_>, dx: i64, dy: i64) -> PyResult<PyOctRegion> {
        let moved = py
            .detach(|| self.inner.translated(rectilis_geom::Point::new(dx, dy)))
            .ok_or_else(|| {
                invalid(format!(
                    "moving the region by ({dx}, {dy}) would carry it past {}, which this engine \
                     cannot hold doubled",
                    rectilis_geom::MAX_OCT_COORD
                ))
            })?;
        Ok(PyOctRegion { inner: moved })
    }

    /// It turned anticlockwise by `degrees`, which must be a multiple of 90.
    ///
    /// Exact, and not by luck: a quarter turn carries a forty-five degree edge onto a forty-five
    /// degree edge and a half unit onto a half unit. It is also not a relabelling of the
    /// trapezoids - a decomposition into trapezoids with *vertical* sides is not one when the
    /// sides are horizontal - so the outlines go back through the engine and come out decomposed
    /// again.
    ///
    /// `ValueError` for anything else: an eighth of a turn would take a region off the grid, and
    /// the nearest region to it is not it.
    fn turned(&self, py: Python<'_>, degrees: f64) -> PyResult<PyOctRegion> {
        self.transformed_by(
            py,
            Transform {
                rotation_deg: degrees,
                ..Transform::IDENTITY
            },
        )
    }

    /// It turned over about the x axis.
    fn mirrored(&self, py: Python<'_>) -> PyResult<PyOctRegion> {
        self.transformed_by(
            py,
            Transform {
                mirror_x: true,
                ..Transform::IDENTITY
            },
        )
    }

    /// It scaled by a whole number of one or more. `ValueError` for anything else, which would
    /// take it off the grid - a half would put a vertex that sits on a half unit onto a quarter
    /// of one.
    ///
    /// `ValueError` too when the scaling would carry it past what the engine can hold doubled,
    /// for the reason `translated` gives: a region past that bound makes the next operation report
    /// a wrong area without failing.
    fn scaled(&self, py: Python<'_>, by: u64) -> PyResult<PyOctRegion> {
        self.transformed_by(
            py,
            Transform {
                magnification: by as f64,
                ..Transform::IDENTITY
            },
        )
    }

    /// This region with `other` taken out of it.
    fn without(&self, py: Python<'_>, other: &PyOctRegion) -> PyOctRegion {
        PyOctRegion {
            inner: py.detach(|| self.inner.without(&other.inner)),
        }
    }

    /// The part of it inside `box4`, whose coordinates are **whole** database units.
    ///
    /// The box is in whole units and what comes back is held in halves, as every octilinear
    /// region is. This is the cut a region walked in pieces needs: an answer computed over a
    /// window and then cut back to the piece it was asked about.
    fn clipped(&self, py: Python<'_>, box4: Box4) -> PyOctRegion {
        PyOctRegion {
            inner: py.detach(|| self.inner.clipped(&rect_of(box4))),
        }
    }

    /// Its outline as closed rings, each a list of `(x, y)` in **half** database units.
    ///
    /// Anticlockwise for an outer boundary and clockwise for a hole, so twice the signed areas of
    /// the rings add up to `area_eighths`. No point sits where the boundary runs straight.
    fn rings(&self, py: Python<'_>) -> Vec<Points> {
        py.detach(|| self.inner.rings())
            .into_iter()
            .map(|p| p.points.into_iter().map(|q| (q.x, q.y)).collect())
            .collect()
    }

    /// It put onto the **whole-unit** grid, as a list of parts, each a list of `(x, y)`.
    ///
    /// `how` is `"outward"` for a superset or `"inward"` for a subset. For writing the region to a
    /// file: a file's coordinates are integers in its own database unit and a vertex of this region
    /// can sit on a half unit, so a file either moves such a vertex or does not hold the region.
    /// Write **both** and the exact region is between them; where the region is already on whole
    /// units the two are the same list.
    ///
    ///     >>> d = rectilis.boolean_oct([[(10, 0), (0, 10), (-10, 0), (0, -10)]], [], "or")
    ///     >>> d.rounded("outward") == d.rounded("inward")
    ///     True
    ///
    /// Parts and not a merged outline, and the outward ones **overlap** where they grew into each
    /// other, so take their union and not their sum. Every slope survives the rounding, so what you
    /// write is still octilinear and `boolean_oct` reads it back.
    ///
    /// `ValueError` for any other word, rather than a guess at which direction was meant.
    fn rounded(&self, py: Python<'_>, how: &str) -> PyResult<Vec<Points>> {
        let how = match how {
            "outward" => rectilis_geom::Rounding::Outward,
            "inward" => rectilis_geom::Rounding::Inward,
            other => {
                return Err(invalid(format!(
                    "rounding is \"outward\" or \"inward\", not {other:?}"
                )));
            }
        };
        Ok(py
            .detach(|| self.inner.rounded(how))
            .into_iter()
            .map(|p| p.points.into_iter().map(|q| (q.x, q.y)).collect())
            .collect())
    }
}

/// An area of the plane: what a boolean operation or a merge comes to.
///
/// Held as rectangles that tile the area without overlapping, so its area and perimeter are exact
/// integers however it was arrived at. `rings` is how it becomes shapes again.
///
///     >>> pad = rectilis.merge([[(0, 0), (100, 0), (100, 100), (0, 100)]])
///     >>> pad.area
///     10000
#[pyclass(module = "rectilis", name = "Region", frozen)]
struct PyRegion {
    inner: Region,
}

impl PyRegion {
    fn of(inner: Region) -> Self {
        PyRegion { inner }
    }
}

#[pymethods]
impl PyRegion {
    /// The area it covers, in square database units, exactly.
    #[getter]
    fn area(&self) -> u128 {
        self.inner.area()
    }

    /// The length of its boundary, holes included. Not the sum of its rectangles' perimeters:
    /// where two of them abut, the edge they share is inside the region.
    #[getter]
    fn perimeter(&self) -> u128 {
        self.inner.perimeter()
    }

    /// True when it covers nothing.
    #[getter]
    fn is_empty(&self) -> bool {
        self.inner.is_empty()
    }

    /// The box it all fits in as `(x1, y1, x2, y2)`, or `None` when it is empty.
    #[getter]
    fn bbox(&self) -> Option<Box4> {
        self.inner.bbox().map(box_of)
    }

    /// The disjoint rectangles it is held as, each `(x1, y1, x2, y2)`, in column-major order.
    fn rects(&self) -> Vec<Box4> {
        self.inner.rects().iter().copied().map(box_of).collect()
    }

    /// Its outline as closed rings, each a list of `(x, y)`.
    ///
    /// Anticlockwise for an outer boundary and clockwise for a hole, so the signed areas of the
    /// rings add up to `area`. No point sits where the boundary runs straight.
    fn rings(&self, py: Python<'_>) -> Vec<Points> {
        py.detach(|| self.inner.rings())
            .into_iter()
            .map(|p| p.points.into_iter().map(|q| (q.x, q.y)).collect())
            .collect()
    }

    /// Its connected pieces, each a region of its own. The pieces' areas add up to `area`.
    ///
    /// This is what turns a rule's answer into a count of violations. A region is held as
    /// rectangles that tile an area, which says nothing about how many separate pieces there
    /// are, so a report that numbered the rectangles would turn one too-narrow channel into two
    /// or three findings and give an engineer no way to tell that from two or three real ones.
    ///
    /// Connected as closed sets: two parts meeting at a single corner are one piece, though
    /// `rings` gives each part a ring of its own.
    fn components(&self, py: Python<'_>) -> Vec<PyRegion> {
        py.detach(|| self.inner.components())
            .into_iter()
            .map(|inner| PyRegion { inner })
            .collect()
    }

    /// Every point within `by` of it: each rectangle grown on all four sides, unioned, so two
    /// parts closer than twice `by` become one.
    fn grown(&self, py: Python<'_>, by: u64) -> PyRegion {
        PyRegion::of(py.detach(|| self.inner.grown(by)))
    }

    /// The points at least `by` from anything outside it. What survives is what is more than
    /// twice `by` across; a part exactly that wide goes with the rest.
    fn shrunk(&self, py: Python<'_>, by: u64) -> PyRegion {
        PyRegion::of(py.detach(|| self.inner.shrunk(by)))
    }

    /// `shrunk` then `grown` by the same amount: what is more than twice `by` across comes back
    /// whole and what is thinner is gone. This is how a sliver is told from a shape.
    fn opened(&self, py: Python<'_>, by: u64) -> PyRegion {
        PyRegion::of(py.detach(|| self.inner.opened(by)))
    }

    /// The part that can hold a `width` by `width` box: what is at least that wide in both
    /// directions, with everything narrower gone and everything wide enough returned as it was.
    fn at_least_wide(&self, py: Python<'_>, width: u64) -> PyRegion {
        PyRegion::of(py.detach(|| self.inner.at_least_wide(width)))
    }

    /// Where it is narrower than `width`, which is the width rule. Empty when the rule holds.
    fn narrower_than(&self, py: Python<'_>, width: u64) -> PyRegion {
        PyRegion::of(py.detach(|| self.inner.narrower_than(width)))
    }

    /// Where the gaps inside `within` are narrower than `space`, which is the spacing rule.
    ///
    /// A gap is part of what the region does not cover, so this needs to be told where the world
    /// ends: outside any shape the gap is infinite and no spacing rule can be broken there.
    /// `within` is `(x1, y1, x2, y2)`.
    fn gaps_narrower_than(&self, py: Python<'_>, space: u64, within: Box4) -> PyRegion {
        PyRegion::of(py.detach(|| self.inner.gaps_narrower_than(space, rect_of(within))))
    }

    /// Where this region is not covered by `other` with `by` to spare all round, which is the
    /// enclosure rule.
    fn not_enclosed_by(&self, py: Python<'_>, other: &PyRegion, by: u64) -> PyRegion {
        PyRegion::of(py.detach(|| self.inner.not_enclosed_by(&other.inner, by)))
    }

    /// This region with `other` taken out of it.
    fn without(&self, py: Python<'_>, other: &PyRegion) -> PyRegion {
        PyRegion::of(py.detach(|| self.inner.without(&other.inner)))
    }

    /// The parts of this region that `other` also covers.
    fn intersected(&self, py: Python<'_>, other: &PyRegion) -> PyRegion {
        PyRegion::of(py.detach(|| self.inner.intersected(&other.inner)))
    }

    /// The pieces of this region that touch or overlap `other`, each returned whole.
    ///
    /// This is how a derived layer is made: the contacts that land on a pad, the tracks that
    /// leave their well. An intersection answers with the overlap; this answers with the piece.
    /// Touching counts, including at a single corner.
    fn interacting(&self, py: Python<'_>, other: &PyRegion) -> PyRegion {
        PyRegion::of(py.detach(|| self.inner.interacting(&other.inner)))
    }

    /// The pieces of this region that do not touch or overlap `other`.
    fn not_interacting(&self, py: Python<'_>, other: &PyRegion) -> PyRegion {
        PyRegion::of(py.detach(|| self.inner.not_interacting(&other.inner)))
    }

    /// The pieces of this region that share area with `other`, each returned whole. A piece that
    /// only meets it along an edge or at a corner is not one.
    fn overlapping(&self, py: Python<'_>, other: &PyRegion) -> PyRegion {
        PyRegion::of(py.detach(|| self.inner.overlapping(&other.inner)))
    }

    /// The pieces of this region that share no area with `other`.
    fn not_overlapping(&self, py: Python<'_>, other: &PyRegion) -> PyRegion {
        PyRegion::of(py.detach(|| self.inner.not_overlapping(&other.inner)))
    }

    /// The pieces of this region that lie entirely within `other`, each returned whole. A piece
    /// covered everywhere but one square unit is not one.
    fn inside(&self, py: Python<'_>, other: &PyRegion) -> PyRegion {
        PyRegion::of(py.detach(|| self.inner.inside(&other.inner)))
    }

    /// The pieces of this region that `other` does not cover entirely.
    fn not_inside(&self, py: Python<'_>, other: &PyRegion) -> PyRegion {
        PyRegion::of(py.detach(|| self.inner.not_inside(&other.inner)))
    }

    /// The part of it inside `box4`.
    fn clipped(&self, py: Python<'_>, box4: Box4) -> PyRegion {
        PyRegion::of(py.detach(|| self.inner.clipped(&rect_of(box4))))
    }

    /// It moved by `(dx, dy)`, which changes no area and no boundary.
    fn translated(&self, py: Python<'_>, dx: i64, dy: i64) -> PyRegion {
        PyRegion::of(py.detach(|| self.inner.translated(rectilis_geom::Point::new(dx, dy))))
    }

    /// It turned anticlockwise by `degrees`, which must be a multiple of 90.
    ///
    /// `ValueError` otherwise: a quarter of a turn is a region and an eighth is a diamond, and
    /// the nearest region to a diamond is not the diamond.
    fn turned(&self, py: Python<'_>, degrees: f64) -> PyResult<PyRegion> {
        self.transformed(
            py,
            Transform {
                rotation_deg: degrees,
                ..Transform::IDENTITY
            },
        )
    }

    /// It turned over about the x axis.
    fn mirrored(&self, py: Python<'_>) -> PyResult<PyRegion> {
        self.transformed(
            py,
            Transform {
                mirror_x: true,
                ..Transform::IDENTITY
            },
        )
    }

    /// It scaled by a whole number of one or more. `ValueError` for anything else, which would
    /// take it off the grid.
    fn scaled(&self, py: Python<'_>, by: u64) -> PyResult<PyRegion> {
        self.transformed(
            py,
            Transform {
                magnification: by as f64,
                ..Transform::IDENTITY
            },
        )
    }

    fn __repr__(&self) -> String {
        format!(
            "Region(area={}, rects={})",
            self.inner.area(),
            self.inner.rects().len()
        )
    }
}

impl PyOctRegion {
    /// The shared refusal: a transform an octilinear region cannot hold exactly, or one that
    /// would carry it out of the engine's range.
    fn transformed_by(&self, py: Python<'_>, t: Transform) -> PyResult<PyOctRegion> {
        py.detach(|| self.inner.transformed(&t))
            .map(|inner| PyOctRegion { inner })
            .ok_or_else(|| {
                invalid(
                    "an octilinear region can only be turned by a right angle, mirrored, scaled \
                     by a whole number of one or more and moved by whole units, and the result \
                     must stay inside what the engine can hold doubled",
                )
            })
    }
}

impl PyRegion {
    /// The shared refusal: a transform a region cannot hold exactly.
    fn transformed(&self, py: Python<'_>, t: Transform) -> PyResult<PyRegion> {
        py.detach(|| self.inner.transformed(&t))
            .map(PyRegion::of)
            .ok_or_else(|| {
                invalid(
                    "a region can only be turned by a right angle, mirrored, scaled by a whole \
                 number and moved by whole units; anything else would take it off the axes or \
                 off the grid",
                )
            })
    }
}

/// The union of some polygons: one layer merged into the area it covers.
///
/// Each polygon is a list of `(x, y)`. Overlaps count once, which is what makes this a merge and
/// not a sum.
///
///     >>> rectilis.merge([[(0, 0), (10, 0), (10, 10), (0, 10)]]).area
///     100
#[pyfunction]
fn merge(py: Python<'_>, polygons: Vec<Points>) -> PyResult<PyRegion> {
    py.detach(|| merge_polygons(&polygons_of(polygons)))
        .map(PyRegion::of)
        .map_err(|e| refuse_geometry(&e))
}

/// `a op b`, where `op` is `"and"`, `"or"`, `"not"` or `"xor"` and each operand is the union of
/// its polygons - which is what a layer of a layout means.
///
///     >>> a = [[(0, 0), (100, 0), (100, 100), (0, 100)]]
///     >>> b = [[(50, 0), (150, 0), (150, 100), (50, 100)]]
///     >>> rectilis.boolean(a, b, "xor").area
///     10000
#[pyfunction]
#[pyo3(name = "boolean")]
fn boolean_py(py: Python<'_>, a: Vec<Points>, b: Vec<Points>, op: &str) -> PyResult<PyRegion> {
    let op = operation_of(op)?;
    py.detach(|| boolean(&polygons_of(a), &polygons_of(b), op))
        .map(PyRegion::of)
        .map_err(|e| refuse_geometry(&e))
}

fn operation_of(op: &str) -> PyResult<BoolOp> {
    match op {
        "and" => Ok(BoolOp::And),
        "or" => Ok(BoolOp::Or),
        "not" => Ok(BoolOp::Not),
        "xor" => Ok(BoolOp::Xor),
        other => Err(invalid(format!(
            "{other:?} is nonsense; the operations are \"and\", \"or\", \"not\" and \"xor\""
        ))),
    }
}

/// `a op b` on operands whose edges are at multiples of forty-five degrees, which `boolean`
/// refuses.
///
/// The answer is an `OctRegion`, measured in eighths and halves rather than whole units, because
/// a vertex where two diagonal edges cross is at a half database unit. An edge at any other angle
/// is refused: that is curvilinear data and a separate problem.
///
///     >>> diamond = [(10, 0), (0, 10), (-10, 0), (0, -10)]
///     >>> rectilis.boolean_oct([diamond], [diamond], "and").area_eighths
///     1600
#[pyfunction]
#[pyo3(name = "boolean_oct")]
fn boolean_oct_py(
    py: Python<'_>,
    a: Vec<Points>,
    b: Vec<Points>,
    op: &str,
) -> PyResult<PyOctRegion> {
    let op = operation_of(op)?;
    py.detach(|| boolean_oct(&polygons_of(a), &polygons_of(b), op))
        .map(|inner| PyOctRegion { inner })
        .map_err(|e| refuse_angle(&e))
}

/// Run a recipe: read layouts, merge them, flatten, rename, map layers, transform, prune or clip
/// them, and write one layout. This is the call that writes a layout from a script.
///
/// `recipe` is the recipe as a `dict` or as JSON text, the document `rectilis apply` reads from a
/// file (`docs/recipe.md`): `inputs`, `ops` and `output`. Relative paths are taken from the working
/// folder. Each input's index is opened, or built when there is none or it is stale, as `Index`
/// does; `memory_budget` bounds that as it does there.
///
/// The answer is the report the command line prints: the output's `cells`, `shapes`, `texts` and
/// `instances`, its `format` and `dbu`, each input with the `scale` its coordinates took, the
/// cells `merged` into one of the same content and `renamed` because another input defined their
/// name, and what was `dropped`. A recipe that cannot be run is `ValueError` before anything is
/// written; an output that would replace an input, or a layout the recipe does not let it
/// replace, is refused as `invalid_argument`.
///
///     >>> rectilis.apply({
///     ...     "inputs": [{"path": "chip.gds"}],
///     ...     "ops": [{"op": "rename_cells", "prefix": "A_"}],
///     ...     "output": {"path": "chip-a.oas"},
///     ... })["cells"] > 0
///     True
#[pyfunction]
#[pyo3(name = "apply", signature = (recipe, memory_budget = None))]
fn apply_py<'py>(
    py: Python<'py>,
    recipe: &Bound<'py, PyAny>,
    memory_budget: Option<u64>,
) -> PyResult<Bound<'py, PyAny>> {
    let text: String = if let Ok(text) = recipe.extract::<String>() {
        text
    } else {
        py.import("json")?
            .call_method1("dumps", (recipe,))
            .map_err(|e| invalid(format!("the recipe cannot be written as JSON: {e}")))?
            .extract()?
    };
    let refuse_op = |e: OpError| fail(e.code, e.message, e.limit);
    let recipe = Recipe::parse(&text).map_err(refuse_op)?;
    let mut options = IndexOptions::default();
    if let Some(budget) = memory_budget {
        options = options.with_memory_budget(budget).map_err(|e| refuse(&e))?;
    }
    let report = py
        .detach(|| {
            let opened = open_inputs(&recipe, &options, &|_| Ok(None), &mut |_| {})?;
            let indexes: Vec<&Inner> = opened.iter().map(|(index, _)| index).collect();
            apply(&recipe, &indexes)
        })
        .map_err(refuse_op)?;
    py_of_json(py, &report.to_json())
}

/// What an edit between two runs of the checks fixed, broke and left alone.
///
/// `before` and `after` are findings as `Index.check` reports them - a list of dicts, each with a
/// `rule` and its `rings` - earlier run first. The answer is one dict per **place** in the design
/// and never one per row of either list:
///
/// * `rule`, which both runs share at that place: one breaking two rules is two places.
/// * `change`: `"new"`, `"fixed"`, `"changed"` or `"unchanged"`.
/// * `before` and `after`: which findings of each list are there, as positions in it.
///
/// A row join cannot answer this. A checker numbers its findings per run, and the numbers move
/// when anything moves, so there is no identity in this field to join two runs on. Two findings
/// are the same place when they are of the same rule and their geometry overlaps - by area, so
/// that two violations sharing only an edge stay two places - and a place is therefore a
/// connected group of what overlaps what rather than a pair: an edit can split one violation into
/// two or join two into one, and then the runs do not agree on how many a place holds.
///
/// `tolerance` is how far a violation may have moved and still count as the same place, in
/// database units, for a design whose cells shifted. It is spent once rather than once on each
/// side, and it decides what *matches* and never what counts as unchanged: a place matched only
/// because of it is `"changed"`, the geometry not being the same.
///
///     >>> before = layout.check(top, space=[(1, 0, 50)])["findings"]
///     >>> after = edited.check(top, space=[(1, 0, 50)])["findings"]
///     >>> sum(1 for place in rectilis.compare(before, after) if place["change"] == "new")
///     0
///
/// `rectilis compare` on the command line is this from two files that `check --findings` wrote. The
/// file names a finding's geometry `piece` where this call names it `rings`, as `check` does, so a
/// row read from one of those files is given as `{"rule": row["rule"], "rings": row["piece"]}`.
#[pyfunction]
#[pyo3(name = "compare", signature = (before, after, tolerance = 0))]
fn compare_py(
    py: Python<'_>,
    before: &Bound<'_, PyAny>,
    after: &Bound<'_, PyAny>,
    tolerance: u64,
) -> PyResult<Vec<Py<PyDict>>> {
    let earlier = findings_given(before, "before")?;
    let later = findings_given(after, "after")?;
    // Detached: the comparison is geometry over however many findings the two runs hold, and a
    // run of tens of thousands of them is ordinary rather than extreme.
    let places = py
        .detach(|| compare(&earlier, &later, tolerance))
        .map_err(|e| refuse_geometry(&e))?;

    let mut out = Vec::with_capacity(places.len());
    for place in &places {
        let row = PyDict::new(py);
        row.set_item("rule", &place.rule)?;
        row.set_item("change", place.change.name())?;
        row.set_item("before", &place.before)?;
        row.set_item("after", &place.after)?;
        out.push(row.unbind());
    }
    Ok(out)
}

/// One run's findings, as the dicts `Index.check` reports.
///
/// Only the rule and the rings are read: a dict `check` returned goes straight back in, with the
/// area, the boundary and the box it also carries left alone. A row from a findings *file* names
/// the geometry `piece`, so the error says that rather than only that `rings` is missing - the two
/// names are for the same thing and a caller meeting one of them should not have to guess.
fn findings_given(rows: &Bound<'_, PyAny>, whose: &str) -> PyResult<Vec<Finding>> {
    let mut out = Vec::new();
    for (i, row) in rows.try_iter()?.enumerate() {
        let row = row?;
        let rule: String = row
            .get_item("rule")
            .map_err(|_| invalid(format!("{whose}[{i}] has no \"rule\": a finding is of one")))?
            .extract()?;
        let rings = row.get_item("rings").map_err(|_| {
            if row.get_item("piece").is_ok() {
                invalid(format!(
                    "{whose}[{i}] names its geometry \"piece\", which is what a findings file \
                     written by `rectilis check --findings` calls it; this call takes the findings \
                     `check` returns, whose key is \"rings\""
                ))
            } else {
                invalid(format!(
                    "{whose}[{i}] has no \"rings\": a finding is a piece of the design"
                ))
            }
        })?;
        out.push(Finding::new(rule, polygons_of(rings.extract()?)));
    }
    Ok(out)
}

/// An indexed layout file.
///
/// Opening one builds its index if there is none beside the file or it is stale, which is the
/// slow part and happens once; every call after it starts in moments.
///
///     >>> layout = rectilis.Index("chip.oas")
///     >>> layout.cell_count > 0
///     True
#[pyclass(module = "rectilis", name = "Index", frozen)]
struct PyIndex {
    inner: Inner,
    path: PathBuf,
    /// What a go-to's queries are sized within.
    memory_budget: u64,
}

#[pymethods]
impl PyIndex {
    /// Open `path`, building its index first if there is none or it is stale.
    ///
    /// `index_path` puts the index somewhere other than beside the layout; with none, the
    /// environment variable `RECTILIS_INDEX_DIR`, an absolute path, keeps every index in that
    /// directory and writes nothing beside a layout. `memory_budget` is in bytes and bounds what a
    /// build and a query may hold; the default is 2 GiB, and less than 64 MiB is `ValueError`
    /// (`memory_budget_too_small`), as it is on the command line and in C.
    #[new]
    #[pyo3(signature = (path, index_path = None, memory_budget = None))]
    fn new(
        py: Python<'_>,
        path: PathBuf,
        index_path: Option<PathBuf>,
        memory_budget: Option<u64>,
    ) -> PyResult<Self> {
        let mut options = IndexOptions::default();
        if let Some(budget) = memory_budget {
            options = options.with_memory_budget(budget).map_err(|e| refuse(&e))?;
        }
        let (inner, _report) = py
            .detach(|| open_or_build(&path, index_path.as_deref(), &options, &mut |_| {}))
            .map_err(|e| refuse(&e))?;
        Ok(PyIndex {
            inner,
            path,
            memory_budget: options.memory_budget,
        })
    }

    /// The path of the layout this index is of.
    #[getter]
    fn path(&self) -> PathBuf {
        self.path.clone()
    }

    /// Cells the index holds.
    #[getter]
    fn cell_count(&self) -> u32 {
        self.inner.cell_count()
    }

    /// `"gdsii"` or `"oasis"`.
    #[getter]
    fn format(&self) -> &'static str {
        match self.inner.header().kind {
            rectilis_index::format::SourceKind::Gds => "gdsii",
            _ => "oasis",
        }
    }

    /// Metres per database unit: the physical size of one coordinate step.
    #[getter]
    fn meters_per_dbu(&self) -> f64 {
        self.inner.header().meters_per_dbu
    }

    /// User units per database unit, as the file declares them.
    #[getter]
    fn user_units_per_dbu(&self) -> f64 {
        self.inner.header().user_units_per_dbu
    }

    /// Every layer and texttype any cell uses, as `(layer, datatype)`, ascending.
    ///
    /// Everything else here takes a layer and a datatype, so without this a caller has no way to
    /// find out what to pass and has to run the command line to learn it - which is the one thing
    /// a library is for avoiding.
    ///
    ///     >>> for layer, datatype in layout.layers():
    ///     ...     layout.merged(top, layer, datatype).area
    fn layers(&self) -> PyResult<Vec<(u64, u64)>> {
        self.inner
            .layers()
            .map(|ks| ks.into_iter().map(|k| (k.layer, k.datatype)).collect())
            .map_err(|e| refuse(&e))
    }

    /// What the file calls its layers: one dict per OASIS LAYERNAME record (19), with `name`, the
    /// inclusive `layers` and `datatypes` ranges it covers, and `text`.
    ///
    /// Empty for GDSII, which carries no layer names, and for an OASIS file with none - an empty
    /// list is the answer and not a failure.
    ///
    /// `text` is not decoration. A LAYERNAME record says whether its ranges are a layer and
    /// datatype or a **textlayer and texttype**, so a caller that ignored it would map a label's
    /// name onto geometry and read an empty layer.
    fn layer_names(&self, py: Python<'_>) -> PyResult<Vec<Py<PyDict>>> {
        let entries = self.inner.layer_names().map_err(|e| refuse(&e))?;
        entries
            .into_iter()
            .map(|e| {
                let d = PyDict::new(py);
                d.set_item("name", e.name)?;
                d.set_item("layers", (*e.layers.start(), *e.layers.end()))?;
                d.set_item("datatypes", (*e.datatypes.start(), *e.datatypes.end()))?;
                d.set_item("text", e.text)?;
                Ok(d.unbind())
            })
            .collect()
    }

    /// What the file calls this layer, or `None` when it names nothing that covers it.
    ///
    /// `text` picks which table to look in: the geometry names by default, the text names when it
    /// is set. The first record covering the key wins, which is what the format's own ordering
    /// means.
    #[pyo3(signature = (layer, datatype, text = false))]
    fn layer_name(&self, layer: u64, datatype: u64, text: bool) -> PyResult<Option<String>> {
        self.inner
            .layer_name(rectilis_index::model::LayerKey { layer, datatype }, text)
            .map_err(|e| refuse(&e))
    }

    /// The properties of `cell`: a dict of `cell`, the cell's own, and `elements`, a list of
    /// `(element, properties)` for each of its shapes, texts and instances that has any, where
    /// `element` is its place among the cell's elements in the order the file holds them. Each
    /// property is a dict of `name` and `values`.
    ///
    /// A GDSII property is named `S_GDS_PROPERTY`, as OASIS names one, with the attribute number
    /// and the value's bytes as its two values, so a script reads either format's the same way.
    fn properties(&self, py: Python<'_>, cell: u32) -> PyResult<Py<PyDict>> {
        let p = self
            .inner
            .properties(CellId(cell))
            .map_err(|e| refuse(&e))?;
        let d = PyDict::new(py);
        d.set_item("cell", property_dicts(py, &p.cell)?)?;
        let elements = p
            .elements
            .iter()
            .map(|(r, list)| Ok((r.0, property_dicts(py, list)?)))
            .collect::<PyResult<Vec<_>>>()?;
        d.set_item("elements", elements)?;
        Ok(d.unbind())
    }

    /// The file's own properties, each a dict of `name` and `values`. Empty for GDSII, which
    /// has none.
    fn file_properties(&self, py: Python<'_>) -> PyResult<Vec<Py<PyDict>>> {
        let list = self.inner.file_properties().map_err(|e| refuse(&e))?;
        property_dicts(py, &list)
    }

    /// How many properties the file holds in all: its own, every cell's and every element's.
    fn property_count(&self) -> u64 {
        self.inner.property_count()
    }

    /// The text labels of `cell`, each a dict of `layer`, `datatype`, `text` and `at`.
    ///
    /// A label is how a layout says what a net or a pin is called, so a script that reads the
    /// geometry and not the names can describe a shape without being able to say what it is.
    /// `region` bounds what is read, as it does for `polygons`.
    #[pyo3(signature = (cell, region = None))]
    fn labels(&self, py: Python<'_>, cell: u32, region: Option<Box4>) -> PyResult<Vec<Py<PyDict>>> {
        let query = Query {
            region: region.map(rect_of),
            layers: LayerFilter::All,
            form: ResultForm::Flat,
            texts: true,
            ..Query::flat(CellId(cell))
        };
        let hits = py.detach(|| {
            let mut hits = Vec::new();
            self.inner
                .query(
                    &query,
                    &QueryOptions::within_for(&self.inner, CellId(cell), self.memory_budget)
                        .map_err(|e| refuse(&e))?,
                    &mut |event: QueryEvent| {
                        if let QueryEvent::Texts(batch) = event {
                            hits.extend(batch);
                        }
                        Control::Continue
                    },
                )
                .map_err(|e| refuse(&e))?;
            Ok::<_, PyErr>(hits)
        })?;
        hits.into_iter()
            .map(|h| {
                let d = PyDict::new(py);
                d.set_item("layer", h.key.layer)?;
                d.set_item("datatype", h.key.datatype)?;
                d.set_item("text", h.string)?;
                d.set_item("at", (h.at.x, h.at.y))?;
                Ok(d.unbind())
            })
            .collect()
    }

    /// The file's one top cell. `ValueError` when it has none or several, naming how many.
    fn top_cell(&self) -> PyResult<u32> {
        match self.inner.top_cells().as_slice() {
            [only] => Ok(only.0),
            [] => Err(fail(
                ErrorCode::NoTopCell,
                "the layout has no top cell",
                None,
            )),
            many => Err(fail(
                ErrorCode::SeveralTopCells,
                format!(
                    "the layout has {} top cells; name one with cell()",
                    many.len()
                ),
                None,
            )),
        }
    }

    /// Every top cell, by id.
    fn top_cells(&self) -> Vec<u32> {
        self.inner.top_cells().iter().map(|c| c.0).collect()
    }

    /// Every cell of the file, by id, in the order the source held them.
    ///
    /// `top_cells` gives the cells nothing places; this gives all of them, which is what a
    /// caller needs to ask something of each. The ids are the index's own and nothing says they
    /// run from zero, so this is the walk rather than a range a caller builds.
    ///
    ///     >>> sum(c["records"] for cell in layout.cells()
    ///     ...     for c in layout.layer_counts(cell))
    fn cells(&self) -> Vec<u32> {
        self.inner.cells().map(|c| c.0).collect()
    }

    /// What one cell's own definition holds, per layer, from the counts the index stores.
    ///
    /// Each entry is a dict of `layer`, `datatype`, `text`, `records` and `expanded`: `records`
    /// is how many records the cell's definition holds and `expanded` is how many that is once
    /// every **repetition** in it is counted separately. Neither looks below the cell, so adding
    /// these up over `cells` gives the file's size in records and not what the hierarchy holds -
    /// `layer_totals` answers that.
    ///
    /// Nothing is read to answer this, and no query could answer it: `polygons` flattens the
    /// hierarchy, so counting its output gives what the hierarchy holds - after reading every
    /// shape in the file - and never what a cell stores.
    fn layer_counts(&self, py: Python<'_>, cell: u32) -> PyResult<Vec<Py<PyDict>>> {
        let counts = py
            .detach(|| self.inner.layer_counts(CellId(cell)))
            .map_err(|e| refuse(&e))?;
        counts
            .into_iter()
            .map(|c| {
                let d = PyDict::new(py);
                d.set_item("layer", c.key.layer)?;
                d.set_item("datatype", c.key.datatype)?;
                d.set_item("text", c.text)?;
                d.set_item("records", c.records)?;
                d.set_item("expanded", c.expanded)?;
                Ok(d.unbind())
            })
            .collect()
    }

    /// What the hierarchy at `cell` holds, per layer, counting a placed cell once per placement.
    ///
    /// Each entry is a dict of `layer`, `datatype`, `text` and `expanded`. This is the answer to
    /// how many shapes a chip has, where `layer_counts` is the answer to how many a file stores:
    /// a cell placed eight times contributes its shapes eight times here and once there. The two
    /// are easy to confuse and one of them is always the wrong answer to the question asked.
    ///
    /// Computed from the stored child counts rather than by walking placements, so the cost is
    /// one pass over the cells below `cell` and nothing is read. That pass is per call, so asking
    /// for every cell of a deep file costs it once each; the question this answers is usually
    /// about a top cell.
    fn layer_totals(&self, py: Python<'_>, cell: u32) -> PyResult<Vec<Py<PyDict>>> {
        let id = CellId(cell);
        // `cell` has to be a cell before the totals are asked for, since a walk from an id the
        // index does not have would report an empty hierarchy rather than a mistake.
        self.inner.cell(id).map_err(|e| refuse(&e))?;
        // Detached, as the other calls that do real work are: this is one pass over the cells
        // below `cell`, which on a deep hierarchy is not instant.
        let totals = py
            .detach(|| expanded_totals(&self.inner, &[id]))
            .map_err(|e| refuse(&e))?;
        let mine = totals.get(&id).cloned().unwrap_or_default();
        mine.into_iter()
            .map(|((layer, datatype, text), expanded)| {
                let d = PyDict::new(py);
                d.set_item("layer", layer)?;
                d.set_item("datatype", datatype)?;
                d.set_item("text", text)?;
                d.set_item("expanded", expanded)?;
                Ok(d.unbind())
            })
            .collect()
    }

    /// The cell list under `top`: every cell its hierarchy reaches, `top` included, one dict
    /// each of `id`, `name`, `area` (its box's, in square database units, 0 for a cell with no
    /// box), `placements` (how many times it is placed under `top`, repetitions counted, `top`
    /// itself once) and `shapes` (what its own definition holds, repetitions expanded, texts not
    /// counted). Sorted by `order`: `"name"`, or `"area"`, `"placements"` or `"shapes"`, the
    /// largest first, ties by name. The viewer's cell list is these rows.
    ///
    /// Computed from the stored child and layer counts, so nothing is read: one pass over the
    /// cells below `top`.
    #[pyo3(signature = (top, order = "name"))]
    fn cell_rows(&self, py: Python<'_>, top: u32, order: &str) -> PyResult<Vec<Py<PyDict>>> {
        let order = CellOrder::of_word(order).ok_or_else(|| {
            fail(
                ErrorCode::InvalidArgument,
                format!("order {order:?} is not one of name, area, placements and shapes"),
                None,
            )
        })?;
        let id = CellId(top);
        self.inner.cell(id).map_err(|e| refuse(&e))?;
        let rows = py
            .detach(|| cell_rows(&self.inner, id, order, None))
            .map_err(|e| refuse(&e))?;
        rows.into_iter()
            .map(|r| {
                let d = PyDict::new(py);
                d.set_item("id", r.id.0)?;
                d.set_item("name", r.name)?;
                d.set_item("area", r.area)?;
                d.set_item("placements", r.placements)?;
                d.set_item("shapes", r.shapes)?;
                Ok(d.unbind())
            })
            .collect()
    }

    /// The id of the cell called `name`. `ValueError` when there is none.
    fn cell(&self, name: &str) -> PyResult<u32> {
        self.inner.cell_by_name(name).map(|c| c.0).ok_or_else(|| {
            fail(
                ErrorCode::UnknownCell,
                format!("no cell called {name:?}"),
                None,
            )
        })
    }

    /// The name of a cell.
    fn cell_name(&self, cell: u32) -> PyResult<String> {
        self.inner
            .cell(CellId(cell))
            .map(|info| info.name.to_string())
            .map_err(|e| refuse(&e))
    }

    /// What the index stores about one cell, as a dict.
    ///
    /// `shape_records` and `text_records` are how many records the cell's own definition holds, a
    /// repetition counted once; `instance_count` how many placements it holds, repetitions
    /// counted per copy; `depth_below` how far the hierarchy goes under it; `ghost` whether it is
    /// a cell something places and nothing defines, which therefore holds nothing.
    ///
    /// Nothing of the cell is read to answer this. `layer_counts` is the same kind of question
    /// per layer; the placement count, the depth and the ghost flag have no other route here at
    /// all, and had to be read out of `rectilis stats --json` before this call existed.
    ///
    /// The file-wide figures that command prints are these summed over
    /// [`cells`](Self::cells), which is how the command itself arrives at them:
    ///
    ///     >>> placements = sum(layout.cell_info(c)["instance_count"]
    ///     ...                  for c in layout.cells())
    fn cell_info(&self, py: Python<'_>, cell: u32) -> PyResult<Py<PyDict>> {
        let info = self.inner.cell(CellId(cell)).map_err(|e| refuse(&e))?;
        let row = PyDict::new(py);
        row.set_item("shape_records", info.shape_records)?;
        row.set_item("text_records", info.text_records)?;
        row.set_item("instance_count", info.instance_count)?;
        row.set_item("depth_below", info.depth_below)?;
        row.set_item("ghost", info.ghost)?;
        Ok(row.unbind())
    }

    /// A cell's bounding box as `(x1, y1, x2, y2)`, or `None` when the cell holds nothing.
    fn bbox(&self, cell: u32) -> PyResult<Option<Box4>> {
        let info = self.inner.cell(CellId(cell)).map_err(|e| refuse(&e))?;
        Ok(info.bbox.map(box_of))
    }

    /// Every polygon of `cell` that meets `region`, flattened through the hierarchy.
    ///
    /// Each one comes back as `(layer, datatype, [(x, y), ...])`. `region` is
    /// `(x1, y1, x2, y2)` in database units, or `None` for the whole cell - and it is what bounds
    /// the memory, since the list is built before it is returned. The query is exact: nothing is
    /// summarised away.
    ///
    /// Use this for a window you have already bounded, and
    /// [`shapes`](Self::shapes) for one you have not: that one answers the same polygons through
    /// an iterator, holding a square of the region at a time instead of the whole answer.
    ///
    /// `exact=True` raises `ValueError` when the engine had to **round** geometry onto the
    /// database grid to read it at all, which happens under a placement that does not carry a
    /// database unit onto a database unit: a turn that is not a quarter of a circle, a
    /// magnification that is not a whole number, or a displacement that is not whole. It does not
    /// ask for a better answer - there is none to compute,
    /// since the format has no coordinates off the grid - it only decides whether you are told. A
    /// caller measuring with the result wants it; a caller drawing a picture does not care and
    /// leaves it alone.
    ///
    ///     >>> polygons = layout.polygons(top, region=(0, 0, 10000, 10000))
    ///     >>> layer, datatype, points = polygons[0]
    #[pyo3(signature = (cell, region = None, exact = false))]
    fn polygons(
        &self,
        py: Python<'_>,
        cell: u32,
        region: Option<Box4>,
        exact: bool,
    ) -> PyResult<Vec<PyPolygon>> {
        let query = Query {
            region: region.map(rect_of),
            layers: LayerFilter::All,
            form: ResultForm::Flat,
            texts: false,
            ..Query::flat(CellId(cell))
        };
        // The engine does its own work without the interpreter, so the lock goes while it runs.
        let (out, rounded) = py.detach(|| {
            let mut out = Vec::new();
            // Collected whether or not they are wanted, because the walk is paid for either way
            // and a refusal should name every cell that rounded rather than the first one found.
            let mut rounded: Vec<u32> = Vec::new();
            self.inner
                .query(
                    &query,
                    &QueryOptions::within_for(&self.inner, CellId(cell), self.memory_budget)
                        .map_err(|e| refuse(&e))?,
                    &mut |event: QueryEvent| {
                        if let QueryEvent::Rounded(cells) = &event {
                            rounded.extend(cells.iter().map(|r| r.cell.0));
                        }
                        if let QueryEvent::Shapes(ShapeBatch {
                            key,
                            starts,
                            points,
                        }) = event
                        {
                            for w in starts.windows(2) {
                                let ring = points[w[0] as usize..w[1] as usize]
                                    .iter()
                                    .map(|p| (p.x, p.y))
                                    .collect();
                                out.push((key.layer, key.datatype, ring));
                            }
                        }
                        Control::Continue
                    },
                )
                .map_err(|e| refuse(&e))?;
            Ok::<_, PyErr>((out, rounded))
        })?;
        if exact && !rounded.is_empty() {
            let mut cells = rounded;
            cells.sort_unstable();
            cells.dedup();
            // Named and not only numbered. Python has the names to hand, and a caller deciding
            // whether the rounding touches what it was measuring needs the name rather than an
            // index into a file it did not write.
            let named: Vec<String> = cells
                .iter()
                .map(|&c| match self.inner.cell(CellId(c)) {
                    Ok(info) => format!("{} ({c})", info.name),
                    Err(_) => format!("cell {c}"),
                })
                .collect();
            return Err(rounded_answer(format!(
                "the geometry of {} cell(s) had to be rounded onto the database grid to be read, \
                 so this answer is not exact: {}. A placement carries a database unit onto a \
                 database unit only if its turn is a quarter of a circle, its magnification whole \
                 and its displacement whole, and the format has no coordinates between them",
                named.len(),
                named.join(", ")
            )));
        }
        Ok(out)
    }

    /// The same polygons as [`polygons`](Self::polygons), through an iterator that holds one
    /// square of the region at a time.
    ///
    /// This is the form for a file rather than a window: memory goes with the square, not with
    /// the answer, so a whole layer of a very large layout can be read without building a list of
    /// it. The polygons are the same objects in a different order - the order the squares are
    /// visited - so a caller that needs them sorted sorts them.
    ///
    ///     >>> total = 0
    ///     >>> for layer, datatype, points in layout.shapes(top):
    ///     ...     total += 1
    ///
    /// There are two ways to say how finely to cut, and they answer different questions. Passing
    /// both is a `ValueError`, since they would disagree.
    ///
    /// `chunk` is the side of the square in database units, and 0 cuts the longer side of the
    /// region into four. A side bounds the **area** a step covers and so says nothing about how
    /// much is in it: the same side hands over peaks sixty-four times apart on two layouts of the
    /// same size, and sixteen squares over a nearly empty window lower the peak by nothing while
    /// costing 1.8 times one `polygons` call.
    ///
    /// `budget` is the most **points** a step may hand over, which is a bound and not a ratio,
    /// and points rather than polygons because points are what you hold - about 16 bytes each,
    /// plus 32 or so a polygon. A budget in polygons was honoured exactly while a step held 470
    /// times what a caller sizing for rectangles would expect, the format allowing a polygon of
    /// thousands of points. A polygon holds at least three points, so a budget of N hands over at
    /// most N/3 polygons. The
    /// region is cut only where the budget asks: one holding less than the budget is walked once
    /// whatever its size, and a crowded one is cut until each step fits. Where a guarantee is what
    /// is wanted, that is about five times cheaper than the fixed side which would have to be
    /// sized for the worst case; where the content is crowded enough to need that side anyway it
    /// costs about the same. Two things come with it. **A step may hand over nothing without the
    /// iteration being over** - a square that was too full is replaced by its two halves and yields
    /// nothing itself - which the loop above does not notice, since it only asks for the next one.
    /// And a budget below what a single unit square holds cannot be met, shapes with the same
    /// bounding box being separated by no cut; there the answer stays whole and the budget gives
    /// way.
    ///
    /// `ValueError` when a cell under this one is placed so that the engine cannot carry a
    /// database unit onto a database unit - a turn that is not a quarter of a circle, a
    /// magnification that is not whole, or a displacement that is not whole - so it rounds the
    /// geometry onto the output grid and says so. A walk in squares cannot be trusted there:
    /// which square owns a polygon is worked out from the polygon and the region, and such a
    /// placement makes the engine cull more closely than that, so the owner can be a square that
    /// never receives it. Use `polygons` for those cells: one query has no such difficulty.
    #[pyo3(signature = (cell, region = None, chunk = 0, budget = 0))]
    fn shapes(
        slf: &Bound<'_, Self>,
        cell: u32,
        region: Option<Box4>,
        chunk: u64,
        budget: u64,
    ) -> PyResult<PyShapes> {
        if chunk != 0 && budget != 0 {
            return Err(invalid(
                "chunk and budget are two different ways to cut the region - a side in database \
             units and a count of points - so give one of them, not both",
            ));
        }
        let me = slf.get();
        // Without a region the whole cell is meant, and the cell's own box is where its geometry
        // is - so the grid is laid over that rather than over the coordinate space, which cut
        // into squares would be mostly empty ones.
        let over = match region {
            Some(b) => Some(rect_of(b)),
            None => me.inner.cell(CellId(cell)).map_err(|e| refuse(&e))?.bbox,
        };
        Ok(PyShapes {
            index: slf.clone().unbind(),
            walked: 0,
            cursor: over.map(|r| {
                if budget == 0 {
                    ShapeChunks::new(CellId(cell), r, chunk)
                } else {
                    ShapeChunks::with_budget(CellId(cell), r, budget)
                }
            }),
            waiting: VecDeque::new(),
        })
    }

    /// One layer of `cell` over `region`, merged into the area it covers.
    ///
    /// This is where the geometric operations are meant to be used: on a layer of an indexed
    /// file. `region` bounds what is read, as it does for `polygons`. `ValueError` when the layer
    /// holds geometry that is not rectilinear, which the boolean engine takes only.
    ///
    ///     >>> metal = layout.merged(top, 1, 0, region=(0, 0, 10000, 10000))
    ///     >>> metal.narrower_than(100).is_empty      # nothing under the width rule
    ///     True
    #[pyo3(signature = (cell, layer, datatype, region = None))]
    fn merged(
        &self,
        py: Python<'_>,
        cell: u32,
        layer: u64,
        datatype: u64,
        region: Option<Box4>,
    ) -> PyResult<PyRegion> {
        let key = rectilis_index::model::LayerKey { layer, datatype };
        let query = Query {
            region: region.map(rect_of),
            layers: LayerFilter::Only(vec![key]),
            form: ResultForm::Flat,
            texts: false,
            ..Query::flat(CellId(cell))
        };
        py.detach(|| {
            let mut polys: Vec<rectilis_geom::Polygon> = Vec::new();
            self.inner
                .query(
                    &query,
                    &QueryOptions::within_for(&self.inner, CellId(cell), self.memory_budget)
                        .map_err(|e| refuse(&e))?,
                    &mut |event: QueryEvent| {
                        if let QueryEvent::Shapes(ShapeBatch { starts, points, .. }) = event {
                            for w in starts.windows(2) {
                                polys.push(rectilis_geom::Polygon {
                                    points: points[w[0] as usize..w[1] as usize].to_vec(),
                                });
                            }
                        }
                        Control::Continue
                    },
                )
                .map_err(|e| refuse(&e))?;
            merge_polygons(&polys)
                .map(PyRegion::of)
                .map_err(|e| refuse_geometry(&e))
        })
    }

    /// What this layout and `other` do not share, as a dict.
    ///
    /// The keys are `layers`, `octilinear`, `regions_compared`, `regions_skipped`, `complete`,
    /// `skipped_identical`, `refused`, `rounded`, and **one of** `area` or `area_eighths` - which
    /// of the two depends on `octilinear` below, and the other is absent rather than `None`.
    /// `layers` is a list of `{"layer", "datatype", "bbox"}` with the same one of the two area
    /// keys. An area is exact wherever `complete` is true. `refused` is a list of
    /// `{"side", "layer", "datatype", "at"}` and `rounded` of `{"side", "cell", "at"}`, with the
    /// cell by name and `at` the box to look in: the rows `rectilis diff --json` writes, built by
    /// the engine for both.
    ///
    /// `bbox` is in whole database units in both cases, which is worth saying for the octilinear
    /// one: everything else about an octilinear region is in half units, and this is that box
    /// rounded *outward* to whole ones, which keeps it a box the difference fits in.
    ///
    /// `complete` is false when a layer could not be compared (`refused`) or when a cell's
    /// geometry had to be rounded onto the grid to be read at all (`rounded`), which happens under
    /// a placement turned by anything but a right angle. The area is still given; it is then wrong
    /// by up to a unit on each coordinate where those cells reach.
    ///
    /// `over` bounds the comparison to a box; without it the whole of both is walked. `sliver`
    /// drops a difference that vanishes when shrunk by that much on every side, which is how grid
    /// noise is told from an edit. `region_side` sets how finely the area is cut, which bounds the
    /// memory and not the answer. `compare_identical` does the comparison even when the two cells
    /// fingerprint alike, and `compare_shared` compares every region instead of only the ones the
    /// two hierarchies do not already agree on; neither can change the answer, and they are how
    /// that is checked.
    ///
    /// `octilinear` compares with the other boolean engine, which takes an edge at forty-five
    /// degrees exactly instead of refusing it. The totals then come back under `area_eighths`, in
    /// eighths of a square database unit, because such an area need not be a whole number of
    /// square units - a triangle one unit on a side covers half of one, and a diamond walked in
    /// regions gives pieces that are not whole numbers either. `octilinear` in the result says
    /// which engine ran, and the key is renamed rather than reused, so a caller that reaches for
    /// `area` raises `KeyError` instead of taking a number eight times the size it meant.
    ///
    /// It does **not** help with `rounded`. A placement turned by other than a right angle has
    /// its geometry rounded onto the grid by the query, before either engine sees a polygon, so
    /// choosing this one changes nothing about that and `complete` stays false.
    ///
    ///     >>> before.diff(before.top_cell(), after, after.top_cell())["area"]
    ///     0
    #[pyo3(signature = (cell, other, other_cell, over = None, sliver = 0, region_side = 0,
                        compare_identical = false, compare_shared = false, octilinear = false,
                        layers = None))]
    // Nine parameters is four options past what the lint allows, and they are the signature a
    // Python caller sees: `diff(top, after, after_top, sliver=1)`. Folding them into a struct
    // would read well in Rust and take keyword arguments away from the people this is for.
    #[allow(clippy::too_many_arguments)]
    fn diff(
        &self,
        py: Python<'_>,
        cell: u32,
        other: &PyIndex,
        other_cell: u32,
        over: Option<Box4>,
        sliver: u64,
        region_side: u64,
        compare_identical: bool,
        compare_shared: bool,
        octilinear: bool,
        layers: Option<Vec<(u64, u64)>>,
    ) -> PyResult<Py<PyDict>> {
        let options = DiffOptions {
            // The layers left out are never read, so comparing the metals costs the metals. It
            // does not interact with `compare_identical`: a fingerprint covers every layer, so a
            // pair that fingerprints alike differs on none of them and therefore on none of these.
            layers: match layers {
                None => LayerFilter::All,
                Some(keys) => LayerFilter::Only(
                    keys.into_iter()
                        .map(|(layer, datatype)| rectilis_index::model::LayerKey {
                            layer,
                            datatype,
                        })
                        .collect(),
                ),
            },
            region_side,
            sliver,
            skip_identical: !compare_identical,
            skip_shared_hierarchy: !compare_shared,
            ..DiffOptions::default()
        };
        let summary = py.detach(|| {
            let a = Side {
                index: &self.inner,
                top: CellId(cell),
            };
            let b = Side {
                index: &other.inner,
                top: CellId(other_cell),
            };
            if octilinear {
                let mut nothing = |_: &diff::Difference<OctRegion>| Control::Continue;
                match over {
                    Some(b4) => diff::walk_oct(&a, &b, rect_of(b4), &options, &mut nothing),
                    None => diff::walk_all_oct(&a, &b, &options, &mut nothing),
                }
            } else {
                let mut nothing = |_: &diff::Difference| Control::Continue;
                match over {
                    Some(b4) => diff::walk(&a, &b, rect_of(b4), &options, &mut nothing),
                    None => diff::walk_all(&a, &b, &options, &mut nothing),
                }
            }
            .map_err(|e| fail_value(e.code(), e.to_string(), e.limit()))
        })?;

        let out = PyDict::new(py);
        // `u128` crosses to Python as an int of any size, which is what an exact area wants. The
        // key is the name of the unit, so a caller cannot read eighths as though they were units.
        let (area_name, area) = area_item(summary.area());
        out.set_item(area_name, area)?;
        out.set_item("octilinear", octilinear)?;
        out.set_item("regions_compared", summary.regions_compared())?;
        out.set_item("regions_skipped", summary.regions_skipped())?;
        out.set_item("complete", summary.is_complete())?;
        out.set_item("skipped_identical", summary.skipped_identical())?;
        let layers = pyo3::types::PyList::empty(py);
        for layer in summary.layers() {
            let entry = PyDict::new(py);
            entry.set_item("layer", layer.key.layer)?;
            entry.set_item("datatype", layer.key.datatype)?;
            let (area_name, area) = area_item(layer.area);
            entry.set_item(area_name, area)?;
            entry.set_item("bbox", layer.bbox.map(box_of))?;
            layers.append(entry)?;
        }
        out.set_item("layers", layers)?;
        // Built by the engine, so the keys and their types are the command line's.
        let refused = pyo3::types::PyList::empty(py);
        for row in summary.refused_rows() {
            refused.append(py_of_json(py, &row)?)?;
        }
        out.set_item("refused", refused)?;
        let a = Side {
            index: &self.inner,
            top: CellId(cell),
        };
        let b = Side {
            index: &other.inner,
            top: CellId(other_cell),
        };
        let rounded = pyo3::types::PyList::empty(py);
        for row in summary.rounded_rows(&a, &b) {
            rounded.append(py_of_json(py, &row)?)?;
        }
        out.set_item("rounded", rounded)?;
        Ok(out.unbind())
    }

    /// Check `cell` against geometric rules and give one report of what is broken.
    ///
    /// Each rule is a tuple of numbers rather than a string: `space`, `width`, `area` and
    /// `enclosed_area` take `(layer, datatype, units)`, and `enclosure` takes
    /// `(layer, datatype, by_layer, by_datatype, units)`, the first pair being the layer that must
    /// sit inside the second. Numbers and not text because parsing `"1/0:50"` here would be a
    /// second copy of the command line's parser, and the one that drifts. An `area` rule's units
    /// are **square** database units, and it is measured on the merged layer, so two abutting
    /// shapes are one shape and a hole does not count towards the area. `enclosed_area` is the
    /// same number about the **holes**: a void the merged layer encloses, where an island inside
    /// one is layer rather than void and a notch open to the outside is not a hole at all.
    ///
    ///     >>> report = layout.check(layout.top_cell(), space=[(1, 0, 50)])
    ///     >>> report["clean"]
    ///     True
    ///
    /// `over` is a box to check, defaulting to the cell's own. A clean verdict is only of the area
    /// walked, so the box that was used comes back under `box`. `region_side` is the side of the
    /// squares the area is cut into, which bounds the memory the check takes and never changes the
    /// answer; 0 lets each rule choose one from the area and its own reach, and every row of
    /// `rules` says which side that rule was walked with.
    ///
    /// The report holds `findings`, a list of `{"rule", "rings", "area", "bbox"}`, with `rings`
    /// the violation's own outline wound as [`Region.rings`](Region.rings) winds one; `rules`, one
    /// row per rule with its kind, its layers, its distance, its `reach`, the `region_side` it
    /// was walked with and how much it found; `clean`; and `stopped`. Unlike the command line, which writes a line per finding to a file and reports
    /// only the count, this holds every finding in memory - so `limit` stops the walk after that
    /// many, and `stopped` says the answer is of what was reached rather than of the whole area.
    /// A caller who wants the findings streamed wants `rectilis check --findings`.
    ///
    /// An `area` rule reaches much further than the other three, which is visible in
    /// `region_side`: its reach is the rule's own area read as a distance, sound because a
    /// connected shape spanning `n` units holds at least `n` square units, so a shape reaching
    /// that far past a region keeps the rule. When `region_side` is 0 the walk therefore chooses
    /// a side of at least twice the reach, and the report says which - a region narrower than the
    /// reach would be nearly all halo.
    ///
    /// Raises `ValueError` if no rule is given, if a rule measures less than two units - which
    /// anything not touching keeps, so it would report nothing - if an area rule measures less
    /// than two square units, which every shape there is holds, or if a layer holds geometry the
    /// rectilinear engine cannot take. A rule about a layer the index does not hold is kept, not
    /// refused: nothing on an empty layer is too close to anything.
    #[pyo3(signature = (cell, space = Vec::new(), width = Vec::new(), enclosure = Vec::new(),
                        area = Vec::new(), enclosed_area = Vec::new(), perimeter = Vec::new(),
                        over = None, region_side = 0, limit = 0))]
    // Nine options past what the lint allows, and they are the signature a Python caller sees:
    // `check(top, space=[(1, 0, 50)], limit=100)`. Folding them into a struct would read well in
    // Rust and take keyword arguments away from the people this is for.
    #[allow(clippy::too_many_arguments)]
    fn check(
        &self,
        py: Python<'_>,
        cell: u32,
        space: Vec<(u64, u64, u64)>,
        width: Vec<(u64, u64, u64)>,
        enclosure: Vec<(u64, u64, u64, u64, u64)>,
        area: Vec<(u64, u64, u64)>,
        enclosed_area: Vec<(u64, u64, u64)>,
        perimeter: Vec<(u64, u64, u64)>,
        over: Option<Box4>,
        region_side: u64,
        limit: u64,
    ) -> PyResult<Py<PyDict>> {
        let top = CellId(cell);
        let walks = planned(
            space,
            width,
            enclosure,
            area,
            enclosed_area,
            perimeter,
            region_side,
        )?;
        // Held rather than streamed, which is what `limit` is the bound on. The walk itself holds
        // only the pieces that reach a region cut, as it does for the command line.
        let mut found: Vec<Finding> = Vec::new();
        let checked = py
            .detach(|| {
                check(&self.inner, top, &walks, over.map(rect_of), &mut |_, f| {
                    found.push(f.clone());
                    if limit > 0 && found.len() as u64 >= limit {
                        Control::Stop
                    } else {
                        Control::Continue
                    }
                })
            })
            .map_err(refuse_check)?;
        let stopped = checked.stopped;
        let rows: Vec<_> = walks
            .iter()
            .zip(&checked.rules)
            .map(|(one, summary)| {
                (
                    one.rule.clone(),
                    one.measure.clone(),
                    summary.findings,
                    summary.regions,
                    summary.fused,
                    summary.region_side,
                )
            })
            .collect();

        let out = PyDict::new(py);
        let findings = pyo3::types::PyList::empty(py);
        for f in &found {
            let entry = PyDict::new(py);
            entry.set_item("rule", &f.rule)?;
            entry.set_item(
                "rings",
                f.piece
                    .iter()
                    .map(|p| p.points.iter().map(|q| (q.x, q.y)).collect::<Points>())
                    .collect::<Vec<Points>>(),
            )?;
            let area = f.area().map_err(|e| {
                fail(
                    boolean_code(&e),
                    format!("a finding's own geometry is not rectilinear: {e}"),
                    None,
                )
            })?;
            entry.set_item("area", area)?;
            // Beside the area, because a perimeter rule's finding is reported for its boundary
            // and a reader should not have to add the rings up to see what it was judged on.
            entry.set_item("perimeter", f.perimeter())?;
            entry.set_item("bbox", f.bbox().map(box_of))?;
            findings.append(entry)?;
        }
        out.set_item("findings", findings)?;
        let rules = pyo3::types::PyList::empty(py);
        for (name, measure, n, regions, fused, side) in &rows {
            let reach = measure.reach();
            let entry = PyDict::new(py);
            entry.set_item("rule", name)?;
            let (kind, key, units) = match measure {
                Rule::Space { key, space } => ("space", key, *space),
                Rule::Width { key, width } => ("width", key, *width),
                Rule::EnclosedArea { key, area } => ("enclosed-area", key, *area),
                Rule::Area { key, area } => ("area", key, *area),
                Rule::Perimeter { key, perimeter } => ("perimeter", key, *perimeter),
                Rule::Enclosure { key, enclosure, .. } => ("enclosure", key, *enclosure),
            };
            entry.set_item("kind", kind)?;
            operand_items(&entry, "", key)?;
            if let Rule::Enclosure { by, .. } = measure {
                operand_items(&entry, "by_", by)?;
            }
            entry.set_item("units", units)?;
            entry.set_item("findings", n)?;
            // The reach beside the side, because the two together say whether cutting helped.
            entry.set_item("reach", reach)?;
            entry.set_item("region_side", side)?;
            entry.set_item("regions", regions)?;
            entry.set_item("fused", fused)?;
            rules.append(entry)?;
        }
        out.set_item("rules", rules)?;
        out.set_item("box", box_of(checked.over))?;
        out.set_item("clean", found.is_empty())?;
        out.set_item("stopped", stopped)?;
        Ok(out.unbind())
    }

    /// A view of `window` on this layout: a view document a person opens in `rectilis-view`,
    /// `rectilis render --view` draws, and `View.write` saves for either.
    ///
    /// `cell` is the top the view shows, by id; with none it is the file's own top, and the view
    /// names no cell. With `frame` set, `window` is the place to show rather than what is shown:
    /// it is framed among its neighbours, three times its size each way, as the viewer frames a
    /// finding and a go-to a placement, and a point or a line is shown in a square ten
    /// micrometres on a side; either way no wider than the top, unless the place itself is, when
    /// it is shown as it is. That is how every place another call returns becomes a view, with no
    /// call of its own:
    ///
    ///     >>> report = layout.check(top, space=[(1, 0, 50)])
    ///     >>> layout.view(report["findings"][0]["bbox"], frame=True).write("finding.view.json")
    ///
    /// A window with no area is `ValueError` (`invalid_argument`) unless it is framed, since no
    /// view can show it.
    #[pyo3(signature = (window, cell = None, frame = false))]
    fn view(&self, window: Box4, cell: Option<u32>, frame: bool) -> PyResult<PyView> {
        let mut shown = rect_of(window);
        if frame {
            let top = match cell {
                Some(c) => CellId(c),
                None => CellId(self.top_cell()?),
            };
            let layout = self.inner.cell(top).map_err(|e| refuse(&e))?.bbox;
            shown = place_window(
                shown,
                layout,
                point_span(self.inner.header().meters_per_dbu),
            );
        }
        if shown.width() == 0 || shown.height() == 0 {
            return Err(invalid(format!(
                "the window {window:?} has no area; pass frame=True to show it among its \
                 neighbours"
            )));
        }
        let mut view = View::of_index(&self.inner, &portable_path(self.inner.source_path()), shown);
        if let Some(c) = cell {
            view.cell = Some(self.cell_name(c)?);
        }
        Ok(PyView { inner: view })
    }

    /// Every place `text` names under `cell`, as the viewer's Go to field and `rectilis view --at`
    /// read it: `x,y` is a point and `x1,y1,x2,y2` a box, each coordinate in database units or with
    /// `nm` or `um`; anything else is a cell's name or a text label's string, and a label ending
    /// in `*` matches by prefix.
    ///
    /// The answer is a dict of `places`, a list, and `truncated`, set when the search stopped at
    /// its limit of a hundred of each kind and there may be more. A place has `kind` - `point`,
    /// `box`, `cell` or `text` - and `window`, the box it is shown in; a point and a label have
    /// `at`, a box and a cell `box`, a cell its name under `cell`, and a label `text`, `layer` and
    /// `datatype`. Placements come before labels, so a name that is both a cell and a label lists
    /// both. `cell` defaults to the file's one top.
    ///
    ///     >>> found = layout.locate("io_in[10]")
    ///     >>> layout.view(found["places"][0]["window"]).write("pin.view.json")
    ///
    /// Nothing found is an empty list, not a failure. The queries are sized within the memory
    /// budget the index was opened with, and a top too large for it raises with its `limit`.
    #[pyo3(signature = (text, cell = None))]
    fn locate(&self, py: Python<'_>, text: &str, cell: Option<u32>) -> PyResult<Py<PyDict>> {
        let top = match cell {
            Some(c) => CellId(c),
            None => CellId(self.top_cell()?),
        };
        let span = point_span(self.inner.header().meters_per_dbu);
        let layout = self.inner.cell(top).map_err(|e| refuse(&e))?.bbox;
        let located = py
            .detach(|| go_to(&self.inner, top, text, self.memory_budget))
            .map_err(|e| refuse_locate(&e))?;
        let places = located
            .found
            .iter()
            .map(|f| {
                let d = PyDict::new(py);
                match f {
                    Found::Point(p) => {
                        d.set_item("kind", "point")?;
                        d.set_item("at", (p.x, p.y))?;
                    }
                    Found::Box(b) => {
                        d.set_item("kind", "box")?;
                        d.set_item("box", box_of(*b))?;
                    }
                    Found::Placement { name, bbox, .. } => {
                        d.set_item("kind", "cell")?;
                        d.set_item("cell", name)?;
                        d.set_item("box", box_of(*bbox))?;
                    }
                    Found::Text { key, string, at } => {
                        d.set_item("kind", "text")?;
                        d.set_item("text", string)?;
                        d.set_item("layer", key.layer)?;
                        d.set_item("datatype", key.datatype)?;
                        d.set_item("at", (at.x, at.y))?;
                    }
                }
                d.set_item("window", box_of(f.window(layout, span)))?;
                Ok(d.unbind())
            })
            .collect::<PyResult<Vec<_>>>()?;
        let out = PyDict::new(py);
        out.set_item("places", places)?;
        out.set_item("truncated", located.truncated)?;
        Ok(out.unbind())
    }

    /// The width or the gap at `at` on each layer asked for, with the two edges facing across
    /// it: the same `measure_at` the C call answers with, whose search the viewer's `W` runs.
    ///
    /// What is measured is the unit square up and right of `at`, in the metric the width and
    /// spacing rules use: a width `d` is where `merged(...).narrower_than(d + 1)` holds the point
    /// and `narrower_than(d)` does not, and a gap the same with `gaps_narrower_than`.
    ///
    /// The answer is a dict of `pairs` and `unmeasured`. A pair has `kind` (`width` or `gap`),
    /// `distance` in database units, `layer`, `datatype`, and `first` and `second`, each edge as
    /// two points, its lower end first: the edge on the left or below, then the one on the right or
    /// above, each cut to the square the answer was read in (it reaches past `at` by more than the
    /// distance on every side, and by at least 1,024 database units, or the reach when that is
    /// less). Widths come first, then the nearer. `unmeasured` lists `{"layer", "datatype", "why"}`
    /// for a layer asked for and not measured: `off_axis` when a shape near the point has a slanted
    /// edge, `beyond_reach` when the width or gap is wider than `reach` (2^17 database units unless
    /// given; 0 is refused with `invalid_argument`) or nothing bounds it.
    ///
    /// `layers` is a list of `(layer, datatype)`; without it every layer with a shape within 1,024
    /// database units of the point is measured. `depth` counts the levels below `cell` (the file's
    /// one top unless given) whose shapes count, every level unless given.
    ///
    ///     >>> layout.measure_at((20, 4), layers=[(1, 0)])["pairs"][0]["distance"]
    ///     10
    #[pyo3(signature = (at, cell = None, layers = None, depth = None, reach = None))]
    fn measure_at(
        &self,
        py: Python<'_>,
        at: (i64, i64),
        cell: Option<u32>,
        layers: Option<Vec<(u64, u64)>>,
        depth: Option<u32>,
        reach: Option<u64>,
    ) -> PyResult<Py<PyDict>> {
        let top = match cell {
            Some(c) => CellId(c),
            None => CellId(self.top_cell()?),
        };
        let layers = match layers {
            None => LayerFilter::All,
            // As on every surface: no layers and every layer are easily confused, and this one
            // would measure nothing and say nothing was wrong.
            Some(keys) if keys.is_empty() => {
                return Err(invalid("a list of no layers measures nothing"));
            }
            Some(keys) => LayerFilter::Only(
                keys.into_iter()
                    .map(|(layer, datatype)| rectilis_index::model::LayerKey { layer, datatype })
                    .collect(),
            ),
        };
        // One rule on every surface: a reach of nothing looks for nothing, and is refused.
        let reach = match reach {
            None => MEASURE_REACH,
            Some(r) => std::num::NonZeroU64::new(r)
                .ok_or_else(|| invalid("reach must be at least one database unit"))?,
        };
        let m = MeasureAt {
            top,
            at: rectilis_geom::Point::new(at.0, at.1),
            layers,
            depth: depth.unwrap_or(u32::MAX),
            reach,
            max_bytes: measure_bytes(self.memory_budget),
        };
        let measured = py
            .detach(|| {
                let opts = QueryOptions::within_for(&self.inner, top, self.memory_budget)?;
                self.inner.measure_at(&m, &opts, Default::default())
            })
            .map_err(|e| refuse(&e))?;
        let edge = |[a, b]: [rectilis_geom::Point; 2]| ((a.x, a.y), (b.x, b.y));
        let pairs = measured
            .pairs
            .iter()
            .map(|p| {
                let d = PyDict::new(py);
                d.set_item(
                    "kind",
                    match p.kind {
                        PairKind::Width => "width",
                        PairKind::Gap => "gap",
                    },
                )?;
                d.set_item("distance", p.distance)?;
                d.set_item("layer", p.layer.layer)?;
                d.set_item("datatype", p.layer.datatype)?;
                d.set_item("first", edge(p.first))?;
                d.set_item("second", edge(p.second))?;
                Ok(d.unbind())
            })
            .collect::<PyResult<Vec<_>>>()?;
        let unmeasured = measured
            .unmeasured
            .iter()
            .map(|(key, why)| {
                let d = PyDict::new(py);
                d.set_item("layer", key.layer)?;
                d.set_item("datatype", key.datatype)?;
                d.set_item(
                    "why",
                    match why {
                        Unmeasured::OffAxis => "off_axis",
                        Unmeasured::BeyondReach => "beyond_reach",
                    },
                )?;
                Ok(d.unbind())
            })
            .collect::<PyResult<Vec<_>>>()?;
        let out = PyDict::new(py);
        out.set_item("pairs", pairs)?;
        out.set_item("unmeasured", unmeasured)?;
        Ok(out.unbind())
    }

    fn __repr__(&self) -> String {
        format!(
            "Index({:?}, {} cells, {})",
            self.path.display().to_string(),
            self.inner.cell_count(),
            self.format()
        )
    }
}

/// A view document: one place in one layout, written down so another client sees the same.
///
/// It names the file by its path and by what it held, a top cell, the box that must be visible
/// and how the layers look; it never holds geometry. `rectilis-view` opens one, `rectilis render
/// --view` draws one, and the C ABI reads and writes the same bytes. The published schema is
/// `docs/schema/view-v2.json` (`view-v1.json` for a view without a layer properties file).
///
///     >>> view = layout.view((0, 0, 1000, 1000))
///     >>> view.write("place.view.json")
///     >>> rectilis.View.read("place.view.json").window
///     (0, 0, 1000, 1000)
#[pyclass(module = "rectilis", name = "View", frozen)]
struct PyView {
    inner: View,
}

#[pymethods]
impl PyView {
    /// Reads a view document from its text. `ValueError` (`invalid_input`) for anything that is
    /// not one this build reads: an unknown field, a newer version, a box with no area, or a list
    /// of views, which is said to be one.
    #[staticmethod]
    fn from_json(text: &str) -> PyResult<PyView> {
        View::from_json(text)
            .map(|inner| PyView { inner })
            .map_err(|e| refuse_view(&e))
    }

    /// Reads the view document at `path`, with a relative path in it read against the document's
    /// folder. `OSError` when it cannot be read, and `ValueError` as `from_json` raises one.
    #[staticmethod]
    fn read(path: PathBuf) -> PyResult<PyView> {
        View::read(&path)
            .map(|inner| PyView { inner })
            .map_err(|e| refuse_view(&e))
    }

    /// The document: its fields in the schema's order and a final newline, so the same view is
    /// always the same bytes, whichever surface wrote it.
    fn to_json(&self) -> String {
        self.inner.to_json()
    }

    /// Writes the document to `path`, naming a layout under the document's folder relative to it
    /// and any other by its full path, so a folder of layouts and their views moves whole.
    fn write(&self, path: PathBuf) -> PyResult<()> {
        self.inner.write(&path).map_err(|e| refuse_view(&e))
    }

    /// The layout's path, as the document names it.
    #[getter]
    fn path(&self) -> String {
        self.inner.path.clone()
    }

    /// What the layout held when the view was taken, as the document writes it, so a caller can
    /// tell whether a file is the one the view was of.
    #[getter]
    fn content_hash(&self) -> String {
        self.inner.source.hash_text()
    }

    /// The top cell shown, by name; `None` is the file's own top.
    #[getter]
    fn cell(&self) -> Option<String> {
        self.inner.cell.clone()
    }

    /// What must be visible, `(x1, y1, x2, y2)` in database units.
    #[getter]
    fn window(&self) -> Box4 {
        box_of(self.inner.window)
    }

    fn __repr__(&self) -> String {
        format!(
            "View({:?}, {:?})",
            self.inner.path,
            box_of(self.inner.window)
        )
    }
}

/// An ordered list of views, each with a short name and a line of note: a reviewer's bookmarks,
/// or a review handed to someone else. `rectilis-view` opens one as its bookmarks and `rectilis
/// render --views` draws every view of it. The schema is `docs/schema/views-v1.json`.
///
///     >>> rectilis.ViewList.add("review.views.json", view, name="via stack")
///     (1, 'via stack')
#[pyclass(module = "rectilis", name = "ViewList")]
struct PyViewList {
    inner: ViewList,
}

#[pymethods]
impl PyViewList {
    /// An empty list.
    #[new]
    fn new() -> Self {
        PyViewList {
            inner: ViewList::default(),
        }
    }

    /// Reads a list from its text. `ValueError` (`invalid_input`) for what is not one this build
    /// reads, naming the entry at fault, and for a single view document, which is said to be one.
    #[staticmethod]
    fn from_json(text: &str) -> PyResult<PyViewList> {
        ViewList::from_json(text)
            .map(|inner| PyViewList { inner })
            .map_err(|e| refuse_view(&e))
    }

    /// Reads the list at `path`, with every relative path in it read against the list's folder.
    #[staticmethod]
    fn read(path: PathBuf) -> PyResult<PyViewList> {
        ViewList::read(&path)
            .map(|inner| PyViewList { inner })
            .map_err(|e| refuse_view(&e))
    }

    /// The list: every view in its own document's order and a final newline, so the same list is
    /// always the same bytes.
    fn to_json(&self) -> String {
        self.inner.to_json()
    }

    /// Writes the list to `path`, naming every layout under the list's folder relative to it.
    fn write(&self, path: PathBuf) -> PyResult<()> {
        self.inner.write(&path).map_err(|e| refuse_view(&e))
    }

    /// Adds `view` to the end of this list in memory, named `name`, with a line of `note`.
    /// `ValueError` (`invalid_argument`) when either is not one line of text or holds a NUL, which
    /// C could not read back, or the name is empty.
    #[pyo3(signature = (name, view, note = None))]
    fn append(&mut self, name: String, view: &PyView, note: Option<String>) -> PyResult<()> {
        let entry = ViewEntry::checked(name, note, view.inner.clone()).map_err(invalid)?;
        self.inner.entries.push(entry);
        Ok(())
    }

    /// The entries in order, each a dict of `name`, `note` (or `None`) and `view`.
    #[getter]
    fn entries(&self, py: Python<'_>) -> PyResult<Vec<Py<PyDict>>> {
        self.inner
            .entries
            .iter()
            .map(|e| {
                let d = PyDict::new(py);
                d.set_item("name", &e.name)?;
                d.set_item("note", &e.note)?;
                d.set_item(
                    "view",
                    PyView {
                        inner: e.view.clone(),
                    },
                )?;
                Ok(d.unbind())
            })
            .collect()
    }

    /// Adds `view` to the end of the list at `path`, making the list when there is none, as
    /// `rectilis view --add` does: several writers adding at once each keep their entry. With no
    /// `name` the entry is called `view N` after its number. Returns the entry's number from 1 and
    /// its name. The wait for another writer is outside the interpreter's lock, so the other
    /// threads of a script run on. The writers wait on `.<list name>.lock` beside the list, which
    /// an add leaves there for good, even one refused for what it found at `path`.
    #[staticmethod]
    #[pyo3(signature = (path, view, name = None, note = None))]
    fn add(
        py: Python<'_>,
        path: PathBuf,
        view: &PyView,
        name: Option<String>,
        note: Option<String>,
    ) -> PyResult<(usize, String)> {
        let view = view.inner.clone();
        py.detach(|| ViewList::add(&path, view, name, note))
            .map_err(|e| refuse_view(&e))
    }

    fn __len__(&self) -> usize {
        self.inner.entries.len()
    }

    fn __repr__(&self) -> String {
        format!("ViewList({} views)", self.inner.entries.len())
    }
}

/// An operand in a rule's entry: a drawn layer by its layer and datatype, as it always was, and a
/// derived one by its name, which is everything it is made of.
fn operand_items(entry: &Bound<'_, PyDict>, prefix: &str, operand: &Operand) -> PyResult<()> {
    match operand.drawn() {
        Some(key) => {
            entry.set_item(format!("{prefix}layer"), key.layer)?;
            entry.set_item(format!("{prefix}datatype"), key.datatype)?;
        }
        None => entry.set_item(format!("{prefix}operand"), operand.name())?,
    }
    Ok(())
}

/// The rules a `check` call asks for, named, in the order the kinds are given: spacing, then
/// width, then enclosure, then area.
///
/// No expansion over datatypes, unlike the command line: a tuple names the pair exactly, so there
/// is nothing to expand and nothing to guess.
fn planned(
    space: Vec<(u64, u64, u64)>,
    width: Vec<(u64, u64, u64)>,
    enclosure: Vec<(u64, u64, u64, u64, u64)>,
    area: Vec<(u64, u64, u64)>,
    enclosed_area: Vec<(u64, u64, u64)>,
    perimeter: Vec<(u64, u64, u64)>,
    region_side: u64,
) -> PyResult<Vec<Walk>> {
    let key = |layer, datatype| Operand::Drawn(rectilis_index::model::LayerKey { layer, datatype });
    let mut out = Vec::new();
    for (layer, datatype, units) in space {
        out.push(Rule::Space {
            key: key(layer, datatype),
            space: units,
        });
    }
    for (layer, datatype, units) in width {
        out.push(Rule::Width {
            key: key(layer, datatype),
            width: units,
        });
    }
    for (layer, datatype, by_layer, by_datatype, units) in enclosure {
        out.push(Rule::Enclosure {
            key: key(layer, datatype),
            by: key(by_layer, by_datatype),
            enclosure: units,
        });
    }
    for (layer, datatype, units) in area {
        out.push(Rule::Area {
            key: key(layer, datatype),
            area: units,
        });
    }
    for (layer, datatype, units) in enclosed_area {
        out.push(Rule::EnclosedArea {
            key: key(layer, datatype),
            area: units,
        });
    }
    for (layer, datatype, units) in perimeter {
        out.push(Rule::Perimeter {
            key: key(layer, datatype),
            perimeter: units,
        });
    }
    Ok(out
        .into_iter()
        .map(|measure| Walk {
            rule: measure.name(),
            measure,
            region_side,
        })
        .collect())
}

/// An iterator over the polygons of a flat query, filled a square of the region at a time.
///
/// Not `frozen`, unlike everything else here, because an iterator is a position and advancing it
/// is a change. It holds the index it came from, so the index outlives it whatever the caller does
/// with the name it opened it under.
#[pyclass(module = "rectilis", name = "Shapes")]
struct PyShapes {
    index: Py<PyIndex>,
    /// `None` for a cell that holds nothing, which has no box to lay a grid over, and again once
    /// the region is exhausted.
    cursor: Option<ShapeChunks>,
    waiting: VecDeque<PyPolygon>,
    /// Squares the cursor had walked when it was let go, since `steps` has to answer after the
    /// iteration as well as during it - that being when a caller reporting progress reads it.
    walked: u64,
}

#[pymethods]
impl PyShapes {
    fn __iter__(slf: PyRef<'_, Self>) -> PyRef<'_, Self> {
        slf
    }

    /// Squares walked so far, a square that was too full and got cut up counting as one.
    ///
    /// Useful for reporting progress, and the only thing a `budget` changes that a caller can
    /// see: the polygons are the same whatever the cutting, so a test that compared only the
    /// answer would pass even if the budget never reached the engine.
    #[getter]
    fn steps(&self) -> u64 {
        self.cursor.as_ref().map_or(self.walked, ShapeChunks::steps)
    }

    /// The next polygon, reading another square whenever the last one is used up.
    ///
    /// The empty squares are skipped here rather than inside the engine, and the interpreter's
    /// signals are checked between them, so `Ctrl-C` is seen between squares instead of after all
    /// of them. A region cut small enough holds more empty squares than a caller would wait
    /// through otherwise.
    fn __next__(&mut self, py: Python<'_>) -> PyResult<Option<PyPolygon>> {
        loop {
            if let Some(shape) = self.waiting.pop_front() {
                return Ok(Some(shape));
            }
            let Some(cursor) = self.cursor.as_mut() else {
                return Ok(None);
            };
            // Between squares and not only between polygons, because the empty squares are
            // skipped inside this loop: a finely cut sparse region can pass through millions of
            // them in one call, and without this a `Ctrl-C` would wait for all of them. A review
            // found that the docstring below already promised what this line provides.
            py.check_signals()?;
            let index = &self.index.get().inner;
            // The engine does its own work without the interpreter, as in `polygons`.
            let Some(batch) = py.detach(|| cursor.next_chunk(index)) else {
                self.walked = cursor.steps();
                self.cursor = None;
                return Ok(None);
            };
            for (key, points) in batch.map_err(|e| refuse_chunk(&e))? {
                self.waiting.push_back((
                    key.layer,
                    key.datatype,
                    points.iter().map(|p| (p.x, p.y)).collect(),
                ));
            }
        }
    }
}

/// A layout query engine for GDSII and OASIS.
///
/// A 10 GB layout opens and answers queries without being loaded into memory: the work goes into
/// a persisted index beside the file, built once, and every call reads from it.
///
///     >>> import rectilis
///     >>> layout = rectilis.Index("chip.oas")
///     >>> top = layout.top_cell()
///     >>> layout.bbox(top)
///     (0, 0, 1000000, 1000000)
///
/// See `docs/python.md` in the repository for what the engine is and is not.
#[pymodule]
fn rectilis(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add("__version__", env!("CARGO_PKG_VERSION"))?;
    m.add_class::<PyIndex>()?;
    m.add_class::<PyShapes>()?;
    m.add_class::<PyRegion>()?;
    m.add_class::<PyOctRegion>()?;
    m.add_class::<PyView>()?;
    m.add_class::<PyViewList>()?;
    m.add_function(wrap_pyfunction!(merge, m)?)?;
    m.add_function(wrap_pyfunction!(boolean_py, m)?)?;
    m.add_function(wrap_pyfunction!(boolean_oct_py, m)?)?;
    m.add_function(wrap_pyfunction!(compare_py, m)?)?;
    m.add_function(wrap_pyfunction!(apply_py, m)?)?;
    Ok(())
}
