// SPDX-License-Identifier: MIT OR Apache-2.0
//! CBLOCKs are inflated through a bounded window (`ReadOptions::max_record_bytes`), not whole.
mod common;

use common::*;
use rectilis_geom::Point;
use rectilis_oasis::{
    Body, Cell, Element, ModalState, NameMode, NameRef, OasisError, OasisLibrary, PropValue,
    ReadOptions, RecordReader, Rectangle, Validation, WriteOptions, parse_oasis, read_element,
    write_oasis,
};

const MIB: usize = 1 << 20;

fn windowed(max_record_bytes: u64) -> ReadOptions {
    ReadOptions {
        max_record_bytes,
        max_model_bytes: 1 << 30,
        ..ReadOptions::default()
    }
}

/// One RECTANGLE with every field present (nine bytes or so), at x = `i`.
fn rect_record(i: i64) -> Vec<u8> {
    let mut out = vec![20, 0x7B];
    uint(&mut out, 1 + (i as u64 % 5));
    uint(&mut out, 0);
    uint(&mut out, 10);
    uint(&mut out, 20);
    sint(&mut out, i);
    sint(&mut out, (i * 7) % 1000);
    out
}

/// A cell of rectangles that inflates to at least `bytes`, in one CBLOCK. Returns the file and
/// the number of rectangles.
fn rect_file(bytes: usize) -> (Vec<u8>, usize) {
    let mut inner = Vec::new();
    let mut n = 0;
    while inner.len() < bytes {
        inner.extend(rect_record(n as i64));
        n += 1;
    }
    let mut recs = cell("TOP");
    recs.extend(cblock(&inner));
    (file(&recs, Scheme::Crc32), n)
}

/// Walks every record of `bytes` the way `parse_oasis` does, retrying a truncated element after
/// `grow`. Returns the element count and the peak window.
fn walk(bytes: &[u8], opts: ReadOptions) -> Result<(usize, usize), OasisError> {
    let (mut r, _) = RecordReader::new(bytes, opts)?;
    let mut modal = ModalState::with_options(&opts, bytes.len() as u64);
    let mut count = 0;
    loop {
        let (id, offset, is_element) = match r.next()? {
            None => break,
            Some(rec) => (rec.id, rec.offset, matches!(rec.body, Body::Element { .. })),
        };
        if !is_element {
            if id == 13 || id == 14 {
                modal.reset();
            }
            continue;
        }
        let snapshot = modal.clone();
        let consumed = loop {
            let mut cur = r.element_cursor()?;
            match read_element(id, offset, &mut cur, &mut modal) {
                Ok(_) => break cur.pos(),
                Err(OasisError::Truncated { .. }) if r.grow()? => modal = snapshot.clone(),
                Err(e) => return Err(e),
            }
        };
        r.finish_element(consumed)?;
        count += 1;
    }
    Ok((count, r.peak_window()))
}

#[test]
fn cblock_of_many_small_records_streams() {
    let (bytes, n) = rect_file(3 * MIB);
    let opts = windowed(MIB as u64);
    let lib = parse_oasis(&bytes, &opts).unwrap();
    assert_eq!(lib.cells.len(), 1);
    assert_eq!(lib.cells[0].elements.len(), n);
    let (count, peak) = walk(&bytes, opts).unwrap();
    assert_eq!(count, n);
    assert!(peak <= 2 * MIB, "peak window {peak}");
    assert!(peak > 0);
    // The same file parses identically with the default limit.
    assert_eq!(lib, parse_oasis(&bytes, &windowed(256 << 20)).unwrap());
}

/// A POLYGON with its own layer, datatype, position and a point list of `n` deltas.
fn polygon(n: u64, at: (i64, i64), seed: &mut u64) -> Vec<u8> {
    let mut out = vec![21, 0x3B];
    uint(&mut out, 2);
    uint(&mut out, 0);
    uint(&mut out, 0);
    uint(&mut out, n);
    for _ in 0..n {
        *seed = seed
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        sint(&mut out, ((*seed >> 33) % 201) as i64 - 100);
    }
    sint(&mut out, at.0);
    sint(&mut out, at.1);
    out
}

#[test]
fn record_larger_than_window_is_error() {
    let mut recs = cell("TOP");
    let mut seed = 1;
    recs.extend(cblock(&polygon(2 * MIB as u64, (0, 0), &mut seed)));
    let bytes = file(&recs, Scheme::Crc32);
    let r = parse_oasis(&bytes, &windowed(MIB as u64));
    assert!(
        matches!(r, Err(OasisError::RecordTooLarge { limit, .. }) if limit == MIB as u64),
        "{r:?}"
    );
    // With room for it, the same file parses.
    assert!(parse_oasis(&bytes, &windowed(4 * MIB as u64)).is_ok());
}

/// One element record of each kind that carries a position, with a repetition after the
/// position, so that a window boundary inside the repetition fails after the modal position has
/// moved (in relative mode it moves again if the record is decoded twice).
fn positioned_record(kind: &str, i: usize) -> Vec<u8> {
    let (x, y) = (11 + (i as i64 % 3), 7 - (i as i64 % 2));
    let mut rec = Vec::new();
    match kind {
        "placement" => {
            rec.extend([17, 0xB8]); // C, X, Y, R; the cell named in place
            astring(&mut rec, "A");
        }
        "text" => {
            rec.extend([19, 0x5F]); // C, X, Y, R, T, L; the string in place
            astring(&mut rec, "t");
            uint(&mut rec, 1);
            uint(&mut rec, 0);
        }
        "rectangle" => {
            rec.extend([20, 0x7F]);
            for v in [1, 0, 30, 40] {
                uint(&mut rec, v);
            }
        }
        "polygon" => {
            rec.extend([21, 0x3F]);
            for v in [1, 0, 0, 4] {
                uint(&mut rec, v);
            }
            for d in [5i64, -3, -5, 3] {
                sint(&mut rec, d);
            }
        }
        "path" => {
            rec.extend([22, 0xFF]);
            for v in [1, 0, 5, 5, 0, 4] {
                uint(&mut rec, v);
            }
            for d in [20i64, -10, -20, 10] {
                sint(&mut rec, d);
            }
        }
        "trapezoid" => {
            rec.extend([23, 0x7F]);
            for v in [1, 0, 100, 100] {
                uint(&mut rec, v);
            }
            sint(&mut rec, 0);
            sint(&mut rec, 0);
        }
        "ctrapezoid" => {
            rec.extend([26, 0xFF]);
            for v in [1, 0, 0, 100, 100] {
                uint(&mut rec, v);
            }
        }
        "circle" => {
            rec.extend([27, 0x3F]);
            for v in [1, 0, 25] {
                uint(&mut rec, v);
            }
        }
        "xgeometry" => {
            rec.extend([33, 0x1F]);
            for v in [3, 1, 0] {
                uint(&mut rec, v);
            }
            bstring(&mut rec, b"xyz");
        }
        _ => unreachable!(),
    }
    sint(&mut rec, x);
    sint(&mut rec, y);
    rep_line_x(&mut rec, 3 + (i as u64 % 4), 100);
    rec
}

const KINDS: [&str; 9] = [
    "placement",
    "text",
    "rectangle",
    "polygon",
    "path",
    "trapezoid",
    "ctrapezoid",
    "circle",
    "xgeometry",
];

/// A cell of `count` records of `kind` in relative mode, in one CBLOCK.
fn relative_records(kind: &str, count: usize) -> Vec<u8> {
    let mut inner = vec![16]; // XYRELATIVE (§21)
    for i in 0..count {
        inner.extend(positioned_record(kind, i));
    }
    let mut recs = cell("TOP");
    recs.extend(cblock(&inner));
    recs
}

#[test]
fn every_window_boundary_inside_a_record_restores_modal_state() {
    for kind in KINDS {
        let bytes = file(&relative_records(kind, 300), Scheme::Crc32);
        let whole = parse_oasis(&bytes, &windowed(256 << 20)).unwrap();
        assert_eq!(whole.cells[0].elements.len(), 300, "{kind}");
        // Windows barely larger than a record put a boundary at every offset in some record.
        for window in 32..=96 {
            let streamed = parse_oasis(&bytes, &windowed(window)).unwrap();
            assert_eq!(streamed, whole, "{kind}, window {window}");
        }
    }
}

#[test]
fn a_non_element_record_larger_than_the_window_grows_it() {
    // PROPERTY (28) with a 300-byte a-string value, after a rectangle.
    let mut inner = rect_record(0);
    inner.extend([28, 0x14]); // one value, name in place
    astring(&mut inner, "P");
    uint(&mut inner, 10); // a-string
    astring(&mut inner, &"v".repeat(300));
    inner.extend(rect_record(1));
    let mut recs = cell("TOP");
    recs.extend(cblock(&inner));
    let bytes = file(&recs, Scheme::Crc32);
    let whole = parse_oasis(&bytes, &windowed(256 << 20)).unwrap();
    for window in [320, 400, 1000] {
        assert_eq!(parse_oasis(&bytes, &windowed(window)).unwrap(), whole);
    }
    assert!(matches!(
        parse_oasis(&bytes, &windowed(200)),
        Err(OasisError::RecordTooLarge { limit: 200, .. })
    ));
}

#[test]
fn one_large_polygon_then_many_rectangles_parses_in_linear_time() {
    // The modal state holds a 100,000-point list for the rest of the CBLOCK; saving it per
    // element once made this take minutes.
    let mut seed = 3;
    let mut inner = polygon(100_000, (0, 0), &mut seed);
    for i in 0..300_000 {
        inner.extend(rect_record(i));
    }
    let mut recs = cell("TOP");
    recs.extend(cblock(&inner));
    let bytes = file(&recs, Scheme::Crc32);
    let started = std::time::Instant::now();
    let lib = parse_oasis(&bytes, &windowed(256 << 20)).unwrap();
    assert_eq!(lib.cells[0].elements.len(), 300_001);
    assert!(
        started.elapsed() < std::time::Duration::from_secs(20),
        "took {:?}",
        started.elapsed()
    );
}

/// A cell of `count` polygons in relative mode, in one CBLOCK; also the inflated size.
fn relative_polygons(count: usize) -> (Vec<u8>, usize) {
    let mut inner = vec![16]; // XYRELATIVE (§21)
    let mut seed = 7;
    for i in 0..count {
        inner.extend(polygon(900, (13 + (i as i64 % 5), 3), &mut seed));
    }
    let mut recs = cell("TOP");
    recs.extend(cblock(&inner));
    (recs, inner.len())
}

#[test]
fn relative_polygon_straddling_a_refill_matches_whole_parse() {
    let (recs, inflated) = relative_polygons(2000);
    let bytes = file(&recs, Scheme::Crc32);
    assert!(inflated > 2 * MIB, "inflates past two windows");
    let streamed = parse_oasis(&bytes, &windowed(MIB as u64)).unwrap();
    let whole = parse_oasis(&bytes, &windowed(256 << 20)).unwrap();
    assert_eq!(streamed.cells[0].elements.len(), 2000);
    assert_eq!(streamed, whole);
}

#[test]
fn gzip_wrapped_cblock_file_streams() {
    let (recs, _) = relative_polygons(2000);
    let bytes = file(&recs, Scheme::Crc32);
    let zipped = gzip(&bytes);
    let opts = windowed(MIB as u64);
    let from_gzip = parse_oasis(&zipped, &opts).unwrap();
    assert!(from_gzip.was_gzipped);
    let mut plain = parse_oasis(&bytes, &opts).unwrap();
    plain.was_gzipped = true;
    assert_eq!(from_gzip, plain);
}

#[test]
fn declared_size_checks_still_apply() {
    let recs = cblock_raw(0, 1 << 30, &[0u8; 20]);
    let bytes = file(&recs, Scheme::None);
    assert!(matches!(
        parse_oasis(&bytes, &windowed(MIB as u64)),
        Err(OasisError::CblockTooLarge { declared, .. }) if declared == 1 << 30
    ));
    // A CBLOCK that inflates to something other than its declared size is still an error, even
    // when the mismatch lies beyond the first window.
    let mut inner = rect_record(0);
    inner.extend([20u8, 0x00].repeat(2 * MIB));
    let mut recs = cell("TOP");
    let cblock_at =
        (MAGIC.len() + start("1.0", 1000, Some(&[(0, 0); 6])).len() + recs.len()) as u64;
    recs.extend(cblock_raw(0, inner.len() as u64 + 5, &deflate(&inner)));
    let bytes = file(&recs, Scheme::None);
    let opts = ReadOptions {
        inflate_base: 1 << 30,
        ..windowed(MIB as u64)
    };
    assert!(
        matches!(
            parse_oasis(&bytes, &opts),
            Err(OasisError::CblockLength { offset, .. }) if offset == cblock_at
        ),
        "{:?}",
        parse_oasis(&bytes, &opts)
    );
}

fn strict_library() -> OasisLibrary {
    let rect = |layer| {
        Element::Rectangle(Rectangle {
            layer,
            datatype: 0,
            at: Point::new(0, 0),
            width: 10,
            height: 10,
            repetition: None,
            properties: vec![],
        })
    };
    let cell = |name: &str, layer| Cell {
        name: name.to_string(),
        elements: vec![rect(layer)],
        properties: vec![],
        name_properties: vec![],
    };
    OasisLibrary {
        version: "1.0".to_string(),
        unit: 1000.0,
        cells: vec![cell("A", 1), cell("B", 2), cell("C", 3)],
        layer_names: vec![],
        properties: vec![],
        name_table_properties: vec![],
        table_offsets: None,
        was_gzipped: false,
    }
}

fn strict_bytes() -> (Vec<u8>, OasisLibrary) {
    let options = WriteOptions {
        names: NameMode::ExplicitNumbers,
        strict: true,
        cblocks: false,
        validation: Validation::Crc32,
        table_offsets_in_end: false,
        use_modal: false,
    };
    let mut bytes = Vec::new();
    write_oasis(&strict_library(), &options, &mut bytes).unwrap();
    let lib = parse_oasis(&bytes, &ReadOptions::default()).unwrap();
    (bytes, lib)
}

fn cell_offset(lib: &OasisLibrary, name: &str) -> u64 {
    let cell = lib.cells.iter().find(|c| c.name == name).unwrap();
    cell.name_properties
        .iter()
        .find_map(|p| match (&p.name, p.values.as_slice()) {
            (NameRef::Name(n), [PropValue::UInt(v)]) if n == "S_CELL_OFFSET" => Some(*v),
            _ => None,
        })
        .expect("strict files carry S_CELL_OFFSET")
}

#[test]
fn reader_at_cell_offset_reads_that_cell() {
    let (bytes, lib) = strict_bytes();
    for name in ["A", "B", "C"] {
        let offset = cell_offset(&lib, name);
        let mut r = RecordReader::at(&bytes, offset, ReadOptions::default()).unwrap();
        let rec = r.next().unwrap().unwrap();
        assert!(rec.id == 13 || rec.id == 14, "{name}: id {}", rec.id);
        assert_eq!(rec.offset, offset);
    }
}

#[test]
fn reader_at_reads_the_cell_then_its_elements() {
    let (bytes, lib) = strict_bytes();
    let offset = cell_offset(&lib, "B");
    let mut r = RecordReader::at(&bytes, offset, ReadOptions::default()).unwrap();
    let mut ids = Vec::new();
    while let Some(rec) = r.next().unwrap() {
        let (id, consumed) = match rec.body {
            Body::Element { mut cursor } => {
                let mut modal = ModalState::new();
                read_element(rec.id, rec.offset, &mut cursor, &mut modal).unwrap();
                (rec.id, Some(cursor.pos()))
            }
            _ => (rec.id, None),
        };
        ids.push(id);
        if let Some(c) = consumed {
            r.finish_element(c).unwrap();
        }
        if ids.len() == 2 {
            break;
        }
    }
    assert!(ids[0] == 13 || ids[0] == 14);
    assert_eq!(ids[1], 20);
}

#[test]
fn reader_at_rejects_bad_offsets() {
    let (bytes, _) = strict_bytes();
    let o = ReadOptions::default;
    for offset in [bytes.len() as u64, bytes.len() as u64 + 100, 0, 5] {
        assert!(
            matches!(
                RecordReader::at(&bytes, offset, o()),
                Err(OasisError::InvalidValue { .. })
            ),
            "offset {offset}"
        );
    }
    assert!(matches!(
        RecordReader::at(&gzip(&bytes), 20, o()),
        Err(OasisError::InvalidValue { .. })
    ));
}

#[test]
fn peek_does_not_consume() {
    let mut recs = cell("TOP");
    let mut inner = rect_record(1);
    inner.extend(rect_record(2));
    recs.extend(cblock(&inner));
    recs.push(0); // PAD
    recs.extend(cell("TWO"));
    let bytes = file(&recs, Scheme::Crc32);
    let (mut r, _) = RecordReader::new(&bytes, ReadOptions::default()).unwrap();

    for expected in [14, 20, 20, 14] {
        assert_eq!(r.peek_id().unwrap(), Some(expected));
        assert_eq!(r.peek_id().unwrap(), Some(expected));
        let rec = r.next().unwrap().unwrap();
        assert_eq!(rec.id, expected);
        if let Body::Element { mut cursor } = rec.body {
            let mut modal = ModalState::new();
            read_element(rec.id, rec.offset, &mut cursor, &mut modal).unwrap();
            let consumed = cursor.pos();
            r.finish_element(consumed).unwrap();
        }
    }
    assert_eq!(r.peek_id().unwrap(), None);
    assert!(r.next().unwrap().is_none());
    assert_eq!(r.peek_id().unwrap(), None);
}
