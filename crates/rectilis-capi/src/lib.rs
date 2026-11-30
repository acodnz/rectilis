// SPDX-License-Identifier: MIT OR Apache-2.0
//! The rectilis query API as a C ABI.
//!
//! This is the narrow surface. The engine's own crates expose everything a query needs and a good
//! deal it does not - varints, block codecs, the on-disk record layouts - and freezing that would
//! promise the index format's internals to callers. What is declared here is what a client gets:
//! open an index, ask what the file is, walk a region's polygons, compare two files. The storage
//! stays behind it and keeps the freedom to change that the README promises.
//!
//! ## The rules this boundary keeps
//!
//! * **No panic crosses it.** Every entry point catches one and turns it into an error, because a
//!   panic unwinding into C is undefined behaviour.
//! * **A callback must not panic.** The other direction is not ours to guard: a callback is an
//!   `extern "C"` function, and Rust aborts the process rather than let a panic unwind out of one.
//!   There is no frame of ours between the panic and that abort, so a caller whose callback can
//!   fail must return `false` and carry the reason itself.
//! * **Every pointer is checked.** A null where one is not allowed is an error, never a
//!   dereference.
//! * **Nothing is freed twice and nothing is freed by the caller's allocator.** Anything this
//!   library hands out is released by the matching `rectilis_*_free`.
//! * **An out parameter is written only on success.** A caller that ignores the return value and
//!   reads the output gets what it had, not something half built.
//!
//! ## Errors
//!
//! A function that can fail takes a final `RectilisError**`. It returns `false` (or a null handle)
//! and writes an error there, which the caller reads with `rectilis_error_message` and releases
//! with `rectilis_error_free`. Passing null for that parameter is allowed: the error is then
//! dropped rather than reported.
//!
//! An error also carries a machine code from the engine's one table (`rectilis_error_code`), the
//! exit code the command line gives the same failure (`rectilis_error_exit_code`) and, when it is
//! a limit that was passed, the limit as numbers (`rectilis_error_limit`).
#![allow(unsafe_code)]
#![deny(missing_docs)]

use std::ffi::{CStr, CString, c_char, c_void};
use std::num::NonZeroU64;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::ptr;

use rectilis_geom::{BoolOp, BooleanError, OctRegion, Region, Transform};
use rectilis_index::build::IndexOptions;
use rectilis_index::diff::{self, DiffOptions, Side};
use rectilis_index::error::boolean_code;
use rectilis_index::findings::{
    Change, CheckError, Finding, Group, Operand, Rule, Walk, check, compare,
};
use rectilis_index::layout_ops::OpError;
use rectilis_index::layout_ops::apply::{apply, open_inputs};
use rectilis_index::layout_ops::recipe::Recipe;
use rectilis_index::locate::{Found, LocateError, go_to, place_window, point_span};
use rectilis_index::model::LayerKey;
use rectilis_index::model::{CellId, Control};
use rectilis_index::pick::{
    MEASURE_REACH, MeasureAt, Measured, PairKind, Unmeasured, measure_bytes,
};
use rectilis_index::placements::{CellOrder, cell_rows};
use rectilis_index::query::{LayerFilter, Query, QueryEvent, QueryOptions, ResultForm, ShapeBatch};
use rectilis_index::totals::expanded_totals;
use rectilis_index::view::{View, ViewEntry, ViewError, ViewList, portable_path};
use rectilis_index::{ErrorCode, Index, IndexError, Limit, open_or_build};

/// An opened index. Released with `rectilis_index_close`.
pub struct RectilisIndex {
    index: Index,
    /// What a go-to's queries are sized within.
    memory_budget: u64,
}

/// Why a call failed. Released with `rectilis_error_free`.
pub struct RectilisError {
    code: ErrorCode,
    code_text: CString,
    message: CString,
    limit: Option<(Limit, CString)>,
}

/// The limit a failure hit, as `rectilis_error_limit` fills it.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct RectilisLimit {
    /// Which limit, by a stable name. The string is the error's, valid until the error is freed.
    pub name: *const c_char,
    /// The value the limit had.
    pub limit: u64,
    /// What the work needed. Read it only when `has_need` is set.
    pub need: u64,
    /// Whether the engine knows the need. A flag and not a 0, because a caller that compared
    /// with 0 would take an unknown need for one the limit holds.
    pub has_need: bool,
    /// Set when the work stopped at the limit, so `need` is a floor and not the whole need.
    pub need_at_least: bool,
    /// The memory budget to pass instead. Read it only when `has_suggested` is set.
    pub suggested: u64,
    /// Whether raising the memory budget is the remedy, and `suggested` the budget to pass.
    pub has_suggested: bool,
}

/// A failure on its way to the caller: a code from the engine's one table, the message and the
/// limit that was hit. There is no way to make one without a code.
struct Failure {
    code: ErrorCode,
    message: String,
    limit: Option<Limit>,
}

impl Failure {
    fn new(code: ErrorCode, message: impl Into<String>) -> Failure {
        Failure {
            code,
            message: message.into(),
            limit: None,
        }
    }

    fn null(message: impl Into<String>) -> Failure {
        Failure::new(ErrorCode::NullArgument, message)
    }

    fn invalid(message: impl Into<String>) -> Failure {
        Failure::new(ErrorCode::InvalidArgument, message)
    }

    /// The same failure with `prefix` in front of its message.
    fn at(mut self, prefix: impl std::fmt::Display) -> Failure {
        self.message = format!("{prefix}: {}", self.message);
        self
    }
}

impl From<IndexError> for Failure {
    fn from(e: IndexError) -> Failure {
        Failure {
            code: e.code(),
            message: e.to_string(),
            limit: e.limit(),
        }
    }
}

impl From<CheckError> for Failure {
    fn from(e: CheckError) -> Failure {
        Failure {
            code: e.code(),
            message: e.to_string(),
            limit: e.limit(),
        }
    }
}

impl From<diff::DiffError> for Failure {
    fn from(e: diff::DiffError) -> Failure {
        Failure {
            code: e.code(),
            message: e.to_string(),
            limit: e.limit(),
        }
    }
}

impl From<OpError> for Failure {
    fn from(e: OpError) -> Failure {
        Failure {
            code: e.code,
            message: e.message,
            limit: e.limit,
        }
    }
}

impl From<BooleanError> for Failure {
    fn from(e: BooleanError) -> Failure {
        Failure::new(boolean_code(&e), e.to_string())
    }
}

/// A box in database units, `x1 <= x2` and `y1 <= y2`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct RectilisRect {
    /// The lower x bound.
    pub x1: i64,
    /// The lower y bound.
    pub y1: i64,
    /// The upper x bound, inside the box rather than one past it.
    pub x2: i64,
    /// The upper y bound, inside the box rather than one past it.
    pub y2: i64,
}

/// What a file says about itself.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct RectilisInfo {
    /// Metres per database unit: the physical size of one coordinate step.
    pub meters_per_dbu: f64,
    /// User units per database unit, as the file declares them.
    pub user_units_per_dbu: f64,
    /// Cells the index holds, ghosts included.
    pub cell_count: u32,
    /// 1 for GDSII, 2 for OASIS.
    pub format: u32,
}

/// What the index stores about one cell, without reading any of the cell.
///
/// `rectilis_index_info` is this for the file; the figures here are the ones `rectilis stats` reported
/// per cell and no library call could reach. The name and the box have calls of their own
/// (`rectilis_cell_name`, `rectilis_cell_bbox`) and are not repeated here. The struct is named apart
/// from the call that fills it because C has one namespace for both, and `rectilis_cell_info` is the
/// better name for the call.
///
/// Whether the index chose to tile the cell is deliberately not here: it is a property of how the
/// index stored the cell rather than of what the file holds, and a caller cannot act on it - every
/// windowed read already uses the tiles where they exist.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct RectilisCellFigures {
    /// How many shape records the cell's own definition holds, a repetition counted once.
    pub shape_records: u64,
    /// How many text records it holds, a repetition counted once.
    pub text_records: u64,
    /// How many placements it holds, repetitions counted per copy.
    pub instance_count: u64,
    /// How far the hierarchy goes below it: 0 for a cell that places nothing.
    pub depth_below: u32,
    /// It is placed somewhere and never defined, so it holds nothing.
    pub ghost: bool,
}

/// How two files are compared. Zero for each field is the default: a region side chosen from the
/// area, every difference reported, and a pair that fingerprints alike answered at once.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct RectilisDiffOptions {
    /// The side of the square regions the area is walked in, or 0 to choose one.
    pub region_side: u64,
    /// Ignore a difference that vanishes when shrunk by this much on every side.
    pub sliver: u64,
    /// Non-zero compares region by region even when the two cells fingerprint alike.
    pub no_skip_identical: u8,
    /// Non-zero compares every region, instead of reading both hierarchies first and comparing
    /// only the regions where they do not already agree.
    pub no_skip_shared: u8,
    /// Layers to compare, as `layer_count` pairs of `layer, datatype`, or null for every layer
    /// either file holds.
    ///
    /// The layers left out are never read, so comparing the metals costs the metals rather than
    /// trimming a whole-file answer. A zeroed options struct therefore asks for every layer,
    /// which is what a caller that does not know about this field gets.
    pub layers: *const u64,
    /// How many pairs `layers` holds. Ignored when `layers` is null. A list of none is refused,
    /// as on every surface: it would compare nothing and report clean.
    pub layer_count: usize,
}

impl RectilisDiffOptions {
    /// The layers this asks for.
    ///
    /// # Safety
    /// `layers` must be null, or point at `layer_count * 2` readable `uint64_t`.
    unsafe fn layer_filter(&self) -> Result<LayerFilter, Failure> {
        if self.layers.is_null() {
            return Ok(LayerFilter::All);
        }
        // A pointer with no pairs is an empty list, which the comparison refuses: "no layers" and
        // "every layer" are what a caller most easily confuses, and one of them is a false pass.
        let pairs = self
            .layer_count
            .checked_mul(2)
            .ok_or_else(|| Failure::invalid("the layer count is past what can be read"))?;
        // SAFETY: the caller promises `layers` points at that many readable values.
        let flat = unsafe { std::slice::from_raw_parts(self.layers, pairs) };
        Ok(LayerFilter::Only(
            (0..self.layer_count)
                .map(|i| LayerKey {
                    layer: flat[i * 2],
                    datatype: flat[i * 2 + 1],
                })
                .collect(),
        ))
    }
}

/// What a comparison came to.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct RectilisDiffSummary {
    /// The area the difference covers over every layer, in square database units.
    ///
    /// `UINT64_MAX` means the area is past what 64 bits hold, which needs a difference more than
    /// four billion database units on a side.
    pub area: u64,
    /// Layers that differ.
    pub layers: u64,
    /// Regions compared; 0 when the two fingerprinted alike.
    pub regions_compared: u64,
    /// Regions the two hierarchies were shown to share, so nothing in them was read.
    pub regions_skipped: u64,
    /// Non-zero when every layer was compared exactly. Zero means a layer could not be, or a cell's
    /// geometry had to be rounded, so the answer is not a verdict on the whole layout.
    pub complete: u8,
    /// Non-zero when the two fingerprinted alike and nothing was compared.
    pub skipped_identical: u8,
    /// Cells whose geometry had to be rounded onto the database grid to be read, which happens
    /// under a placement turned by anything but a right angle. Non-zero means the area is wrong
    /// by up to a unit on each coordinate where those cells reach, and `complete` is zero.
    pub rounded_cells: u64,
}

/// An area of the plane: what a merge or a boolean operation comes to. Released with
/// `rectilis_region_free`.
///
/// Held as rectangles that tile the area without overlapping, so its area and perimeter are exact
/// however it was arrived at. `rectilis_region_rings` is how it becomes shapes again.
pub struct RectilisRegion {
    region: Region,
}

/// An area of the plane whose edges may be at forty-five degrees, which `RectilisRegion` cannot
/// hold.
///
/// Held as trapezoids with vertical sides, and measured in halves and eighths of a database unit
/// rather than whole ones, which is what keeps it exact: a vertex where two diagonal edges cross
/// sits at a half unit and no whole-unit answer could place it. Free it with
/// `rectilis_oct_region_free`.
pub struct RectilisOctRegion {
    region: OctRegion,
}

/// Every connected piece of an `RectilisRegion`, released with `rectilis_components_free`.
///
/// Held rather than walked, because the search settles every piece at once and there is nothing
/// to stream. `rectilis_components_at` hands back a borrowed region that lives exactly as long as
/// this handle, so a caller frees this and not the pieces.
pub struct RectilisComponents {
    pieces: Vec<RectilisRegion>,
}

/// Every connected piece of an `RectilisOctRegion`, released with `rectilis_oct_components_free`.
///
/// As `RectilisComponents` is, and borrowed the same way.
pub struct RectilisOctComponents {
    pieces: Vec<RectilisOctRegion>,
}

/// Which boolean operation. Each operand is the union of its polygons, which is what a layer of a
/// layout means.
#[repr(C)]
#[derive(Clone, Copy)]
pub enum RectilisBoolOp {
    /// Where both cover.
    And = 0,
    /// Where either covers.
    Or = 1,
    /// Where the first covers and the second does not.
    Not = 2,
    /// Where one covers and the other does not.
    Xor = 3,
}

/// Called once for each ring of a region's outline. Return `false` to stop.
///
/// `xy` holds `points * 2` coordinates, x then y, and is valid only for the call. A ring runs
/// anticlockwise for an outer boundary and clockwise for a hole.
pub type RectilisRingFn =
    Option<unsafe extern "C" fn(user: *mut c_void, xy: *const i64, points: usize) -> bool>;

/// Called once for each polygon of a query. Return `false` to stop the walk.
///
/// `xy` holds `points * 2` coordinates, x then y, and is valid only for the call.
pub type RectilisPolygonFn = Option<
    unsafe extern "C" fn(
        user: *mut c_void,
        layer: u64,
        datatype: u64,
        xy: *const i64,
        points: usize,
    ) -> bool,
>;

/// Called once for each layer a file uses, ascending. Return `false` to stop.
///
/// A list and not a count with an index, because the layers come from a section of the index that
/// is read whole: a count and a per-index call would read it once for each layer.
pub type RectilisLayerKeyFn =
    Option<unsafe extern "C" fn(user: *mut c_void, layer: u64, datatype: u64) -> bool>;

/// Called once for each of a file's top cells, in the order the index holds them. Return `false`
/// to stop.
///
/// A list and not a count with an index, for the reason `RectilisLayerKeyFn` gives: these come
/// from a section of the index that is read whole. Nothing here is owned by the caller - a cell
/// is a number - which is why this is a walk rather than the handle `rectilis_region_components`
/// hands back for pieces that have to be freed.
pub type RectilisCellFn = Option<unsafe extern "C" fn(user: *mut c_void, cell: u32) -> bool>;

/// Called once for each layer one cell's own definition holds, ascending. Return `false` to stop.
///
/// `records` is how many records the definition holds and `expanded` how many that is once every
/// **repetition** inside it is counted separately. Neither looks below the cell, so these added up
/// over `rectilis_cells` give the file's size in records rather than what the hierarchy holds -
/// `rectilis_cell_layer_totals` answers that. `text` says the count is of texts and not shapes.
pub type RectilisLayerCountFn = Option<
    unsafe extern "C" fn(
        user: *mut c_void,
        layer: u64,
        datatype: u64,
        text: bool,
        records: u64,
        expanded: u64,
    ) -> bool,
>;

/// Called once for each layer the hierarchy at a cell holds, ascending. Return `false` to stop.
///
/// One number and not two, because a hierarchy total has no stored form to report: `expanded`
/// counts a placed cell once per placement, and a repetition inside it once per copy.
pub type RectilisLayerTotalFn = Option<
    unsafe extern "C" fn(
        user: *mut c_void,
        layer: u64,
        datatype: u64,
        text: bool,
        expanded: u64,
    ) -> bool,
>;

/// Called once for each row of a cell list, in the order asked for. Return `false` to stop.
///
/// `name` is zero-terminated UTF-8, valid only for the call. `area` is the cell's box's area in
/// square database units, 0 for a cell with no box: a `double`, exact up to 2^53, since a box area
/// can pass what 64 bits hold. `placements` is how many times the cell is placed under the top,
/// repetitions counted, and `shapes` what its own definition holds, repetitions expanded, texts
/// not counted.
pub type RectilisCellRowFn = Option<
    unsafe extern "C" fn(
        user: *mut c_void,
        cell: u32,
        name: *const c_char,
        area: f64,
        placements: u64,
        shapes: u64,
    ) -> bool,
>;

/// A cell list sorted by name.
pub const RECTILIS_CELL_ORDER_NAME: u32 = 0;
/// A cell list sorted by box area, the largest first.
pub const RECTILIS_CELL_ORDER_AREA: u32 = 1;
/// A cell list sorted by placements under the top, the most first.
pub const RECTILIS_CELL_ORDER_PLACEMENTS: u32 = 2;
/// A cell list sorted by own shapes, the most first.
pub const RECTILIS_CELL_ORDER_SHAPES: u32 = 3;

/// Called once for each layer name a file carries, in file order. Return `false` to stop.
///
/// `name` is zero-terminated UTF-8, valid only for the call. The ranges are inclusive, and `text`
/// says which table they belong to: with it set they are a textlayer and texttype range rather
/// than a layer and datatype one, so a caller mapping a name onto geometry has to skip those or
/// it will read a layer no shape is on.
pub type RectilisLayerNameFn = Option<
    unsafe extern "C" fn(
        user: *mut c_void,
        name: *const c_char,
        layer_lo: u64,
        layer_hi: u64,
        datatype_lo: u64,
        datatype_hi: u64,
        text: bool,
    ) -> bool,
>;

/// A [`RectilisPropertyValue`] that is a real, in `real`.
pub const RECTILIS_PROPERTY_REAL: u32 = 0;
/// An unsigned integer, in `uint`.
pub const RECTILIS_PROPERTY_UINT: u32 = 1;
/// A signed integer, in `sint`.
pub const RECTILIS_PROPERTY_SINT: u32 = 2;
/// Text, UTF-8, in `bytes` and `len`.
pub const RECTILIS_PROPERTY_STRING: u32 = 3;
/// Bytes that need not be text, in `bytes` and `len`.
pub const RECTILIS_PROPERTY_BYTES: u32 = 4;

/// One value of a property. `kind` is one of the `RECTILIS_PROPERTY_` constants and says which
/// field holds it; the others are zero. `bytes` is valid only for the call it is handed to and is
/// not zero-terminated.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct RectilisPropertyValue {
    /// Which field holds the value.
    pub kind: u32,
    /// A real.
    pub real: f64,
    /// An unsigned integer.
    pub uint: u64,
    /// A signed integer.
    pub sint: i64,
    /// Text or bytes.
    pub bytes: *const u8,
    /// How many bytes `bytes` points at.
    pub len: usize,
}

/// Called once for each property. Return `false` to stop.
///
/// `element` is -1 for a property of the cell itself (or of the file), else the element's place
/// among its cell's shapes, texts and instances in the order the file holds them. `name` is
/// zero-terminated UTF-8 and it and `values` are valid only for the call. A GDSII property is
/// named `S_GDS_PROPERTY`, as OASIS names one: the attribute number, then the value's bytes.
pub type RectilisPropertyFn = Option<
    unsafe extern "C" fn(
        user: *mut c_void,
        element: i64,
        name: *const c_char,
        values: *const RectilisPropertyValue,
        count: usize,
    ) -> bool,
>;

/// Hands each property to `each` until it returns false; `Ok(false)` when it stopped.
///
/// # Safety
/// `each` must be a valid function pointer.
unsafe fn each_property(
    each: RectilisPropertyFn,
    user: *mut c_void,
    element: i64,
    list: &[rectilis_index::properties::Property],
) -> Result<bool, Failure> {
    use rectilis_index::properties::PropertyValue as V;
    let Some(each) = each else {
        return Err(Failure::null("the callback is null"));
    };
    for p in list {
        let name = CString::new(p.name.as_str()).map_err(|_| {
            Failure::new(ErrorCode::InvalidInput, "a property name held a zero byte")
        })?;
        let values: Vec<RectilisPropertyValue> = p
            .values
            .iter()
            .map(|v| {
                let mut out = RectilisPropertyValue {
                    kind: RECTILIS_PROPERTY_REAL,
                    real: 0.0,
                    uint: 0,
                    sint: 0,
                    bytes: ptr::null(),
                    len: 0,
                };
                match v {
                    V::Real(r) => out.real = *r,
                    V::UInt(n) => (out.kind, out.uint) = (RECTILIS_PROPERTY_UINT, *n),
                    V::SInt(n) => (out.kind, out.sint) = (RECTILIS_PROPERTY_SINT, *n),
                    V::String(s) => {
                        (out.kind, out.bytes, out.len) =
                            (RECTILIS_PROPERTY_STRING, s.as_ptr(), s.len())
                    }
                    V::Bytes(b) => {
                        (out.kind, out.bytes, out.len) =
                            (RECTILIS_PROPERTY_BYTES, b.as_ptr(), b.len())
                    }
                }
                out
            })
            .collect();
        // SAFETY: `each` is the caller's function; `name` and `values` outlive the call.
        if !unsafe { each(user, element, name.as_ptr(), values.as_ptr(), values.len()) } {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Called once for each text label of a query. Return `false` to stop.
///
/// `text` is zero-terminated UTF-8, valid only for the call, and `x` and `y` are in output
/// coordinates.
pub type RectilisLabelFn = Option<
    unsafe extern "C" fn(
        user: *mut c_void,
        layer: u64,
        datatype: u64,
        text: *const c_char,
        x: i64,
        y: i64,
    ) -> bool,
>;

/// Called once for each layer a comparison found a difference on. Return `false` to stop.
///
/// `area` is in square database units, and `at` is the box that layer's difference fits in, in
/// whole database units too.
pub type RectilisLayerFn = Option<
    unsafe extern "C" fn(
        user: *mut c_void,
        layer: u64,
        datatype: u64,
        area: u64,
        at: RectilisRect,
    ) -> bool,
>;

/// Called once for each layer an octilinear comparison found a difference on. Return `false` to
/// stop.
///
/// The same shape as `rectilis_layer_fn` and a type of its own because `area_eighths` is in eighths
/// of a square database unit, which is eight times the number the other one is handed. C has no
/// way to keep the two apart but the name, so the name is where the unit is kept.
///
/// **`at` is in whole database units**, unlike everything else octilinear, and it is the one thing
/// here whose name cannot say so. An octilinear region's own box is in half units, because its
/// extreme can be where two diagonals cross; this one is that box rounded *outward* to whole
/// units, which keeps it a box the difference fits in. Rounding inward would not, which is why the
/// rounding is done here rather than left to a caller.
pub type RectilisOctLayerFn = Option<
    unsafe extern "C" fn(
        user: *mut c_void,
        layer: u64,
        datatype: u64,
        area_eighths: u64,
        at: RectilisRect,
    ) -> bool,
>;

/// What an octilinear comparison came to.
///
/// The same as `rectilis_diff_summary` but for the unit of its area, and a type of its own for that
/// reason: a field called `area` holding eighths would be eight times what every reader of the
/// other struct expects, and nothing in the struct would say so.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct RectilisOctDiffSummary {
    /// The area the difference covers over every layer, in eighths of a square database unit.
    ///
    /// `UINT64_MAX` means the area is past what 64 bits hold, which needs a difference covering
    /// more than two billion database units on a side. It is saturated rather than rounded,
    /// because a rounded area in a field that says it is exact is the mistake this engine exists
    /// to stop - and it cannot mean anything else, since an octilinear area is always a whole
    /// number of eighths.
    pub area_eighths: u64,
    /// Layers that differ.
    pub layers: u64,
    /// Regions compared; 0 when the two fingerprinted alike.
    pub regions_compared: u64,
    /// Regions the two hierarchies were shown to share, so nothing in them was read.
    pub regions_skipped: u64,
    /// Non-zero when every layer was compared exactly. Zero means a layer could not be, or a
    /// cell's geometry had to be rounded, so the answer is not a verdict on the whole layout.
    pub complete: u8,
    /// Non-zero when the two fingerprinted alike and nothing was compared.
    pub skipped_identical: u8,
    /// Cells whose geometry had to be rounded onto the database grid to be read, which happens
    /// under a placement turned by anything but a right angle. Non-zero means the area is wrong by
    /// up to a unit on each coordinate where those cells reach, and `complete` is zero.
    ///
    /// Choosing the octilinear engine does **not** help with this. The rounding happens in the
    /// query, before either engine sees a polygon: a shape whose own edges are diagonal comes out
    /// of such a placement axis-aligned, so there is nothing left for an engine to refuse or to
    /// take exactly.
    pub rounded_cells: u64,
}

// ---------------------------------------------------------------------------------------
// Keeping the boundary.
// ---------------------------------------------------------------------------------------

/// Runs `body`, turning a failure or a panic into an error at `out_err` and returning `fallback`.
fn guard<T>(
    out_err: *mut *mut RectilisError,
    fallback: T,
    body: impl FnOnce() -> Result<T, Failure>,
) -> T {
    match catch_unwind(AssertUnwindSafe(body)) {
        Ok(Ok(value)) => value,
        Ok(Err(failure)) => {
            report(out_err, failure);
            fallback
        }
        // A panic must not unwind into C. The message is deliberately plain: whatever it was, the
        // library is the thing that went wrong.
        Err(_) => {
            report(
                out_err,
                Failure::new(
                    ErrorCode::Internal,
                    "rectilis panicked; the call did nothing",
                ),
            );
            fallback
        }
    }
}

fn report(out_err: *mut *mut RectilisError, failure: Failure) {
    if out_err.is_null() {
        return;
    }
    let message = CString::new(failure.message)
        .unwrap_or_else(|_| CString::new("the error message held a zero byte").unwrap());
    // Codes and limit names are literals of this workspace with no zero byte in them.
    let boxed = Box::new(RectilisError {
        code: failure.code,
        code_text: CString::new(failure.code.as_str()).unwrap_or_default(),
        message,
        limit: failure
            .limit
            .map(|l| (l, CString::new(l.name).unwrap_or_default())),
    });
    // SAFETY: `out_err` is not null and the caller promises it points at a writable pointer.
    unsafe { ptr::write(out_err, Box::into_raw(boxed)) };
}

/// A borrowed C string as a path, or an error naming the parameter.
///
/// # Safety
/// `s` must be null or a valid NUL-terminated string.
unsafe fn path_of(s: *const c_char, what: &str) -> Result<PathBuf, Failure> {
    if s.is_null() {
        return Err(Failure::null(format!("{what} is null")));
    }
    // SAFETY: not null, and the caller promises it is NUL-terminated.
    let bytes = unsafe { CStr::from_ptr(s) };
    bytes
        .to_str()
        .map(|s| PathBuf::from(Path::new(s)))
        .map_err(|_| Failure::invalid(format!("{what} is not valid UTF-8")))
}

/// A borrowed handle, or an error.
///
/// # Safety
/// `handle` must be null or a pointer this library gave out and has not freed.
unsafe fn index_of(handle: *const RectilisIndex) -> Result<&'static Index, Failure> {
    if handle.is_null() {
        return Err(Failure::null("the index handle is null"));
    }
    // SAFETY: not null, and the caller promises it is live.
    Ok(unsafe { &(*handle).index })
}

impl From<RectilisRect> for rectilis_geom::Rect {
    fn from(r: RectilisRect) -> Self {
        rectilis_geom::Rect::from_points(
            rectilis_geom::Point::new(r.x1, r.y1),
            rectilis_geom::Point::new(r.x2, r.y2),
        )
    }
}

impl From<rectilis_geom::Rect> for RectilisRect {
    fn from(r: rectilis_geom::Rect) -> Self {
        RectilisRect {
            x1: r.min.x,
            y1: r.min.y,
            x2: r.max.x,
            y2: r.max.y,
        }
    }
}

// ---------------------------------------------------------------------------------------
// Errors.
// ---------------------------------------------------------------------------------------

/// The message of an error, valid until it is freed. Never null.
///
/// # Safety
/// `err` must be a pointer this library gave out and has not freed.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rectilis_error_message(err: *const RectilisError) -> *const c_char {
    if err.is_null() {
        return c"the error is null".as_ptr();
    }
    // SAFETY: not null, and the caller promises it is live.
    unsafe { (*err).message.as_ptr() }
}

/// The machine code of an error: one of the codes in `docs/errors.md`, such as `unknown_cell`.
/// Valid until the error is freed, and never null. A code is never renamed, so this is what a
/// caller compares; the message is for a person.
///
/// # Safety
/// `err` must be a pointer this library gave out and has not freed.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rectilis_error_code(err: *const RectilisError) -> *const c_char {
    if err.is_null() {
        return c"null_argument".as_ptr();
    }
    // SAFETY: not null, and the caller promises it is live.
    unsafe { (*err).code_text.as_ptr() }
}

/// The exit code the command line gives the same failure: 1 for a wrong request, 2 for input that
/// could not be read or was refused, 3 for I/O, 101 when the library itself failed.
///
/// # Safety
/// `err` must be a pointer this library gave out and has not freed.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rectilis_error_exit_code(err: *const RectilisError) -> i32 {
    if err.is_null() {
        return i32::from(ErrorCode::NullArgument.class().exit_code());
    }
    // SAFETY: not null, and the caller promises it is live.
    i32::from(unsafe { (*err).code }.class().exit_code())
}

/// The limit an error hit. Returns `true` and fills `out` when the failure is a limit, and
/// `false`, leaving `out` alone, when it is not or when either pointer is null.
///
/// # Safety
/// `err` must be null or a pointer this library gave out and has not freed; `out` must be null
/// or point at a writable `RectilisLimit`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rectilis_error_limit(
    err: *const RectilisError,
    out: *mut RectilisLimit,
) -> bool {
    if err.is_null() || out.is_null() {
        return false;
    }
    // SAFETY: not null, and the caller promises it is live.
    let Some((limit, name)) = (unsafe { &(*err).limit }) else {
        return false;
    };
    let filled = RectilisLimit {
        name: name.as_ptr(),
        limit: limit.limit,
        need: limit.need.unwrap_or(0),
        has_need: limit.need.is_some(),
        need_at_least: limit.need_at_least,
        suggested: limit.suggested.unwrap_or(0),
        has_suggested: limit.suggested.is_some(),
    };
    // SAFETY: not null, and the caller promises it is writable.
    unsafe { ptr::write(out, filled) };
    true
}

/// Releases an error. Null is allowed and does nothing.
///
/// # Safety
/// `err` must be null, or a pointer this library gave out and has not freed.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rectilis_error_free(err: *mut RectilisError) {
    if err.is_null() {
        return;
    }
    // SAFETY: not null, and the caller promises it is live and unfreed.
    drop(unsafe { Box::from_raw(err) });
}

/// Releases a string this library gave out. Null is allowed and does nothing.
///
/// # Safety
/// `s` must be null, or a string this library gave out and has not freed.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rectilis_string_free(s: *mut c_char) {
    if s.is_null() {
        return;
    }
    // SAFETY: not null, and the caller promises this library allocated it.
    drop(unsafe { CString::from_raw(s) });
}

/// The library's version, a static string that is never freed.
#[unsafe(no_mangle)]
pub extern "C" fn rectilis_version() -> *const c_char {
    c"0.1.0".as_ptr()
}

// ---------------------------------------------------------------------------------------
// Opening.
// ---------------------------------------------------------------------------------------

/// Opens `path`, building its index first if there is none or it is stale.
///
/// `index_path` may be null for the default place beside the layout, or in the directory the
/// environment variable `RECTILIS_INDEX_DIR` names when it is set, so that nothing is written
/// beside the layout. `memory_budget` may be 0 for the default (2 GiB); any other value under
/// 64 MiB is `memory_budget_too_small`, as it is on the command line and in Python, whether or
/// not the index has to be built. Returns null on failure.
///
/// # Safety
/// `path` must be a valid NUL-terminated string; `index_path` must be null or one. `out_err` must
/// be null or point at a writable pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rectilis_index_open(
    path: *const c_char,
    index_path: *const c_char,
    memory_budget: u64,
    out_err: *mut *mut RectilisError,
) -> *mut RectilisIndex {
    guard(out_err, ptr::null_mut(), || {
        // SAFETY: the caller's promise about `path` and `index_path`.
        let source = unsafe { path_of(path, "the layout path") }?;
        let beside = if index_path.is_null() {
            None
        } else {
            Some(unsafe { path_of(index_path, "the index path") }?)
        };
        let mut options = IndexOptions::default();
        if memory_budget > 0 {
            options = options.with_memory_budget(memory_budget)?;
        }
        let (index, _report) = open_or_build(&source, beside.as_deref(), &options, &mut |_| {})
            .map_err(|e| Failure::from(e).at(source.display()))?;
        Ok(Box::into_raw(Box::new(RectilisIndex {
            index,
            memory_budget: options.memory_budget,
        })))
    })
}

/// Releases an index. Null is allowed and does nothing.
///
/// # Safety
/// `handle` must be null, or a pointer `rectilis_index_open` gave out and has not freed.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rectilis_index_close(handle: *mut RectilisIndex) {
    if handle.is_null() {
        return;
    }
    // SAFETY: not null, and the caller promises it is live and unfreed.
    drop(unsafe { Box::from_raw(handle) });
}

/// What the file says about itself. Writes `out` and returns true on success.
///
/// # Safety
/// `handle` must be live and `out` must point at a writable `RectilisInfo`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rectilis_index_info(
    handle: *const RectilisIndex,
    out: *mut RectilisInfo,
    out_err: *mut *mut RectilisError,
) -> bool {
    guard(out_err, false, || {
        // SAFETY: the caller's promise about `handle`.
        let index = unsafe { index_of(handle) }?;
        if out.is_null() {
            return Err(Failure::null("the output is null"));
        }
        let header = index.header();
        let info = RectilisInfo {
            meters_per_dbu: header.meters_per_dbu,
            user_units_per_dbu: header.user_units_per_dbu,
            cell_count: index.cell_count(),
            format: match header.kind {
                rectilis_index::format::SourceKind::Gds => 1,
                _ => 2,
            },
        };
        // SAFETY: checked not null just above.
        unsafe { ptr::write(out, info) };
        Ok(true)
    })
}

// ---------------------------------------------------------------------------------------
// Cells.
// ---------------------------------------------------------------------------------------

/// The file's one top cell, or an error naming the others when it has several.
///
/// # Safety
/// `handle` must be live and `out` must point at a writable `uint32_t`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rectilis_top_cell(
    handle: *const RectilisIndex,
    out: *mut u32,
    out_err: *mut *mut RectilisError,
) -> bool {
    guard(out_err, false, || {
        // SAFETY: the caller's promise about `handle`.
        let index = unsafe { index_of(handle) }?;
        if out.is_null() {
            return Err(Failure::null("the output is null"));
        }
        let tops = index.top_cells();
        match tops.as_slice() {
            [only] => {
                // SAFETY: checked not null just above.
                unsafe { ptr::write(out, only.0) };
                Ok(true)
            }
            [] => Err(Failure::new(
                ErrorCode::NoTopCell,
                "the layout has no top cell",
            )),
            many => Err(Failure::new(
                ErrorCode::SeveralTopCells,
                format!(
                    "the layout has {} top cells; list them with rectilis_top_cells, or name one with \
                 rectilis_cell_by_name",
                    many.len()
                ),
            )),
        }
    })
}

/// Every top cell of the file: the cells nothing else places.
///
/// `rectilis_top_cell` is for the common file with one, and fails on a file with several because
/// there is no one answer. This is how a caller learns what those several are - without it the
/// failure names a count and the error's advice, to name a cell, needs a name the caller has no
/// way to get.
///
/// # Safety
/// `handle` must be live and `each` must be a valid function pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rectilis_top_cells(
    handle: *const RectilisIndex,
    each: RectilisCellFn,
    user: *mut c_void,
    out_err: *mut *mut RectilisError,
) -> bool {
    guard(out_err, false, || {
        // SAFETY: the caller's promise about `handle`.
        let index = unsafe { index_of(handle) }?;
        let Some(each) = each else {
            return Err(Failure::null("the callback is null"));
        };
        for cell in index.top_cells() {
            // SAFETY: `each` is the caller's function.
            if !unsafe { each(user, cell.0) } {
                break;
            }
        }
        Ok(true)
    })
}

/// Every cell of the file, in the order the index holds them.
///
/// `rectilis_top_cells` gives the cells nothing places; this gives all of them, which is what a
/// caller needs to ask something of each. The ids are the index's own and nothing promises they
/// run from zero, so this is a walk rather than a range the caller builds from
/// `rectilis_index_info`'s `cell_count`.
///
/// # Safety
/// `handle` must be live and `each` must be a valid function pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rectilis_cells(
    handle: *const RectilisIndex,
    each: RectilisCellFn,
    user: *mut c_void,
    out_err: *mut *mut RectilisError,
) -> bool {
    guard(out_err, false, || {
        // SAFETY: the caller's promise about `handle`.
        let index = unsafe { index_of(handle) }?;
        let Some(each) = each else {
            return Err(Failure::null("the callback is null"));
        };
        for cell in index.cells() {
            // SAFETY: `each` is the caller's function.
            if !unsafe { each(user, cell.0) } {
                break;
            }
        }
        Ok(true)
    })
}

/// What one cell's own definition holds, per layer, from the counts the index stores.
///
/// Nothing is read to answer this, and no query could answer it: `rectilis_query_polygons` flattens
/// the hierarchy, so counting its output gives what the hierarchy holds - after reading every
/// shape in the file - and never what a cell stores.
///
/// # Safety
/// `handle` must be live and `each` must be a valid function pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rectilis_cell_layer_counts(
    handle: *const RectilisIndex,
    cell: u32,
    each: RectilisLayerCountFn,
    user: *mut c_void,
    out_err: *mut *mut RectilisError,
) -> bool {
    guard(out_err, false, || {
        // SAFETY: the caller's promise about `handle`.
        let index = unsafe { index_of(handle) }?;
        let Some(each) = each else {
            return Err(Failure::null("the callback is null"));
        };
        let counts = index.layer_counts(CellId(cell)).map_err(Failure::from)?;
        for c in counts {
            // SAFETY: `each` is the caller's function.
            if !unsafe {
                each(
                    user,
                    c.key.layer,
                    c.key.datatype,
                    c.text,
                    c.records,
                    c.expanded,
                )
            } {
                break;
            }
        }
        Ok(true)
    })
}

/// What the hierarchy at `cell` holds, per layer, counting a placed cell once per placement.
///
/// This is how many shapes a chip has, where `rectilis_cell_layer_counts` is how many a file
/// stores: a cell placed eight times contributes its shapes eight times here and once there. The
/// two are easy to confuse and one of them is always the wrong answer to the question asked.
///
/// Computed from the stored child counts rather than by walking placements, so the cost is one
/// pass over the cells below `cell`. That pass is per call, so asking for every cell of a deep
/// file costs it once each; the question this answers is usually about a top cell.
///
/// # Safety
/// `handle` must be live and `each` must be a valid function pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rectilis_cell_layer_totals(
    handle: *const RectilisIndex,
    cell: u32,
    each: RectilisLayerTotalFn,
    user: *mut c_void,
    out_err: *mut *mut RectilisError,
) -> bool {
    guard(out_err, false, || {
        // SAFETY: the caller's promise about `handle`.
        let index = unsafe { index_of(handle) }?;
        let Some(each) = each else {
            return Err(Failure::null("the callback is null"));
        };
        let id = CellId(cell);
        // The cell has to exist before the totals are asked for: a walk from an id the index does
        // not have would report an empty hierarchy rather than a mistake.
        index.cell(id).map_err(Failure::from)?;
        let totals = expanded_totals(index, &[id]).map_err(Failure::from)?;
        for (&(layer, datatype, text), &expanded) in totals.get(&id).into_iter().flatten() {
            // SAFETY: `each` is the caller's function.
            if !unsafe { each(user, layer, datatype, text, expanded) } {
                break;
            }
        }
        Ok(true)
    })
}

/// The cell list under `top`: every cell its hierarchy reaches, `top` included, one call of
/// `each` a row, sorted by `order` (`RECTILIS_CELL_ORDER_*`), ties by name. The viewer's cell list
/// is these rows. Computed from the stored counts, so nothing is read: one pass over the cells
/// below `top`.
///
/// # Safety
/// `handle` must be live and `each` must be a valid function pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rectilis_cell_rows(
    handle: *const RectilisIndex,
    top: u32,
    order: u32,
    each: RectilisCellRowFn,
    user: *mut c_void,
    out_err: *mut *mut RectilisError,
) -> bool {
    guard(out_err, false, || {
        // SAFETY: the caller's promise about `handle`.
        let index = unsafe { index_of(handle) }?;
        let Some(each) = each else {
            return Err(Failure::null("the callback is null"));
        };
        let order = *CellOrder::ALL.get(order as usize).ok_or_else(|| {
            Failure::invalid(format!("order {order} is not a RECTILIS_CELL_ORDER"))
        })?;
        let id = CellId(top);
        index.cell(id).map_err(Failure::from)?;
        for row in cell_rows(index, id, order, None).map_err(Failure::from)? {
            let name = CString::new(row.name)
                .map_err(|_| Failure::invalid("a cell name holds a NUL byte"))?;
            // SAFETY: `each` is the caller's function; `name` lives for the call.
            if !unsafe {
                each(
                    user,
                    row.id.0,
                    name.as_ptr(),
                    row.area as f64,
                    row.placements,
                    row.shapes,
                )
            } {
                break;
            }
        }
        Ok(true)
    })
}

/// The id of the cell called `name`, or an error.
///
/// # Safety
/// `handle` must be live, `name` a valid NUL-terminated string, `out` writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rectilis_cell_by_name(
    handle: *const RectilisIndex,
    name: *const c_char,
    out: *mut u32,
    out_err: *mut *mut RectilisError,
) -> bool {
    guard(out_err, false, || {
        // SAFETY: the caller's promise about `handle`.
        let index = unsafe { index_of(handle) }?;
        if name.is_null() || out.is_null() {
            return Err(Failure::null("the name or the output is null"));
        }
        // SAFETY: checked not null, and the caller promises NUL termination.
        let name = unsafe { CStr::from_ptr(name) }
            .to_str()
            .map_err(|_| Failure::invalid("the name is not valid UTF-8"))?;
        let id = index.cell_by_name(name).ok_or_else(|| {
            Failure::new(ErrorCode::UnknownCell, format!("no cell called {name:?}"))
        })?;
        // SAFETY: checked not null just above.
        unsafe { ptr::write(out, id.0) };
        Ok(true)
    })
}

/// The name of a cell, as a string the caller releases with `rectilis_string_free`. Null on
/// failure.
///
/// # Safety
/// `handle` must be live.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rectilis_cell_name(
    handle: *const RectilisIndex,
    cell: u32,
    out_err: *mut *mut RectilisError,
) -> *mut c_char {
    guard(out_err, ptr::null_mut(), || {
        // SAFETY: the caller's promise about `handle`.
        let index = unsafe { index_of(handle) }?;
        let info = index.cell(CellId(cell)).map_err(Failure::from)?;
        let name = CString::new(info.name)
            .map_err(|_| Failure::new(ErrorCode::InvalidInput, "the cell name held a zero byte"))?;
        Ok(name.into_raw())
    })
}

/// A cell's bounding box. False when the cell holds nothing, which is not an error, so `out_err`
/// is left alone and `out` is not written.
///
/// # Safety
/// `handle` must be live and `out` must point at a writable `RectilisRect`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rectilis_cell_bbox(
    handle: *const RectilisIndex,
    cell: u32,
    out: *mut RectilisRect,
    out_err: *mut *mut RectilisError,
) -> bool {
    guard(out_err, false, || {
        // SAFETY: the caller's promise about `handle`.
        let index = unsafe { index_of(handle) }?;
        if out.is_null() {
            return Err(Failure::null("the output is null"));
        }
        let info = index.cell(CellId(cell)).map_err(Failure::from)?;
        match info.bbox {
            Some(b) => {
                // SAFETY: checked not null just above.
                unsafe { ptr::write(out, b.into()) };
                Ok(true)
            }
            None => Ok(false),
        }
    })
}

/// The figures the index stores about one cell: records, placements, depth and whether it is a
/// ghost. Writes `out` and returns true on success.
///
/// Nothing of the cell is read to answer this, and no query can answer it either: a query reads
/// shapes, and a count of what it hands back is the hierarchy total
/// (`rectilis_cell_layer_totals`), never what the cell itself stores. The placement count, the
/// depth and the ghost flag have no other route at all.
///
/// `out` is left alone when the call fails, as everywhere in this ABI.
///
/// # Safety
/// `handle` must be live and `out` must point at a writable `RectilisCellFigures`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rectilis_cell_info(
    handle: *const RectilisIndex,
    cell: u32,
    out: *mut RectilisCellFigures,
    out_err: *mut *mut RectilisError,
) -> bool {
    guard(out_err, false, || {
        // SAFETY: the caller's promise about `handle`.
        let index = unsafe { index_of(handle) }?;
        if out.is_null() {
            return Err(Failure::null("the output is null"));
        }
        let info = index.cell(CellId(cell)).map_err(Failure::from)?;
        let figures = RectilisCellFigures {
            shape_records: info.shape_records,
            text_records: info.text_records,
            instance_count: info.instance_count,
            depth_below: info.depth_below,
            ghost: info.ghost,
        };
        // SAFETY: checked not null just above.
        unsafe { ptr::write(out, figures) };
        Ok(true)
    })
}

// ---------------------------------------------------------------------------------------
// Querying.
// ---------------------------------------------------------------------------------------

/// Every polygon of `cell` that meets `region`, flattened, one call of `each` per polygon.
///
/// `region` may be null for the whole cell. No feature size and no level of detail, so nothing is
/// summarised away.
///
/// `exact` asks to be **told** when the engine had to round geometry onto the database grid to
/// read it at all, which happens under a placement that does not carry a database unit onto a
/// database unit - a turn that is not a quarter of a circle, a magnification that is not whole, or
/// a displacement that is not whole: the call then fails with a message naming the cells, after
/// the polygons have been delivered. It does not ask for a better answer - there is none to compute, the format having no
/// coordinates between grid points - so a caller drawing a picture passes `false` and a caller
/// measuring passes `true`. `rectilis_diff_summary` carries the same fact as `rounded_cells`.
///
/// # Safety
/// `handle` must be live, `region` null or a valid `RectilisRect`, and `each` must be a function
/// that does not unwind.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rectilis_query_polygons(
    handle: *const RectilisIndex,
    cell: u32,
    region: *const RectilisRect,
    exact: bool,
    each: RectilisPolygonFn,
    user: *mut c_void,
    out_err: *mut *mut RectilisError,
) -> bool {
    guard(out_err, false, || {
        // SAFETY: the caller's promise about `handle`.
        let index = unsafe { index_of(handle) }?;
        let Some(each) = each else {
            return Err(Failure::null("the callback is null"));
        };
        let region = if region.is_null() {
            None
        } else {
            // SAFETY: the caller promises it points at a valid rect.
            Some(rectilis_geom::Rect::from(unsafe { *region }))
        };
        let query = Query {
            region,
            layers: LayerFilter::All,
            form: ResultForm::Flat,
            texts: false,
            ..Query::flat(CellId(cell))
        };
        let mut xy: Vec<i64> = Vec::new();
        // Collected whether or not `exact` wants them, because the walk is paid for either way and
        // a refusal should name every cell that rounded rather than the first one found.
        let mut rounded: Vec<u32> = Vec::new();
        // Whether the caller's callback ended the walk. It matters for `exact`: the engine sends
        // its rounding report at the **end** of a walk, so a walk stopped early has not been told
        // whether it rounded, and reporting success would be a promise kept only by luck.
        let mut stopped = false;
        // SAFETY: not null, checked by `index_of`.
        let budget = unsafe { (*handle).memory_budget };
        index
            .query(
                &query,
                &QueryOptions::within_for(index, CellId(cell), budget)?,
                &mut |event: QueryEvent| {
                    if let QueryEvent::Rounded(cells) = &event {
                        rounded.extend(cells.iter().map(|r| r.cell.0));
                    }
                    let QueryEvent::Shapes(ShapeBatch {
                        key,
                        starts,
                        points,
                    }) = event
                    else {
                        return Control::Continue;
                    };
                    for w in starts.windows(2) {
                        xy.clear();
                        for p in &points[w[0] as usize..w[1] as usize] {
                            xy.push(p.x);
                            xy.push(p.y);
                        }
                        // SAFETY: `each` is the caller's function and `xy` outlives the call.
                        let keep = unsafe {
                            each(user, key.layer, key.datatype, xy.as_ptr(), xy.len() / 2)
                        };
                        if !keep {
                            stopped = true;
                            return Control::Stop;
                        }
                    }
                    Control::Continue
                },
            )
            .map_err(Failure::from)?;
        if exact && !rounded.is_empty() {
            rounded.sort_unstable();
            rounded.dedup();
            return Err(Failure::new(
                ErrorCode::RoundedPlacement,
                format!(
                    "the geometry of {} cell(s) had to be rounded onto the database grid to be read, \
                 so this answer is not exact: {rounded:?} (cell indices); a placement carries a \
                 database unit onto a database unit only if its turn is a quarter of a circle, its \
                 magnification whole and its displacement whole",
                    rounded.len()
                ),
            ));
        }
        if exact && stopped {
            // A review found this: the callback returning false ends the walk before the engine
            // reports its rounding, so `exact` used to answer success for an answer it had not
            // been able to check. Refused instead, and the message says which it is - the walk may
            // well have been exact, and the caller is told that it is unknown rather than told a
            // figure that might be wrong.
            return Err(Failure::invalid(
                "the walk was stopped by the callback before the engine could report whether it \
                 had to round any geometry, so `exact` cannot be answered; read the whole region, \
                 or ask about a smaller one",
            ));
        }
        Ok(true)
    })
}

// ---------------------------------------------------------------------------------------
// Regions: merging, the boolean operations, sizing and the rules.
// ---------------------------------------------------------------------------------------

/// A borrowed region, or an error.
///
/// # Safety
/// `handle` must be null or a pointer this library gave out and has not freed.
unsafe fn region_of(handle: *const RectilisRegion) -> Result<&'static Region, Failure> {
    if handle.is_null() {
        return Err(Failure::null("the region handle is null"));
    }
    // SAFETY: not null, and the caller promises it is live.
    Ok(unsafe { &(*handle).region })
}

/// An area as the number its own unit calls for: square database units for a rectilinear one and
/// eighths of one for an octilinear one.
///
/// Derived from the area rather than chosen beside it, which is the whole point. The unit used to
/// be picked by a converter passed in and the engine by a flag passed in separately, so the two
/// could be set apart and still compile - a review pointed out that `rectilis_diff` with the
/// octilinear flag would have written eighths into a field documented as square units. Nothing
/// passes a converter now, and each entry point checks the unit it is about to report.
///
/// Saturating at [`u64::MAX`], which is what both fields have always done, and now that is the
/// only thing saturation means here: the "not a whole number of units" case cannot reach it,
/// because a whole-unit figure is only ever taken from a rectilinear summary.
fn number(area: diff::Area) -> u64 {
    let exact = match area {
        diff::Area::Units(n) | diff::Area::Eighths(n) => n,
    };
    u64::try_from(exact).unwrap_or(u64::MAX)
}

const fn operation_of(op: RectilisBoolOp) -> BoolOp {
    match op {
        RectilisBoolOp::And => BoolOp::And,
        RectilisBoolOp::Or => BoolOp::Or,
        RectilisBoolOp::Not => BoolOp::Not,
        RectilisBoolOp::Xor => BoolOp::Xor,
    }
}

fn handed_out(region: Region) -> *mut RectilisRegion {
    Box::into_raw(Box::new(RectilisRegion { region }))
}

/// Every layer and texttype any cell of the file uses, ascending. Writes nothing; calls `each`.
///
/// Everything else that takes a layer needs numbers, so without this a caller has no way to learn
/// what to pass and has to run the command line to find out - which is what a library is for
/// avoiding.
///
/// # Safety
/// `handle` must be live and `each` must be a valid function pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rectilis_layers(
    handle: *const RectilisIndex,
    each: RectilisLayerKeyFn,
    user: *mut c_void,
    out_err: *mut *mut RectilisError,
) -> bool {
    guard(out_err, false, || {
        // SAFETY: the caller's promise about `handle`.
        let index = unsafe { index_of(handle) }?;
        let Some(each) = each else {
            return Err(Failure::null("the callback is null"));
        };
        for key in index.layers().map_err(Failure::from)? {
            // SAFETY: `each` is the caller's function.
            if !unsafe { each(user, key.layer, key.datatype) } {
                break;
            }
        }
        Ok(true)
    })
}

/// What the file calls its layers: one call per OASIS LAYERNAME record (19), in file order.
///
/// No calls at all for GDSII, which carries no layer names, and for an OASIS file with none. That
/// is the answer rather than a failure, which is why this returns true having called nothing.
///
/// # Safety
/// `handle` must be live and `each` must be a valid function pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rectilis_layer_names(
    handle: *const RectilisIndex,
    each: RectilisLayerNameFn,
    user: *mut c_void,
    out_err: *mut *mut RectilisError,
) -> bool {
    guard(out_err, false, || {
        // SAFETY: the caller's promise about `handle`.
        let index = unsafe { index_of(handle) }?;
        let Some(each) = each else {
            return Err(Failure::null("the callback is null"));
        };
        for entry in index.layer_names().map_err(Failure::from)? {
            let name = CString::new(entry.name).map_err(|_| {
                Failure::new(ErrorCode::InvalidInput, "a layer name held a zero byte")
            })?;
            // SAFETY: `each` is the caller's function and `name` outlives the call.
            let go = unsafe {
                each(
                    user,
                    name.as_ptr(),
                    *entry.layers.start(),
                    *entry.layers.end(),
                    *entry.datatypes.start(),
                    *entry.datatypes.end(),
                    entry.text,
                )
            };
            if !go {
                break;
            }
        }
        Ok(true)
    })
}

/// The properties of `cell`: its own first, then each element's in element order, one call per
/// property.
///
/// No calls at all for a cell with none, which is the answer rather than a failure. They are read
/// only by this call, so a query never pays for them.
///
/// # Safety
/// `handle` must be live and `each` must be a valid function pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rectilis_properties(
    handle: *const RectilisIndex,
    cell: u32,
    each: RectilisPropertyFn,
    user: *mut c_void,
    out_err: *mut *mut RectilisError,
) -> bool {
    guard(out_err, false, || {
        // SAFETY: the caller's promise about `handle`.
        let index = unsafe { index_of(handle) }?;
        let p = index
            .properties(rectilis_index::model::CellId(cell))
            .map_err(Failure::from)?;
        // SAFETY: the caller's promise about `each`.
        if !unsafe { each_property(each, user, -1, &p.cell) }? {
            return Ok(true);
        }
        for (r, list) in &p.elements {
            // SAFETY: as above.
            if !unsafe { each_property(each, user, i64::from(r.0), list) }? {
                break;
            }
        }
        Ok(true)
    })
}

/// The file's own properties, in file order, each with `element` -1. None for GDSII.
///
/// # Safety
/// `handle` must be live and `each` must be a valid function pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rectilis_file_properties(
    handle: *const RectilisIndex,
    each: RectilisPropertyFn,
    user: *mut c_void,
    out_err: *mut *mut RectilisError,
) -> bool {
    guard(out_err, false, || {
        // SAFETY: the caller's promise about `handle`.
        let index = unsafe { index_of(handle) }?;
        let list = index.file_properties().map_err(Failure::from)?;
        // SAFETY: the caller's promise about `each`.
        unsafe { each_property(each, user, -1, &list) }?;
        Ok(true)
    })
}

/// How many properties the file holds in all - its own, every cell's and every element's -
/// written to `out`.
///
/// # Safety
/// `handle` must be live and `out` must point at a writable `uint64_t`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rectilis_property_count(
    handle: *const RectilisIndex,
    out: *mut u64,
    out_err: *mut *mut RectilisError,
) -> bool {
    guard(out_err, false, || {
        // SAFETY: the caller's promise about `handle`.
        let index = unsafe { index_of(handle) }?;
        if out.is_null() {
            return Err(Failure::null("the output is null"));
        }
        // SAFETY: checked not null just above.
        unsafe { ptr::write(out, index.property_count()) };
        Ok(true)
    })
}

/// What the file calls this layer, as a string the caller frees with `rectilis_string_free`.
///
/// Writes null to `out` and returns true when the file names nothing covering the key: that is an
/// answer and not a failure. `text` picks the table - the geometry names with it clear, the text
/// names with it set - and the first record covering the key wins, which is what the format's own
/// ordering means.
///
/// # Safety
/// `handle` must be live and `out` must point at a writable `char *`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rectilis_layer_name(
    handle: *const RectilisIndex,
    layer: u64,
    datatype: u64,
    text: bool,
    out: *mut *mut c_char,
    out_err: *mut *mut RectilisError,
) -> bool {
    guard(out_err, false, || {
        // SAFETY: the caller's promise about `handle`.
        let index = unsafe { index_of(handle) }?;
        if out.is_null() {
            return Err(Failure::null("the output is null"));
        }
        let found = index
            .layer_name(LayerKey { layer, datatype }, text)
            .map_err(Failure::from)?;
        let ptr = match found {
            None => ptr::null_mut(),
            Some(name) => CString::new(name)
                .map_err(|_| {
                    Failure::new(ErrorCode::InvalidInput, "a layer name held a zero byte")
                })?
                .into_raw(),
        };
        // SAFETY: checked not null just above.
        unsafe { ptr::write(out, ptr) };
        Ok(true)
    })
}

/// The text labels of `cell`, one call each. `region` may be null for the whole cell.
///
/// A label is how a layout says what a net or a pin is called, so a caller that reads the geometry
/// and not the names can describe a shape without being able to say what it is.
///
/// # Safety
/// `handle` must be live, `each` must be a valid function pointer, and `region` must be null or
/// point at a valid rect.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rectilis_labels(
    handle: *const RectilisIndex,
    cell: u32,
    region: *const RectilisRect,
    each: RectilisLabelFn,
    user: *mut c_void,
    out_err: *mut *mut RectilisError,
) -> bool {
    guard(out_err, false, || {
        // SAFETY: the caller's promise about `handle`.
        let index = unsafe { index_of(handle) }?;
        let Some(each) = each else {
            return Err(Failure::null("the callback is null"));
        };
        let region = if region.is_null() {
            None
        } else {
            // SAFETY: the caller promises it points at a valid rect.
            Some(rectilis_geom::Rect::from(unsafe { *region }))
        };
        let query = Query {
            region,
            layers: LayerFilter::All,
            form: ResultForm::Flat,
            texts: true,
            ..Query::flat(CellId(cell))
        };
        let mut failed: Option<Failure> = None;
        // SAFETY: not null, checked by `index_of`.
        let budget = unsafe { (*handle).memory_budget };
        index
            .query(
                &query,
                &QueryOptions::within_for(index, CellId(cell), budget)?,
                &mut |event: QueryEvent| {
                    let QueryEvent::Texts(batch) = event else {
                        return Control::Continue;
                    };
                    for hit in batch {
                        let Ok(text) = CString::new(hit.string) else {
                            failed = Some(Failure::new(
                                ErrorCode::InvalidInput,
                                "a label held a zero byte",
                            ));
                            return Control::Stop;
                        };
                        // SAFETY: `each` is the caller's function and `text` outlives the call.
                        let go = unsafe {
                            each(
                                user,
                                hit.key.layer,
                                hit.key.datatype,
                                text.as_ptr(),
                                hit.at.x,
                                hit.at.y,
                            )
                        };
                        if !go {
                            return Control::Stop;
                        }
                    }
                    Control::Continue
                },
            )
            .map_err(Failure::from)?;
        match failed {
            Some(e) => Err(e),
            None => Ok(true),
        }
    })
}

/// Releases a region. Null is allowed and does nothing.
///
/// # Safety
/// `handle` must be null, or a pointer this library gave out and has not freed.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rectilis_region_free(handle: *mut RectilisRegion) {
    if handle.is_null() {
        return;
    }
    // SAFETY: not null, and the caller promises it is live and unfreed.
    drop(unsafe { Box::from_raw(handle) });
}

/// One layer of `cell` over `region`, merged into the area it covers. Null on failure.
///
/// This is where the geometric operations are meant to be used: on a layer of an indexed file,
/// bounded by a region as everything else in the engine is. `region` may be null for the whole
/// cell, which reads all of it.
///
/// # Safety
/// `handle` must be live and `region` null or a valid rect.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rectilis_merged_layer(
    handle: *const RectilisIndex,
    cell: u32,
    layer: u64,
    datatype: u64,
    region: *const RectilisRect,
    out_err: *mut *mut RectilisError,
) -> *mut RectilisRegion {
    guard(out_err, ptr::null_mut(), || {
        // SAFETY: the caller's promise about `handle`.
        let index = unsafe { index_of(handle) }?;
        let within = if region.is_null() {
            None
        } else {
            // SAFETY: the caller promises it points at a valid rect.
            Some(rectilis_geom::Rect::from(unsafe { *region }))
        };
        let query = Query {
            region: within,
            layers: LayerFilter::Only(vec![LayerKey { layer, datatype }]),
            form: ResultForm::Flat,
            texts: false,
            ..Query::flat(CellId(cell))
        };
        let mut polys: Vec<rectilis_geom::Polygon> = Vec::new();
        // SAFETY: not null, checked by `index_of`.
        let budget = unsafe { (*handle).memory_budget };
        index
            .query(
                &query,
                &QueryOptions::within_for(index, CellId(cell), budget)?,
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
            .map_err(Failure::from)?;
        let merged = rectilis_geom::merge(&polys).map_err(Failure::from)?;
        Ok(handed_out(merged))
    })
}

/// Reads a caller's polygons: `xy` holds every coordinate, x then y, and `ring_points[i]` is how
/// many points ring `i` has.
///
/// # Safety
/// `xy` must hold twice the sum of `ring_points`, and `ring_points` must hold `rings` entries.
unsafe fn polygons_from(
    xy: *const i64,
    ring_points: *const usize,
    rings: usize,
    what: &str,
) -> Result<Vec<rectilis_geom::Polygon>, Failure> {
    if rings == 0 {
        return Ok(Vec::new());
    }
    if xy.is_null() || ring_points.is_null() {
        return Err(Failure::null(format!("{what} is null")));
    }
    // SAFETY: the caller promises `ring_points` holds `rings` entries.
    let lengths = unsafe { std::slice::from_raw_parts(ring_points, rings) };
    let total: usize = lengths.iter().copied().sum();
    // SAFETY: the caller promises `xy` holds twice the sum of the lengths.
    let flat = unsafe { std::slice::from_raw_parts(xy, total * 2) };
    let mut out = Vec::with_capacity(rings);
    let mut at = 0;
    for count in lengths.iter().copied() {
        let points = flat[at * 2..(at + count) * 2]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| rectilis_geom::Point::new(c[0], c[1]))
            .collect();
        out.push(rectilis_geom::Polygon { points });
        at += count;
    }
    Ok(out)
}

/// The union of a caller's polygons. Null on failure.
///
/// # Safety
/// `xy` must hold twice the sum of `ring_points`, which must hold `rings` entries.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rectilis_merge(
    xy: *const i64,
    ring_points: *const usize,
    rings: usize,
    out_err: *mut *mut RectilisError,
) -> *mut RectilisRegion {
    guard(out_err, ptr::null_mut(), || {
        // SAFETY: the caller's promise about the three arguments.
        let polys = unsafe { polygons_from(xy, ring_points, rings, "the polygons") }?;
        let merged = rectilis_geom::merge(&polys).map_err(Failure::from)?;
        Ok(handed_out(merged))
    })
}

/// `a op b`, each operand the union of its polygons. Null on failure.
///
/// # Safety
/// Each `xy` must hold twice the sum of its `ring_points`, which must hold its `rings` entries.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rectilis_boolean(
    a_xy: *const i64,
    a_ring_points: *const usize,
    a_rings: usize,
    b_xy: *const i64,
    b_ring_points: *const usize,
    b_rings: usize,
    op: RectilisBoolOp,
    out_err: *mut *mut RectilisError,
) -> *mut RectilisRegion {
    guard(out_err, ptr::null_mut(), || {
        // SAFETY: the caller's promise about both sets of arguments.
        let a = unsafe { polygons_from(a_xy, a_ring_points, a_rings, "the first operand") }?;
        let b = unsafe { polygons_from(b_xy, b_ring_points, b_rings, "the second operand") }?;
        let result = rectilis_geom::boolean(&a, &b, operation_of(op)).map_err(Failure::from)?;
        Ok(handed_out(result))
    })
}

/// `a op b` on operands whose edges are at multiples of forty-five degrees, which
/// `rectilis_boolean` refuses. Null on failure.
///
/// The answer is measured in eighths and halves rather than whole units; see `RectilisOctRegion`.
/// An edge at any other angle is refused, which is curvilinear data and a separate problem.
///
/// # Safety
/// Each `xy` must hold twice the sum of its `ring_points`, which must hold its `rings` entries.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rectilis_boolean_oct(
    a_xy: *const i64,
    a_ring_points: *const usize,
    a_rings: usize,
    b_xy: *const i64,
    b_ring_points: *const usize,
    b_rings: usize,
    op: RectilisBoolOp,
    out_err: *mut *mut RectilisError,
) -> *mut RectilisOctRegion {
    guard(out_err, ptr::null_mut(), || {
        // SAFETY: the caller's promise about both sets of arguments.
        let a = unsafe { polygons_from(a_xy, a_ring_points, a_rings, "the first operand") }?;
        let b = unsafe { polygons_from(b_xy, b_ring_points, b_rings, "the second operand") }?;
        let result = rectilis_geom::boolean_oct(&a, &b, operation_of(op)).map_err(Failure::from)?;
        Ok(handed_out_oct(result))
    })
}

/// An octilinear region handed to the caller, to be released with `rectilis_oct_region_free`.
fn handed_out_oct(region: OctRegion) -> *mut RectilisOctRegion {
    Box::into_raw(Box::new(RectilisOctRegion { region }))
}

/// One octilinear region derived from another by `op`, with the boundary's rules kept.
///
/// # Safety
/// `handle` must be null or live.
unsafe fn oct_derived(
    handle: *const RectilisOctRegion,
    out_err: *mut *mut RectilisError,
    op: impl FnOnce(&OctRegion) -> OctRegion,
) -> *mut RectilisOctRegion {
    guard(out_err, ptr::null_mut(), || {
        // SAFETY: the caller's promise about `handle`.
        let region = unsafe { oct_region_of(handle) }?;
        Ok(handed_out_oct(op(region)))
    })
}

/// A borrowed octilinear region, or an error.
///
/// # Safety
/// `handle` must be null or a pointer this library gave out and has not freed.
unsafe fn oct_region_of(handle: *const RectilisOctRegion) -> Result<&'static OctRegion, Failure> {
    if handle.is_null() {
        return Err(Failure::null("the region handle is null"));
    }
    // SAFETY: not null, and the caller promises it is live.
    Ok(unsafe { &(*handle).region })
}

/// Releases an octilinear region. Null is allowed and does nothing.
///
/// # Safety
/// `handle` must be null, or a pointer this library gave out and has not freed.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rectilis_oct_region_free(handle: *mut RectilisOctRegion) {
    if handle.is_null() {
        return;
    }
    // SAFETY: not null, and the caller promises it is live and unfreed.
    drop(unsafe { Box::from_raw(handle) });
}

/// The area an octilinear region covers, in **eighths** of a square database unit. Writes `out`
/// and returns true.
///
/// Eighths and not whole units because a whole number of them cannot hold the answer: two
/// diagonal edges with integer endpoints meet at a half unit, so the smallest area such a shape
/// can have is an eighth. The unit changes; nothing is rounded.
///
/// # Safety
/// `handle` must be live and `out` must point at a writable `uint64_t`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rectilis_oct_region_area_eighths(
    handle: *const RectilisOctRegion,
    out: *mut u64,
    out_err: *mut *mut RectilisError,
) -> bool {
    guard(out_err, false, || {
        // SAFETY: the caller's promise about `handle`.
        let region = unsafe { oct_region_of(handle) }?;
        if out.is_null() {
            return Err(Failure::null("the output is null"));
        }
        let area = region.area_eighths();
        let fits = u64::try_from(area).map_err(|_| {
            Failure::invalid(format!(
                "the area is {area} eighths, more than 64 bits hold"
            ))
        })?;
        // SAFETY: checked not null just above.
        unsafe { ptr::write(out, fits) };
        Ok(true)
    })
}

/// The length of an octilinear region's boundary, as two numbers in **half** database units:
/// the length is `orthogonal + diagonal * sqrt(2)`.
///
/// Two out parameters rather than one, because one number cannot hold it. Since 1 and the square
/// root of two are linearly independent over the rationals the pair is unique, so nothing is lost
/// by keeping them apart and only an approximation could put them together - which is the
/// caller's to make, at the edge, where an approximation belongs.
///
/// # Safety
/// `handle` must be live and both outputs must point at writable `uint64_t`s.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rectilis_oct_region_perimeter(
    handle: *const RectilisOctRegion,
    out_orthogonal: *mut u64,
    out_diagonal: *mut u64,
    out_err: *mut *mut RectilisError,
) -> bool {
    guard(out_err, false, || {
        // SAFETY: the caller's promise about `handle`.
        let region = unsafe { oct_region_of(handle) }?;
        if out_orthogonal.is_null() || out_diagonal.is_null() {
            return Err(Failure::null("an output is null"));
        }
        let p = region.perimeter();
        let orthogonal = u64::try_from(p.orthogonal).map_err(|_| {
            Failure::invalid(format!(
                "the orthogonal part is {} halves, more than 64 bits hold",
                p.orthogonal
            ))
        })?;
        let diagonal = u64::try_from(p.diagonal).map_err(|_| {
            Failure::invalid(format!(
                "the diagonal part is {} halves, more than 64 bits hold",
                p.diagonal
            ))
        })?;
        // SAFETY: both checked not null just above.
        unsafe {
            ptr::write(out_orthogonal, orthogonal);
            ptr::write(out_diagonal, diagonal);
        }
        Ok(true)
    })
}

/// Whether an octilinear region covers nothing. A null handle counts as empty.
///
/// # Safety
/// `handle` must be null or live.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rectilis_oct_region_is_empty(handle: *const RectilisOctRegion) -> bool {
    // SAFETY: the caller's promise; null is handled by `oct_region_of` and counts as empty.
    unsafe { oct_region_of(handle) }.map_or(true, OctRegion::is_empty)
}

/// How many trapezoids an octilinear region is held as.
///
/// # Safety
/// `handle` must be null or live.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rectilis_oct_region_trapezoid_count(
    handle: *const RectilisOctRegion,
) -> usize {
    // SAFETY: the caller's promise; null gives 0.
    unsafe { oct_region_of(handle) }.map_or(0, |r| r.trapezoids().len())
}

/// Trapezoid `index` of an octilinear region, in **half** database units. Writes six coordinates
/// to `out` - `x1`, `x2`, `lo1`, `hi1`, `lo2`, `hi2` - and returns true.
///
/// The sides are vertical, at `x1` and `x2`, and the trapezoid runs from `lo` to `hi` on each.
/// Either side may be degenerate, which is how a triangle is held.
///
/// # Safety
/// `handle` must be live and `out` must point at six writable `int64_t`s.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rectilis_oct_region_trapezoid(
    handle: *const RectilisOctRegion,
    index: usize,
    out: *mut i64,
    out_err: *mut *mut RectilisError,
) -> bool {
    guard(out_err, false, || {
        // SAFETY: the caller's promise about `handle`.
        let region = unsafe { oct_region_of(handle) }?;
        if out.is_null() {
            return Err(Failure::null("the output is null"));
        }
        let traps = region.trapezoids();
        let t = traps
            .get(index)
            .ok_or_else(|| Failure::invalid(format!("trapezoid {index} of {}", traps.len())))?;
        // SAFETY: checked not null just above, and six are written to six.
        unsafe {
            ptr::copy_nonoverlapping([t.x0, t.x1, t.lo0, t.hi0, t.lo1, t.hi1].as_ptr(), out, 6);
        }
        Ok(true)
    })
}

/// Calls `each` once for every part of an octilinear region put onto the **whole-unit** grid:
/// a superset when `outward`, a subset otherwise.
///
/// For writing the region to a file. A file's coordinates are integers in its own database unit
/// and a vertex of this region can sit on a half unit, so a file either moves such a vertex or
/// does not hold the region. A caller that writes **both** answers has written the exact region
/// between them, and where the region is already on whole units the two are the same.
///
/// The parts are polygons and not a merged outline, and the outward ones **overlap** where they
/// grew into each other, so take their union and not their sum. Each part keeps every slope, so
/// what is written is still octilinear and `rectilis_boolean_oct` reads it back.
///
/// Stop by returning false, as with `rectilis_oct_region_rings`.
///
/// # Safety
/// `handle` must be live, and `each` must be a function this process can call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rectilis_oct_region_rounded(
    handle: *const RectilisOctRegion,
    outward: bool,
    each: RectilisRingFn,
    user: *mut c_void,
    out_err: *mut *mut RectilisError,
) -> bool {
    guard(out_err, false, || {
        // SAFETY: the caller's promise about `handle`.
        let region = unsafe { oct_region_of(handle) }?;
        let Some(each) = each else {
            return Err(Failure::null("the callback is null"));
        };
        let how = if outward {
            rectilis_geom::Rounding::Outward
        } else {
            rectilis_geom::Rounding::Inward
        };
        let mut xy: Vec<i64> = Vec::new();
        for part in region.rounded(how) {
            xy.clear();
            for p in &part.points {
                xy.push(p.x);
                xy.push(p.y);
            }
            // SAFETY: `each` is the caller's function and `xy` outlives the call.
            if !unsafe { each(user, xy.as_ptr(), xy.len() / 2) } {
                break;
            }
        }
        Ok(true)
    })
}

/// Calls `each` once for every closed ring of an octilinear region's outline, in **half**
/// database units.
///
/// Anticlockwise for an outer boundary and clockwise for a hole, so twice the signed areas of the
/// rings add up to the area in eighths. The unit is halves because a vertex where two diagonal
/// edges cross is at a half unit and is not a whole-unit point at all.
///
/// # Safety
/// `handle` must be live, and `each` must be a function this process can call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rectilis_oct_region_rings(
    handle: *const RectilisOctRegion,
    each: RectilisRingFn,
    user: *mut c_void,
    out_err: *mut *mut RectilisError,
) -> bool {
    guard(out_err, false, || {
        // SAFETY: the caller's promise about `handle`.
        let region = unsafe { oct_region_of(handle) }?;
        let Some(each) = each else {
            return Err(Failure::null("the callback is null"));
        };
        let mut xy: Vec<i64> = Vec::new();
        for ring in region.rings() {
            xy.clear();
            for p in &ring.points {
                xy.push(p.x);
                xy.push(p.y);
            }
            // SAFETY: `each` is the caller's function and `xy` outlives the call.
            if !unsafe { each(user, xy.as_ptr(), xy.len() / 2) } {
                break;
            }
        }
        Ok(true)
    })
}

/// An octilinear region's connected pieces, each a region of its own. Null on failure.
///
/// Connected as closed sets, as `rectilis_region_components` is: two parts meeting at a single
/// point are one piece. A piece is not a ring - a ring is a boundary, and two diamonds meeting at
/// their tips are one piece with two of them.
///
/// Without this an octilinear check could find a violation and have no way to say how many there
/// were. The pieces' areas add up to the region's.
///
/// # Safety
/// `handle` must be live.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rectilis_oct_region_components(
    handle: *const RectilisOctRegion,
    out_err: *mut *mut RectilisError,
) -> *mut RectilisOctComponents {
    guard(out_err, ptr::null_mut(), || {
        // SAFETY: the caller's promise about `handle`.
        let region = unsafe { oct_region_of(handle) }?;
        let pieces = region
            .components()
            .into_iter()
            .map(|region| RectilisOctRegion { region })
            .collect();
        Ok(Box::into_raw(Box::new(RectilisOctComponents { pieces })))
    })
}

/// How many connected pieces a handle holds. Zero for a null handle.
///
/// # Safety
/// `handle` must be null or live.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rectilis_oct_components_count(
    handle: *const RectilisOctComponents,
) -> usize {
    if handle.is_null() {
        return 0;
    }
    // SAFETY: not null, and the caller promises it is live.
    unsafe { (*handle).pieces.len() }
}

/// One connected piece, **borrowed**: valid until `rectilis_oct_components_free` and not to be
/// freed itself. Null on failure, an `index` past the end included.
///
/// Every `rectilis_oct_region_*` call works on it.
///
/// # Safety
/// `handle` must be null or live, and the pointer handed back must not be used after `handle` is
/// freed.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rectilis_oct_components_at(
    handle: *const RectilisOctComponents,
    index: usize,
    out_err: *mut *mut RectilisError,
) -> *const RectilisOctRegion {
    guard(out_err, ptr::null(), || {
        if handle.is_null() {
            return Err(Failure::null("the components handle is null"));
        }
        // SAFETY: not null, and the caller promises it is live.
        let held = unsafe { &(*handle).pieces };
        match held.get(index) {
            Some(piece) => Ok(ptr::from_ref(piece)),
            None => Err(Failure::invalid(format!(
                "there is no piece {index}: the region splits into {}",
                held.len()
            ))),
        }
    })
}

/// Releases a components handle and every piece it handed out. Null is allowed and does nothing.
///
/// # Safety
/// `handle` must be null, or a pointer this library gave out and has not freed.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rectilis_oct_components_free(handle: *mut RectilisOctComponents) {
    if handle.is_null() {
        return;
    }
    // SAFETY: not null, and the caller promises it is live and unfreed.
    drop(unsafe { Box::from_raw(handle) });
}

/// `handle` grown by `by` database units on every side: the region summed with a box of that
/// reach. Released with `rectilis_oct_region_free`.
///
/// # Safety
/// `handle` must be live.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rectilis_oct_region_grown(
    handle: *const RectilisOctRegion,
    by: u64,
    out_err: *mut *mut RectilisError,
) -> *mut RectilisOctRegion {
    // SAFETY: the caller's promise about `handle`.
    unsafe { oct_derived(handle, out_err, |r| r.grown(by)) }
}

/// The points of `handle` at least `by` from anything outside it, in both axes. Released with
/// `rectilis_oct_region_free`.
///
/// # Safety
/// `handle` must be live.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rectilis_oct_region_shrunk(
    handle: *const RectilisOctRegion,
    by: u64,
    out_err: *mut *mut RectilisError,
) -> *mut RectilisOctRegion {
    // SAFETY: the caller's promise about `handle`.
    unsafe { oct_derived(handle, out_err, |r| r.shrunk(by)) }
}

/// `handle` shrunk by `by` and grown back: what is more than `2 * by` across in both axes comes
/// back and what is not is gone. Released with `rectilis_oct_region_free`.
///
/// Not the same as "comes back unchanged": a rectangle does, because shrinking and growing a box
/// are inverse, and a diamond does not, because its tips are genuinely thinner than the rule.
///
/// # Safety
/// `handle` must be live.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rectilis_oct_region_opened(
    handle: *const RectilisOctRegion,
    by: u64,
    out_err: *mut *mut RectilisError,
) -> *mut RectilisOctRegion {
    // SAFETY: the caller's promise about `handle`.
    unsafe { oct_derived(handle, out_err, |r| r.opened(by)) }
}

/// `handle` with `other` taken out of it. Released with `rectilis_oct_region_free`.
///
/// # Safety
/// Both handles must be live.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rectilis_oct_region_without(
    handle: *const RectilisOctRegion,
    other: *const RectilisOctRegion,
    out_err: *mut *mut RectilisError,
) -> *mut RectilisOctRegion {
    guard(out_err, ptr::null_mut(), || {
        // SAFETY: the caller's promise about both handles.
        let region = unsafe { oct_region_of(handle) }?;
        let other = unsafe { oct_region_of(other) }?;
        Ok(handed_out_oct(region.without(other)))
    })
}

/// The part of `handle` that can hold a `width` by `width` box: what is at least `width` across in
/// both directions. Released with `rectilis_oct_region_free`.
///
/// A box and not a radius, deliberately: a radius takes the same amount off each side, so it can
/// only ever express an even width and cannot say "narrower than seven". `width` of 0 or 1 is no
/// rule and returns the region.
///
/// # Safety
/// `handle` must be live.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rectilis_oct_region_at_least_wide(
    handle: *const RectilisOctRegion,
    width: u64,
    out_err: *mut *mut RectilisError,
) -> *mut RectilisOctRegion {
    // SAFETY: the caller's promise about `handle`.
    unsafe { oct_derived(handle, out_err, |r| r.at_least_wide(width)) }
}

/// Where `handle` is narrower than `width`, which is the width rule: the parts a `width` by
/// `width` box does not fit in. Empty when the rule holds everywhere. Released with
/// `rectilis_oct_region_free`.
///
/// This is the rule no rectilinear engine can answer on geometry at forty-five degrees, and the
/// answer is not a surprise once seen: a diamond is narrow at its tips however wide it is across
/// the middle, so a width rule finds four pieces there.
///
/// # Safety
/// `handle` must be live.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rectilis_oct_region_narrower_than(
    handle: *const RectilisOctRegion,
    width: u64,
    out_err: *mut *mut RectilisError,
) -> *mut RectilisOctRegion {
    // SAFETY: the caller's promise about `handle`.
    unsafe { oct_derived(handle, out_err, |r| r.narrower_than(width)) }
}

/// Where the gaps in `handle` inside `within` are narrower than `space`, which is the spacing
/// rule. Released with `rectilis_oct_region_free`.
///
/// `within` is in **whole** database units and says where the world ends, which the rule needs:
/// outside any shape the gap is infinite and no spacing rule can be broken there.
///
/// A box past the engine's bound is clamped to it, and that can change the answer here in a way it
/// cannot for a clip: for this rule the box *is* the universe and its interior is the answer, so a
/// moved side invents a gap at the new one. It is an **error** only when the move can be seen -
/// when the region comes within `space - 1` of a side the clamp moved - because beyond that the
/// gap is wider than the rule in both the box asked about and the box used. So "the whole world",
/// which is how a caller says there is no edge, is answered rather than refused.
///
/// A box of no area, or one with its corners the wrong way round, asks about nothing and gives an
/// empty region.
///
/// # Safety
/// `handle` must be live and `within` must point at a valid rect.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rectilis_oct_region_gaps_narrower_than(
    handle: *const RectilisOctRegion,
    space: u64,
    within: *const RectilisRect,
    out_err: *mut *mut RectilisError,
) -> *mut RectilisOctRegion {
    guard(out_err, ptr::null_mut(), || {
        // SAFETY: the caller's promise about `handle`.
        let region = unsafe { oct_region_of(handle) }?;
        if within.is_null() {
            return Err(Failure::null(
                "the box is null, and the spacing rule needs one saying where the world ends",
            ));
        }
        // SAFETY: the caller promises it points at a valid rect.
        let within = rectilis_geom::Rect::from(unsafe { *within });
        let found = region.gaps_narrower_than(space, &within).ok_or_else(|| {
            Failure::invalid(format!(
                "the box has a coordinate past {}, which the octilinear engine cannot hold \
                 doubled; for this rule the box is the universe and narrowing it would invent a \
                 gap at the new edge",
                rectilis_geom::MAX_OCT_COORD
            ))
        })?;
        Ok(handed_out_oct(found))
    })
}

/// Where `handle` is not covered by `other` with `by` to spare all round, which is the enclosure
/// rule. Empty when every part of it is that far inside `other`. Released with
/// `rectilis_oct_region_free`.
///
/// # Safety
/// Both handles must be live.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rectilis_oct_region_not_enclosed_by(
    handle: *const RectilisOctRegion,
    other: *const RectilisOctRegion,
    by: u64,
    out_err: *mut *mut RectilisError,
) -> *mut RectilisOctRegion {
    guard(out_err, ptr::null_mut(), || {
        // SAFETY: the caller's promise about both handles.
        let region = unsafe { oct_region_of(handle) }?;
        let other = unsafe { oct_region_of(other) }?;
        Ok(handed_out_oct(region.not_enclosed_by(other, by)))
    })
}

/// `handle` moved by `(dx, dy)` database units, which changes no area and no boundary. Released
/// with `rectilis_oct_region_free`.
///
/// The transform that needs no re-sweep: a move changes no trapezoid's shape. A quarter turn makes
/// the vertical sides horizontal, so `rectilis_oct_region_transformed` hands the outlines back to the
/// engine instead; it is exact too.
///
/// A move that would carry the region past the engine's bound is an **error**, not a region at the
/// bound: this is the one call that could manufacture geometry the engine refuses to be given, and
/// clamping would put it somewhere it is not.
///
/// # Safety
/// `handle` must be live.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rectilis_oct_region_translated(
    handle: *const RectilisOctRegion,
    dx: i64,
    dy: i64,
    out_err: *mut *mut RectilisError,
) -> *mut RectilisOctRegion {
    guard(out_err, ptr::null_mut(), || {
        // SAFETY: the caller's promise about `handle`.
        let region = unsafe { oct_region_of(handle) }?;
        let moved = region
            .translated(rectilis_geom::Point::new(dx, dy))
            .ok_or_else(|| {
                Failure::invalid(format!(
                    "moving the region by ({dx}, {dy}) would carry it past {}, which the \
                     octilinear engine cannot hold doubled",
                    rectilis_geom::MAX_OCT_COORD
                ))
            })?;
        Ok(handed_out_oct(moved))
    })
}

/// An octilinear region under an orthogonal transform: `turn_degrees` must be a multiple of 90 and
/// `magnification` a whole number of one or more. Released with `rectilis_oct_region_free`.
///
/// Exact, and the reason is worth stating because the rest of the engine refuses what is not: a
/// quarter turn, a mirror and a whole magnification each carry a forty-five degree edge onto a
/// forty-five degree edge and a half unit onto a half unit. An eighth of a turn does not, and the
/// nearest octilinear region to the result is not the result, so it is an error rather than an
/// approximation.
///
/// It is **not** a relabelling of the trapezoids. The region is held as trapezoids with *vertical*
/// sides, and a quarter turn makes those horizontal, so the outlines go back through the sweep and
/// come out decomposed again. That is why this call arrived after `rectilis_region_transformed`
/// rather than with it.
///
/// A magnification that would carry the region past what the engine can hold doubled is an
/// **error**, not a region at the bound, for the reason `rectilis_oct_region_translated` gives.
///
/// # Safety
/// `handle` must be live.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rectilis_oct_region_transformed(
    handle: *const RectilisOctRegion,
    turn_degrees: i32,
    mirror_x: bool,
    magnification: u64,
    out_err: *mut *mut RectilisError,
) -> *mut RectilisOctRegion {
    guard(out_err, ptr::null_mut(), || {
        // SAFETY: the caller's promise about `handle`.
        let region = unsafe { oct_region_of(handle) }?;
        let t = Transform {
            mirror_x,
            rotation_deg: f64::from(turn_degrees),
            magnification: magnification as f64,
            dx: 0.0,
            dy: 0.0,
        };
        let moved = region.transformed(&t).ok_or_else(|| {
            Failure::invalid(format!(
                "an octilinear region cannot be turned by {turn_degrees} degrees or scaled by \
                 {magnification}: only a right angle, a mirror and a whole-number magnification \
                 of one or more keep it on the grid, and the result must stay inside {}",
                rectilis_geom::MAX_OCT_COORD
            ))
        })?;
        Ok(handed_out_oct(moved))
    })
}

/// An octilinear region's bounding box, in **half** database units. False when it is empty, which
/// is not an error: `out_err` is left alone and `out` is not written.
///
/// In halves because the extreme point of such a region can be where two diagonal edges cross,
/// which is at a half unit, so a box in whole units could only be loose or wrong. A caller that
/// needs whole units rounds it outward - down for `x1`/`y1` and up for `x2`/`y2` - which keeps it
/// a box the region fits in. Rounding inward would not.
///
/// # Safety
/// `handle` must be live and `out` must point at a writable rect.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rectilis_oct_region_bbox_halves(
    handle: *const RectilisOctRegion,
    out: *mut RectilisRect,
    out_err: *mut *mut RectilisError,
) -> bool {
    guard(out_err, false, || {
        // SAFETY: the caller's promise about `handle`.
        let region = unsafe { oct_region_of(handle) }?;
        if out.is_null() {
            return Err(Failure::null("the output is null"));
        }
        match region.bbox_halves() {
            Some(b) => {
                // SAFETY: checked not null just above.
                unsafe { ptr::write(out, b.into()) };
                Ok(true)
            }
            None => Ok(false),
        }
    })
}

/// The part of an octilinear region inside `box4`, whose coordinates are **whole** database units.
///
/// The operands and the box are in whole units; what comes back is held in halves, as every
/// octilinear region is. Cutting rather than sweeping is what a region walked in pieces needs: an
/// answer computed over a window and then cut back to the piece it was asked about.
///
/// # Safety
/// `handle` must be live and `box4` must point at a valid rect.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rectilis_oct_region_clipped(
    handle: *const RectilisOctRegion,
    box4: *const RectilisRect,
    out_err: *mut *mut RectilisError,
) -> *mut RectilisOctRegion {
    guard(out_err, ptr::null_mut(), || {
        // SAFETY: the caller's promise about `handle`.
        let region = unsafe { oct_region_of(handle) }?;
        if box4.is_null() {
            return Err(Failure::null("the box is null"));
        }
        // SAFETY: the caller promises it points at a valid rect.
        let to = rectilis_geom::Rect::from(unsafe { *box4 });
        Ok(handed_out_oct(region.clipped(&to)))
    })
}

/// The area a region covers, in square database units. Writes `out` and returns true.
///
/// An area is exact in 128 bits and this is 64, which an area more than four billion database
/// units on a side would need; such an area is an error rather than a rounded answer.
///
/// # Safety
/// `handle` must be live and `out` must point at a writable `uint64_t`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rectilis_region_area(
    handle: *const RectilisRegion,
    out: *mut u64,
    out_err: *mut *mut RectilisError,
) -> bool {
    guard(out_err, false, || {
        // SAFETY: the caller's promise about `handle`.
        let region = unsafe { region_of(handle) }?;
        if out.is_null() {
            return Err(Failure::null("the output is null"));
        }
        let area = region.area();
        let fits = u64::try_from(area).map_err(|_| {
            Failure::invalid(format!(
                "the area is {area} square units, more than 64 bits hold"
            ))
        })?;
        // SAFETY: checked not null just above.
        unsafe { ptr::write(out, fits) };
        Ok(true)
    })
}

/// The length of a region's boundary, holes included. Not the sum of its rectangles' perimeters:
/// where two of them abut, the edge they share is inside the region.
///
/// # Safety
/// `handle` must be live and `out` must point at a writable `uint64_t`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rectilis_region_perimeter(
    handle: *const RectilisRegion,
    out: *mut u64,
    out_err: *mut *mut RectilisError,
) -> bool {
    guard(out_err, false, || {
        // SAFETY: the caller's promise about `handle`.
        let region = unsafe { region_of(handle) }?;
        if out.is_null() {
            return Err(Failure::null("the output is null"));
        }
        let length = region.perimeter();
        let fits = u64::try_from(length).map_err(|_| {
            Failure::invalid(format!(
                "the perimeter is {length} units, more than 64 bits hold"
            ))
        })?;
        // SAFETY: checked not null just above.
        unsafe { ptr::write(out, fits) };
        Ok(true)
    })
}

/// Whether a region covers nothing. A null handle counts as empty, since it covers nothing
/// either and this cannot report an error.
///
/// # Safety
/// `handle` must be null or live.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rectilis_region_is_empty(handle: *const RectilisRegion) -> bool {
    // SAFETY: the caller's promise; null is handled by `region_of` and counts as empty.
    unsafe { region_of(handle) }.map_or(true, Region::is_empty)
}

/// How many disjoint rectangles a region is held as.
///
/// # Safety
/// `handle` must be null or live.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rectilis_region_rect_count(handle: *const RectilisRegion) -> usize {
    // SAFETY: the caller's promise; null gives 0.
    unsafe { region_of(handle) }.map_or(0, |r| r.rects().len())
}

/// One of a region's rectangles, in column-major order. False when `index` is past the end.
///
/// # Safety
/// `handle` must be live and `out` must point at a writable rect.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rectilis_region_rect(
    handle: *const RectilisRegion,
    index: usize,
    out: *mut RectilisRect,
    out_err: *mut *mut RectilisError,
) -> bool {
    guard(out_err, false, || {
        // SAFETY: the caller's promise about `handle`.
        let region = unsafe { region_of(handle) }?;
        if out.is_null() {
            return Err(Failure::null("the output is null"));
        }
        match region.rects().get(index) {
            Some(r) => {
                // SAFETY: checked not null just above.
                unsafe { ptr::write(out, (*r).into()) };
                Ok(true)
            }
            None => Ok(false),
        }
    })
}

/// A region's bounding box. False when it is empty, which is not an error.
///
/// # Safety
/// `handle` must be live and `out` must point at a writable rect.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rectilis_region_bbox(
    handle: *const RectilisRegion,
    out: *mut RectilisRect,
    out_err: *mut *mut RectilisError,
) -> bool {
    guard(out_err, false, || {
        // SAFETY: the caller's promise about `handle`.
        let region = unsafe { region_of(handle) }?;
        if out.is_null() {
            return Err(Failure::null("the output is null"));
        }
        match region.bbox() {
            Some(b) => {
                // SAFETY: checked not null just above.
                unsafe { ptr::write(out, b.into()) };
                Ok(true)
            }
            None => Ok(false),
        }
    })
}

/// A region's outline as closed rings, one call of `each` per ring.
///
/// # Safety
/// `handle` must be live and `each` must be a function that does not unwind.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rectilis_region_rings(
    handle: *const RectilisRegion,
    each: RectilisRingFn,
    user: *mut c_void,
    out_err: *mut *mut RectilisError,
) -> bool {
    guard(out_err, false, || {
        // SAFETY: the caller's promise about `handle`.
        let region = unsafe { region_of(handle) }?;
        let Some(each) = each else {
            return Err(Failure::null("the callback is null"));
        };
        let mut xy: Vec<i64> = Vec::new();
        for ring in region.rings() {
            xy.clear();
            for p in &ring.points {
                xy.push(p.x);
                xy.push(p.y);
            }
            // SAFETY: `each` is the caller's function and `xy` outlives the call.
            if !unsafe { each(user, xy.as_ptr(), xy.len() / 2) } {
                break;
            }
        }
        Ok(true)
    })
}

/// A region's connected pieces, each a region of its own. Null on failure.
///
/// This is what turns a rule's answer into a count of violations. A region is held as rectangles
/// that tile an area, which says nothing about how many separate pieces there are, so a report
/// that numbered the rectangles would turn one too-narrow channel into two or three findings and
/// give an engineer no way to tell that from two or three real ones.
///
/// Connected as closed sets: two parts meeting at a single corner are one piece, though
/// `rectilis_region_rings` gives each part a ring of its own. The pieces' areas add up to the
/// region's.
///
/// # Safety
/// `handle` must be live.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rectilis_region_components(
    handle: *const RectilisRegion,
    out_err: *mut *mut RectilisError,
) -> *mut RectilisComponents {
    guard(out_err, ptr::null_mut(), || {
        // SAFETY: the caller's promise about `handle`.
        let region = unsafe { region_of(handle) }?;
        let pieces = region
            .components()
            .into_iter()
            .map(|region| RectilisRegion { region })
            .collect();
        Ok(Box::into_raw(Box::new(RectilisComponents { pieces })))
    })
}

/// How many connected pieces a handle holds. Zero for a null handle, which is also what an empty
/// region splits into, so a caller need not tell them apart to iterate.
///
/// # Safety
/// `handle` must be null or live.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rectilis_components_count(handle: *const RectilisComponents) -> usize {
    if handle.is_null() {
        return 0;
    }
    // SAFETY: not null, and the caller promises it is live.
    unsafe { (*handle).pieces.len() }
}

/// One connected piece, **borrowed**: valid until `rectilis_components_free` and not to be freed
/// itself. Null on failure, an `index` past the end included.
///
/// Every `rectilis_region_*` call works on it, which is the point of handing back a region rather
/// than a list of rectangles: a piece is a region, so it can be measured, outlined and sized.
///
/// # Safety
/// `handle` must be null or live, and the pointer handed back must not be used after `handle` is
/// freed.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rectilis_components_at(
    handle: *const RectilisComponents,
    index: usize,
    out_err: *mut *mut RectilisError,
) -> *const RectilisRegion {
    guard(out_err, ptr::null(), || {
        if handle.is_null() {
            return Err(Failure::null("the components handle is null"));
        }
        // SAFETY: not null, and the caller promises it is live.
        let held = unsafe { &(*handle).pieces };
        match held.get(index) {
            Some(piece) => Ok(ptr::from_ref(piece)),
            None => Err(Failure::invalid(format!(
                "there is no piece {index}: the region splits into {}",
                held.len()
            ))),
        }
    })
}

/// Releases a components handle and every piece it handed out. Null is allowed and does nothing.
///
/// # Safety
/// `handle` must be null, or a pointer this library gave out and has not freed.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rectilis_components_free(handle: *mut RectilisComponents) {
    if handle.is_null() {
        return;
    }
    // SAFETY: not null, and the caller promises it is live and unfreed.
    drop(unsafe { Box::from_raw(handle) });
}

/// Runs `op` on a region and hands back a new one. Null on failure.
///
/// # Safety
/// `handle` must be live.
unsafe fn derived(
    handle: *const RectilisRegion,
    out_err: *mut *mut RectilisError,
    op: impl FnOnce(&Region) -> Result<Region, Failure>,
) -> *mut RectilisRegion {
    guard(out_err, ptr::null_mut(), || {
        // SAFETY: the caller's promise about `handle`.
        let region = unsafe { region_of(handle) }?;
        Ok(handed_out(op(region)?))
    })
}

/// Every point within `by` of the region: each rectangle grown on all four sides, unioned, so two
/// parts closer than twice `by` become one.
///
/// # Safety
/// `handle` must be live.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rectilis_region_grown(
    handle: *const RectilisRegion,
    by: u64,
    out_err: *mut *mut RectilisError,
) -> *mut RectilisRegion {
    // SAFETY: the caller's promise about `handle`.
    unsafe { derived(handle, out_err, |r| Ok(r.grown(by))) }
}

/// The points at least `by` from anything outside the region. What survives is what is more than
/// twice `by` across.
///
/// # Safety
/// `handle` must be live.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rectilis_region_shrunk(
    handle: *const RectilisRegion,
    by: u64,
    out_err: *mut *mut RectilisError,
) -> *mut RectilisRegion {
    // SAFETY: the caller's promise about `handle`.
    unsafe { derived(handle, out_err, |r| Ok(r.shrunk(by))) }
}

/// Shrunk and then grown by the same amount: what is more than twice `by` across comes back whole
/// and what is thinner is gone. This is how a sliver is told from a shape.
///
/// # Safety
/// `handle` must be live.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rectilis_region_opened(
    handle: *const RectilisRegion,
    by: u64,
    out_err: *mut *mut RectilisError,
) -> *mut RectilisRegion {
    // SAFETY: the caller's promise about `handle`.
    unsafe { derived(handle, out_err, |r| Ok(r.opened(by))) }
}

/// The part that can hold a `width` by `width` box: what is at least that wide in both
/// directions, with everything narrower gone and everything wide enough returned as it was.
///
/// # Safety
/// `handle` must be live.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rectilis_region_at_least_wide(
    handle: *const RectilisRegion,
    width: u64,
    out_err: *mut *mut RectilisError,
) -> *mut RectilisRegion {
    // SAFETY: the caller's promise about `handle`.
    unsafe { derived(handle, out_err, |r| Ok(r.at_least_wide(width))) }
}

/// Where the region is narrower than `width`, which is the width rule. Empty when it holds.
///
/// # Safety
/// `handle` must be live.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rectilis_region_narrower_than(
    handle: *const RectilisRegion,
    width: u64,
    out_err: *mut *mut RectilisError,
) -> *mut RectilisRegion {
    // SAFETY: the caller's promise about `handle`.
    unsafe { derived(handle, out_err, |r| Ok(r.narrower_than(width))) }
}

/// Where the gaps inside `within` are narrower than `space`, which is the spacing rule.
///
/// A gap is part of what the region does not cover, so this has to be told where the world ends:
/// outside any shape the gap is infinite and no spacing rule can be broken there.
///
/// # Safety
/// `handle` must be live and `within` must point at a valid rect.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rectilis_region_gaps_narrower_than(
    handle: *const RectilisRegion,
    space: u64,
    within: *const RectilisRect,
    out_err: *mut *mut RectilisError,
) -> *mut RectilisRegion {
    guard(out_err, ptr::null_mut(), || {
        // SAFETY: the caller's promise about `handle`.
        let region = unsafe { region_of(handle) }?;
        if within.is_null() {
            return Err(Failure::null(
                "the box is null, and the spacing rule needs one saying where the world ends",
            ));
        }
        // SAFETY: the caller promises it points at a valid rect.
        let edge = rectilis_geom::Rect::from(unsafe { *within });
        Ok(handed_out(region.gaps_narrower_than(space, edge)))
    })
}

/// Where this region is not covered by `other` with `by` to spare all round, which is the
/// enclosure rule.
///
/// # Safety
/// Both handles must be live.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rectilis_region_not_enclosed_by(
    handle: *const RectilisRegion,
    other: *const RectilisRegion,
    by: u64,
    out_err: *mut *mut RectilisError,
) -> *mut RectilisRegion {
    guard(out_err, ptr::null_mut(), || {
        // SAFETY: the caller's promise about both handles.
        let region = unsafe { region_of(handle) }?;
        let outer = unsafe { region_of(other) }?;
        Ok(handed_out(region.not_enclosed_by(outer, by)))
    })
}

/// This region with `other` taken out of it.
///
/// # Safety
/// Both handles must be live.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rectilis_region_without(
    handle: *const RectilisRegion,
    other: *const RectilisRegion,
    out_err: *mut *mut RectilisError,
) -> *mut RectilisRegion {
    guard(out_err, ptr::null_mut(), || {
        // SAFETY: the caller's promise about both handles.
        let region = unsafe { region_of(handle) }?;
        let taken = unsafe { region_of(other) }?;
        Ok(handed_out(region.without(taken)))
    })
}

/// The parts of the region that `other` also covers.
///
/// # Safety
/// Both handles must be live.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rectilis_region_intersected(
    handle: *const RectilisRegion,
    other: *const RectilisRegion,
    out_err: *mut *mut RectilisError,
) -> *mut RectilisRegion {
    guard(out_err, ptr::null_mut(), || {
        // SAFETY: the caller's promise about both handles.
        let region = unsafe { region_of(handle) }?;
        let probe = unsafe { region_of(other) }?;
        Ok(handed_out(region.intersected(probe)))
    })
}

/// The pieces of the region that touch or overlap `other`, each returned whole.
///
/// This is how a derived layer is made: the contacts that land on a pad, the tracks that
/// leave their well. An intersection answers with the overlap; this answers with the
/// piece. Touching counts, including at a single corner.
///
/// # Safety
/// Both handles must be live.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rectilis_region_interacting(
    handle: *const RectilisRegion,
    other: *const RectilisRegion,
    out_err: *mut *mut RectilisError,
) -> *mut RectilisRegion {
    guard(out_err, ptr::null_mut(), || {
        // SAFETY: the caller's promise about both handles.
        let region = unsafe { region_of(handle) }?;
        let probe = unsafe { region_of(other) }?;
        Ok(handed_out(region.interacting(probe)))
    })
}

/// The pieces of the region that do not touch or overlap `other`.
///
/// # Safety
/// Both handles must be live.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rectilis_region_not_interacting(
    handle: *const RectilisRegion,
    other: *const RectilisRegion,
    out_err: *mut *mut RectilisError,
) -> *mut RectilisRegion {
    guard(out_err, ptr::null_mut(), || {
        // SAFETY: the caller's promise about both handles.
        let region = unsafe { region_of(handle) }?;
        let probe = unsafe { region_of(other) }?;
        Ok(handed_out(region.not_interacting(probe)))
    })
}

/// The pieces of the region that share area with `other`, each returned whole. A piece that
/// only meets it along an edge or at a corner is not one.
///
/// # Safety
/// Both handles must be live.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rectilis_region_overlapping(
    handle: *const RectilisRegion,
    other: *const RectilisRegion,
    out_err: *mut *mut RectilisError,
) -> *mut RectilisRegion {
    guard(out_err, ptr::null_mut(), || {
        // SAFETY: the caller's promise about both handles.
        let region = unsafe { region_of(handle) }?;
        let probe = unsafe { region_of(other) }?;
        Ok(handed_out(region.overlapping(probe)))
    })
}

/// The pieces of the region that share no area with `other`.
///
/// # Safety
/// Both handles must be live.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rectilis_region_not_overlapping(
    handle: *const RectilisRegion,
    other: *const RectilisRegion,
    out_err: *mut *mut RectilisError,
) -> *mut RectilisRegion {
    guard(out_err, ptr::null_mut(), || {
        // SAFETY: the caller's promise about both handles.
        let region = unsafe { region_of(handle) }?;
        let probe = unsafe { region_of(other) }?;
        Ok(handed_out(region.not_overlapping(probe)))
    })
}

/// The pieces of the region that lie entirely within `other`, each returned whole. A piece
/// covered everywhere but one square unit is not one.
///
/// # Safety
/// Both handles must be live.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rectilis_region_inside(
    handle: *const RectilisRegion,
    other: *const RectilisRegion,
    out_err: *mut *mut RectilisError,
) -> *mut RectilisRegion {
    guard(out_err, ptr::null_mut(), || {
        // SAFETY: the caller's promise about both handles.
        let region = unsafe { region_of(handle) }?;
        let probe = unsafe { region_of(other) }?;
        Ok(handed_out(region.inside(probe)))
    })
}

/// The pieces of the region that `other` does not cover entirely.
///
/// # Safety
/// Both handles must be live.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rectilis_region_not_inside(
    handle: *const RectilisRegion,
    other: *const RectilisRegion,
    out_err: *mut *mut RectilisError,
) -> *mut RectilisRegion {
    guard(out_err, ptr::null_mut(), || {
        // SAFETY: the caller's promise about both handles.
        let region = unsafe { region_of(handle) }?;
        let probe = unsafe { region_of(other) }?;
        Ok(handed_out(region.not_inside(probe)))
    })
}

/// The part of the region inside `box4`.
///
/// # Safety
/// `handle` must be live and `box4` must point at a valid rect.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rectilis_region_clipped(
    handle: *const RectilisRegion,
    box4: *const RectilisRect,
    out_err: *mut *mut RectilisError,
) -> *mut RectilisRegion {
    guard(out_err, ptr::null_mut(), || {
        // SAFETY: the caller's promise about `handle`.
        let region = unsafe { region_of(handle) }?;
        if box4.is_null() {
            return Err(Failure::null("the box is null"));
        }
        // SAFETY: the caller promises it points at a valid rect.
        let to = rectilis_geom::Rect::from(unsafe { *box4 });
        Ok(handed_out(region.clipped(&to)))
    })
}

/// The region moved by `(dx, dy)`, which changes no area and no boundary.
///
/// # Safety
/// `handle` must be live.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rectilis_region_translated(
    handle: *const RectilisRegion,
    dx: i64,
    dy: i64,
    out_err: *mut *mut RectilisError,
) -> *mut RectilisRegion {
    // SAFETY: the caller's promise about `handle`.
    unsafe {
        derived(handle, out_err, |r| {
            Ok(r.translated(rectilis_geom::Point::new(dx, dy)))
        })
    }
}

/// The region under an orthogonal transform: `turn_degrees` must be a multiple of 90, and
/// `magnification` a whole number of one or more.
///
/// An error otherwise rather than an approximation: a quarter of a turn is a region and an eighth
/// is a diamond, and the nearest region to a diamond is not the diamond.
///
/// # Safety
/// `handle` must be live.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rectilis_region_transformed(
    handle: *const RectilisRegion,
    turn_degrees: i32,
    mirror_x: bool,
    magnification: u64,
    out_err: *mut *mut RectilisError,
) -> *mut RectilisRegion {
    // SAFETY: the caller's promise about `handle`.
    unsafe {
        derived(handle, out_err, |r| {
            let t = Transform {
                mirror_x,
                rotation_deg: f64::from(turn_degrees),
                // Not `.max(1)`: a magnification of zero is a caller's mistake, and reading it
                // as one would answer a question nobody asked. The octilinear sibling refuses it
                // and these two must not disagree about the same argument.
                magnification: magnification as f64,
                dx: 0.0,
                dy: 0.0,
            };
            r.transformed(&t).ok_or_else(|| {
                Failure::invalid(format!(
                    "a region cannot be turned by {turn_degrees} degrees or scaled by \
                     {magnification}: only a right angle, a mirror and a whole-number \
                     magnification of one or more keep it on the axes and on the grid"
                ))
            })
        })
    }
}

// ---------------------------------------------------------------------------------------
// Comparing.
// ---------------------------------------------------------------------------------------

/// Everything the two comparison entry points share: the handles, the options and the walk.
///
/// Which engine walks is the only difference between them, and a summary names the unit it
/// measured in, so that is all this has to hand back.
///
/// # Safety
/// As the entry points: both handles live, `over` and `options` null or valid.
unsafe fn walked(
    first: *const RectilisIndex,
    first_cell: u32,
    second: *const RectilisIndex,
    second_cell: u32,
    over: *const RectilisRect,
    options: *const RectilisDiffOptions,
    octilinear: bool,
) -> Result<diff::Summary, Failure> {
    // SAFETY: the caller's promise about both handles.
    let a = unsafe { index_of(first) }?;
    let b = unsafe { index_of(second) }?;
    // SAFETY: the caller promises `options` is null or valid.
    let given = if options.is_null() {
        RectilisDiffOptions {
            region_side: 0,
            sliver: 0,
            no_skip_identical: 0,
            no_skip_shared: 0,
            layers: ptr::null(),
            layer_count: 0,
        }
    } else {
        unsafe { *options }
    };
    let walking = DiffOptions {
        // SAFETY: the caller's promise about the options struct's list.
        layers: unsafe { given.layer_filter() }?,
        region_side: given.region_side,
        sliver: given.sliver,
        skip_identical: given.no_skip_identical == 0,
        skip_shared_hierarchy: given.no_skip_shared == 0,
        ..DiffOptions::default()
    };
    let sides = (
        Side {
            index: a,
            top: CellId(first_cell),
        },
        Side {
            index: b,
            top: CellId(second_cell),
        },
    );
    // SAFETY: the caller promises `over` is null or points at a valid rect.
    let over = (!over.is_null()).then(|| rectilis_geom::Rect::from(unsafe { *over }));
    // Nothing is handed over region by region: a caller of this boundary wants the layers and
    // their totals, not the walk's own steps, so `each` is called from the summary once the walk
    // is done. The Rust API keeps the per-region stream for a client that needs it.
    if octilinear {
        let mut handed = |_: &diff::Difference<OctRegion>| Control::Continue;
        match over {
            Some(over) => diff::walk_oct(&sides.0, &sides.1, over, &walking, &mut handed),
            None => diff::walk_all_oct(&sides.0, &sides.1, &walking, &mut handed),
        }
    } else {
        let mut handed = |_: &diff::Difference| Control::Continue;
        match over {
            Some(over) => diff::walk(&sides.0, &sides.1, over, &walking, &mut handed),
            None => diff::walk_all(&sides.0, &sides.1, &walking, &mut handed),
        }
    }
    .map_err(Failure::from)
}

/// Hands each layer of `summary` to `each`, with its area as the number its own unit calls for.
///
/// # Safety
/// `each` must not unwind.
unsafe fn hand_layers(summary: &diff::Summary, each: RectilisLayerFn, user: *mut c_void) {
    let Some(each) = each else { return };
    for layer in summary.layers() {
        let at = layer.bbox.map_or(
            RectilisRect {
                x1: 0,
                y1: 0,
                x2: 0,
                y2: 0,
            },
            RectilisRect::from,
        );
        // SAFETY: `each` is the caller's function and nothing of ours outlives the call.
        if !unsafe {
            each(
                user,
                layer.key.layer,
                layer.key.datatype,
                number(layer.area),
                at,
            )
        } {
            break;
        }
    }
}

/// Compares two opened files over `over`, or over the whole of both when it is null.
///
/// `each` may be null when only the totals are wanted. `options` may be null for the defaults.
///
/// # Safety
/// Both handles must be live, `over` and `options` null or valid, and `each` must not unwind.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rectilis_diff(
    first: *const RectilisIndex,
    first_cell: u32,
    second: *const RectilisIndex,
    second_cell: u32,
    over: *const RectilisRect,
    options: *const RectilisDiffOptions,
    each: RectilisLayerFn,
    user: *mut c_void,
    out: *mut RectilisDiffSummary,
    out_err: *mut *mut RectilisError,
) -> bool {
    guard(out_err, false, || {
        if out.is_null() {
            return Err(Failure::null("the output is null"));
        }
        // SAFETY: the caller's promises, passed on.
        let summary =
            unsafe { walked(first, first_cell, second, second_cell, over, options, false) }?;
        // The engine a walk uses and the struct an entry point writes are two decisions, and this
        // is what keeps them one. It can fire - swap the flag above and it does - which is why it
        // is here rather than left to the two call sites being right.
        let diff::Area::Units(_) = summary.area() else {
            return Err(Failure::invalid(
                "a rectilinear walk did not measure in square database units",
            ));
        };
        // SAFETY: the caller promises `each` does not unwind.
        unsafe { hand_layers(&summary, each, user) };
        let value = RectilisDiffSummary {
            area: number(summary.area()),
            layers: summary.layers().len() as u64,
            regions_compared: summary.regions_compared(),
            regions_skipped: summary.regions_skipped(),
            complete: u8::from(summary.is_complete()),
            skipped_identical: u8::from(summary.skipped_identical()),
            rounded_cells: summary.rounded().len() as u64,
        };
        // SAFETY: checked not null above.
        unsafe { ptr::write(out, value) };
        Ok(true)
    })
}

/// As `rectilis_diff`, by the octilinear engine: a layer whose geometry runs at forty-five degrees
/// is compared instead of refused, and the areas come back in eighths of a square database unit.
///
/// `each` may be null when only the totals are wanted. `options` may be null for the defaults. A
/// `sliver` above zero is refused: the rule needs a difference shrunk on every side, which this
/// engine cannot do yet, and a rule that quietly did nothing would be worse than one refused.
///
/// # Safety
/// Both handles must be live, `over` and `options` null or valid, and `each` must not unwind.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rectilis_diff_oct(
    first: *const RectilisIndex,
    first_cell: u32,
    second: *const RectilisIndex,
    second_cell: u32,
    over: *const RectilisRect,
    options: *const RectilisDiffOptions,
    each: RectilisOctLayerFn,
    user: *mut c_void,
    out: *mut RectilisOctDiffSummary,
    out_err: *mut *mut RectilisError,
) -> bool {
    guard(out_err, false, || {
        if out.is_null() {
            return Err(Failure::null("the output is null"));
        }
        // SAFETY: the caller's promises, passed on.
        let summary =
            unsafe { walked(first, first_cell, second, second_cell, over, options, true) }?;
        // As in `rectilis_diff`: the check is what keeps the engine and the field one decision.
        let diff::Area::Eighths(_) = summary.area() else {
            return Err(Failure::invalid(
                "an octilinear walk did not measure in eighths of a square database unit",
            ));
        };
        // SAFETY: the caller promises `each` does not unwind.
        unsafe { hand_layers(&summary, each, user) };
        let value = RectilisOctDiffSummary {
            area_eighths: number(summary.area()),
            layers: summary.layers().len() as u64,
            regions_compared: summary.regions_compared(),
            regions_skipped: summary.regions_skipped(),
            complete: u8::from(summary.is_complete()),
            skipped_identical: u8::from(summary.skipped_identical()),
            rounded_cells: summary.rounded().len() as u64,
        };
        // SAFETY: checked not null above.
        unsafe { ptr::write(out, value) };
        Ok(true)
    })
}

// ---------------------------------------------------------------------------------------
// The checks.
// ---------------------------------------------------------------------------------------

/// Which rule a `RectilisRule` carries. A tag and not a union, so a language that is not C can
/// declare the struct without having to model one.
#[repr(C)]
#[derive(Clone, Copy)]
pub enum RectilisRuleKind {
    /// How far apart two separate shapes on a layer must be.
    Space = 0,
    /// How wide a shape on a layer must be everywhere.
    Width = 1,
    /// How far inside `by_layer` a shape on `layer` must sit.
    Enclosure = 2,
    /// How much area a merged shape on a layer must hold, in **square** database units.
    Area = 3,
    /// How much area a **hole** in a layer must hold, in **square** database units. A hole is a
    /// void the merged layer encloses: an island inside one is layer rather than void, and a notch
    /// open to the outside is not a hole.
    EnclosedArea = 4,
    /// How long the boundary of a merged shape on a layer must be, in database units, holes
    /// counted. Not a foundry constraint and not the area rule in other units: a boundary goes by
    /// a shape's extent where an area goes by extent times width, so it clears a long thin sliver
    /// and reports a short stub however wide.
    Perimeter = 5,
}

/// One geometric rule to check a cell against.
///
/// `layer` and `datatype` name the layer the rule is about, exactly: nothing is expanded, unlike
/// `rectilis check --space 1:50` on the command line. `by_layer` and `by_datatype` are read only
/// when `kind` is `Enclosure` and are the layer the first must sit inside; leave them zero
/// otherwise. `units` is the distance, in database units, and must be two or more - nothing that
/// is not touching is closer than that, so a smaller rule is kept by every layout there is and is
/// refused rather than answered with nothing.
///
/// For `Area` and `EnclosedArea`, `units` is an **area** in square database units, held to its
/// own floor of two: the
/// smallest shape this grid can hold is one unit by one. That number is also the rule's **reach**,
/// the halo each region is read with, which is sound because a connected shape spanning `n` units
/// holds at least `n` square units: a shape reaching that far past a region keeps the rule. It
/// makes `region_side` matter in a way it does not for the other three - see `rectilis_check`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct RectilisRule {
    /// Which of the six rules this is.
    pub kind: RectilisRuleKind,
    /// The layer the rule is about.
    pub layer: u64,
    /// The datatype of that layer.
    pub datatype: u64,
    /// For `Enclosure`, the layer the first must sit inside; zero otherwise.
    pub by_layer: u64,
    /// For `Enclosure`, the datatype of that layer; zero otherwise.
    pub by_datatype: u64,
    /// The distance the rule measures, in database units. Two or more.
    pub units: u64,
}

/// What a whole check came to. Written by `rectilis_findings_summary`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct RectilisCheckSummary {
    /// Rules that were walked, which is fewer than were given if a limit stopped the check.
    pub rules: u64,
    /// Violations found, which is what `rectilis_findings_count` holds.
    pub findings: u64,
    /// Regions the area was walked in, summed over the rules.
    pub regions: u64,
    /// Violations that reached a region cut and were joined back into one across it. A bound on
    /// the memory the walk took and never on the answer.
    pub fused: u64,
    /// The area that was checked. A clean verdict is only of this box.
    pub checked: RectilisRect,
    /// Non-zero when a limit stopped the walk, so the answer is of what was reached rather than
    /// of the whole area.
    pub stopped: u8,
    /// Non-zero when nothing was found over the area walked.
    pub clean: u8,
}

/// Every violation one check found, released with `rectilis_findings_free`.
///
/// Held rather than streamed, which is what the `limit` on `rectilis_check` bounds: a die with a
/// million violations is `rectilis check --findings` on the command line, which writes a line per
/// finding as it goes.
pub struct RectilisFindings {
    found: Vec<Finding>,
    /// The rule names as C strings, built once at the end of the walk, so asking for one is not a
    /// place an allocation can fail per call.
    names: Vec<CString>,
    summary: RectilisCheckSummary,
}

/// The rules a check asks for, or an error saying why they are not rules.
///
/// # Safety
/// `rules` must be null or point at `count` readable `RectilisRule`s.
unsafe fn rules_of(
    rules: *const RectilisRule,
    count: usize,
    region_side: u64,
) -> Result<Vec<Walk>, Failure> {
    // None, which the check refuses as every surface does, and before the array is read: a
    // null array with a count of zero is not a slice to build.
    if count == 0 {
        return Ok(Vec::new());
    }
    if rules.is_null() {
        return Err(Failure::null("the rules array is null"));
    }
    // SAFETY: not null, and the caller promises `count` of them are readable.
    let rules = unsafe { std::slice::from_raw_parts(rules, count) };
    rules
        .iter()
        .map(|one| {
            let key = Operand::Drawn(LayerKey {
                layer: one.layer,
                datatype: one.datatype,
            });
            let by = Operand::Drawn(LayerKey {
                layer: one.by_layer,
                datatype: one.by_datatype,
            });
            let measure = match one.kind {
                RectilisRuleKind::Space => Rule::Space {
                    key,
                    space: one.units,
                },
                RectilisRuleKind::Width => Rule::Width {
                    key,
                    width: one.units,
                },
                RectilisRuleKind::Enclosure => Rule::Enclosure {
                    key,
                    by,
                    enclosure: one.units,
                },
                RectilisRuleKind::Area => Rule::Area {
                    key,
                    area: one.units,
                },
                RectilisRuleKind::EnclosedArea => Rule::EnclosedArea {
                    key,
                    area: one.units,
                },
                RectilisRuleKind::Perimeter => Rule::Perimeter {
                    key,
                    perimeter: one.units,
                },
            };
            Ok(Walk {
                rule: measure.name(),
                measure,
                region_side,
            })
        })
        .collect()
}

/// Checks `cell` against `rules` and hands back every violation. Null on failure.
///
/// A `region_side` of zero lets each rule choose one from the area and its own reach, never less
/// than twice that reach: a region narrower than the reach is nearly all halo and the cutting
/// costs more than it saves. That only ever matters for the two rules measured in
/// square units, whose reach is that area; on a real block the choice is 6 s against 150 s for the same answer.
///
/// `over` may be null for the cell's own box; a clean answer is only of the area walked, and
/// `rectilis_findings_summary` says which box that was. `region_side` is the side of the squares
/// the area is cut into, which bounds the memory the walk takes and never changes the answer; zero
/// chooses one from the area. `limit` stops the walk after that many violations, zero meaning no
/// limit, and the summary's `stopped` then says the answer is partial.
///
/// A cell that keeps every rule is an empty handle and not null: nothing found is an answer.
///
/// # Safety
/// `handle` must be live, `rules` must point at `rule_count` readable `RectilisRule`s, and `over`
/// must be null or a valid `RectilisRect`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rectilis_check(
    handle: *const RectilisIndex,
    cell: u32,
    rules: *const RectilisRule,
    rule_count: usize,
    over: *const RectilisRect,
    region_side: u64,
    limit: u64,
    out_err: *mut *mut RectilisError,
) -> *mut RectilisFindings {
    guard(out_err, ptr::null_mut(), || {
        // SAFETY: the caller's promise about `handle`.
        let index = unsafe { index_of(handle) }?;
        // SAFETY: the caller's promise about `rules` and `rule_count`.
        let walks = unsafe { rules_of(rules, rule_count, region_side) }?;
        let top = CellId(cell);
        let over = if over.is_null() {
            None
        } else {
            // SAFETY: not null, and the caller promises it is a valid rect.
            Some(unsafe { *over }.into())
        };
        let mut found: Vec<Finding> = Vec::new();
        let checked = check(index, top, &walks, over, &mut |_, f| {
            found.push(f.clone());
            if limit > 0 && found.len() as u64 >= limit {
                Control::Stop
            } else {
                Control::Continue
            }
        })
        .map_err(Failure::from)?;
        let mut summary = RectilisCheckSummary {
            rules: checked.rules.len() as u64,
            findings: 0,
            regions: checked.rules.iter().map(|r| r.regions).sum(),
            fused: checked.rules.iter().map(|r| r.fused).sum(),
            checked: checked.over.into(),
            stopped: u8::from(checked.stopped),
            clean: 1,
        };
        summary.findings = found.len() as u64;
        summary.clean = u8::from(found.is_empty());
        let names = found
            .iter()
            .map(|f| {
                CString::new(f.rule.clone())
                    .map_err(|_| Failure::invalid("a rule name held a zero byte"))
            })
            .collect::<Result<Vec<CString>, Failure>>()?;
        Ok(Box::into_raw(Box::new(RectilisFindings {
            found,
            names,
            summary,
        })))
    })
}

/// Releases a findings handle. Null is allowed and does nothing.
///
/// # Safety
/// `handle` must be null, or a pointer this library gave out and has not freed.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rectilis_findings_free(handle: *mut RectilisFindings) {
    if handle.is_null() {
        return;
    }
    // SAFETY: not null, and the caller promises it is live and unfreed.
    drop(unsafe { Box::from_raw(handle) });
}

/// How many violations the check found. Zero for a null handle, which is also what an empty one
/// holds, so a caller need not tell them apart to iterate.
///
/// # Safety
/// `handle` must be null or live.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rectilis_findings_count(handle: *const RectilisFindings) -> usize {
    if handle.is_null() {
        return 0;
    }
    // SAFETY: not null, and the caller promises it is live.
    unsafe { (*handle).found.len() }
}

/// A findings handle, or an error naming what was wrong.
///
/// # Safety
/// `handle` must be null or live.
unsafe fn findings_of(
    handle: *const RectilisFindings,
) -> Result<&'static RectilisFindings, Failure> {
    if handle.is_null() {
        return Err(Failure::null("the findings handle is null"));
    }
    // SAFETY: not null, and the caller promises it is live.
    Ok(unsafe { &*handle })
}

/// One finding of a handle, or an error saying how many there are.
///
/// # Safety
/// `handle` must be null or live.
unsafe fn finding_at(
    handle: *const RectilisFindings,
    i: usize,
) -> Result<(&'static RectilisFindings, &'static Finding), Failure> {
    // SAFETY: the caller's promise about `handle`.
    let found = unsafe { findings_of(handle) }?;
    match found.found.get(i) {
        Some(one) => Ok((found, one)),
        None => Err(Failure::invalid(format!(
            "there is no finding {i}: the check found {}",
            found.found.len()
        ))),
    }
}

/// What a whole check came to. False on failure.
///
/// # Safety
/// `handle` must be null or live, and `out` must point at a writable `RectilisCheckSummary`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rectilis_findings_summary(
    handle: *const RectilisFindings,
    out: *mut RectilisCheckSummary,
    out_err: *mut *mut RectilisError,
) -> bool {
    guard(out_err, false, || {
        // SAFETY: the caller's promise about `handle`.
        let found = unsafe { findings_of(handle) }?;
        if out.is_null() {
            return Err(Failure::null("the output is null"));
        }
        // SAFETY: checked not null just above.
        unsafe { ptr::write(out, found.summary) };
        Ok(true)
    })
}

/// The name of the rule finding `i` breaks, as a string the caller releases with
/// `rectilis_string_free`. Null on failure.
///
/// # Safety
/// `handle` must be null or live.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rectilis_finding_rule(
    handle: *const RectilisFindings,
    i: usize,
    out_err: *mut *mut RectilisError,
) -> *mut c_char {
    guard(out_err, ptr::null_mut(), || {
        // SAFETY: the caller's promise about `handle`.
        let (found, _) = unsafe { finding_at(handle, i) }?;
        Ok(found.names[i].clone().into_raw())
    })
}

/// The area finding `i` covers, in square database units. False on failure.
///
/// # Safety
/// `handle` must be null or live, and `out` must point at a writable `uint64_t`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rectilis_finding_area(
    handle: *const RectilisFindings,
    i: usize,
    out: *mut u64,
    out_err: *mut *mut RectilisError,
) -> bool {
    guard(out_err, false, || {
        // SAFETY: the caller's promise about `handle`.
        let (_, one) = unsafe { finding_at(handle, i) }?;
        if out.is_null() {
            return Err(Failure::null("the output is null"));
        }
        let area = one.area().map_err(|e| {
            Failure::new(
                boolean_code(&e),
                format!("the finding's own geometry is not rectilinear: {e}"),
            )
        })?;
        let area = u64::try_from(area)
            .map_err(|_| Failure::invalid("the area is larger than a 64-bit number"))?;
        // SAFETY: checked not null just above.
        unsafe { ptr::write(out, area) };
        Ok(true)
    })
}

/// The length of finding `i`'s boundary, in database units, every ring counted. False on failure.
///
/// A hole's ring is boundary as much as the outline is, so both count - the convention a perimeter
/// rule is measured with. It comes with every finding, whatever rule reported it.
///
/// # Safety
/// `handle` must be null or live, and `out` must point at a writable `uint64_t`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rectilis_finding_perimeter(
    handle: *const RectilisFindings,
    i: usize,
    out: *mut u64,
    out_err: *mut *mut RectilisError,
) -> bool {
    guard(out_err, false, || {
        // SAFETY: the caller's promise about `handle`.
        let (_, one) = unsafe { finding_at(handle, i) }?;
        if out.is_null() {
            return Err(Failure::null("the output is null"));
        }
        let perimeter = u64::try_from(one.perimeter())
            .map_err(|_| Failure::invalid("the boundary is longer than a 64-bit number"))?;
        // SAFETY: checked not null just above.
        unsafe { ptr::write(out, perimeter) };
        Ok(true)
    })
}

/// The box finding `i` fits in. False when it has no points, which is not an error, so `out_err`
/// is left alone and `out` is not written.
///
/// # Safety
/// `handle` must be null or live, and `out` must point at a writable `RectilisRect`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rectilis_finding_bbox(
    handle: *const RectilisFindings,
    i: usize,
    out: *mut RectilisRect,
    out_err: *mut *mut RectilisError,
) -> bool {
    guard(out_err, false, || {
        // SAFETY: the caller's promise about `handle`.
        let (_, one) = unsafe { finding_at(handle, i) }?;
        if out.is_null() {
            return Err(Failure::null("the output is null"));
        }
        match one.bbox() {
            Some(b) => {
                // SAFETY: checked not null just above.
                unsafe { ptr::write(out, b.into()) };
                Ok(true)
            }
            None => Ok(false),
        }
    })
}

/// Finding `i`'s own outline as closed rings, one call of `each` per ring.
///
/// Anticlockwise for an outer boundary and clockwise for a hole, as `rectilis_region_rings` winds
/// them, so a violation with a hole in it comes back as the shape it is. `xy` is valid only for
/// the call: copy what is wanted out of it.
///
/// # Safety
/// `handle` must be null or live, and `each` must be a function that does not unwind.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rectilis_finding_rings(
    handle: *const RectilisFindings,
    i: usize,
    each: RectilisRingFn,
    user: *mut c_void,
    out_err: *mut *mut RectilisError,
) -> bool {
    guard(out_err, false, || {
        // SAFETY: the caller's promise about `handle`.
        let (_, one) = unsafe { finding_at(handle, i) }?;
        let Some(each) = each else {
            return Err(Failure::null("the callback is null"));
        };
        let mut xy: Vec<i64> = Vec::new();
        for ring in &one.piece {
            xy.clear();
            for p in &ring.points {
                xy.push(p.x);
                xy.push(p.y);
            }
            // SAFETY: `each` is the caller's function and `xy` outlives the call.
            if !unsafe { each(user, xy.as_ptr(), xy.len() / 2) } {
                break;
            }
        }
        Ok(true)
    })
}

/// What became of one place between two runs of the checks.
///
/// Reported per place and never per row of either run, because this field has no identity for a
/// violation that survives an edit: a checker numbers its findings per run and the numbers move
/// when anything moves. Matching the geometry needs no identity at all - see
/// `rectilis_findings_compare`.
#[repr(C)]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum RectilisChange {
    /// Broken in both runs, and the geometry is identical.
    Unchanged = 0,
    /// Broken in both runs, and the geometry differs: worked on and still broken.
    Changed = 1,
    /// Broken in the earlier run only: what the edit fixed.
    Fixed = 2,
    /// Broken in the later run only: what the edit introduced.
    New = 3,
}

/// One place, as `rectilis_place_info` writes it.
///
/// The two counts are part of the answer rather than a detail of it: an edit can split one
/// violation into two or join two into one, so the runs need not agree on how many violations a
/// place holds, and a place is therefore not a pair. `rectilis_place_before` and
/// `rectilis_place_after` give the findings themselves, as positions in the two handles that were
/// compared.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct RectilisPlace {
    /// What became of the place.
    pub change: RectilisChange,
    /// How many findings the earlier run reported here.
    pub before: usize,
    /// How many the later run reported here.
    pub after: usize,
}

/// Every place two runs of the checks disagree or agree about, released with
/// `rectilis_places_free`.
///
/// Holds no geometry of its own: a place names its findings by their position in the two handles
/// given to `rectilis_findings_compare`, so reading one of those findings needs that handle still
/// live. Freeing this handle frees neither of them.
pub struct RectilisPlaces {
    places: Vec<Group>,
    /// The rule names as C strings, built once, so asking for one is not a place an allocation
    /// can fail per call - the reason `RectilisFindings` keeps its own.
    names: Vec<CString>,
}

/// What an edit between two runs of the checks fixed, broke and left alone. Null on failure.
///
/// The two handles are runs of `rectilis_check` over the same design, earlier first. Neither is
/// consumed and neither is freed: the answer names findings by their position in them, so both
/// must outlive the places handle for those positions to be read. `rectilis check --findings` on
/// the command line writes the same runs to a file, which `rectilis compare` reads; this is that
/// comparison without the files, for a caller that already holds both runs in memory.
///
/// Two findings are the same place when they are of the same rule and their geometry overlaps -
/// by area, so that two violations sharing only an edge stay two places rather than chaining a
/// whole layer into one. Overlap is not a pairing, so a place is a connected group of what
/// overlaps what and may hold one finding on one side and several on the other.
///
/// `tolerance` is how far a violation may have moved and still count as the same place, in
/// database units, for a design whose cells shifted between the runs. It is spent once rather
/// than once on each side, and it decides what *matches* and never what counts as unchanged: a
/// place matched only because of the tolerance is `RECTILIS_CHANGE_CHANGED`, because the geometry is
/// not the same.
///
/// Fails on a finding whose own geometry is not rectilinear, which is the same refusal the rules
/// make.
///
/// # Safety
/// `before` and `after` must each be null or live.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rectilis_findings_compare(
    before: *const RectilisFindings,
    after: *const RectilisFindings,
    tolerance: u64,
    out_err: *mut *mut RectilisError,
) -> *mut RectilisPlaces {
    guard(out_err, ptr::null_mut(), || {
        // SAFETY: the caller's promise about both handles.
        let (first, second) = unsafe { (findings_of(before)?, findings_of(after)?) };
        let places = compare(&first.found, &second.found, tolerance).map_err(|e| {
            Failure::new(
                boolean_code(&e),
                format!("a finding's own geometry is not rectilinear: {e}"),
            )
        })?;
        let names = places
            .iter()
            .map(|place| CString::new(place.rule.clone()))
            .collect::<Result<Vec<CString>, _>>()
            .map_err(|_| Failure::invalid("a rule name holds a zero byte"))?;
        Ok(Box::into_raw(Box::new(RectilisPlaces { places, names })))
    })
}

/// Releases a places handle. Null is allowed and does nothing.
///
/// # Safety
/// `handle` must be null or a places handle this library returned and has not already freed.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rectilis_places_free(handle: *mut RectilisPlaces) {
    if !handle.is_null() {
        // SAFETY: the caller's promise, and the box was made by `rectilis_findings_compare`.
        drop(unsafe { Box::from_raw(handle) });
    }
}

/// How many places the comparison found. Zero for a null handle, which is also what an empty one
/// holds, so a caller need not tell them apart to iterate.
///
/// Two clean runs are zero places, and so are two runs of the same clean design: there is nothing
/// to say about a design with no violations in it.
///
/// # Safety
/// `handle` must be null or live.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rectilis_places_count(handle: *const RectilisPlaces) -> usize {
    if handle.is_null() {
        return 0;
    }
    // SAFETY: not null, and the caller promises it is live.
    unsafe { (*handle).places.len() }
}

/// One place of a handle, or an error saying how many there are.
///
/// # Safety
/// `handle` must be null or live.
unsafe fn place_at(
    handle: *const RectilisPlaces,
    i: usize,
) -> Result<(&'static RectilisPlaces, &'static Group), Failure> {
    if handle.is_null() {
        return Err(Failure::null("the places handle is null"));
    }
    // SAFETY: not null, and the caller promises it is live.
    let found = unsafe { &*handle };
    match found.places.get(i) {
        Some(one) => Ok((found, one)),
        None => Err(Failure::invalid(format!(
            "there is no place {i}: the comparison found {}",
            found.places.len()
        ))),
    }
}

/// What became of place `i`, and how many findings each run reported there. False on failure.
///
/// # Safety
/// `handle` must be null or live, and `out` must point at a writable `RectilisPlace`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rectilis_place_info(
    handle: *const RectilisPlaces,
    i: usize,
    out: *mut RectilisPlace,
    out_err: *mut *mut RectilisError,
) -> bool {
    guard(out_err, false, || {
        // SAFETY: the caller's promise about `handle`.
        let (_, one) = unsafe { place_at(handle, i) }?;
        if out.is_null() {
            return Err(Failure::null("the output is null"));
        }
        let place = RectilisPlace {
            change: match one.change {
                Change::Unchanged => RectilisChange::Unchanged,
                Change::Changed => RectilisChange::Changed,
                Change::Fixed => RectilisChange::Fixed,
                Change::New => RectilisChange::New,
            },
            before: one.before.len(),
            after: one.after.len(),
        };
        // SAFETY: checked not null just above.
        unsafe { ptr::write(out, place) };
        Ok(true)
    })
}

/// The name of the rule place `i` is of, as a string the caller releases with
/// `rectilis_string_free`. Null on failure.
///
/// Both runs share it: a place that breaks two rules at once is two places.
///
/// # Safety
/// `handle` must be null or live.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rectilis_place_rule(
    handle: *const RectilisPlaces,
    i: usize,
    out_err: *mut *mut RectilisError,
) -> *mut c_char {
    guard(out_err, ptr::null_mut(), || {
        // SAFETY: the caller's promise about `handle`.
        let (found, _) = unsafe { place_at(handle, i) }?;
        Ok(found.names[i].clone().into_raw())
    })
}

/// Finding `k` of what the earlier run reported at place `i`, as its position in the `before`
/// handle that was compared. False on failure.
///
/// `k` runs to the `before` count `rectilis_place_info` wrote, which is zero for a place the edit
/// introduced. The positions ascend.
///
/// # Safety
/// `handle` must be null or live, and `out` must point at a writable `size_t`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rectilis_place_before(
    handle: *const RectilisPlaces,
    i: usize,
    k: usize,
    out: *mut usize,
    out_err: *mut *mut RectilisError,
) -> bool {
    guard(out_err, false, || {
        // SAFETY: the caller's promise about `handle`.
        let (_, one) = unsafe { place_at(handle, i) }?;
        // SAFETY: the caller's promise about `out`.
        unsafe { side_at(&one.before, k, "the earlier run", out) }
    })
}

/// Finding `k` of what the later run reported at place `i`, as its position in the `after` handle
/// that was compared. False on failure.
///
/// As `rectilis_place_before`, and zero of them for a place the edit fixed.
///
/// # Safety
/// `handle` must be null or live, and `out` must point at a writable `size_t`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rectilis_place_after(
    handle: *const RectilisPlaces,
    i: usize,
    k: usize,
    out: *mut usize,
    out_err: *mut *mut RectilisError,
) -> bool {
    guard(out_err, false, || {
        // SAFETY: the caller's promise about `handle`.
        let (_, one) = unsafe { place_at(handle, i) }?;
        // SAFETY: the caller's promise about `out`.
        unsafe { side_at(&one.after, k, "the later run", out) }
    })
}

/// Writes one side's finding `k`, or says how many that side holds.
///
/// # Safety
/// `out` must be null or point at a writable `usize`.
unsafe fn side_at(side: &[usize], k: usize, whose: &str, out: *mut usize) -> Result<bool, Failure> {
    let Some(&at) = side.get(k) else {
        return Err(Failure::invalid(format!(
            "there is no finding {k} here from {whose}: it reported {}",
            side.len()
        )));
    };
    if out.is_null() {
        return Err(Failure::null("the output is null"));
    }
    // SAFETY: checked not null just above.
    unsafe { ptr::write(out, at) };
    Ok(true)
}

// ---------------------------------------------------------------------------------------
// Views: a place handed to a person, and the places a typed name names.
// ---------------------------------------------------------------------------------------

/// A view document: one place in one layout, which `rectilis-view` opens and `rectilis render
/// --view` draws. Released with `rectilis_view_free`.
pub struct RectilisView {
    view: View,
}

/// An ordered list of views, each with a name and a line of note. Released with
/// `rectilis_view_list_free`.
pub struct RectilisViewList {
    list: ViewList,
}

/// The places a go-to found. Released with `rectilis_located_free`.
pub struct RectilisLocated {
    found: Vec<Found>,
    windows: Vec<rectilis_geom::Rect>,
    /// The cell's name or the label's text of each place, and nothing for a point or a box.
    names: Vec<Option<CString>>,
    truncated: bool,
}

/// What kind of place a go-to found.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RectilisFoundKind {
    /// The point typed.
    Point,
    /// The box typed.
    Box,
    /// A placement of the cell named.
    Cell,
    /// A text label whose string matched.
    Text,
}

/// One place a go-to found, as `rectilis_located_at` fills it.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct RectilisFound {
    /// What it is.
    pub kind: RectilisFoundKind,
    /// The place itself: the box typed or placed, or a point or a label as a box with no area.
    pub place: RectilisRect,
    /// The window it is shown in, which `rectilis_view_of` takes as it is.
    pub window: RectilisRect,
    /// The cell placed, for a placement; 0 otherwise.
    pub cell: u32,
    /// The label's layer, for a label; 0 otherwise.
    pub layer: u64,
    /// The label's texttype, for a label; 0 otherwise.
    pub datatype: u64,
}

impl From<ViewError> for Failure {
    fn from(e: ViewError) -> Failure {
        Failure::new(e.code(), e.to_string())
    }
}

impl From<LocateError> for Failure {
    fn from(e: LocateError) -> Failure {
        Failure {
            code: e.code(),
            message: e.to_string(),
            limit: e.limit(),
        }
    }
}

/// A borrowed C string as text, or an error naming the parameter.
///
/// # Safety
/// `s` must be null or a valid NUL-terminated string.
unsafe fn text_of(s: *const c_char, what: &str) -> Result<String, Failure> {
    if s.is_null() {
        return Err(Failure::null(format!("{what} is null")));
    }
    // SAFETY: not null, and the caller promises it is NUL-terminated.
    unsafe { CStr::from_ptr(s) }
        .to_str()
        .map(str::to_owned)
        .map_err(|_| Failure::invalid(format!("{what} is not valid UTF-8")))
}

/// A borrowed C string that may be null for none, as text.
///
/// # Safety
/// `s` must be null or a valid NUL-terminated string.
unsafe fn optional_text_of(s: *const c_char, what: &str) -> Result<Option<String>, Failure> {
    if s.is_null() {
        return Ok(None);
    }
    // SAFETY: the caller's promise about `s`.
    unsafe { text_of(s, what) }.map(Some)
}

/// `text` as a string the caller releases with `rectilis_string_free`.
fn owned(text: &str, what: &str) -> Result<*mut c_char, Failure> {
    CString::new(text)
        .map(CString::into_raw)
        .map_err(|_| Failure::new(ErrorCode::InvalidInput, format!("{what} held a zero byte")))
}

/// The cell `cell` points at, or the file's one top when it is null.
///
/// # Safety
/// `cell` must be null or point at a readable `uint32_t`.
unsafe fn cell_or_top(index: &Index, cell: *const u32) -> Result<CellId, Failure> {
    if !cell.is_null() {
        // SAFETY: not null, and the caller promises it is readable.
        return Ok(CellId(unsafe { *cell }));
    }
    match index.top_cells().as_slice() {
        [only] => Ok(*only),
        [] => Err(Failure::new(
            ErrorCode::NoTopCell,
            "the layout has no top cell",
        )),
        many => Err(Failure::new(
            ErrorCode::SeveralTopCells,
            format!(
                "the layout has {} top cells; name one by passing a cell",
                many.len()
            ),
        )),
    }
}

/// A borrowed view handle, or an error.
///
/// # Safety
/// `handle` must be null or live.
unsafe fn view_of(handle: *const RectilisView) -> Result<&'static View, Failure> {
    if handle.is_null() {
        return Err(Failure::null("the view handle is null"));
    }
    // SAFETY: not null, and the caller promises it is live.
    Ok(unsafe { &(*handle).view })
}

/// A borrowed list handle, or an error.
///
/// # Safety
/// `handle` must be null or live.
unsafe fn list_of(handle: *const RectilisViewList) -> Result<&'static ViewList, Failure> {
    if handle.is_null() {
        return Err(Failure::null("the list handle is null"));
    }
    // SAFETY: not null, and the caller promises it is live.
    Ok(unsafe { &(*handle).list })
}

/// Entry `i` of a list, or an error saying how many there are.
///
/// # Safety
/// `handle` must be null or live.
unsafe fn entry_at(
    handle: *const RectilisViewList,
    i: usize,
) -> Result<&'static ViewEntry, Failure> {
    // SAFETY: the caller's promise about `handle`.
    let list = unsafe { list_of(handle) }?;
    list.entries.get(i).ok_or_else(|| {
        Failure::invalid(format!(
            "there is no entry {i}: the list holds {}",
            list.entries.len()
        ))
    })
}

fn boxed_view(view: View) -> *mut RectilisView {
    Box::into_raw(Box::new(RectilisView { view }))
}

// ---------------------------------------------------------------------------------------
// Writing a layout.
// ---------------------------------------------------------------------------------------

/// Runs a recipe, given as its JSON text (`docs/recipe.md`): reads its layouts, merges them,
/// applies its operations and writes its output. The answer is the report as JSON, which the
/// caller releases with `rectilis_string_free`; the same report the command line's `apply`
/// prints, without its time and memory. Relative paths are taken from the working folder. Each
/// input's index is opened, or built, as `rectilis_index_open` does with a null `index_path`;
/// `memory_budget` may be 0 for the default. Null on failure, and the output is not written: a
/// recipe that cannot be run, an output that would replace an input, or a layout there the recipe
/// does not let it replace, is `invalid_argument`, refused before any index is opened or built; a
/// failure later leaves the index of each input it built beside the input.
///
/// # Safety
/// `recipe` must be a valid NUL-terminated string; `out_err` must be null or point at a writable
/// pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rectilis_apply(
    recipe: *const c_char,
    memory_budget: u64,
    out_err: *mut *mut RectilisError,
) -> *mut c_char {
    guard(out_err, ptr::null_mut(), || {
        // SAFETY: the caller's promise about `recipe`.
        let text = unsafe { text_of(recipe, "the recipe") }?;
        let recipe = Recipe::parse(&text)?;
        let mut options = IndexOptions::default();
        if memory_budget > 0 {
            options = options.with_memory_budget(memory_budget)?;
        }
        let opened = open_inputs(&recipe, &options, &|_| Ok(None), &mut |_| {})?;
        let indexes: Vec<&Index> = opened.iter().map(|(index, _)| index).collect();
        let report = apply(&recipe, &indexes)?;
        owned(&report.to_json().to_string(), "the report")
    })
}

/// A view of `window` on the layout `handle` was opened from: a view document a person opens in
/// the viewer and `rectilis render --view` draws. Null on failure.
///
/// `cell` is the top the view shows, or null for the file's own top, and then the view names no
/// cell. With `frame` set, `window` is the place to show rather than what is shown: it is framed
/// among its neighbours, three times its size each way, as the viewer frames a finding and a
/// go-to a placement, and a point or a line is shown in a square ten micrometres on a side;
/// either way no wider than the top, unless the place itself is, when it is shown as it is. That
/// is how a finding's box (`rectilis_finding_bbox`) becomes a view. A window with no area is
/// `invalid_argument` unless it is framed.
///
/// # Safety
/// `handle` must be live and `cell` null or readable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rectilis_view_of(
    handle: *const RectilisIndex,
    cell: *const u32,
    window: RectilisRect,
    frame: bool,
    out_err: *mut *mut RectilisError,
) -> *mut RectilisView {
    guard(out_err, ptr::null_mut(), || {
        // SAFETY: the caller's promise about `handle`.
        let index = unsafe { index_of(handle) }?;
        let mut shown = rectilis_geom::Rect::from(window);
        if frame {
            // SAFETY: the caller's promise about `cell`.
            let top = unsafe { cell_or_top(index, cell) }?;
            let layout = index.cell(top).map_err(Failure::from)?.bbox;
            shown = place_window(shown, layout, point_span(index.header().meters_per_dbu));
        }
        if shown.width() == 0 || shown.height() == 0 {
            return Err(Failure::invalid(
                "the window has no area; pass frame to show it among its neighbours",
            ));
        }
        let mut view = View::of_index(index, &portable_path(index.source_path()), shown);
        if !cell.is_null() {
            // SAFETY: not null, and the caller promises it is readable.
            let id = CellId(unsafe { *cell });
            view.cell = Some(index.cell(id).map_err(Failure::from)?.name.to_owned());
        }
        Ok(boxed_view(view))
    })
}

/// Reads the view document at `path`, with a relative path in it read against the document's
/// folder. A list of views is refused as `invalid_input`, said to be one. Null on failure.
///
/// # Safety
/// `path` must be a valid NUL-terminated string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rectilis_view_read(
    path: *const c_char,
    out_err: *mut *mut RectilisError,
) -> *mut RectilisView {
    guard(out_err, ptr::null_mut(), || {
        // SAFETY: the caller's promise about `path`.
        let path = unsafe { path_of(path, "the view path") }?;
        Ok(boxed_view(View::read(&path)?))
    })
}

/// Reads a view document from its text, refusing what this build does not read and a list of
/// views (`invalid_input`). Null on failure.
///
/// # Safety
/// `text` must be a valid NUL-terminated string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rectilis_view_from_json(
    text: *const c_char,
    out_err: *mut *mut RectilisError,
) -> *mut RectilisView {
    guard(out_err, ptr::null_mut(), || {
        // SAFETY: the caller's promise about `text`.
        let text = unsafe { text_of(text, "the document") }?;
        Ok(boxed_view(View::from_json(&text)?))
    })
}

/// The document, its fields in the schema's order and a final newline, so the same view is the
/// same bytes on every surface; a string the caller releases with `rectilis_string_free`. Null on
/// failure.
///
/// # Safety
/// `handle` must be null or live.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rectilis_view_to_json(
    handle: *const RectilisView,
    out_err: *mut *mut RectilisError,
) -> *mut c_char {
    guard(out_err, ptr::null_mut(), || {
        // SAFETY: the caller's promise about `handle`.
        owned(&unsafe { view_of(handle) }?.to_json(), "the document")
    })
}

/// Writes the document to `path`, naming a layout under the document's folder relative to it
/// and any other by its full path. False on failure.
///
/// # Safety
/// `handle` must be null or live, and `path` a valid NUL-terminated string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rectilis_view_write(
    handle: *const RectilisView,
    path: *const c_char,
    out_err: *mut *mut RectilisError,
) -> bool {
    guard(out_err, false, || {
        // SAFETY: the caller's promises about `handle` and `path`.
        let view = unsafe { view_of(handle) }?;
        let path = unsafe { path_of(path, "the view path") }?;
        view.write(&path)?;
        Ok(true)
    })
}

/// The layout's path as the view names it, as a string the caller releases with
/// `rectilis_string_free`. Null on failure.
///
/// # Safety
/// `handle` must be null or live.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rectilis_view_path(
    handle: *const RectilisView,
    out_err: *mut *mut RectilisError,
) -> *mut c_char {
    guard(out_err, ptr::null_mut(), || {
        // SAFETY: the caller's promise about `handle`.
        owned(&unsafe { view_of(handle) }?.path, "the path")
    })
}

/// What the layout held when the view was taken, as the document writes it (`xxh3-128-chunked:`
/// and 32 hex digits), as a string the caller releases with `rectilis_string_free`. Null on
/// failure.
///
/// # Safety
/// `handle` must be null or live.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rectilis_view_content_hash(
    handle: *const RectilisView,
    out_err: *mut *mut RectilisError,
) -> *mut c_char {
    guard(out_err, ptr::null_mut(), || {
        // SAFETY: the caller's promise about `handle`.
        owned(&unsafe { view_of(handle) }?.source.hash_text(), "the hash")
    })
}

/// The top cell the view shows, by name, as a string the caller releases with
/// `rectilis_string_free`. Null with `out_err` left alone when the view names no cell, which
/// means the file's own top; null with an error on failure.
///
/// # Safety
/// `handle` must be null or live.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rectilis_view_cell(
    handle: *const RectilisView,
    out_err: *mut *mut RectilisError,
) -> *mut c_char {
    guard(out_err, ptr::null_mut(), || {
        // SAFETY: the caller's promise about `handle`.
        match &unsafe { view_of(handle) }?.cell {
            Some(name) => owned(name, "the cell name"),
            None => Ok(ptr::null_mut()),
        }
    })
}

/// What the view must show, in database units. False on failure.
///
/// # Safety
/// `handle` must be null or live, and `out` must point at a writable `RectilisRect`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rectilis_view_window(
    handle: *const RectilisView,
    out: *mut RectilisRect,
    out_err: *mut *mut RectilisError,
) -> bool {
    guard(out_err, false, || {
        // SAFETY: the caller's promise about `handle`.
        let view = unsafe { view_of(handle) }?;
        if out.is_null() {
            return Err(Failure::null("the output is null"));
        }
        // SAFETY: checked not null just above.
        unsafe { ptr::write(out, RectilisRect::from(view.window)) };
        Ok(true)
    })
}

/// Releases a view. Null is allowed and does nothing.
///
/// # Safety
/// `handle` must be null, or a pointer this library gave out and has not freed.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rectilis_view_free(handle: *mut RectilisView) {
    if handle.is_null() {
        return;
    }
    // SAFETY: not null, and the caller promises it is live and unfreed.
    drop(unsafe { Box::from_raw(handle) });
}

fn boxed_list(list: ViewList) -> *mut RectilisViewList {
    Box::into_raw(Box::new(RectilisViewList { list }))
}

/// An empty list of views. Null only when the library failed.
#[unsafe(no_mangle)]
pub extern "C" fn rectilis_view_list_new(
    out_err: *mut *mut RectilisError,
) -> *mut RectilisViewList {
    guard(out_err, ptr::null_mut(), || {
        Ok(boxed_list(ViewList::default()))
    })
}

/// Reads the list at `path`, with every relative path in it read against the list's folder. A
/// single view document is refused as `invalid_input`, said to be one. Null on failure.
///
/// # Safety
/// `path` must be a valid NUL-terminated string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rectilis_view_list_read(
    path: *const c_char,
    out_err: *mut *mut RectilisError,
) -> *mut RectilisViewList {
    guard(out_err, ptr::null_mut(), || {
        // SAFETY: the caller's promise about `path`.
        let path = unsafe { path_of(path, "the list path") }?;
        Ok(boxed_list(ViewList::read(&path)?))
    })
}

/// Reads a list from its text, refusing what this build does not read (naming the entry) and a
/// single view document (`invalid_input`). Null on failure.
///
/// # Safety
/// `text` must be a valid NUL-terminated string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rectilis_view_list_from_json(
    text: *const c_char,
    out_err: *mut *mut RectilisError,
) -> *mut RectilisViewList {
    guard(out_err, ptr::null_mut(), || {
        // SAFETY: the caller's promise about `text`.
        let text = unsafe { text_of(text, "the document") }?;
        Ok(boxed_list(ViewList::from_json(&text)?))
    })
}

/// The list, every view in its own document's order and a final newline, as a string the caller
/// releases with `rectilis_string_free`. Null on failure.
///
/// # Safety
/// `handle` must be null or live.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rectilis_view_list_to_json(
    handle: *const RectilisViewList,
    out_err: *mut *mut RectilisError,
) -> *mut c_char {
    guard(out_err, ptr::null_mut(), || {
        // SAFETY: the caller's promise about `handle`.
        owned(&unsafe { list_of(handle) }?.to_json(), "the document")
    })
}

/// Writes the list to `path`, naming every layout under the list's folder relative to it. False
/// on failure.
///
/// # Safety
/// `handle` must be null or live, and `path` a valid NUL-terminated string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rectilis_view_list_write(
    handle: *const RectilisViewList,
    path: *const c_char,
    out_err: *mut *mut RectilisError,
) -> bool {
    guard(out_err, false, || {
        // SAFETY: the caller's promises about `handle` and `path`.
        let list = unsafe { list_of(handle) }?;
        let path = unsafe { path_of(path, "the list path") }?;
        list.write(&path)?;
        Ok(true)
    })
}

/// Adds a copy of `view` to the end of the list in memory, named `name`, with `note` or null for
/// none. A name that is empty or more than one line, or a note of more than one line, is
/// `invalid_argument` and the list is left as it was. False on failure.
///
/// # Safety
/// `handle` must be null or live; `view` null or live; `name` a valid NUL-terminated string and
/// `note` null or one.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rectilis_view_list_append(
    handle: *mut RectilisViewList,
    name: *const c_char,
    note: *const c_char,
    view: *const RectilisView,
    out_err: *mut *mut RectilisError,
) -> bool {
    guard(out_err, false, || {
        if handle.is_null() {
            return Err(Failure::null("the list handle is null"));
        }
        // SAFETY: the caller's promises about `view`, `name` and `note`.
        let view = unsafe { view_of(view) }?.clone();
        let name = unsafe { text_of(name, "the name") }?;
        let note = unsafe { optional_text_of(note, "the note") }?;
        let entry = ViewEntry::checked(name, note, view).map_err(Failure::invalid)?;
        // SAFETY: not null, and the caller promises it is live and not shared while this runs.
        unsafe { (*handle).list.entries.push(entry) };
        Ok(true)
    })
}

/// How many views the list holds. Zero for a null handle.
///
/// # Safety
/// `handle` must be null or live.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rectilis_view_list_count(handle: *const RectilisViewList) -> usize {
    if handle.is_null() {
        return 0;
    }
    // SAFETY: not null, and the caller promises it is live.
    unsafe { (*handle).list.entries.len() }
}

/// A copy of the view of entry `i`, released with `rectilis_view_free` and valid after the list
/// is freed. Null on failure.
///
/// # Safety
/// `handle` must be null or live.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rectilis_view_list_at(
    handle: *const RectilisViewList,
    i: usize,
    out_err: *mut *mut RectilisError,
) -> *mut RectilisView {
    guard(out_err, ptr::null_mut(), || {
        // SAFETY: the caller's promise about `handle`.
        Ok(boxed_view(unsafe { entry_at(handle, i) }?.view.clone()))
    })
}

/// The name of entry `i`, as a string the caller releases with `rectilis_string_free`. Null on
/// failure.
///
/// # Safety
/// `handle` must be null or live.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rectilis_view_list_name(
    handle: *const RectilisViewList,
    i: usize,
    out_err: *mut *mut RectilisError,
) -> *mut c_char {
    guard(out_err, ptr::null_mut(), || {
        // SAFETY: the caller's promise about `handle`.
        owned(&unsafe { entry_at(handle, i) }?.name, "the name")
    })
}

/// The note of entry `i`, as a string the caller releases with `rectilis_string_free`. Null with
/// `out_err` left alone when the entry has none; null with an error on failure.
///
/// # Safety
/// `handle` must be null or live.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rectilis_view_list_note(
    handle: *const RectilisViewList,
    i: usize,
    out_err: *mut *mut RectilisError,
) -> *mut c_char {
    guard(out_err, ptr::null_mut(), || {
        // SAFETY: the caller's promise about `handle`.
        match &unsafe { entry_at(handle, i) }?.note {
            Some(note) => owned(note, "the note"),
            None => Ok(ptr::null_mut()),
        }
    })
}

/// Adds `view` to the end of the list at `path`, making the list when there is none, as `rectilis
/// view --add` does: writers adding at once each keep their entry. `name` null names the entry
/// `view N` after its number; `note` may be null. Writes the entry's number from 1 to `out` when
/// it is not null. False on failure, with the list as it was. The writers wait for each other on
/// `.<list name>.lock` beside the list, which an add leaves there for good, even one refused for
/// what it found at `path`.
///
/// # Safety
/// `path` must be a valid NUL-terminated string, `view` null or live, `name` and `note` null or
/// valid NUL-terminated strings, and `out` null or a writable `size_t`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rectilis_view_list_add(
    path: *const c_char,
    view: *const RectilisView,
    name: *const c_char,
    note: *const c_char,
    out: *mut usize,
    out_err: *mut *mut RectilisError,
) -> bool {
    guard(out_err, false, || {
        // SAFETY: the caller's promises about each pointer.
        let path = unsafe { path_of(path, "the list path") }?;
        let view = unsafe { view_of(view) }?.clone();
        let name = unsafe { optional_text_of(name, "the name") }?;
        let note = unsafe { optional_text_of(note, "the note") }?;
        let (n, _) = ViewList::add(&path, view, name, note)?;
        if !out.is_null() {
            // SAFETY: not null, and the caller promises it is writable.
            unsafe { ptr::write(out, n) };
        }
        Ok(true)
    })
}

/// Releases a list. Null is allowed and does nothing.
///
/// # Safety
/// `handle` must be null, or a pointer this library gave out and has not freed.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rectilis_view_list_free(handle: *mut RectilisViewList) {
    if handle.is_null() {
        return;
    }
    // SAFETY: not null, and the caller promises it is live and unfreed.
    drop(unsafe { Box::from_raw(handle) });
}

/// Every place `text` names under `cell`, or under the file's one top when `cell` is null, as the
/// viewer's Go to field and `rectilis view --at` read it: `x,y` is a point and `x1,y1,x2,y2` a box,
/// each coordinate in database units or with `nm` or `um`; anything else is a cell's name or a
/// text label's string, and a label ending in `*` matches by prefix. Placements come before
/// labels. Nothing found is a handle with no places, not a failure; a search that stopped at its
/// limit of a hundred of each kind says so (`rectilis_located_truncated`). The queries are sized
/// within the memory budget the index was opened with. Null on failure.
///
/// # Safety
/// `handle` must be live, `cell` null or readable, and `text` a valid NUL-terminated string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rectilis_locate(
    handle: *const RectilisIndex,
    cell: *const u32,
    text: *const c_char,
    out_err: *mut *mut RectilisError,
) -> *mut RectilisLocated {
    guard(out_err, ptr::null_mut(), || {
        // SAFETY: the caller's promises about `handle`, `cell` and `text`.
        let index = unsafe { index_of(handle) }?;
        let top = unsafe { cell_or_top(index, cell) }?;
        let text = unsafe { text_of(text, "the place") }?;
        // SAFETY: not null, checked by `index_of`.
        let budget = unsafe { (*handle).memory_budget };
        let located = go_to(index, top, &text, budget)?;
        let layout = index.cell(top).map_err(Failure::from)?.bbox;
        let span = point_span(index.header().meters_per_dbu);
        let windows = located
            .found
            .iter()
            .map(|f| f.window(layout, span))
            .collect();
        let names = located
            .found
            .iter()
            .map(|f| match f {
                Found::Placement { name: text, .. } | Found::Text { string: text, .. } => {
                    CString::new(text.as_str()).map(Some).map_err(|_| {
                        Failure::new(ErrorCode::InvalidInput, "a name found held a zero byte")
                    })
                }
                Found::Point(_) | Found::Box(_) => Ok(None),
            })
            .collect::<Result<Vec<_>, Failure>>()?;
        Ok(Box::into_raw(Box::new(RectilisLocated {
            found: located.found,
            windows,
            names,
            truncated: located.truncated,
        })))
    })
}

/// How many places the go-to found. Zero for a null handle.
///
/// # Safety
/// `handle` must be null or live.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rectilis_located_count(handle: *const RectilisLocated) -> usize {
    if handle.is_null() {
        return 0;
    }
    // SAFETY: not null, and the caller promises it is live.
    unsafe { (*handle).found.len() }
}

/// Whether the search stopped at its limit, so there may be places not listed. False for a null
/// handle.
///
/// # Safety
/// `handle` must be null or live.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rectilis_located_truncated(handle: *const RectilisLocated) -> bool {
    if handle.is_null() {
        return false;
    }
    // SAFETY: not null, and the caller promises it is live.
    unsafe { (*handle).truncated }
}

/// Place `i`, or an error saying how many there are.
///
/// # Safety
/// `handle` must be null or live.
unsafe fn found_at(
    handle: *const RectilisLocated,
    i: usize,
) -> Result<&'static RectilisLocated, Failure> {
    if handle.is_null() {
        return Err(Failure::null("the located handle is null"));
    }
    // SAFETY: not null, and the caller promises it is live.
    let located = unsafe { &*handle };
    if i >= located.found.len() {
        return Err(Failure::invalid(format!(
            "there is no place {i}: the go-to found {}",
            located.found.len()
        )));
    }
    Ok(located)
}

/// What place `i` is, where, and the window it is shown in. False on failure.
///
/// # Safety
/// `handle` must be null or live, and `out` must point at a writable `RectilisFound`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rectilis_located_at(
    handle: *const RectilisLocated,
    i: usize,
    out: *mut RectilisFound,
    out_err: *mut *mut RectilisError,
) -> bool {
    guard(out_err, false, || {
        // SAFETY: the caller's promise about `handle`.
        let located = unsafe { found_at(handle, i) }?;
        if out.is_null() {
            return Err(Failure::null("the output is null"));
        }
        let f = &located.found[i];
        let (kind, cell, layer, datatype) = match f {
            Found::Point(_) => (RectilisFoundKind::Point, 0, 0, 0),
            Found::Box(_) => (RectilisFoundKind::Box, 0, 0, 0),
            Found::Placement { cell, .. } => (RectilisFoundKind::Cell, cell.0, 0, 0),
            Found::Text { key, .. } => (RectilisFoundKind::Text, 0, key.layer, key.datatype),
        };
        let filled = RectilisFound {
            kind,
            place: RectilisRect::from(f.bbox()),
            window: RectilisRect::from(located.windows[i]),
            cell,
            layer,
            datatype,
        };
        // SAFETY: checked not null just above.
        unsafe { ptr::write(out, filled) };
        Ok(true)
    })
}

/// The cell's name of a placement or the text of a label, as a string the caller releases
/// with `rectilis_string_free`. Null with `out_err` left alone for a point or a box, which have no
/// name; null with an error on failure.
///
/// # Safety
/// `handle` must be null or live.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rectilis_located_name(
    handle: *const RectilisLocated,
    i: usize,
    out_err: *mut *mut RectilisError,
) -> *mut c_char {
    guard(out_err, ptr::null_mut(), || {
        // SAFETY: the caller's promise about `handle`.
        let located = unsafe { found_at(handle, i) }?;
        Ok(located.names[i]
            .as_ref()
            .map_or(ptr::null_mut(), |n| n.clone().into_raw()))
    })
}

/// Releases a go-to's places. Null is allowed and does nothing.
///
/// # Safety
/// `handle` must be null, or a pointer this library gave out and has not freed.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rectilis_located_free(handle: *mut RectilisLocated) {
    if handle.is_null() {
        return;
    }
    // SAFETY: not null, and the caller promises it is live and unfreed.
    drop(unsafe { Box::from_raw(handle) });
}

// ---------------------------------------------------------------------------------------
// The width or the gap at a point.
// ---------------------------------------------------------------------------------------

/// What a measure found. Released with `rectilis_measured_free`.
pub struct RectilisMeasured {
    measured: Measured,
}

/// Which side of a layer's edges the point is on.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RectilisPairKind {
    /// Inside a shape: the distance is the layer's width there.
    Width,
    /// Outside every shape: the distance is the gap.
    Gap,
}

/// The two edges facing each other across a point on one layer, as `rectilis_measured_at` fills
/// it. Each edge is a box with no area along one axis, its lower end first.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct RectilisEdgePair {
    /// The edge on the left or below.
    pub first: RectilisRect,
    /// The edge on the right or above.
    pub second: RectilisRect,
    /// How far apart they are, in database units, in the metric the width and spacing rules use.
    pub distance: u64,
    /// A width or a gap.
    pub kind: RectilisPairKind,
    /// The layer measured.
    pub layer: u64,
    /// Its datatype.
    pub datatype: u64,
}

/// Why a layer asked for was not measured.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RectilisUnmeasuredWhy {
    /// A shape near the point has an edge that is neither horizontal nor vertical.
    OffAxis,
    /// The width or the gap is wider than the reach, or nothing near enough bounds it.
    BeyondReach,
}

/// A layer asked for that was not measured, as `rectilis_measured_unmeasured_at` fills it.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct RectilisUnmeasured {
    /// The layer.
    pub layer: u64,
    /// Its datatype.
    pub datatype: u64,
    /// Why it was not measured.
    pub why: RectilisUnmeasuredWhy,
}

/// The width or the gap at `(x, y)` under `cell` (or the file's one top), on each layer asked
/// for, with the two edges facing across it: the engine's `measure_at`, which every surface
/// calls. What is measured is the unit square up and right of the point, in the metric the width
/// and spacing rules use, so a width `d` is where `narrower_than(d + 1)` holds the point and
/// `narrower_than(d)` does not.
///
/// `layers` is `layer_count` pairs of `layer, datatype`, or null for every layer with a shape
/// within 1,024 database units of the point; a list of none is refused. `depth` is how many
/// levels below the top count, or null for every level. `reach` points at the widest width or
/// gap looked for, at least 1, or is null for the default of 2^17 database units; a reach of 0 is
/// refused as `invalid_argument`, as it is from Python and the command line. Null with an error
/// on failure. The queries are sized within the memory budget the index was opened with, and the
/// polygons one look reads are held to an eighth of it (`budget_exceeded` past that).
///
/// Each edge reported is cut to the square the answer was read in, which reaches past the point by
/// more than the distance on every side (at least 1,024 database units, or the reach when that is
/// less): an edge that runs on beyond it is reported only as far as that square.
///
/// # Safety
/// `handle` must be null or live; `cell`, `depth` and `reach` null or readable; `layers` null or
/// pointing at `layer_count * 2` readable `uint64_t`.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn rectilis_measure_at(
    handle: *const RectilisIndex,
    cell: *const u32,
    x: i64,
    y: i64,
    layers: *const u64,
    layer_count: usize,
    depth: *const u32,
    reach: *const u64,
    out_err: *mut *mut RectilisError,
) -> *mut RectilisMeasured {
    guard(out_err, ptr::null_mut(), || {
        // SAFETY: the caller's promises about `handle` and `cell`.
        let index = unsafe { index_of(handle) }?;
        let top = unsafe { cell_or_top(index, cell) }?;
        let layers = if layers.is_null() {
            LayerFilter::All
        } else if layer_count == 0 {
            // As on every surface: no layers and every layer are easily confused, and this one
            // would measure nothing and say nothing was wrong.
            return Err(Failure::invalid("a list of no layers measures nothing"));
        } else {
            let n = layer_count
                .checked_mul(2)
                .ok_or_else(|| Failure::invalid("the layer count is past what can be read"))?;
            // SAFETY: the caller promises `layers` points at that many readable values.
            let flat = unsafe { std::slice::from_raw_parts(layers, n) };
            LayerFilter::Only(
                flat.as_chunks::<2>()
                    .0
                    .iter()
                    .map(|&[layer, datatype]| LayerKey { layer, datatype })
                    .collect(),
            )
        };
        // SAFETY: the caller promises `depth` is null or readable.
        let depth = if depth.is_null() {
            u32::MAX
        } else {
            unsafe { *depth }
        };
        // SAFETY: not null, checked by `index_of`.
        let budget = unsafe { (*handle).memory_budget };
        // One rule on every surface: a reach of nothing looks for nothing, and is refused.
        let reach = if reach.is_null() {
            MEASURE_REACH
        } else {
            // SAFETY: the caller promises `reach` is null or readable.
            NonZeroU64::new(unsafe { *reach })
                .ok_or_else(|| Failure::invalid("the reach must be at least one database unit"))?
        };
        let m = MeasureAt {
            top,
            at: rectilis_geom::Point::new(x, y),
            layers,
            depth,
            reach,
            max_bytes: measure_bytes(budget),
        };
        let opts = QueryOptions::within_for(index, top, budget)?;
        let measured = index.measure_at(&m, &opts, Default::default())?;
        Ok(Box::into_raw(Box::new(RectilisMeasured { measured })))
    })
}

/// How many layers a measure measured. Zero for a null handle.
///
/// # Safety
/// `handle` must be null or live.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rectilis_measured_count(handle: *const RectilisMeasured) -> usize {
    if handle.is_null() {
        return 0;
    }
    // SAFETY: not null, and the caller promises it is live.
    unsafe { (*handle).measured.pairs.len() }
}

/// The measure behind a handle, or an error naming it.
///
/// # Safety
/// `handle` must be null or live.
unsafe fn measured_of(handle: *const RectilisMeasured) -> Result<&'static Measured, Failure> {
    if handle.is_null() {
        return Err(Failure::null("the measured handle is null"));
    }
    // SAFETY: not null, and the caller promises it is live.
    Ok(unsafe { &(*handle).measured })
}

/// Pair `i`, widths first, then the nearer, then by layer. False on failure.
///
/// # Safety
/// `handle` must be null or live, and `out` must point at a writable `RectilisEdgePair`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rectilis_measured_at(
    handle: *const RectilisMeasured,
    i: usize,
    out: *mut RectilisEdgePair,
    out_err: *mut *mut RectilisError,
) -> bool {
    guard(out_err, false, || {
        // SAFETY: the caller's promise about `handle`.
        let m = unsafe { measured_of(handle) }?;
        let p = m.pairs.get(i).ok_or_else(|| {
            Failure::invalid(format!(
                "there is no pair {i}: the measure found {}",
                m.pairs.len()
            ))
        })?;
        if out.is_null() {
            return Err(Failure::null("the output is null"));
        }
        let edge = |[a, b]: [rectilis_geom::Point; 2]| RectilisRect {
            x1: a.x,
            y1: a.y,
            x2: b.x,
            y2: b.y,
        };
        let filled = RectilisEdgePair {
            first: edge(p.first),
            second: edge(p.second),
            distance: p.distance,
            kind: match p.kind {
                PairKind::Width => RectilisPairKind::Width,
                PairKind::Gap => RectilisPairKind::Gap,
            },
            layer: p.layer.layer,
            datatype: p.layer.datatype,
        };
        // SAFETY: checked not null just above.
        unsafe { ptr::write(out, filled) };
        Ok(true)
    })
}

/// How many layers asked for were not measured. Zero for a null handle.
///
/// # Safety
/// `handle` must be null or live.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rectilis_measured_unmeasured_count(
    handle: *const RectilisMeasured,
) -> usize {
    if handle.is_null() {
        return 0;
    }
    // SAFETY: not null, and the caller promises it is live.
    unsafe { (*handle).measured.unmeasured.len() }
}

/// The layer `i` that was not measured, and why, by layer. False on failure.
///
/// # Safety
/// `handle` must be null or live, and `out` must point at a writable `RectilisUnmeasured`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rectilis_measured_unmeasured_at(
    handle: *const RectilisMeasured,
    i: usize,
    out: *mut RectilisUnmeasured,
    out_err: *mut *mut RectilisError,
) -> bool {
    guard(out_err, false, || {
        // SAFETY: the caller's promise about `handle`.
        let m = unsafe { measured_of(handle) }?;
        let (key, why) = m.unmeasured.get(i).ok_or_else(|| {
            Failure::invalid(format!(
                "there is no layer {i}: {} were not measured",
                m.unmeasured.len()
            ))
        })?;
        if out.is_null() {
            return Err(Failure::null("the output is null"));
        }
        let filled = RectilisUnmeasured {
            layer: key.layer,
            datatype: key.datatype,
            why: match why {
                Unmeasured::OffAxis => RectilisUnmeasuredWhy::OffAxis,
                Unmeasured::BeyondReach => RectilisUnmeasuredWhy::BeyondReach,
            },
        };
        // SAFETY: checked not null just above.
        unsafe { ptr::write(out, filled) };
        Ok(true)
    })
}

/// Releases a measure. Null is allowed and does nothing.
///
/// # Safety
/// `handle` must be null, or a pointer this library gave out and has not freed.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rectilis_measured_free(handle: *mut RectilisMeasured) {
    if handle.is_null() {
        return;
    }
    // SAFETY: not null, and the caller promises it is live and unfreed.
    drop(unsafe { Box::from_raw(handle) });
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The guard every entry point is wrapped in. A panic inside it is caught and reported,
    /// which is what keeps one from unwinding into C; the entry points themselves cannot be made
    /// to panic on purpose, so this is where that promise is held.
    #[test]
    fn a_panic_inside_the_guard_becomes_an_error() {
        let mut err: *mut RectilisError = ptr::null_mut();
        let hook = std::panic::take_hook();
        std::panic::set_hook(Box::new(|_| {}));
        let answer = guard(&raw mut err, -1, || panic!("something went wrong inside"));
        std::panic::set_hook(hook);
        assert_eq!(answer, -1, "the fallback is returned");
        assert!(!err.is_null(), "and an error is reported");
        // SAFETY: `err` was just set by `report`, which boxes a live error.
        let message = unsafe { CStr::from_ptr(rectilis_error_message(err)) }
            .to_string_lossy()
            .into_owned();
        assert!(message.contains("panicked"), "{message}");
        // SAFETY: the same pointer, freed once.
        unsafe { rectilis_error_free(err) };
    }

    #[test]
    fn a_failure_inside_the_guard_is_reported_as_given() {
        let mut err: *mut RectilisError = ptr::null_mut();
        let answer = guard(&raw mut err, false, || {
            Err(Failure::invalid("no such thing"))
        });
        assert!(!answer);
        // SAFETY: just set.
        let message = unsafe { CStr::from_ptr(rectilis_error_message(err)) }
            .to_string_lossy()
            .into_owned();
        assert_eq!(message, "no such thing");
        // SAFETY: the same pointer, freed once.
        unsafe { rectilis_error_free(err) };
    }

    /// A limit reaches C as numbers: the engine's own refusal, read back through the readers.
    #[test]
    fn a_limit_is_read_back_as_numbers() {
        let mut err: *mut RectilisError = ptr::null_mut();
        guard(&raw mut err, false, || {
            Err(IndexError::TablesOverBudget {
                what: "cell tables",
                more_than: true,
                need: 300,
                limit: 200,
                budget: 400,
                suggested: 800,
            }
            .into())
        });
        assert!(!err.is_null());
        let mut hit = RectilisLimit {
            name: ptr::null(),
            limit: 0,
            need: 0,
            has_need: false,
            need_at_least: false,
            suggested: 0,
            has_suggested: false,
        };
        // SAFETY: just set, and `hit` is writable.
        unsafe {
            assert!(rectilis_error_limit(err, &raw mut hit));
            assert_eq!(CStr::from_ptr(hit.name).to_str().unwrap(), "table_bytes");
            assert_eq!(
                CStr::from_ptr(rectilis_error_code(err)).to_str().unwrap(),
                "tables_over_budget"
            );
            assert_eq!(rectilis_error_exit_code(err), 1);
        }
        assert_eq!((hit.limit, hit.need, hit.suggested), (200, 300, 800));
        assert!(hit.need_at_least && hit.has_need && hit.has_suggested);
        // SAFETY: the same pointer, freed once.
        unsafe { rectilis_error_free(err) };

        // A limit whose need the engine does not know says so, rather than giving a need of 0.
        let mut err: *mut RectilisError = ptr::null_mut();
        guard(&raw mut err, false, || {
            Err(IndexError::DepthExceeded { limit: 64 }.into())
        });
        // SAFETY: just set, and `hit` is writable.
        unsafe {
            assert!(rectilis_error_limit(err, &raw mut hit));
            assert_eq!(CStr::from_ptr(hit.name).to_str().unwrap(), "depth");
            rectilis_error_free(err);
        }
        assert_eq!(hit.limit, 64);
        assert!(!hit.has_need && !hit.has_suggested);
    }

    /// A panic is the library's own failure, and says so by its code.
    #[test]
    fn a_panic_is_an_internal_failure() {
        let mut err: *mut RectilisError = ptr::null_mut();
        guard(&raw mut err, false, || -> Result<bool, Failure> {
            panic!("on purpose")
        });
        assert!(!err.is_null());
        // SAFETY: just set.
        unsafe {
            assert_eq!(
                CStr::from_ptr(rectilis_error_code(err)).to_str().unwrap(),
                "internal"
            );
            assert_eq!(rectilis_error_exit_code(err), 101);
            rectilis_error_free(err);
        }
    }

    /// A message with a zero byte in it cannot be a C string, and must not be lost for that.
    #[test]
    fn a_message_holding_a_zero_byte_is_still_reported() {
        let mut err: *mut RectilisError = ptr::null_mut();
        guard(&raw mut err, false, || {
            Err(Failure::invalid("before\0after"))
        });
        assert!(!err.is_null());
        // SAFETY: just set.
        let message = unsafe { CStr::from_ptr(rectilis_error_message(err)) }
            .to_string_lossy()
            .into_owned();
        assert!(message.contains("zero byte"), "{message}");
        // SAFETY: the same pointer, freed once.
        unsafe { rectilis_error_free(err) };
    }
}
