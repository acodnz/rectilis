// SPDX-License-Identifier: MIT OR Apache-2.0
//! A deterministic OASIS writer for an [`OasisLibrary`]. It produces the record forms of §11 to
//! §35 and is built to be read back by [`parse_oasis`](crate::parse_oasis); it exists to build
//! fixtures for record kinds and file structures other tools never write, and for strict
//! rewriting.
//!
//! File layout: magic bytes (§6.4), START (§13), file-level properties, every CELL with its
//! body, the name tables, END (§14). Name records follow all cells, which is legal because a
//! reference may point forward (§13.7); that layout also makes every strict table contiguous
//! (§13.8).
//!
//! Option semantics:
//! - [`NameMode`] picks how cells, text strings, property names and property strings are
//!   referred to. `Inline` stores names in place (CELL 14, n-strings and a-strings in the
//!   records); the numbered modes refer by number and write the tables, with record types
//!   3/5/7/9 (implicit numbers) or 4/6/8/10 (explicit numbers). In `Inline` mode a table
//!   record is still written for an entry that carries properties, with implicit numbers.
//! - `strict` forces number references (so `Inline` behaves as `ImplicitNumbers`), flags every
//!   table strict in the table-offsets structure with the byte offset of its first record (or
//!   of the CBLOCK that holds it, §13.9), and writes an `S_CELL_OFFSET` property (§15.3, A2-2.3)
//!   after each CELLNAME (0 for a cell this file does not define), first among its properties.
//!   It replaces any `S_CELL_OFFSET` already in [`Cell::name_properties`]. Absent tables are
//!   flagged strict with offset 0 (§13.6). Without `strict` the offsets are still written,
//!   flagged non-strict, and `name_properties` are written as given, except that any
//!   `S_CELL_OFFSET` is dropped: it would point into some other file.
//! - `cblocks` puts each cell's body (the records after its CELL record) and each name table in
//!   its own CBLOCK, compressed with raw DEFLATE at a fixed level (§35). CELL, START and END
//!   stay outside (§35.4).
//! - `table_offsets_in_end` stores the table offsets in END instead of START (§13.4, §14).
//! - `use_modal` omits any field whose value equals its modal variable (§10), including a
//!   repetition (type 0, §7.6.2), the placement cell, point lists and properties (record 29,
//!   §31.2). The modal state is reset where the reader resets it: at the start of the file, at
//!   every CELL and at every name record (§10.1).
//!
//! Points the writer chooses for itself: a rectangle with equal sides is a square (§25);
//! TRAPEZOID record 24 or 25 when delta-b or delta-a is 0 (§28); PLACEMENT record 17 when the
//! magnification is 1 and the angle a multiple of 90 degrees, else 18 (§22, §23); point list
//! types 2, 3 or 4 by content, taking the closing-vector rule of §7.7.8 into account for
//! polygons; repetition types 1, 2, 3, 4, 6, 8, 9 and 10 (§7.6), choosing the axis-aligned
//! forms only when their unsigned fields can carry the steps.
//!
//! The model holds resolved names. A [`NameRef::Number`] or a property string reference in the
//! model cannot be resolved here and is `InvalidInput`, as are strings the format cannot carry
//! (§7.4), repetitions of fewer than two elements, duplicate cell names, and values that do not
//! fit the encoding. Nothing is written to `out` unless the whole library encodes.
//!
//! The output is a pure function of the arguments: no timestamps, a fixed DEFLATE level, and
//! first-use ordering for table entries.

use std::collections::{HashMap, HashSet};
use std::io::{self, Write};

use flate2::Compression;
use flate2::write::DeflateEncoder;
use rectilis_geom::Point;

use crate::library::{LayerName, OasisLibrary};
use crate::model::{Element, NameRef, Property};
use crate::property::PropValue;
use crate::repetition::Repetition;
use crate::validity::{ctrapezoid_fits, trapezoid_deltas_fit};

/// The 13 magic bytes (§6.4).
pub(crate) const MAGIC: &[u8; 13] = b"%SEMI-OASIS\r\n";
/// Total length of the END record (§14.2).
const END_LEN: usize = 256;
/// The fixed DEFLATE level for CBLOCKs.
pub(crate) const DEFLATE_LEVEL: u32 = 6;

/// How names are referred to; see the module documentation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NameMode {
    /// Every name is written where it is used.
    Inline,
    /// Names go in their tables and are referred to by position, the table's records
    /// carrying no number.
    ImplicitNumbers,
    /// Names go in their tables and are referred to by a number each record carries.
    ExplicitNumbers,
}

/// The validation scheme written in END (§14.4).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Validation {
    /// No validation: END carries scheme 0.
    None,
    /// A CRC-32 over the file before the signature.
    Crc32,
    /// A byte-sum checksum over the file before the signature.
    Checksum32,
}

/// What [`write_oasis`] writes; see the module documentation for each switch.
///
/// With `strict`, or any `names` other than `Inline`, string-valued property values (a-string,
/// b-string, n-string) are written as references into the PROPSTRING table (property value
/// types 13 to 15, §7.8) and property names as PROPNAME references; with `Inline` and no
/// `strict` they are stored in place.
#[derive(Clone, Copy, Debug)]
pub struct WriteOptions {
    /// Whether names are written in place or through their tables.
    pub names: NameMode,
    /// Write strict mode: the name tables are contiguous and their offsets are recorded, so
    /// a reader can find a cell without scanning the file (§13.8).
    pub strict: bool,
    /// Compress each cell's records into a CBLOCK (§35).
    pub cblocks: bool,
    /// Which validation scheme END carries.
    pub validation: Validation,
    /// Put the table offsets in END rather than in START (§13.5).
    pub table_offsets_in_end: bool,
    /// Use the modal variables, which makes a smaller file that says the same thing.
    pub use_modal: bool,
}

/// Writes `lib` as an OASIS stream. Content the format cannot carry is
/// [`io::ErrorKind::InvalidInput`]; the output is deterministic.
pub fn write_oasis(
    lib: &OasisLibrary,
    opts: &WriteOptions,
    out: &mut impl Write,
) -> io::Result<()> {
    let bytes = encode(lib, opts)?;
    out.write_all(&bytes)
}

pub(crate) fn bad(what: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, what.into())
}

// ---------------------------------------------------------------------------------------
// Primitive encoders (§7).
// ---------------------------------------------------------------------------------------

/// `m << bits`, or `None` when it would lose bits.
fn shl(m: u64, bits: u32) -> Option<u64> {
    (m >> (64 - bits) == 0).then(|| m << bits)
}

/// Unsigned integer (§7.2.1).
pub(crate) fn put_uint(out: &mut Vec<u8>, mut v: u64) {
    loop {
        let low = (v & 0x7F) as u8;
        v >>= 7;
        if v == 0 {
            out.push(low);
            return;
        }
        out.push(low | 0x80);
    }
}

/// Signed integer (§7.2.2). The magnitude has at most 63 bits.
pub(crate) fn put_sint(out: &mut Vec<u8>, v: i64) -> io::Result<()> {
    let raw = shl(v.unsigned_abs(), 1).ok_or_else(|| bad("integer magnitude too large"))?
        | u64::from(v < 0);
    put_uint(out, raw);
    Ok(())
}

/// True when two value lists are identical, comparing reals bit for bit so that -0.0 does not
/// reuse +0.0 (and a NaN reuses itself).
fn same_bits(a: &[PropValue], b: &[PropValue]) -> bool {
    a.len() == b.len()
        && a.iter().zip(b).all(|(x, y)| match (x, y) {
            (PropValue::Real(x), PropValue::Real(y)) => x.to_bits() == y.to_bits(),
            _ => x == y,
        })
}

/// Real (§7.3): a whole number below 2^53 as type 0 or 1, anything else as type 7. Type 1 with a
/// zero magnitude is -0.0, so the sign of a zero survives.
pub(crate) fn put_real(out: &mut Vec<u8>, v: f64) {
    if v.is_finite() && v.fract() == 0.0 && v.abs() < 9_007_199_254_740_992.0 {
        if v.is_sign_negative() {
            put_uint(out, 1);
        } else {
            put_uint(out, 0);
        }
        put_uint(out, v.abs() as u64);
    } else {
        put_uint(out, 7);
        out.extend_from_slice(&v.to_le_bytes());
    }
}

/// Length-prefixed bytes (§7.4.1).
pub(crate) fn put_bytes(out: &mut Vec<u8>, b: &[u8]) {
    put_uint(out, b.len() as u64);
    out.extend_from_slice(b);
}

pub(crate) fn check_a(s: &str) -> io::Result<()> {
    if s.bytes().all(|b| (0x20..=0x7E).contains(&b)) {
        Ok(())
    } else {
        Err(bad(format!("not an a-string (bytes 0x20 to 0x7E): {s:?}")))
    }
}

pub(crate) fn check_n(s: &str) -> io::Result<()> {
    if !s.is_empty() && s.bytes().all(|b| (0x21..=0x7E).contains(&b)) {
        Ok(())
    } else {
        Err(bad(format!(
            "not an n-string (one or more bytes 0x21 to 0x7E): {s:?}"
        )))
    }
}

pub(crate) fn put_astring(out: &mut Vec<u8>, s: &str) -> io::Result<()> {
    check_a(s)?;
    put_bytes(out, s.as_bytes());
    Ok(())
}

pub(crate) fn put_nstring(out: &mut Vec<u8>, s: &str) -> io::Result<()> {
    check_n(s)?;
    put_bytes(out, s.as_bytes());
    Ok(())
}

/// The octangular direction code (east, north, west, south, then the four diagonals; §7.5.4)
/// and magnitude of a vector, if it has one.
fn octangular(dx: i64, dy: i64) -> Option<(u64, u64)> {
    let (ax, ay) = (dx.unsigned_abs(), dy.unsigned_abs());
    Some(match (dx.signum(), dy.signum()) {
        (0, 0) => (0, 0),
        (1, 0) => (0, ax),
        (0, 1) => (1, ay),
        (-1, 0) => (2, ax),
        (0, -1) => (3, ay),
        (1, 1) if ax == ay => (4, ax),
        (-1, 1) if ax == ay => (5, ax),
        (-1, -1) if ax == ay => (6, ax),
        (1, -1) if ax == ay => (7, ax),
        _ => return None,
    })
}

/// 2-delta (§7.5.3).
fn delta2(dx: i64, dy: i64) -> Option<u64> {
    let (dir, m) = octangular(dx, dy).filter(|&(d, _)| d < 4)?;
    Some(shl(m, 2)? | dir)
}

/// 3-delta (§7.5.4).
fn delta3(dx: i64, dy: i64) -> Option<u64> {
    let (dir, m) = octangular(dx, dy)?;
    Some(shl(m, 3)? | dir)
}

/// g-delta (§7.5.5): form 1 where the vector is octangular, else form 2.
fn put_gdelta(out: &mut Vec<u8>, dx: i64, dy: i64) -> io::Result<()> {
    if let Some((dir, m)) = octangular(dx, dy)
        && let Some(v) = shl(m, 4)
    {
        put_uint(out, v | (dir << 1));
        return Ok(());
    }
    let too_big = || bad("displacement too large");
    let first = shl(dx.unsigned_abs(), 2).ok_or_else(too_big)? | (u64::from(dx < 0) << 1) | 1;
    let second = shl(dy.unsigned_abs(), 1).ok_or_else(too_big)? | u64::from(dy < 0);
    put_uint(out, first);
    put_uint(out, second);
    Ok(())
}

fn sub(a: Point, b: Point) -> io::Result<Point> {
    match (a.x.checked_sub(b.x), a.y.checked_sub(b.y)) {
        (Some(x), Some(y)) => Ok(Point::new(x, y)),
        _ => Err(bad("coordinate difference overflows")),
    }
}

/// Point list (§7.7) of vertices relative to the first, which is `(0, 0)`. The type is 2, 3 or
/// 4 by content. For a polygon the implied closing vector must also be manhattan (type 2) or
/// octangular (type 3), else type 4 is used (§7.7.8).
fn put_point_list(out: &mut Vec<u8>, rel: &[Point], polygon: bool) -> io::Result<()> {
    let mut edges = Vec::with_capacity(rel.len().saturating_sub(1));
    for w in rel.windows(2) {
        let d = sub(w[1], w[0])?;
        edges.push((d.x, d.y));
    }
    let last = rel[rel.len() - 1];
    let closing_manhattan = !polygon || last.x == 0 || last.y == 0;
    let closing_octangular =
        !polygon || closing_manhattan || last.x.unsigned_abs() == last.y.unsigned_abs();
    if closing_manhattan && edges.iter().all(|&(x, y)| delta2(x, y).is_some()) {
        put_uint(out, 2);
        put_uint(out, edges.len() as u64);
        for &(x, y) in &edges {
            put_uint(out, delta2(x, y).expect("checked"));
        }
    } else if closing_octangular && edges.iter().all(|&(x, y)| delta3(x, y).is_some()) {
        put_uint(out, 3);
        put_uint(out, edges.len() as u64);
        for &(x, y) in &edges {
            put_uint(out, delta3(x, y).expect("checked"));
        }
    } else {
        put_uint(out, 4);
        put_uint(out, edges.len() as u64);
        for &(x, y) in &edges {
            put_gdelta(out, x, y)?;
        }
    }
    Ok(())
}

/// Repetition (§7.6). The type depends on the axes and signs of the steps: the unsigned forms
/// are used only where their fields can carry the steps.
pub(crate) fn put_repetition(out: &mut Vec<u8>, rep: &Repetition) -> io::Result<()> {
    let dimension = |count: u64| {
        count
            .checked_sub(2)
            .ok_or_else(|| bad("a repetition needs at least two elements"))
    };
    match rep {
        // A grid of one row or column is a line: the grid forms cannot carry a dimension of 1.
        Repetition::Grid {
            cols: 1,
            rows,
            row_step,
            ..
        } => {
            return put_repetition(
                out,
                &Repetition::Line {
                    count: *rows,
                    step: *row_step,
                },
            );
        }
        Repetition::Grid {
            cols,
            rows: 1,
            col_step,
            ..
        } => {
            return put_repetition(
                out,
                &Repetition::Line {
                    count: *cols,
                    step: *col_step,
                },
            );
        }
        Repetition::Grid {
            cols,
            rows,
            col_step,
            row_step,
        } => {
            let (c, r) = (dimension(*cols)?, dimension(*rows)?);
            if col_step.y == 0 && row_step.x == 0 && col_step.x >= 0 && row_step.y >= 0 {
                put_uint(out, 1);
                put_uint(out, c);
                put_uint(out, r);
                put_uint(out, col_step.x as u64);
                put_uint(out, row_step.y as u64);
            } else {
                put_uint(out, 8);
                put_uint(out, c);
                put_uint(out, r);
                put_gdelta(out, col_step.x, col_step.y)?;
                put_gdelta(out, row_step.x, row_step.y)?;
            }
        }
        Repetition::Line { count, step } => {
            let c = dimension(*count)?;
            if step.y == 0 && step.x >= 0 {
                put_uint(out, 2);
                put_uint(out, c);
                put_uint(out, step.x as u64);
            } else if step.x == 0 && step.y >= 0 {
                put_uint(out, 3);
                put_uint(out, c);
                put_uint(out, step.y as u64);
            } else {
                put_uint(out, 9);
                put_uint(out, c);
                put_gdelta(out, step.x, step.y)?;
            }
        }
        Repetition::Explicit { offsets } => {
            let c = dimension(offsets.len() as u64)?;
            if offsets[0] != Point::new(0, 0) {
                return Err(bad("explicit repetition must start at (0, 0)"));
            }
            let mut steps = Vec::with_capacity(offsets.len() - 1);
            for w in offsets.windows(2) {
                steps.push(sub(w[1], w[0])?);
            }
            if steps.iter().all(|s| s.y == 0 && s.x >= 0) {
                put_uint(out, 4);
                put_uint(out, c);
                for s in &steps {
                    put_uint(out, s.x as u64);
                }
            } else if steps.iter().all(|s| s.x == 0 && s.y >= 0) {
                put_uint(out, 6);
                put_uint(out, c);
                for s in &steps {
                    put_uint(out, s.y as u64);
                }
            } else {
                put_uint(out, 10);
                put_uint(out, c);
                for s in &steps {
                    put_gdelta(out, s.x, s.y)?;
                }
            }
        }
    }
    Ok(())
}

/// A LAYERNAME interval (§19.4, Table 19-1).
pub(crate) fn put_interval(out: &mut Vec<u8>, (lo, hi): (u64, u64)) -> io::Result<()> {
    if lo > hi {
        return Err(bad("layer interval bounds are reversed"));
    }
    if (lo, hi) == (0, u64::MAX) {
        put_uint(out, 0);
    } else if lo == hi {
        put_uint(out, 3);
        put_uint(out, lo);
    } else if hi == u64::MAX {
        put_uint(out, 2);
        put_uint(out, lo);
    } else if lo == 0 {
        put_uint(out, 1);
        put_uint(out, hi);
    } else {
        put_uint(out, 4);
        put_uint(out, lo);
        put_uint(out, hi);
    }
    Ok(())
}

// ---------------------------------------------------------------------------------------
// Name tables.
// ---------------------------------------------------------------------------------------

pub(crate) const CELL: usize = 0;
pub(crate) const TEXT: usize = 1;
pub(crate) const PROPNAME: usize = 2;
pub(crate) const PROPSTRING: usize = 3;

/// One name table in first-use order, with the properties that follow each entry.
#[derive(Default)]
pub(crate) struct NameTable {
    pub(crate) names: Vec<Vec<u8>>,
    pub(crate) index: HashMap<Vec<u8>, usize>,
    pub(crate) props: Vec<Vec<Property>>,
}

impl NameTable {
    pub(crate) fn intern(&mut self, b: &[u8]) -> usize {
        if let Some(&i) = self.index.get(b) {
            return i;
        }
        let i = self.names.len();
        self.names.push(b.to_vec());
        self.index.insert(b.to_vec(), i);
        self.props.push(Vec::new());
        i
    }

    fn find(&self, b: &[u8]) -> io::Result<u64> {
        self.index
            .get(b)
            .map(|&i| i as u64)
            .ok_or_else(|| bad("internal error: name missing from its table"))
    }
}

#[derive(Default)]
pub(crate) struct Tables {
    pub(crate) t: [NameTable; 4],
    /// Properties that follow each LAYERNAME record.
    layer_props: Vec<Vec<Property>>,
}

pub(crate) fn unresolved() -> io::Error {
    bad("unresolved name or string reference in the model")
}

/// Checks a property and, when names go through tables, interns what it refers to.
fn scan_property(t: &mut [NameTable; 4], use_tables: bool, p: &Property) -> io::Result<()> {
    match &p.name {
        NameRef::Name(s) => {
            check_n(s)?;
            if use_tables {
                t[PROPNAME].intern(s.as_bytes());
            }
        }
        NameRef::Number(_) => return Err(unresolved()),
    }
    for v in &p.values {
        match v {
            PropValue::AString(s) => {
                check_a(s)?;
                if use_tables {
                    t[PROPSTRING].intern(s.as_bytes());
                }
            }
            PropValue::NString(s) => {
                check_n(s)?;
                if use_tables {
                    t[PROPSTRING].intern(s.as_bytes());
                }
            }
            PropValue::BString(b) => {
                if use_tables {
                    t[PROPSTRING].intern(b);
                }
            }
            PropValue::AStringRef(_) | PropValue::BStringRef(_) | PropValue::NStringRef(_) => {
                return Err(unresolved());
            }
            PropValue::Real(_) | PropValue::UInt(_) | PropValue::SInt(_) => {}
        }
    }
    Ok(())
}

pub(crate) fn is_cell_offset(p: &Property) -> bool {
    matches!(&p.name, NameRef::Name(n) if n == "S_CELL_OFFSET")
}

fn use_tables(opts: &WriteOptions) -> bool {
    opts.strict || opts.names != NameMode::Inline
}

/// First pass: validates the library and builds every name table, so that references can be
/// resolved while writing.
fn build_tables(lib: &OasisLibrary, opts: &WriteOptions) -> io::Result<Tables> {
    let tables_on = use_tables(opts);
    let mut tb = Tables::default();
    let t = &mut tb.t;

    let mut seen = HashSet::new();
    for cell in &lib.cells {
        check_n(&cell.name)?;
        if !seen.insert(cell.name.as_str()) {
            return Err(bad(format!("two cells are named {:?}", cell.name)));
        }
        let props: Vec<Property> = cell
            .name_properties
            .iter()
            .filter(|p| !is_cell_offset(p))
            .cloned()
            .collect();
        if tables_on || !props.is_empty() {
            let i = t[CELL].intern(cell.name.as_bytes());
            t[CELL].props[i].extend(props);
        }
    }
    // Cells take the first numbers, in order; names that only appear in references follow.
    for cell in &lib.cells {
        for el in &cell.elements {
            match el {
                Element::Placement(p) => match &p.cell {
                    NameRef::Name(s) => {
                        check_n(s)?;
                        if tables_on {
                            t[CELL].intern(s.as_bytes());
                        }
                    }
                    NameRef::Number(_) => return Err(unresolved()),
                },
                Element::Text(x) => match &x.string {
                    NameRef::Name(s) => {
                        check_a(s)?;
                        if tables_on {
                            t[TEXT].intern(s.as_bytes());
                        }
                    }
                    NameRef::Number(_) => return Err(unresolved()),
                },
                _ => {}
            }
        }
    }
    if opts.strict && !lib.cells.is_empty() {
        t[PROPNAME].intern(b"S_CELL_OFFSET");
    }

    tb.layer_props = vec![Vec::new(); lib.layer_names.len()];
    let mut layer_used = vec![false; lib.layer_names.len()];
    for tp in &lib.name_table_properties {
        let table = match tp.table {
            "cellname" => CELL,
            "textstring" => TEXT,
            "propname" => PROPNAME,
            "propstring" => PROPSTRING,
            "layername" => {
                let i = lib
                    .layer_names
                    .iter()
                    .enumerate()
                    .position(|(i, l)| !layer_used[i] && l.name == tp.name)
                    .ok_or_else(|| bad(format!("no LAYERNAME record for {:?}", tp.name)))?;
                layer_used[i] = true;
                tb.layer_props[i].extend(tp.properties.iter().cloned());
                continue;
            }
            other => return Err(bad(format!("unknown name table {other:?}"))),
        };
        match table {
            TEXT => check_a(&tp.name)?,
            PROPSTRING => {}
            _ => check_n(&tp.name)?,
        }
        let i = t[table].intern(tp.name.as_bytes());
        // A stored S_CELL_OFFSET would point into some other file.
        t[table].props[i].extend(
            tp.properties
                .iter()
                .filter(|p| table != CELL || !is_cell_offset(p))
                .cloned(),
        );
    }

    // Properties anywhere in the file may refer to property names and strings.
    let mut lists: Vec<&Property> = lib.properties.iter().collect();
    for cell in &lib.cells {
        lists.extend(cell.properties.iter());
        for el in &cell.elements {
            lists.extend(el.properties().iter());
        }
    }
    for p in lists {
        scan_property(t, tables_on, p)?;
    }
    let attached: Vec<Property> = t
        .iter()
        .flat_map(|n| n.props.iter().flatten())
        .chain(tb.layer_props.iter().flatten())
        .cloned()
        .collect();
    for p in &attached {
        scan_property(&mut tb.t, tables_on, p)?;
    }
    for l in &lib.layer_names {
        check_n(&l.name)?;
    }
    Ok(tb)
}

// ---------------------------------------------------------------------------------------
// Modal state and element records (§10, §22 to §34).
// ---------------------------------------------------------------------------------------

/// The writer's copy of the modal variables of §10 that its choices depend on.
#[derive(Default)]
pub(crate) struct WModal {
    repetition: Option<Repetition>,
    placement_cell: Option<NameRef>,
    layer: Option<u64>,
    datatype: Option<u64>,
    textlayer: Option<u64>,
    texttype: Option<u64>,
    text_string: Option<NameRef>,
    placement: (i64, i64),
    text: (i64, i64),
    geometry: (i64, i64),
    geometry_w: Option<u64>,
    geometry_h: Option<u64>,
    polygon_points: Option<Vec<Point>>,
    path_points: Option<Vec<Point>>,
    path_halfwidth: Option<u64>,
    path_start: Option<i64>,
    path_end: Option<i64>,
    ctrapezoid_type: Option<u8>,
    circle_radius: Option<u64>,
    last_name: Option<NameRef>,
    last_values: Option<Vec<PropValue>>,
    last_standard: bool,
}

/// Whether a field must be written: false when modal omission is on and the modal variable
/// already holds the value. Either way the variable then holds it.
fn emit<T: Clone + PartialEq>(use_modal: bool, slot: &mut Option<T>, v: &T) -> bool {
    let write = !(use_modal && slot.as_ref() == Some(v));
    *slot = Some(v.clone());
    write
}

/// The x and y fields of a record, same rule as [`emit`].
fn emit_xy(use_modal: bool, slot: &mut (i64, i64), at: Point) -> (bool, bool) {
    let r = (
        !(use_modal && slot.0 == at.x),
        !(use_modal && slot.1 == at.y),
    );
    *slot = (at.x, at.y);
    r
}

// Info-byte bits shared by the geometry records (§25 to §30, §34).
const L: u8 = 0x01;
const D: u8 = 0x02;
const R: u8 = 0x04;
const Y: u8 = 0x08;
const X: u8 = 0x10;

/// Where an [`Emitter`] gets the number of a name when it writes a reference: a lookup in tables
/// built beforehand, or an interning table that numbers a name on first sight.
pub(crate) trait NameNumbers {
    fn number(&mut self, table: usize, name: &[u8]) -> io::Result<u64>;
}

impl NameNumbers for &Tables {
    fn number(&mut self, table: usize, name: &[u8]) -> io::Result<u64> {
        self.t[table].find(name)
    }
}

/// Encodes elements and properties into record bytes, keeping the modal variables of §10.
pub(crate) struct Emitter<N> {
    use_modal: bool,
    tables_on: bool,
    names: N,
    pub(crate) modal: WModal,
}

impl<N: NameNumbers> Emitter<N> {
    pub(crate) fn new(use_modal: bool, tables_on: bool, names: N) -> Self {
        Self {
            use_modal,
            tables_on,
            names,
            modal: WModal::default(),
        }
    }

    pub(crate) fn names(&self) -> &N {
        &self.names
    }

    pub(crate) fn names_mut(&mut self) -> &mut N {
        &mut self.names
    }

    fn um(&self) -> bool {
        self.use_modal
    }

    /// The wire form of a cell, text string or property name: a number or the name itself.
    pub(crate) fn name_wire(&mut self, table: usize, r: &NameRef) -> io::Result<NameRef> {
        let NameRef::Name(s) = r else {
            return Err(unresolved());
        };
        Ok(if self.tables_on {
            NameRef::Number(self.names.number(table, s.as_bytes())?)
        } else {
            NameRef::Name(s.clone())
        })
    }

    pub(crate) fn put_name(out: &mut Vec<u8>, r: &NameRef, text: bool) -> io::Result<()> {
        match r {
            NameRef::Number(n) => put_uint(out, *n),
            NameRef::Name(s) if text => put_astring(out, s)?,
            NameRef::Name(s) => put_nstring(out, s)?,
        }
        Ok(())
    }

    /// The repetition field: writes it and returns the R bit, or 0.
    fn repetition(&mut self, rep: &Option<Repetition>, body: &mut Vec<u8>) -> io::Result<u8> {
        let Some(r) = rep else {
            return Ok(0);
        };
        if self.um() && self.modal.repetition.as_ref() == Some(r) {
            put_uint(body, 0);
        } else {
            put_repetition(body, r)?;
        }
        self.modal.repetition = Some(r.clone());
        Ok(R)
    }

    /// X and Y fields of the modal position `slot`: writes them and returns the info bits.
    fn position(um: bool, slot: &mut (i64, i64), at: Point, body: &mut Vec<u8>) -> io::Result<u8> {
        let (xp, yp) = emit_xy(um, slot, at);
        if xp {
            put_sint(body, at.x)?;
        }
        if yp {
            put_sint(body, at.y)?;
        }
        Ok((if xp { X } else { 0 }) | (if yp { Y } else { 0 }))
    }

    /// Layer and datatype fields (bits L and D), which share modal variables across the
    /// geometry records.
    fn layer_datatype(&mut self, layer: u64, datatype: u64, body: &mut Vec<u8>) -> u8 {
        let um = self.um();
        let lp = emit(um, &mut self.modal.layer, &layer);
        let dp = emit(um, &mut self.modal.datatype, &datatype);
        if lp {
            put_uint(body, layer);
        }
        if dp {
            put_uint(body, datatype);
        }
        (if lp { L } else { 0 }) | (if dp { D } else { 0 })
    }

    fn finish(out: &mut Vec<u8>, id: u8, info: u8, body: Vec<u8>) {
        out.push(id);
        out.push(info);
        out.extend_from_slice(&body);
    }

    pub(crate) fn element(&mut self, out: &mut Vec<u8>, el: &Element) -> io::Result<()> {
        let um = self.um();
        let mut body = Vec::new();
        match el {
            Element::Placement(p) => {
                if !p.magnification.is_finite() || p.magnification <= 0.0 {
                    return Err(bad("placement magnification must be finite and positive"));
                }
                if !p.angle_deg.is_finite() {
                    return Err(bad("placement angle must be finite"));
                }
                let cell = self.name_wire(CELL, &p.cell)?;
                let m = &mut self.modal;
                let cp = emit(um, &mut m.placement_cell, &cell);
                let mut info = u8::from(p.flip);
                if cp {
                    info |= 0x80;
                    if matches!(cell, NameRef::Number(_)) {
                        info |= 0x40;
                    }
                    Self::put_name(&mut body, &cell, false)?;
                }
                let quarter = [0.0, 90.0, 180.0, 270.0]
                    .iter()
                    .position(|&a| a == p.angle_deg)
                    .filter(|_| p.magnification == 1.0);
                let id = if let Some(q) = quarter {
                    info |= (q as u8) << 1;
                    17
                } else {
                    if p.magnification != 1.0 {
                        info |= 0x04;
                        put_real(&mut body, p.magnification);
                    }
                    if p.angle_deg != 0.0 {
                        info |= 0x02;
                        put_real(&mut body, p.angle_deg);
                    }
                    18
                };
                // X, Y and R sit one place higher than in the geometry records.
                info |= Self::position(um, &mut m.placement, p.at, &mut body)? << 1;
                info |= self.repetition(&p.repetition, &mut body)? << 1;
                Self::finish(out, id, info, body);
            }
            Element::Text(t) => {
                let string = self.name_wire(TEXT, &t.string)?;
                let m = &mut self.modal;
                let mut info = 0u8;
                if emit(um, &mut m.text_string, &string) {
                    info |= 0x40;
                    if matches!(string, NameRef::Number(_)) {
                        info |= 0x20;
                    }
                    Self::put_name(&mut body, &string, true)?;
                }
                if emit(um, &mut m.textlayer, &t.layer) {
                    info |= 0x01;
                    put_uint(&mut body, t.layer);
                }
                if emit(um, &mut m.texttype, &t.texttype) {
                    info |= 0x02;
                    put_uint(&mut body, t.texttype);
                }
                info |= Self::position(um, &mut m.text, t.at, &mut body)?;
                info |= self.repetition(&t.repetition, &mut body)?;
                Self::finish(out, 19, info, body);
            }
            Element::Rectangle(r) => {
                let mut info = self.layer_datatype(r.layer, r.datatype, &mut body);
                let m = &mut self.modal;
                let square = r.width == r.height;
                if emit(um, &mut m.geometry_w, &r.width) {
                    info |= 0x40;
                    put_uint(&mut body, r.width);
                }
                if square {
                    info |= 0x80;
                    m.geometry_h = Some(r.width);
                } else if emit(um, &mut m.geometry_h, &r.height) {
                    info |= 0x20;
                    put_uint(&mut body, r.height);
                }
                info |= Self::position(um, &mut m.geometry, r.at, &mut body)?;
                info |= self.repetition(&r.repetition, &mut body)?;
                Self::finish(out, 20, info, body);
            }
            Element::Polygon(p) => {
                if p.points.len() < 3 {
                    return Err(bad("a polygon needs at least three vertices"));
                }
                let first = p.points[0];
                let rel = p
                    .points
                    .iter()
                    .map(|&q| sub(q, first))
                    .collect::<io::Result<Vec<_>>>()?;
                let mut info = self.layer_datatype(p.layer, p.datatype, &mut body);
                let m = &mut self.modal;
                if emit(um, &mut m.polygon_points, &rel) {
                    info |= 0x20;
                    put_point_list(&mut body, &rel, true)?;
                }
                info |= Self::position(um, &mut m.geometry, first, &mut body)?;
                info |= self.repetition(&p.repetition, &mut body)?;
                Self::finish(out, 21, info, body);
            }
            Element::Path(p) => {
                let Some(&first) = p.points.first() else {
                    return Err(bad("a path needs at least one vertex"));
                };
                let rel = p
                    .points
                    .iter()
                    .map(|&q| sub(q, first))
                    .collect::<io::Result<Vec<_>>>()?;
                let mut info = self.layer_datatype(p.layer, p.datatype, &mut body);
                let m = &mut self.modal;
                if emit(um, &mut m.path_halfwidth, &p.half_width) {
                    info |= 0x40;
                    put_uint(&mut body, p.half_width);
                }
                // Extension scheme (§27.8): 0 reuses the modal value, 1 is flush, 2 is the
                // half-width, 3 is explicit.
                let half = i64::try_from(p.half_width).ok();
                let code = |slot: &mut Option<i64>, v: i64| -> u64 {
                    let c = if um && *slot == Some(v) {
                        0
                    } else if v == 0 {
                        1
                    } else if half == Some(v) {
                        2
                    } else {
                        3
                    };
                    *slot = Some(v);
                    c
                };
                let cs = code(&mut m.path_start, p.start_extension);
                let ce = code(&mut m.path_end, p.end_extension);
                if cs != 0 || ce != 0 {
                    info |= 0x80;
                    put_uint(&mut body, (cs << 2) | ce);
                    if cs == 3 {
                        put_sint(&mut body, p.start_extension)?;
                    }
                    if ce == 3 {
                        put_sint(&mut body, p.end_extension)?;
                    }
                }
                if emit(um, &mut m.path_points, &rel) {
                    info |= 0x20;
                    put_point_list(&mut body, &rel, false)?;
                }
                info |= Self::position(um, &mut m.geometry, first, &mut body)?;
                info |= self.repetition(&p.repetition, &mut body)?;
                Self::finish(out, 22, info, body);
            }
            Element::Trapezoid(t) => {
                if !trapezoid_deltas_fit(t.width, t.height, t.vertical, t.delta_a, t.delta_b) {
                    return Err(bad("trapezoid deltas cross or leave the bounding box"));
                }
                let id = if t.delta_b == 0 {
                    24
                } else if t.delta_a == 0 {
                    25
                } else {
                    23
                };
                let mut info = self.layer_datatype(t.layer, t.datatype, &mut body);
                if t.vertical {
                    info |= 0x80;
                }
                let m = &mut self.modal;
                if emit(um, &mut m.geometry_w, &t.width) {
                    info |= 0x40;
                    put_uint(&mut body, t.width);
                }
                if emit(um, &mut m.geometry_h, &t.height) {
                    info |= 0x20;
                    put_uint(&mut body, t.height);
                }
                if id != 25 {
                    put_sint(&mut body, t.delta_a)?;
                }
                if id != 24 {
                    put_sint(&mut body, t.delta_b)?;
                }
                info |= Self::position(um, &mut m.geometry, t.at, &mut body)?;
                info |= self.repetition(&t.repetition, &mut body)?;
                Self::finish(out, id, info, body);
            }
            Element::CTrapezoid(c) => {
                if c.ctype > 25 {
                    return Err(bad("CTRAPEZOID type above 25"));
                }
                let mut info = self.layer_datatype(c.layer, c.datatype, &mut body);
                let m = &mut self.modal;
                if emit(um, &mut m.ctrapezoid_type, &c.ctype) {
                    info |= 0x80;
                    put_uint(&mut body, u64::from(c.ctype));
                }
                let (w, h) = (u128::from(c.width), u128::from(c.height));
                let dims = || bad("CTRAPEZOID width and height do not suit its type");
                match c.ctype {
                    // Only the width is stored; the height follows from it (§29.6, §29.7).
                    16..=19 | 22 | 23 | 25 => {
                        let factor = if matches!(c.ctype, 22 | 23) { 2 } else { 1 };
                        if h != w * factor {
                            return Err(dims());
                        }
                        if emit(um, &mut m.geometry_w, &c.width) {
                            info |= 0x40;
                            put_uint(&mut body, c.width);
                        }
                        // Section 29.7 sets both modal dimensions to the stored width, but a
                        // reader may take the derived box instead. Where the two disagree
                        // (geometry-h after types 22 and 23) leave it unknown, so the next
                        // record states it and means the same to both readings.
                        m.geometry_h = (factor == 1).then_some(c.width);
                    }
                    20 | 21 => {
                        if w != h * 2 {
                            return Err(dims());
                        }
                        if emit(um, &mut m.geometry_h, &c.height) {
                            info |= 0x20;
                            put_uint(&mut body, c.height);
                        }
                        // As above: a reader may derive geometry-w = 2h; section 29.7 says h.
                        m.geometry_w = None;
                    }
                    t => {
                        let fits = ctrapezoid_fits(t, c.width, c.height);
                        if !fits {
                            return Err(dims());
                        }
                        if emit(um, &mut m.geometry_w, &c.width) {
                            info |= 0x40;
                            put_uint(&mut body, c.width);
                        }
                        if emit(um, &mut m.geometry_h, &c.height) {
                            info |= 0x20;
                            put_uint(&mut body, c.height);
                        }
                    }
                }
                info |= Self::position(um, &mut m.geometry, c.at, &mut body)?;
                info |= self.repetition(&c.repetition, &mut body)?;
                Self::finish(out, 26, info, body);
            }
            Element::Circle(c) => {
                let mut info = self.layer_datatype(c.layer, c.datatype, &mut body);
                let m = &mut self.modal;
                if emit(um, &mut m.circle_radius, &c.radius) {
                    info |= 0x20;
                    put_uint(&mut body, c.radius);
                }
                info |= Self::position(um, &mut m.geometry, c.centre, &mut body)?;
                info |= self.repetition(&c.repetition, &mut body)?;
                Self::finish(out, 27, info, body);
            }
            Element::XGeometry(g) => {
                // The attribute comes before the layer and datatype fields (§34).
                put_uint(&mut body, g.attribute);
                let mut info = self.layer_datatype(g.layer, g.datatype, &mut body);
                put_bytes(&mut body, &g.data);
                info |= Self::position(um, &mut self.modal.geometry, g.at, &mut body)?;
                info |= self.repetition(&g.repetition, &mut body)?;
                Self::finish(out, 33, info, body);
            }
        }
        Ok(())
    }

    /// The property in its wire form: the name and the values with string references applied.
    fn property_wire(&mut self, p: &Property) -> io::Result<(NameRef, Vec<PropValue>)> {
        let name = self.name_wire(PROPNAME, &p.name)?;
        let mut values = Vec::with_capacity(p.values.len());
        for v in &p.values {
            values.push(match v {
                PropValue::Real(_) | PropValue::UInt(_) | PropValue::SInt(_) => v.clone(),
                PropValue::AString(s) => {
                    check_a(s)?;
                    if self.tables_on {
                        PropValue::AStringRef(self.names.number(PROPSTRING, s.as_bytes())?)
                    } else {
                        v.clone()
                    }
                }
                PropValue::NString(s) => {
                    check_n(s)?;
                    if self.tables_on {
                        PropValue::NStringRef(self.names.number(PROPSTRING, s.as_bytes())?)
                    } else {
                        v.clone()
                    }
                }
                PropValue::BString(b) => {
                    if self.tables_on {
                        PropValue::BStringRef(self.names.number(PROPSTRING, b)?)
                    } else {
                        v.clone()
                    }
                }
                _ => return Err(unresolved()),
            });
        }
        Ok((name, values))
    }

    /// PROPERTY, records 28 and 29 (§31).
    pub(crate) fn property(&mut self, out: &mut Vec<u8>, p: &Property) -> io::Result<()> {
        let (name, values) = self.property_wire(p)?;
        let um = self.um();
        let m = &mut self.modal;
        let same_name = um && m.last_name.as_ref() == Some(&name);
        let same_values = um
            && m.last_values
                .as_deref()
                .is_some_and(|l| same_bits(l, &values));
        if same_name && same_values && m.last_standard == p.standard {
            out.push(29);
        } else {
            out.push(28);
            let mut info = u8::from(p.standard);
            if !same_name {
                info |= 0x04;
                if matches!(name, NameRef::Number(_)) {
                    info |= 0x02;
                }
            }
            if same_values {
                info |= 0x08;
            } else if values.len() < 15 {
                info |= (values.len() as u8) << 4;
            } else {
                info |= 0xF0;
            }
            out.push(info);
            if !same_name {
                Self::put_name(out, &name, false)?;
            }
            if !same_values {
                if values.len() >= 15 {
                    put_uint(out, values.len() as u64);
                }
                for v in &values {
                    put_prop_value(out, v)?;
                }
            }
        }
        m.last_name = Some(name);
        m.last_values = Some(values);
        m.last_standard = p.standard;
        Ok(())
    }
}

/// A property value (§7.8).
fn put_prop_value(out: &mut Vec<u8>, v: &PropValue) -> io::Result<()> {
    match v {
        PropValue::Real(f) => put_real(out, *f),
        PropValue::UInt(n) => {
            put_uint(out, 8);
            put_uint(out, *n);
        }
        PropValue::SInt(n) => {
            put_uint(out, 9);
            put_sint(out, *n)?;
        }
        PropValue::AString(s) => {
            put_uint(out, 10);
            put_astring(out, s)?;
        }
        PropValue::BString(b) => {
            put_uint(out, 11);
            put_bytes(out, b);
        }
        PropValue::NString(s) => {
            put_uint(out, 12);
            put_nstring(out, s)?;
        }
        PropValue::AStringRef(n) => {
            put_uint(out, 13);
            put_uint(out, *n);
        }
        PropValue::BStringRef(n) => {
            put_uint(out, 14);
            put_uint(out, *n);
        }
        PropValue::NStringRef(n) => {
            put_uint(out, 15);
            put_uint(out, *n);
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------------------
// File assembly.
// ---------------------------------------------------------------------------------------

/// The table-offsets structure (§13.5) as (strict flag, byte offset) pairs.
pub(crate) type Offsets = [(bool, u64); 6];

struct Body {
    bytes: Vec<u8>,
    offsets: Offsets,
}

/// A CBLOCK (§35) holding `body`, deflated at a fixed level.
pub(crate) fn put_cblock(out: &mut Vec<u8>, body: &[u8]) -> io::Result<()> {
    let mut enc = DeflateEncoder::new(Vec::new(), Compression::new(DEFLATE_LEVEL));
    enc.write_all(body)?;
    let packed = enc.finish()?;
    put_uint(out, 34);
    put_uint(out, 0);
    put_uint(out, body.len() as u64);
    put_uint(out, packed.len() as u64);
    out.extend_from_slice(&packed);
    Ok(())
}

/// Everything between START and END, assuming it starts at file offset `base`.
fn build_body(
    lib: &OasisLibrary,
    opts: &WriteOptions,
    tables: &Tables,
    base: u64,
) -> io::Result<Body> {
    let mut e = Emitter::new(opts.use_modal, use_tables(opts), tables);
    let mut out: Vec<u8> = Vec::new();
    let append = |out: &mut Vec<u8>, body: Vec<u8>| -> io::Result<()> {
        if body.is_empty() {
            Ok(())
        } else if opts.cblocks {
            put_cblock(out, &body)
        } else {
            out.extend_from_slice(&body);
            Ok(())
        }
    };

    for p in &lib.properties {
        e.property(&mut out, p)?;
    }

    let mut cell_offsets: HashMap<&str, u64> = HashMap::new();
    for cell in &lib.cells {
        cell_offsets.insert(&cell.name, base + out.len() as u64);
        e.modal = WModal::default();
        if e.tables_on {
            out.push(13);
            put_uint(&mut out, tables.t[CELL].find(cell.name.as_bytes())?);
        } else {
            out.push(14);
            put_nstring(&mut out, &cell.name)?;
        }
        let mut body = Vec::new();
        for p in &cell.properties {
            e.property(&mut body, p)?;
        }
        for el in &cell.elements {
            e.element(&mut body, el)?;
            for p in el.properties() {
                e.property(&mut body, p)?;
            }
        }
        append(&mut out, body)?;
    }

    let mut offsets: Offsets = [(opts.strict, 0); 6];
    let explicit = opts.names == NameMode::ExplicitNumbers;
    // Record ids of the implicit-number forms: CELLNAME, TEXTSTRING, PROPNAME, PROPSTRING.
    let ids = [3u8, 5, 7, 9];
    for (k, table) in tables.t.iter().enumerate() {
        if table.names.is_empty() {
            continue;
        }
        let mut body = Vec::new();
        for (i, name) in table.names.iter().enumerate() {
            e.modal = WModal::default();
            body.push(ids[k] + u8::from(explicit));
            match k {
                TEXT => put_astring(&mut body, &String::from_utf8_lossy(name))?,
                PROPSTRING => put_bytes(&mut body, name),
                _ => put_nstring(&mut body, &String::from_utf8_lossy(name))?,
            }
            if explicit {
                put_uint(&mut body, i as u64);
            }
            let mut props: Vec<Property> = table.props[i].clone();
            if k == CELL && opts.strict {
                // First among the entry's properties (A2-2.1); 0 marks a cell this file does
                // not define (A2-2.3).
                let at = std::str::from_utf8(name)
                    .ok()
                    .and_then(|n| cell_offsets.get(n))
                    .copied()
                    .unwrap_or(0);
                props.insert(
                    0,
                    Property {
                        name: NameRef::Name("S_CELL_OFFSET".to_string()),
                        values: vec![PropValue::UInt(at)],
                        standard: true,
                    },
                );
            }
            for p in &props {
                e.property(&mut body, p)?;
            }
        }
        offsets[k].1 = base + out.len() as u64;
        append(&mut out, body)?;
    }

    if !lib.layer_names.is_empty() {
        let mut body = Vec::new();
        for (i, l) in lib.layer_names.iter().enumerate() {
            e.modal = WModal::default();
            put_layer_name(&mut body, l)?;
            for p in &tables.layer_props[i] {
                e.property(&mut body, p)?;
            }
        }
        offsets[4].1 = base + out.len() as u64;
        append(&mut out, body)?;
    }
    Ok(Body {
        bytes: out,
        offsets,
    })
}

/// LAYERNAME, records 11 and 12 (§19).
pub(crate) fn put_layer_name(out: &mut Vec<u8>, l: &LayerName) -> io::Result<()> {
    out.push(if l.text { 12 } else { 11 });
    put_nstring(out, &l.name)?;
    put_interval(out, l.layers)?;
    put_interval(out, l.types)
}

fn put_offsets(out: &mut Vec<u8>, offsets: &Offsets) {
    for &(strict, at) in offsets {
        put_uint(out, u64::from(strict));
        put_uint(out, at);
    }
}

/// START (§13).
fn encode_start(lib: &OasisLibrary, in_end: bool, offsets: &Offsets) -> io::Result<Vec<u8>> {
    let mut out = vec![1];
    put_astring(&mut out, &lib.version)?;
    put_real(&mut out, lib.unit);
    if in_end {
        put_uint(&mut out, 1);
    } else {
        put_uint(&mut out, 0);
        put_offsets(&mut out, offsets);
    }
    Ok(out)
}

/// END (§14) up to and including the validation scheme: everything but the signature, which
/// covers these bytes. `end_signature` completes it to exactly 256 bytes.
pub(crate) fn end_unsigned(
    in_end: bool,
    offsets: &Offsets,
    validation: Validation,
) -> io::Result<Vec<u8>> {
    let mut end = vec![2];
    if in_end {
        put_offsets(&mut end, offsets);
    }
    let sig_len = if validation == Validation::None { 0 } else { 4 };
    // The padding string's length prefix is one byte below 128, else two.
    let room = END_LEN
        .checked_sub(end.len() + 1 + sig_len)
        .filter(|&r| r >= 2)
        .ok_or_else(|| bad("END record does not fit 256 bytes"))?;
    if room - 1 < 128 {
        put_uint(&mut end, (room - 1) as u64);
        end.resize(end.len() + room - 1, 0);
    } else {
        // Two bytes for the length; 127 takes the redundant form, which §7.2.1 allows.
        let len = room - 2;
        end.push((len & 0x7F) as u8 | 0x80);
        end.push((len >> 7) as u8);
        end.resize(end.len() + len, 0);
    }
    put_uint(
        &mut end,
        match validation {
            Validation::None => 0,
            Validation::Crc32 => 1,
            Validation::Checksum32 => 2,
        },
    );
    Ok(end)
}

/// END (§14): exactly 256 bytes, with the validation signature over everything from the START
/// record id to the validation scheme, both included. `file` holds the magic bytes, START and
/// the body.
fn encode_end(
    file: &[u8],
    in_end: bool,
    offsets: &Offsets,
    validation: Validation,
) -> io::Result<Vec<u8>> {
    let mut end = end_unsigned(in_end, offsets, validation)?;
    let covered = &file[MAGIC.len()..];
    let signature = match validation {
        Validation::None => None,
        Validation::Crc32 => {
            let mut h = crc32fast::Hasher::new();
            h.update(covered);
            h.update(&end);
            Some(h.finalize())
        }
        Validation::Checksum32 => Some(
            covered
                .iter()
                .chain(&end)
                .fold(0u32, |sum, &b| sum.wrapping_add(u32::from(b))),
        ),
    };
    if let Some(s) = signature {
        end.extend_from_slice(&s.to_le_bytes());
    }
    debug_assert_eq!(end.len(), END_LEN);
    Ok(end)
}

fn encode(lib: &OasisLibrary, opts: &WriteOptions) -> io::Result<Vec<u8>> {
    if lib.version != "1.0" {
        return Err(bad("only OASIS version 1.0 can be written"));
    }
    if !lib.unit.is_finite() || lib.unit <= 0.0 {
        return Err(bad("unit must be finite and positive"));
    }
    let tables = build_tables(lib, opts)?;
    let in_end = opts.table_offsets_in_end;
    // The offsets in START are numbers whose length depends on the offsets, which depend on
    // the length of START (and, through S_CELL_OFFSET, on the CBLOCK of the CELLNAME table).
    // `reserved` is the largest START length tried so far. Each round builds the body for a
    // START of exactly that length. If the real START comes out longer, `reserved` grows and
    // the round repeats; if it comes out shorter or equal, PAD records (§12) fill the gap, so
    // the offsets stay right and the loop ends. `reserved` can only grow up to the longest
    // possible START (version, unit and twelve 10-byte integers, under 160 bytes) and each
    // repeat grows it by at least one, so the cap below is never reached.
    let mut reserved = encode_start(lib, in_end, &[(opts.strict, 0); 6])?.len();
    for _ in 0..512 {
        let body = build_body(lib, opts, &tables, (MAGIC.len() + reserved) as u64)?;
        let mut start = encode_start(lib, in_end, &body.offsets)?;
        if start.len() <= reserved {
            // Padding is a safeguard: a round builds on the offsets of the one before, which
            // only grow, so START has never come out shorter than `reserved` (a search over
            // strict files of up to 700 cells in every name mode, with and without CBLOCKs,
            // found none). No input is known that reaches the fill, so no test does.
            start.resize(reserved, 0);
            let mut file =
                Vec::with_capacity(MAGIC.len() + start.len() + body.bytes.len() + END_LEN);
            file.extend_from_slice(MAGIC);
            file.extend_from_slice(&start);
            file.extend_from_slice(&body.bytes);
            let end = encode_end(&file, in_end, &body.offsets, opts.validation)?;
            file.extend_from_slice(&end);
            return Ok(file);
        }
        reserved = start.len();
    }
    unreachable!("START cannot grow without bound")
}
