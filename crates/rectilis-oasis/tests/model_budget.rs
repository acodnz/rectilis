// SPDX-License-Identifier: MIT OR Apache-2.0
//! Adversarial inputs for the reader's model budget: tiny records that make the reader copy a
//! large modal value or table string every time, or that each add an element. Everything the
//! parser creates is charged against `ReadOptions::max_model_bytes`, so the work and
//! allocation are bounded by that limit instead of growing with the input.
mod common;

use common::*;
use rectilis_geom::Point;
use rectilis_oasis::{
    Cell, Element, NameMode, NameRef, OasisError, OasisLibrary, Placement, ReadOptions, Validation,
    WriteOptions, parse_oasis, write_oasis,
};

fn parse_with(records: &[u8], limit: u64) -> Result<OasisLibrary, OasisError> {
    let opts = ReadOptions {
        max_model_bytes: limit,
        // A flat limit, so the charges below are exact.
        model_bytes_per_input_byte: 0,
        ..ReadOptions::default()
    };
    parse_oasis(&file(records, Scheme::Crc32), &opts)
}

fn too_large(r: Result<OasisLibrary, OasisError>) -> bool {
    match r {
        Err(OasisError::ModelTooLarge { .. }) => true,
        Ok(lib) => {
            eprintln!("parsed {} cells", lib.cells.len());
            false
        }
        Err(e) => {
            eprintln!("other error: {e}");
            false
        }
    }
}

/// A type 0 point list of `n` explicit deltas (n even), as a polygon needs.
fn point_list(n: u64) -> Vec<u8> {
    let mut out = Vec::new();
    uint(&mut out, 0);
    uint(&mut out, n);
    for i in 0..n {
        sint(&mut out, if i % 4 < 2 { 1 } else { -1 });
    }
    out
}

/// POLYGON (21) with its own layer, datatype, point list and position.
fn polygon_first(n: u64) -> Vec<u8> {
    let mut out = vec![21, 0x3B];
    uint(&mut out, 1);
    uint(&mut out, 0);
    out.extend(point_list(n));
    sint(&mut out, 0);
    sint(&mut out, 0);
    out
}

/// A two-byte POLYGON that reuses everything.
const POLYGON_REUSE: [u8; 2] = [21, 0x00];

fn repeated(unit: &[u8], times: usize) -> Vec<u8> {
    unit.repeat(times)
}

#[test]
fn polygon_point_list_reuse_is_bounded_by_default() {
    // A file of about 130 KB would otherwise copy 1000 points 60,000 times (about 1 GB).
    let mut rec = cell("TOP");
    rec.extend(polygon_first(1000));
    rec.extend(repeated(&POLYGON_REUSE, 60_000));
    assert!(rec.len() < 140_000);
    assert!(too_large(parse_with(
        &rec,
        ReadOptions::default().max_model_bytes
    )));
}

/// The smallest flat limit under which `records` parses, found by bisection.
fn min_limit(records: &[u8]) -> u64 {
    let (mut lo, mut hi) = (0u64, 1u64 << 32);
    assert!(parse_with(records, hi).is_ok());
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        if parse_with(records, mid).is_ok() {
            hi = mid;
        } else {
            lo = mid + 1;
        }
    }
    lo
}

fn polygon_with_reuses(points: u64, reuses: usize) -> Vec<u8> {
    let mut rec = cell("TOP");
    rec.extend(polygon_first(points));
    rec.extend(repeated(&POLYGON_REUSE, reuses));
    rec
}

#[test]
fn polygon_reuse_is_charged_per_vertex() {
    // 100 explicit deltas make 102 vertices of 16 bytes: each reuse costs at least 1632 bytes
    // for its points, plus the element itself, which is a fixed size.
    let m10 = min_limit(&polygon_with_reuses(100, 10));
    let m11 = min_limit(&polygon_with_reuses(100, 11));
    let m12 = min_limit(&polygon_with_reuses(100, 12));
    assert!(m11 - m10 >= 102 * 16 && m11 - m10 < 102 * 16 + 1024);
    assert_eq!(m12 - m11, m11 - m10);
    assert!(too_large(parse_with(&polygon_with_reuses(100, 11), m10)));
}

#[test]
fn fresh_elements_are_charged_too() {
    // 100,000 fully modal two-byte rectangles: the file is 200 KB, the elements are megabytes.
    let mut rec = cell("TOP");
    rec.extend([20u8, 0x7B]);
    uint(&mut rec, 1);
    uint(&mut rec, 0);
    uint(&mut rec, 5);
    uint(&mut rec, 5);
    sint(&mut rec, 0);
    sint(&mut rec, 0);
    rec.extend(repeated(&[20, 0x00], 100_000));
    assert!(too_large(parse_with(&rec, 8 << 20)));
    assert!(parse_with(&rec, 1 << 30).is_ok());
}

#[test]
fn a_fresh_point_list_is_charged() {
    let rec = polygon_with_reuses(10_000, 0);
    assert!(too_large(parse_with(&rec, 100_000)));
    assert!(parse_with(&rec, 1 << 20).is_ok());
}

#[test]
fn fresh_names_and_properties_are_charged() {
    // A 100 KB inline placement name, and a 100 KB property value, against 50 KB.
    let mut rec = cell("TOP");
    rec.extend([17, 0xB0]);
    astring(&mut rec, &"N".repeat(100_000));
    sint(&mut rec, 0);
    sint(&mut rec, 0);
    assert!(too_large(parse_with(&rec, 50_000)));
    let mut rec = cell("TOP");
    rec.extend([28, 0x14]);
    astring(&mut rec, "P");
    uint(&mut rec, 11);
    bstring(&mut rec, &vec![7u8; 100_000]);
    assert!(too_large(parse_with(&rec, 50_000)));
}

#[test]
fn polygon_reuse_inside_cblocks_is_bounded() {
    // 64 KB of two-byte records deflates to well under 1 KB, so the file is a few KB.
    // CELL may not sit inside a CBLOCK (§35.4).
    let mut rec = cell("TOP");
    rec.extend(cblock(&polygon_first(1000)));
    let chunk = repeated(&POLYGON_REUSE, 32_000);
    for _ in 0..4 {
        rec.extend(cblock(&chunk));
    }
    let file_len = file(&rec, Scheme::Crc32).len();
    assert!(file_len < 8_000, "file is {file_len} bytes");
    assert!(too_large(parse_with(
        &rec,
        ReadOptions::default().max_model_bytes
    )));
}

#[test]
fn path_point_list_reuse_is_bounded() {
    // PATH 'EWPXYRDL': extension scheme 5 is flush at both ends.
    let mut first = vec![22, 0xFB];
    uint(&mut first, 1);
    uint(&mut first, 0);
    uint(&mut first, 3);
    uint(&mut first, 5);
    first.extend(point_list(1000));
    sint(&mut first, 0);
    sint(&mut first, 0);
    let mut rec = cell("TOP");
    rec.extend(first);
    rec.extend(repeated(&[22, 0x00], 60_000));
    assert!(too_large(parse_with(
        &rec,
        ReadOptions::default().max_model_bytes
    )));
}

#[test]
fn repetition_reuse_is_bounded() {
    // RECTANGLE 'SWHXYRDL' with an explicit repetition of type 4 (10,000 offsets), then record
    // after record that reuses it with repetition type 0.
    let mut first = vec![20, 0x7F];
    uint(&mut first, 1);
    uint(&mut first, 0);
    uint(&mut first, 5);
    uint(&mut first, 5);
    sint(&mut first, 0);
    sint(&mut first, 0);
    uint(&mut first, 4);
    uint(&mut first, 9_998);
    for _ in 0..9_999 {
        uint(&mut first, 1);
    }
    let mut rec = cell("TOP");
    rec.extend(first);
    rec.extend(repeated(&[20, 0x04, 0], 20_000));
    assert!(too_large(parse_with(
        &rec,
        ReadOptions::default().max_model_bytes
    )));
}

#[test]
fn property_value_list_reuse_is_bounded() {
    // PROPERTY 'UUUUVCNS' with one 64 KB b-string value, then single-byte PROPERTY 29 records.
    let mut first = vec![28, 0x14];
    astring(&mut first, "P");
    uint(&mut first, 11);
    bstring(&mut first, &vec![7u8; 64 << 10]);
    let mut rec = cell("TOP");
    rec.extend(first);
    rec.extend(repeated(&[29], 5_000));
    assert!(too_large(parse_with(&rec, 100 << 20)));
}

#[test]
fn inline_name_reuse_is_bounded() {
    // PLACEMENT 'CNXYRAAF' with a 60 KB cell name in place, then records that reuse it.
    let mut first = vec![17, 0xB0];
    astring(&mut first, &"N".repeat(60 << 10));
    sint(&mut first, 0);
    sint(&mut first, 0);
    let mut rec = cell("TOP");
    rec.extend(first);
    rec.extend(repeated(&[17, 0x00], 4_000));
    assert!(too_large(parse_with(&rec, 100 << 20)));
}

#[test]
fn name_reference_resolution_is_bounded() {
    // One 60 KB CELLNAME, then placements that each refer to it by number.
    let mut rec = cellname(&"N".repeat(60 << 10));
    rec.extend(cell("TOP"));
    rec.extend(repeated(&[17, 0xC0, 0], 4_000));
    assert!(too_large(parse_with(&rec, 100 << 20)));
}

#[test]
fn property_string_resolution_is_bounded() {
    // One 60 KB PROPSTRING, one property that refers to it, then PROPERTY 29 repeats of it.
    let mut rec = vec![9];
    bstring(&mut rec, &vec![b'x'; 60 << 10]);
    rec.extend(cell("TOP"));
    rec.extend([28, 0x14]);
    let mut name = Vec::new();
    astring(&mut name, "P");
    rec.extend(name);
    uint(&mut rec, 14);
    uint(&mut rec, 0);
    rec.extend(repeated(&[29], 4_000));
    assert!(too_large(parse_with(&rec, 100 << 20)));
}

#[test]
fn ordinary_reuse_stays_within_the_default_budget() {
    // A modest file that reuses a 10-vertex list 100 times is untouched by the budget.
    let mut rec = cell("TOP");
    rec.extend(polygon_first(8));
    rec.extend(repeated(&POLYGON_REUSE, 100));
    let lib = parse_with(&rec, ReadOptions::default().max_model_bytes).unwrap();
    assert_eq!(lib.cells[0].elements.len(), 101);
}

#[test]
fn the_budget_is_shared_across_cells() {
    // A reset at each CELL clears the modal variables but not the budget: each further cell
    // with a placement of a 1000-byte name costs at least 1000 bytes more.
    let build = |cells: usize| {
        let mut rec = cellname(&"N".repeat(1000));
        for i in 0..cells {
            rec.extend(cell(&format!("C{i}")));
            rec.extend([17, 0xC0, 0]);
        }
        rec
    };
    let (m10, m11) = (min_limit(&build(10)), min_limit(&build(11)));
    assert!(m11 - m10 >= 1000);
    assert!(too_large(parse_with(&build(11), m10)));
}

#[test]
fn the_error_names_the_record_that_tripped_the_budget() {
    // Ten reuses fit exactly; the eleventh is at a known offset.
    let limit = min_limit(&polygon_with_reuses(100, 10));
    let head = cell("TOP");
    let first = polygon_first(100);
    let start_len = start("1.0", 1000, Some(&[(0, 0); 6])).len();
    let eleventh = (MAGIC.len() + start_len + head.len() + first.len() + 10 * 2) as u64;
    match parse_with(&polygon_with_reuses(100, 11), limit) {
        Err(OasisError::ModelTooLarge { offset, limit: l }) => {
            assert_eq!(offset, eleventh);
            assert_eq!(l, limit);
        }
        other => panic!("expected ModelTooLarge, got {other:?}"),
    }
}

/// A placement-heavy library like a chip top cell: many placements of cells with long names.
fn placement_heavy(count: usize, name_len: usize) -> OasisLibrary {
    let names: Vec<String> = (0..4)
        .map(|k| format!("{k}{}", "N".repeat(name_len - 1)))
        .collect();
    let elements = (0..count)
        .map(|i| {
            Element::Placement(Placement {
                cell: NameRef::Name(names[i % 4].clone()),
                at: Point::new((i % 1000) as i64 * 10, (i / 1000) as i64 * 10),
                flip: false,
                magnification: 1.0,
                angle_deg: 0.0,
                repetition: None,
                properties: vec![],
            })
        })
        .collect();
    OasisLibrary {
        version: "1.0".into(),
        unit: 1000.0,
        cells: vec![Cell {
            name: "TOP".into(),
            elements,
            properties: vec![],
            name_properties: vec![],
        }],
        layer_names: vec![],
        properties: vec![],
        name_table_properties: vec![],
        table_offsets: None,
        was_gzipped: false,
    }
}

#[test]
fn a_placement_heavy_file_parses_with_the_default_budget() {
    // Every placement refers to a 100-byte cell name by number, so resolving them charges
    // 1.4M x 100 bytes = 140 MB, more than the old flat 128 MiB limit, from a file of a few MB.
    let (count, name_len) = (1_400_000usize, 100usize);
    assert!((count * name_len) as u64 > 128 << 20);
    let lib = placement_heavy(count, name_len);
    let opts = WriteOptions {
        names: NameMode::ImplicitNumbers,
        strict: false,
        cblocks: false,
        validation: Validation::Crc32,
        table_offsets_in_end: false,
        use_modal: true,
    };
    let mut bytes = Vec::new();
    write_oasis(&lib, &opts, &mut bytes).unwrap();
    assert!(
        (count * name_len) as u64 <= 64 * bytes.len() as u64,
        "file is {} bytes",
        bytes.len()
    );
    let parsed = parse_oasis(&bytes, &ReadOptions::default()).unwrap();
    assert_eq!(parsed.cells[0].elements.len(), count);
}

/// One 1000-point polygon, then `blocks` CBLOCKs that each inflate to 1 MiB: PAD records, then
/// 2000 two-byte reuses (32 MB of copies). Deflate shrinks a block to about 1 KB.
fn cblock_reuse_file(blocks: usize) -> Vec<u8> {
    let mut rec = cell("TOP");
    rec.extend(polygon_first(1000));
    let mut inner = vec![0u8; (1 << 20) - 2 * 2000];
    inner.extend(repeated(&POLYGON_REUSE, 2000));
    let chunk = cblock(&inner);
    for _ in 0..blocks {
        rec.extend(&chunk);
    }
    file(&rec, Scheme::Crc32)
}

#[test]
fn the_allowance_follows_the_raw_size_not_the_inflated_size_of_cblocks() {
    // 40 CBLOCKs cost a few tens of KB but inflate to 40 MiB, and each reuse copies 16 KB.
    let bytes = cblock_reuse_file(40);
    assert!(bytes.len() < 100_000, "file is {} bytes", bytes.len());
    let r = parse_oasis(&bytes, &ReadOptions::default());
    assert!(too_large(r));
}

#[test]
fn the_allowance_follows_the_raw_size_of_a_gzip_wrapper() {
    let inner = cblock_reuse_file(40);
    let bytes = gzip(&inner);
    assert!(bytes.len() < 10_000, "file is {} bytes", bytes.len());
    let r = parse_oasis(&bytes, &ReadOptions::default());
    assert!(too_large(r));
}
