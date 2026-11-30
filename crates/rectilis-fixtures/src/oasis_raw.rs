// SPDX-License-Identifier: MIT OR Apache-2.0
//! Hand-assembled OASIS byte streams for the encodings [`write_oasis`](rectilis_oasis::write_oasis)
//! never produces: point list types 0, 1 and 5 (§7.7), repetition types 5, 7 and 11 with a grid
//! above 1 (§7.6) and XNAME records (§32), inline (record 30) and numbered (record 31).
//!
//! The streams are built record by record from the small helpers below, so each byte can be
//! traced to a section of the draft. They are non-strict, carry no tables and no validation.
//! Positions are absolute (the default xy mode, §21).

use crate::Exactness;

/// A raw OASIS file and how closely the oracle must agree.
pub struct OasisRawCase {
    /// The case's name, which is also its file's.
    pub name: &'static str,
    /// The cell a reader should start from.
    pub top: String,
    /// How closely a comparison against the oracle must agree.
    pub exactness: Exactness,
    /// The file, byte for byte.
    pub bytes: Vec<u8>,
}

// ---------------------------------------------------------------------------------------
// Primitives (§7).
// ---------------------------------------------------------------------------------------

/// Unsigned integer (§7.2.1).
fn uint(out: &mut Vec<u8>, mut v: u64) {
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

/// Signed integer (§7.2.2): magnitude shifted left, sign in bit 0.
fn sint(out: &mut Vec<u8>, v: i64) {
    uint(out, (v.unsigned_abs() << 1) | u64::from(v < 0));
}

/// String (§7.4): length, then bytes.
fn string(out: &mut Vec<u8>, s: &str) {
    uint(out, s.len() as u64);
    out.extend_from_slice(s.as_bytes());
}

/// A g-delta in its general form (§7.5.5, form 2): both components, sign bits low.
fn gdelta(out: &mut Vec<u8>, dx: i64, dy: i64) {
    uint(out, (dx.unsigned_abs() << 2) | (u64::from(dx < 0) << 1) | 1);
    uint(out, (dy.unsigned_abs() << 1) | u64::from(dy < 0));
}

/// A 2-delta (§7.5.3): magnitude above a direction in bits 0-1 (east, north, west, south).
fn delta2(out: &mut Vec<u8>, dx: i64, dy: i64) {
    let (dir, m) = match (dx, dy) {
        (x, 0) if x >= 0 => (0, x),
        (0, y) if y >= 0 => (1, y),
        (x, 0) => (2, -x),
        (0, y) => (3, -y),
        _ => panic!("not a manhattan delta"),
    };
    uint(out, ((m as u64) << 2) | dir);
}

// ---------------------------------------------------------------------------------------
// Records.
// ---------------------------------------------------------------------------------------

/// Info-byte bits of the geometry records (§25 to §27): layer, datatype, repetition, y, x.
const L: u8 = 0x01;
const D: u8 = 0x02;
const R: u8 = 0x04;
const Y: u8 = 0x08;
const X: u8 = 0x10;
/// Point list present in POLYGON and PATH (§26, §27).
const P: u8 = 0x20;

/// The whole file: magic (§6.4), START with no table offsets (§13), the records, END of exactly
/// 256 bytes with no validation (§14).
fn file(records: &[u8]) -> Vec<u8> {
    let mut out = b"%SEMI-OASIS\r\n".to_vec();
    out.push(1);
    string(&mut out, "1.0");
    uint(&mut out, 0); // unit: a whole number (§7.3 type 0) ...
    uint(&mut out, 1000); // ... of 1000 grid steps per micron
    uint(&mut out, 0); // offset-flag 0: the table-offsets structure follows in START
    for _ in 0..6 {
        uint(&mut out, 0); // strict flag
        uint(&mut out, 0); // offset (absent table, §13.6)
    }
    out.extend_from_slice(records);
    // END: id, padding b-string (length takes two bytes above 127), scheme 0.
    out.push(2);
    uint(&mut out, 252);
    out.extend(std::iter::repeat_n(0u8, 252));
    uint(&mut out, 0);
    out
}

/// CELL with the name in place (§20, record 14).
fn cell(name: &str) -> Vec<u8> {
    let mut out = vec![14];
    string(&mut out, name);
    out
}

/// A POLYGON (record 21) with layer, datatype, an explicit point list and a position (§26).
fn polygon(layer: u64, at: (i64, i64), point_list: &[u8]) -> Vec<u8> {
    let mut out = vec![21, L | D | P | X | Y];
    uint(&mut out, layer);
    uint(&mut out, 0);
    out.extend_from_slice(point_list);
    sint(&mut out, at.0);
    sint(&mut out, at.1);
    out
}

/// A PATH (record 22) with half-width 10 and both ends flush (§27.8: scheme 1 at each end).
fn path(layer: u64, at: (i64, i64), point_list: &[u8]) -> Vec<u8> {
    let mut out = vec![22, 0x80 | 0x40 | P | X | Y | L | D];
    uint(&mut out, layer);
    uint(&mut out, 0);
    uint(&mut out, 10); // half-width
    uint(&mut out, (1 << 2) | 1); // start and end extension: flush
    out.extend_from_slice(point_list);
    sint(&mut out, at.0);
    sint(&mut out, at.1);
    out
}

/// A point list of type 0 or 1 (§7.7.2, §7.7.3): count, then 1-deltas (signed integers).
fn point_list_1deltas(kind: u64, deltas: &[i64]) -> Vec<u8> {
    let mut out = Vec::new();
    uint(&mut out, kind);
    uint(&mut out, deltas.len() as u64);
    for &d in deltas {
        sint(&mut out, d);
    }
    out
}

/// A point list of type 5 (§7.7.7): count, then g-deltas that adjust a running displacement.
fn point_list_double_delta(adjustments: &[(i64, i64)]) -> Vec<u8> {
    let mut out = Vec::new();
    uint(&mut out, 5);
    uint(&mut out, adjustments.len() as u64);
    for &(dx, dy) in adjustments {
        gdelta(&mut out, dx, dy);
    }
    out
}

/// A repetition of type 5 or 7 (§7.6.7, §7.6.9): dimension (count minus 2), grid, then the
/// spaces between neighbours, all multiplied by grid on expansion. `spaces` has count minus 1
/// entries.
fn rep_axis_grid(kind: u64, grid: u64, spaces: &[u64]) -> Vec<u8> {
    let mut out = Vec::new();
    uint(&mut out, kind);
    uint(&mut out, spaces.len() as u64 - 1);
    uint(&mut out, grid);
    for &s in spaces {
        uint(&mut out, s);
    }
    out
}

/// A repetition of type 11 (§7.6.13): dimension, grid, then g-delta displacements.
fn rep_free_grid(grid: u64, displacements: &[(i64, i64)]) -> Vec<u8> {
    let mut out = Vec::new();
    uint(&mut out, 11);
    uint(&mut out, displacements.len() as u64 - 1);
    uint(&mut out, grid);
    for &(dx, dy) in displacements {
        gdelta(&mut out, dx, dy);
    }
    out
}

/// A RECTANGLE (record 20) of the given size, with an optional repetition (§25). Layer and
/// datatype are always written.
fn rectangle(layer: u64, size: (u64, u64), at: (i64, i64), rep: &[u8]) -> Vec<u8> {
    let rep_bit = if rep.is_empty() { 0 } else { R };
    // S=0 (not a square), W and H present, then X, Y, layer, datatype.
    let mut out = vec![20, 0x40 | 0x20 | X | Y | L | D | rep_bit];
    uint(&mut out, layer);
    uint(&mut out, 0);
    uint(&mut out, size.0);
    uint(&mut out, size.1);
    sint(&mut out, at.0);
    sint(&mut out, at.1);
    out.extend_from_slice(rep);
    out
}

/// A PLACEMENT (record 17, angle 0, no flip) of `cell` named in place (§22), with an optional
/// repetition. Bits: cellname present 0x80, X 0x20, Y 0x10, R 0x08.
fn placement(cell: &str, at: (i64, i64), rep: &[u8]) -> Vec<u8> {
    let rep_bit = if rep.is_empty() { 0 } else { 0x08 };
    let mut out = vec![17, 0x80 | 0x20 | 0x10 | rep_bit];
    string(&mut out, cell);
    sint(&mut out, at.0);
    sint(&mut out, at.1);
    out.extend_from_slice(rep);
    out
}

/// A TEXT (record 19) with the string in place, an optional repetition (§24).
fn text(s: &str, layer: u64, at: (i64, i64), rep: &[u8]) -> Vec<u8> {
    let rep_bit = if rep.is_empty() { 0 } else { R };
    let mut out = vec![19, 0x40 | X | Y | 0x02 | 0x01 | rep_bit];
    string(&mut out, s);
    uint(&mut out, layer);
    uint(&mut out, 0);
    sint(&mut out, at.0);
    sint(&mut out, at.1);
    out.extend_from_slice(rep);
    out
}

/// An XNAME (§32): record 30 with just attribute and string, record 31 with a reference number
/// as well. The two may not share a file (§32.3).
fn xname(attribute: u64, name: &str, number: Option<u64>) -> Vec<u8> {
    let mut out = vec![if number.is_some() { 31 } else { 30 }];
    uint(&mut out, attribute);
    string(&mut out, name);
    if let Some(n) = number {
        uint(&mut out, n);
    }
    out
}

/// An asymmetric L, so a wrong offset or orientation changes the region: built with a type 2
/// point list (§7.7.4) from the origin.
fn l_shape_cell() -> Vec<u8> {
    let mut list = Vec::new();
    uint(&mut list, 2);
    uint(&mut list, 5);
    for (dx, dy) in [(40, 0), (0, 10), (-30, 0), (0, 20), (-10, 0)] {
        delta2(&mut list, dx, dy);
    }
    let mut out = cell("SUB");
    out.extend(polygon(1, (0, 0), &list));
    out
}

// ---------------------------------------------------------------------------------------
// Cases.
// ---------------------------------------------------------------------------------------

fn case(name: &'static str, top: &str, records: Vec<u8>) -> OasisRawCase {
    OasisRawCase {
        name,
        top: top.to_string(),
        exactness: Exactness::Exact,
        bytes: file(&records),
    }
}

/// Polygons and paths using point list types 0, 1 and 5.
fn pointlist_types() -> OasisRawCase {
    let mut r = cell("TOP");
    // Type 0, horizontal first: the last two displacements of a polygon are implied (§7.7.2).
    // (0,0) (100,0) (100,50) (50,50) (50,100), then back to x = 0 and to the start.
    r.extend(polygon(
        1,
        (0, 0),
        &point_list_1deltas(0, &[100, 50, -50, 50]),
    ));
    // Type 1, vertical first (§7.7.3): (300,0) (300,100) (400,100) (400,50) (350,50), then down
    // to y = 0 and back to the start.
    r.extend(polygon(
        2,
        (300, 0),
        &point_list_1deltas(1, &[100, 100, -50, -50]),
    ));
    // Type 5, double deltas (§7.7.7): displacement vectors (100,0), (100,100), (0,100),
    // (-100,100), (-100,0) give a convex hexagon from (600,0).
    r.extend(polygon(
        3,
        (600, 0),
        &point_list_double_delta(&[(100, 0), (0, 100), (-100, 0), (-100, 0), (0, -100)]),
    ));
    // Paths take the same lists, with no implied closing displacements.
    r.extend(path(4, (0, 300), &point_list_1deltas(0, &[200, 100, 100])));
    r.extend(path(
        5,
        (400, 300),
        &point_list_1deltas(1, &[100, 100, -50]),
    ));
    r.extend(path(
        6,
        (700, 300),
        &point_list_double_delta(&[(100, 0), (0, 50), (0, 50), (-100, 0)]),
    ));
    case("raw_pointlist_types_0_1_5", "TOP", r)
}

/// Repetition types 5, 7 and 11 (grid 2 or 3) on placements, rectangles and a text, then a
/// type 0 reuse of the last one.
fn repetition_types() -> OasisRawCase {
    let mut r = l_shape_cell();
    r.extend(cell("TOP"));
    // Type 5 (§7.6.7): 4 columns, offsets 0, 60, 150, 225 (spaces 20, 30, 25 times grid 3).
    r.extend(placement(
        "SUB",
        (0, 0),
        &rep_axis_grid(5, 3, &[20, 30, 25]),
    ));
    // Type 7 (§7.6.9): 3 rows, offsets 0, 50, 120 (spaces 25, 35 times grid 2).
    r.extend(placement("SUB", (0, 200), &rep_axis_grid(7, 2, &[25, 35])));
    // Type 11 (§7.6.13): 3 elements, displacements (30,20) and (-20,40) times grid 3, so the
    // offsets are (0,0), (90,60) and (30,180).
    r.extend(placement(
        "SUB",
        (500, 200),
        &rep_free_grid(3, &[(30, 20), (-20, 40)]),
    ));
    // The same three on geometry.
    r.extend(rectangle(
        2,
        (20, 15),
        (0, 600),
        &rep_axis_grid(5, 2, &[15, 25, 20]),
    ));
    r.extend(rectangle(
        3,
        (20, 15),
        (200, 600),
        &rep_axis_grid(7, 4, &[6, 9]),
    ));
    r.extend(rectangle(
        4,
        (20, 15),
        (400, 600),
        &rep_free_grid(2, &[(20, 30), (-10, 25), (35, -5)]),
    ));
    // Type 0 (§7.6.2) reuses the last repetition.
    r.extend(rectangle(5, (20, 15), (700, 600), &[0]));
    // A text on a type 7 repetition.
    r.extend(text("rep7", 6, (0, 900), &rep_axis_grid(7, 3, &[10, 20])));
    case("raw_repetition_types_5_7_11", "TOP", r)
}

/// XNAME records between and after cells, which a reader ignores (§32). Inline names (record
/// 30) and numbered names (record 31) cannot share a file, so there is one file of each.
fn xname_case(name: &'static str, numbered: bool) -> OasisRawCase {
    let number = |n| numbered.then_some(n);
    let mut r = xname(7, "vendor_a", number(0));
    r.extend(cell("TOP"));
    r.extend(rectangle(1, (100, 100), (0, 0), &[]));
    r.extend(rectangle(2, (100, 60), (200, 0), &[]));
    r.extend(xname(7, "vendor_b", number(1)));
    r.extend(xname(300, "attribute_over_one_byte", number(2)));
    case(name, "TOP", r)
}

/// Every raw case, in a stable order.
pub fn oasis_raw_cases() -> Vec<OasisRawCase> {
    vec![
        pointlist_types(),
        repetition_types(),
        xname_case("raw_xname_inline", false),
        xname_case("raw_xname_numbered", true),
    ]
}
