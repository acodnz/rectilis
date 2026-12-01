// SPDX-License-Identifier: MIT OR Apache-2.0
mod common;

use common::*;
use rectilis_oasis::{
    Body, CellRef, Interval, OasisError, PropNameField, ReadOptions, RecordReader, read_start,
};

/// Reads every record, returning (id, offset) pairs and the reader's final state.
fn drain(bytes: &[u8], opts: ReadOptions) -> Result<Vec<(u64, u64)>, OasisError> {
    let (mut reader, _) = RecordReader::new(bytes, opts)?;
    let mut out = Vec::new();
    while let Some(rec) = reader.next()? {
        out.push((rec.id, rec.offset));
    }
    Ok(out)
}

fn opts() -> ReadOptions {
    ReadOptions::default()
}

#[test]
fn default_options() {
    let o = ReadOptions::default();
    assert_eq!(o.max_inflated_bytes, 8 << 30);
    assert!(o.verify_validation);
}

#[test]
fn magic_and_start_minimal_file() {
    let bytes = file(&[], Scheme::None);
    let (_, info) = RecordReader::new(&bytes, opts()).unwrap();
    assert_eq!(info.version, "1.0");
    assert_eq!(info.unit, 1000.0);
    assert!(!info.was_gzipped);
    let t = info.table_offsets.expect("offsets are in START");
    assert_eq!(t.cellname, (false, 0));
    assert_eq!(read_start(&bytes).unwrap().unit, 1000.0);
    assert!(drain(&bytes, opts()).unwrap().is_empty());
}

#[test]
fn start_table_offsets_are_read() {
    let offsets = [(1, 100), (0, 0), (1, 300), (0, 0), (0, 0), (1, 600)];
    let mut body = start("1.0", 2000, Some(&offsets));
    let end = end(&body, Scheme::None, None);
    body.extend_from_slice(&end);
    let mut bytes = MAGIC.to_vec();
    bytes.extend_from_slice(&body);
    let info = read_start(&bytes).unwrap();
    let t = info.table_offsets.unwrap();
    assert_eq!(t.cellname, (true, 100));
    assert_eq!(t.propname, (true, 300));
    assert_eq!(t.xname, (true, 600));
}

#[test]
fn end_table_offsets_are_kept_when_start_flag_is_one() {
    let offsets = [(1, 7), (0, 0), (0, 0), (0, 0), (0, 0), (0, 0)];
    let mut body = start("1.0", 1000, None);
    let end = end(&body, Scheme::Crc32, Some(&offsets));
    body.extend_from_slice(&end);
    let mut bytes = MAGIC.to_vec();
    bytes.extend_from_slice(&body);
    let (mut reader, info) = RecordReader::new(&bytes, opts()).unwrap();
    assert!(info.table_offsets.is_none());
    assert!(info.offsets_in_end);
    assert!(reader.table_offsets().is_none());
    assert!(reader.next().unwrap().is_none());
    assert_eq!(reader.table_offsets().unwrap().cellname, (true, 7));
}

#[test]
fn bad_magic() {
    let mut bytes = file(&[], Scheme::None);
    bytes[3] = b'X';
    assert!(matches!(
        RecordReader::new(&bytes, opts()),
        Err(OasisError::BadMagic)
    ));
    assert!(matches!(
        RecordReader::new(b"%SEMI", opts()),
        Err(OasisError::BadMagic)
    ));
    assert!(matches!(read_start(b""), Err(OasisError::BadMagic)));
}

#[test]
fn start_must_come_first_and_be_valid() {
    // PAD before START is fatal (§12.3).
    let mut bytes = MAGIC.to_vec();
    bytes.push(0);
    bytes.extend_from_slice(&start("1.0", 1000, Some(&[(0, 0); 6])));
    assert!(matches!(
        RecordReader::new(&bytes, opts()),
        Err(OasisError::InvalidValue { offset: 13, .. })
    ));
    // Wrong version, zero unit (§13.10).
    for (version, unit) in [("2.0", 1000), ("1.0", 0)] {
        let mut bytes = MAGIC.to_vec();
        bytes.extend_from_slice(&start(version, unit, Some(&[(0, 0); 6])));
        assert!(matches!(
            RecordReader::new(&bytes, opts()),
            Err(OasisError::InvalidValue { .. })
        ));
    }
}

#[test]
fn missing_end_is_truncated() {
    let mut bytes = file(&cellname("A"), Scheme::None);
    bytes.truncate(bytes.len() - 256);
    let (mut reader, _) = RecordReader::new(&bytes, opts()).unwrap();
    assert!(reader.next().unwrap().is_some());
    assert!(matches!(
        reader.next(),
        Err(OasisError::Truncated { offset }) if offset == bytes.len() as u64
    ));
}

#[test]
fn trailing_bytes_after_end_is_error() {
    let mut bytes = file(&[], Scheme::None);
    let end_at = bytes.len() as u64;
    bytes.push(0);
    assert!(matches!(
        drain(&bytes, opts()),
        Err(OasisError::InvalidValue { offset, .. }) if offset == end_at
    ));
}

fn raw_end_with_padding(pad_len: usize) -> Vec<u8> {
    let mut body = start("1.0", 1000, Some(&[(0, 0); 6]));
    body.push(2);
    bstring(&mut body, &vec![0u8; pad_len]);
    body.push(0);
    let mut bytes = MAGIC.to_vec();
    bytes.extend_from_slice(&body);
    bytes
}

#[test]
fn end_record_is_256_bytes() {
    // 1 id byte + 2 length bytes + 252 padding + 1 scheme byte = 256.
    assert!(
        drain(&raw_end_with_padding(252), opts())
            .unwrap()
            .is_empty()
    );
    for pad in [251, 253] {
        assert!(
            matches!(
                drain(&raw_end_with_padding(pad), opts()),
                Err(OasisError::InvalidValue { .. } | OasisError::Truncated { .. })
            ),
            "padding {pad}"
        );
    }
}

#[test]
fn crc32_validation_ok_and_bad() {
    let ok = file(&cellname("A"), Scheme::Crc32);
    assert_eq!(drain(&ok, opts()).unwrap().len(), 1);
    let mut bad = ok.clone();
    let last = bad.len() - 1;
    bad[last] ^= 1;
    assert!(matches!(
        drain(&bad, opts()),
        Err(OasisError::Validation { .. })
    ));
    // A change in the covered range is caught too.
    let mut bad = ok.clone();
    bad[17] ^= 1;
    assert!(drain(&bad, opts()).is_err());
    // Verification can be switched off.
    let mut o = opts();
    o.verify_validation = false;
    let mut bad = ok;
    let last = bad.len() - 1;
    bad[last] ^= 1;
    assert_eq!(drain(&bad, o).unwrap().len(), 1);
}

#[test]
fn checksum32_validation_ok_and_bad() {
    let ok = file(&cellname("A"), Scheme::Checksum32);
    assert_eq!(drain(&ok, opts()).unwrap().len(), 1);
    let mut bad = ok;
    let n = bad.len();
    bad[n - 4] ^= 1;
    assert!(matches!(
        drain(&bad, opts()),
        Err(OasisError::Validation { .. })
    ));
}

/// gdstk 1.0.2, a third-party writer, computes both signatures from the first byte of the file
/// (the magic string included) rather than from START (§14.4.2, §14.5.1; the draft's own sample
/// program in A1-1 also reads the whole file). The reader accepts either extent.
#[test]
fn validation_signature_may_cover_the_magic_string() {
    for scheme in [Scheme::Crc32, Scheme::Checksum32] {
        let mut bytes = file(&cellname("A"), scheme);
        let n = bytes.len();
        let covered = &bytes[..n - 4];
        let sig = match scheme {
            Scheme::Crc32 => crc32fast::hash(covered),
            _ => covered
                .iter()
                .fold(0u32, |a, &b| a.wrapping_add(u32::from(b))),
        };
        bytes[n - 4..].copy_from_slice(&sig.to_le_bytes());
        assert_eq!(drain(&bytes, opts()).unwrap().len(), 1);
        // A signature of neither extent is still rejected.
        bytes[n - 4] ^= 1;
        assert!(matches!(
            drain(&bytes, opts()),
            Err(OasisError::Validation { .. })
        ));
    }
}

/// The signature is kept up as the file is read rather than taken over the whole file at END, so
/// it is checked here over a file of many steps of the running signature: a change far from both
/// ends is still caught under either scheme and either extent.
#[test]
fn validation_covers_a_long_file() {
    let records: Vec<u8> = (0..40_000)
        .flat_map(|i| cellname(&format!("C{i:06}")))
        .collect();
    for scheme in [Scheme::Crc32, Scheme::Checksum32] {
        let crc = matches!(scheme, Scheme::Crc32);
        let ok = file(&records, scheme);
        assert!(ok.len() > 300 << 10);
        let mut from_magic = ok.clone();
        let n = ok.len();
        let covered = &from_magic[..n - 4];
        let sig = if crc {
            crc32fast::hash(covered)
        } else {
            covered
                .iter()
                .fold(0u32, |a, &b| a.wrapping_add(u32::from(b)))
        };
        from_magic[n - 4..].copy_from_slice(&sig.to_le_bytes());
        for good in [ok, from_magic] {
            assert_eq!(drain(&good, opts()).unwrap().len(), 40_000);
            // One digit of a name in the middle, so the file still parses.
            let mut bad = good;
            let at = bad.len() / 2;
            let at = at + bad[at..].iter().position(|&b| b == b'C').unwrap() + 3;
            bad[at] = if bad[at] == b'9' { b'0' } else { bad[at] + 1 };
            assert!(
                matches!(drain(&bad, opts()), Err(OasisError::Validation { .. })),
                "crc {crc}"
            );
        }
    }
}

#[test]
fn unknown_validation_scheme_is_error() {
    let mut body = start("1.0", 1000, Some(&[(0, 0); 6]));
    let mut end = end(&body, Scheme::None, None);
    let n = end.len();
    end[n - 1] = 3;
    body.extend_from_slice(&end);
    let mut bytes = MAGIC.to_vec();
    bytes.extend_from_slice(&body);
    assert!(matches!(
        drain(&bytes, opts()),
        Err(OasisError::InvalidValue { .. })
    ));
}

#[test]
fn pad_records_are_skipped() {
    let mut recs = vec![0, 0];
    recs.extend(cellname("A"));
    recs.push(0);
    let bytes = file(&recs, Scheme::None);
    let got = drain(&bytes, opts()).unwrap();
    assert_eq!(got.len(), 1);
    assert_eq!(got[0].0, 3);
}

#[test]
fn cblock_yields_inner_records() {
    let mut inner = cellname("TOP");
    inner.push(0);
    inner.extend(cellname("SUB"));
    let mut recs = cellname("FIRST");
    let cblock_at = 13 + start("1.0", 1000, Some(&[(0, 0); 6])).len() + recs.len();
    recs.extend(cblock(&inner));
    recs.extend(cellname("LAST"));
    let bytes = file(&recs, Scheme::Crc32);
    let got = drain(&bytes, opts()).unwrap();
    let ids: Vec<u64> = got.iter().map(|r| r.0).collect();
    assert_eq!(ids, [3, 3, 3, 3]);
    assert_eq!(got[1].1, cblock_at as u64);
    assert_eq!(got[2].1, cblock_at as u64);
    assert_ne!(got[3].1, cblock_at as u64);

    let (mut reader, _) = RecordReader::new(&bytes, opts()).unwrap();
    let mut names = Vec::new();
    while let Some(rec) = reader.next().unwrap() {
        if let Body::CellName { name, number } = rec.body {
            assert_eq!(number, None);
            names.push(name);
        }
    }
    assert_eq!(names, ["FIRST", "TOP", "SUB", "LAST"]);
}

#[test]
fn cblock_record_may_not_span_its_end() {
    // CELLNAME whose string runs past the inflated data.
    let mut inner = vec![3];
    uint(&mut inner, 10);
    inner.extend_from_slice(b"AB");
    let mut recs = cblock(&inner);
    recs.extend(cellname("AFTER-THE-BLOCK"));
    let bytes = file(&recs, Scheme::None);
    let cblock_at = (13 + start("1.0", 1000, Some(&[(0, 0); 6])).len()) as u64;
    assert!(matches!(
        drain(&bytes, opts()),
        Err(OasisError::Truncated { offset }) if offset == cblock_at
    ));
}

#[test]
fn cblock_declared_too_large_is_rejected_before_inflating() {
    let recs = cblock_raw(0, 1 << 30, &[0u8; 20]);
    let bytes = file(&recs, Scheme::None);
    assert!(matches!(
        drain(&bytes, opts()),
        Err(OasisError::CblockTooLarge { declared, .. }) if declared == 1 << 30
    ));
}

#[test]
fn cblock_over_the_remaining_budget_is_rejected() {
    let inner = vec![0u8; 5000];
    let bytes = file(&cblock(&inner), Scheme::None);
    let mut o = opts();
    o.max_inflated_bytes = 4999;
    assert!(matches!(
        drain(&bytes, o),
        Err(OasisError::CblockTooLarge { declared: 5000, .. })
    ));
    o.max_inflated_bytes = 5000;
    assert!(drain(&bytes, o).unwrap().is_empty());
    // The budget is shared across CBLOCKs.
    let mut recs = cblock(&inner);
    recs.extend(cblock(&inner));
    let bytes = file(&recs, Scheme::None);
    assert!(matches!(
        drain(&bytes, o),
        Err(OasisError::CblockTooLarge { .. })
    ));
}

#[test]
fn cblock_length_mismatch() {
    let inner = cellname("A");
    let comp = deflate(&inner);
    for declared in [inner.len() as u64 - 1, inner.len() as u64 + 1] {
        let bytes = file(&cblock_raw(0, declared, &comp), Scheme::None);
        assert!(
            matches!(
                drain(&bytes, opts()),
                Err(OasisError::CblockLength { declared: d, actual, .. })
                    if d == declared && actual == inner.len() as u64
            ),
            "declared {declared}"
        );
    }
}

#[test]
fn cblock_bad_compression_type_and_bad_data() {
    let comp = deflate(&cellname("A"));
    let bytes = file(&cblock_raw(1, 4, &comp), Scheme::None);
    assert!(matches!(
        drain(&bytes, opts()),
        Err(OasisError::InvalidValue { .. })
    ));
    let bytes = file(&cblock_raw(0, 4, &[0xFF; 8]), Scheme::None);
    assert!(drain(&bytes, opts()).is_err());
    // Compressed bytes run past the end of the file.
    let mut recs = cblock_raw(0, 4, &comp);
    recs.truncate(recs.len() - 1);
    let mut body = start("1.0", 1000, Some(&[(0, 0); 6]));
    body.extend_from_slice(&recs);
    let mut bytes = MAGIC.to_vec();
    bytes.extend_from_slice(&body);
    assert!(matches!(
        drain(&bytes, opts()),
        Err(OasisError::Truncated { .. })
    ));
}

#[test]
fn nested_cblock_is_error() {
    let inner = cblock(&cellname("A"));
    let bytes = file(&cblock(&inner), Scheme::None);
    let cblock_at = (13 + start("1.0", 1000, Some(&[(0, 0); 6])).len()) as u64;
    assert!(matches!(
        drain(&bytes, opts()),
        Err(OasisError::NestedCblock { offset }) if offset == cblock_at
    ));
}

#[test]
fn start_end_and_cell_inside_a_cblock_are_errors() {
    for inner in [start("1.0", 1000, Some(&[(0, 0); 6])), vec![2], vec![13, 0]] {
        let bytes = file(&cblock(&inner), Scheme::None);
        assert!(matches!(
            drain(&bytes, opts()),
            Err(OasisError::InvalidValue { .. })
        ));
    }
}

#[test]
fn unknown_record_id() {
    let bytes = file(&[35], Scheme::None);
    let at = (13 + start("1.0", 1000, Some(&[(0, 0); 6])).len()) as u64;
    assert!(matches!(
        drain(&bytes, opts()),
        Err(OasisError::UnknownRecord { offset, id: 35 }) if offset == at
    ));
}

#[test]
fn second_start_is_error() {
    let recs = start("1.0", 1000, Some(&[(0, 0); 6]));
    let bytes = file(&recs, Scheme::None);
    assert!(drain(&bytes, opts()).is_err());
}

#[test]
fn gzip_wrapped_file_is_inflated() {
    let plain = file(&cellname("A"), Scheme::Crc32);
    let zipped = gzip(&plain);
    let (mut reader, info) = RecordReader::new(&zipped, opts()).unwrap();
    assert!(info.was_gzipped);
    assert_eq!(info.unit, 1000.0);
    assert!(reader.next().unwrap().is_some());
    assert!(reader.next().unwrap().is_none());
    // The budget is enforced on the inflated size.
    let mut o = opts();
    o.max_inflated_bytes = plain.len() as u64 - 1;
    assert!(matches!(
        RecordReader::new(&zipped, o),
        Err(OasisError::GzipTooLarge { .. })
    ));
    // Corrupt gzip data.
    let mut bad = zipped.clone();
    let n = bad.len();
    bad[n / 2] ^= 0xFF;
    bad.truncate(n - 8);
    assert!(RecordReader::new(&bad, opts()).is_err());
}

#[test]
fn name_records_decode() {
    let mut recs = Vec::new();
    // CELLNAME with explicit number, TEXTSTRING, PROPNAME, PROPSTRING, XNAME.
    recs.push(4);
    astring(&mut recs, "CELL1");
    uint(&mut recs, 5);
    recs.push(6);
    astring(&mut recs, "hello world");
    uint(&mut recs, 2);
    recs.push(7);
    astring(&mut recs, "PROP");
    recs.push(10);
    bstring(&mut recs, &[0, 1, 2]);
    uint(&mut recs, 9);
    recs.push(31);
    uint(&mut recs, 4);
    bstring(&mut recs, b"x");
    uint(&mut recs, 1);
    // LAYERNAME text, layer interval all, datatype range 3..7.
    recs.push(12);
    astring(&mut recs, "METAL");
    uint(&mut recs, 0);
    uint(&mut recs, 4);
    uint(&mut recs, 3);
    uint(&mut recs, 7);
    // CELL by number, CELL by name, XY modes, XELEMENT.
    recs.extend([13, 5]);
    recs.push(14);
    astring(&mut recs, "NAMED");
    recs.extend([15, 16]);
    recs.push(32);
    uint(&mut recs, 3);
    bstring(&mut recs, b"zz");
    let bytes = file(&recs, Scheme::Crc32);
    let (mut reader, _) = RecordReader::new(&bytes, opts()).unwrap();
    let checks: [fn(&Body) -> bool; 11] = [
        |b| matches!(b, Body::CellName { name, number: Some(5) } if name == "CELL1"),
        |b| matches!(b, Body::TextString { text, number: Some(2) } if text == "hello world"),
        |b| matches!(b, Body::PropName { name, number: None } if name == "PROP"),
        |b| matches!(b, Body::PropString { value, number: Some(9) } if value == &[0, 1, 2]),
        |b| matches!(b, Body::XName { attribute: 4, value, number: Some(1) } if value == b"x"),
        |b| {
            matches!(b, Body::LayerName { name, text: true, layer: Interval::All, datatype: Interval::Range(3, 7) }
            if name == "METAL")
        },
        |b| matches!(b, Body::Cell(CellRef::Number(5))),
        |b| matches!(b, Body::Cell(CellRef::Name(n)) if n == "NAMED"),
        |b| matches!(b, Body::XyAbsolute),
        |b| matches!(b, Body::XyRelative),
        |b| matches!(b, Body::XElement { attribute: 3, data } if data == b"zz"),
    ];
    for check in checks {
        let rec = reader.next().unwrap().unwrap();
        assert!(check(&rec.body), "{:?}", rec);
    }
    assert!(reader.next().unwrap().is_none());
}

#[test]
fn layername_interval_types() {
    let cases: [(&[u64], Interval); 5] = [
        (&[0], Interval::All),
        (&[1, 9], Interval::UpTo(9)),
        (&[2, 9], Interval::From(9)),
        (&[3, 9], Interval::Exact(9)),
        (&[4, 2, 9], Interval::Range(2, 9)),
    ];
    for (ints, expected) in cases {
        let mut recs = vec![11];
        astring(&mut recs, "L");
        for &i in ints {
            uint(&mut recs, i);
        }
        uint(&mut recs, 0);
        let bytes = file(&recs, Scheme::None);
        let (mut reader, _) = RecordReader::new(&bytes, opts()).unwrap();
        let rec = reader.next().unwrap().unwrap();
        assert!(
            matches!(&rec.body, Body::LayerName { text: false, layer, datatype: Interval::All, .. } if *layer == expected)
        );
    }
    let mut recs = vec![11];
    astring(&mut recs, "L");
    uint(&mut recs, 5);
    let bytes = file(&recs, Scheme::None);
    assert!(drain(&bytes, opts()).is_err());
}

#[test]
fn property_records_decode() {
    let mut recs = Vec::new();
    // Name by reference, 2 values (UUUU=2, V=0, C=1, N=1, S=1) -> 0010 0 1 1 1.
    recs.extend([28, 0b0010_0111]);
    uint(&mut recs, 8);
    recs.extend([8, 42]); // type 8: unsigned integer 42
    recs.extend([10, 2, b'h', b'i']); // type 10: a-string
    // Name inline, count in a separate integer (UUUU=15), S=0: 1111 0 1 0 0.
    recs.extend([28, 0b1111_0100]);
    astring(&mut recs, "NAME");
    uint(&mut recs, 1);
    recs.extend([9, 6]); // type 9: signed integer 3
    // Reuse of name and value list: V=1, C=0.
    recs.extend([28, 0b0000_1000]);
    // Record 29.
    recs.push(29);
    let bytes = file(&recs, Scheme::None);
    let (mut reader, _) = RecordReader::new(&bytes, opts()).unwrap();
    let r = reader.next().unwrap().unwrap();
    let Body::Property(p) = r.body else { panic!() };
    assert!(p.standard);
    assert_eq!(p.name, Some(PropNameField::Ref(8)));
    assert_eq!(p.values.unwrap().len(), 2);
    let r = reader.next().unwrap().unwrap();
    let Body::Property(p) = r.body else { panic!() };
    assert!(!p.standard);
    assert_eq!(p.name, Some(PropNameField::Name("NAME".into())));
    assert_eq!(p.values.unwrap().len(), 1);
    let r = reader.next().unwrap().unwrap();
    let Body::Property(p) = r.body else { panic!() };
    assert_eq!(p.name, None);
    assert_eq!(p.values, None);
    let r = reader.next().unwrap().unwrap();
    assert_eq!(r.id, 29);
    assert!(matches!(r.body, Body::PropertyRepeat));
}

#[test]
fn property_value_count_is_bounded_by_the_input() {
    // 2^40 values claimed with no bytes behind them.
    let mut recs = vec![28, 0b1111_0111];
    uint(&mut recs, 1);
    uint(&mut recs, 1 << 40);
    let bytes = file(&recs, Scheme::None);
    assert!(matches!(
        drain(&bytes, opts()),
        Err(OasisError::Truncated { .. })
    ));
}

#[test]
fn element_records_hand_back_a_cursor() {
    // RECTANGLE (20) is decoded by a later layer. The reader positions a cursor on the body and
    // resumes after however many bytes the caller consumed.
    let mut recs = vec![20, 0xAA, 0xBB];
    recs.extend(cellname("AFTER"));
    let bytes = file(&recs, Scheme::None);
    let (mut reader, _) = RecordReader::new(&bytes, opts()).unwrap();
    let consumed = {
        let rec = reader.next().unwrap().unwrap();
        assert_eq!(rec.id, 20);
        let Body::Element { mut cursor } = rec.body else {
            panic!()
        };
        assert_eq!(cursor.u8().unwrap(), 0xAA);
        assert_eq!(cursor.u8().unwrap(), 0xBB);
        cursor.pos()
    };
    // The next record cannot be read until the element body has been consumed.
    assert!(reader.next().is_err());
    reader.finish_element(consumed).unwrap();
    let rec = reader.next().unwrap().unwrap();
    assert!(matches!(rec.body, Body::CellName { ref name, .. } if name == "AFTER"));
}

#[test]
fn element_inside_cblock() {
    let mut inner = vec![21, 7];
    inner.extend(cellname("IN"));
    let bytes = file(&cblock(&inner), Scheme::None);
    let (mut reader, _) = RecordReader::new(&bytes, opts()).unwrap();
    let consumed = {
        let rec = reader.next().unwrap().unwrap();
        let Body::Element { mut cursor } = rec.body else {
            panic!()
        };
        assert_eq!(cursor.u8().unwrap(), 7);
        cursor.pos()
    };
    reader.finish_element(consumed).unwrap();
    assert_eq!(reader.next().unwrap().unwrap().id, 3);
    assert!(reader.next().unwrap().is_none());
}

#[test]
fn finish_element_without_an_element_is_error() {
    let bytes = file(&[], Scheme::None);
    let (mut reader, _) = RecordReader::new(&bytes, opts()).unwrap();
    assert!(reader.finish_element(0).is_err());
}

#[test]
fn finish_element_with_zero_bytes_is_error() {
    // Every element body starts with an info byte, so consuming nothing is a caller bug.
    let bytes = file(&[20, 0], Scheme::None);
    let (mut reader, _) = RecordReader::new(&bytes, opts()).unwrap();
    assert!(matches!(
        reader.next().unwrap().unwrap().body,
        Body::Element { .. }
    ));
    assert!(matches!(
        reader.finish_element(0),
        Err(OasisError::InvalidValue { .. })
    ));
    reader.finish_element(1).unwrap();
    assert!(reader.next().unwrap().is_none());
}

#[test]
fn gzip_with_trailing_bytes_after_the_first_member_is_not_silently_accepted() {
    let plain = file(&cellname("A"), Scheme::Crc32);
    // A second member continuing the data is part of the file (RFC 1952), so a file split over
    // two members reads as the whole.
    let (head, tail) = plain.split_at(plain.len() / 2);
    let mut two = gzip(head);
    two.extend(gzip(tail));
    let (mut reader, info) = RecordReader::new(&two, opts()).unwrap();
    assert!(info.was_gzipped);
    assert!(reader.next().unwrap().is_some());
    assert!(reader.next().unwrap().is_none());
    // Bytes after the member that are not another member are an error, not ignored data.
    let mut junk = gzip(&plain);
    junk.extend([0x42; 12]);
    assert!(RecordReader::new(&junk, opts()).is_err());
    // Zero bytes after the last member are padding.
    let mut padded = gzip(&plain);
    padded.extend([0; 12]);
    assert!(RecordReader::new(&padded, opts()).is_ok());
    // Padding followed by anything non-zero is not.
    padded.push(1);
    assert!(RecordReader::new(&padded, opts()).is_err());
}

#[test]
fn gzip_wrapped_cblock_shares_one_inflation_budget() {
    let inner = vec![0u8; 5000];
    let plain = file(&cblock(&inner), Scheme::None);
    let zipped = gzip(&plain);
    // The wrapper takes plain.len() of the budget and the CBLOCK needs 5000 more.
    let mut o = opts();
    o.max_inflated_bytes = plain.len() as u64 + 4999;
    assert!(matches!(
        drain(&zipped, o),
        Err(OasisError::CblockTooLarge { declared: 5000, .. })
    ));
    o.max_inflated_bytes = plain.len() as u64 + 5000;
    assert!(drain(&zipped, o).unwrap().is_empty());
}

#[test]
fn property_value_list_flag_with_a_count_field_is_an_error() {
    // V = 1 says the value list is reused, so the UUUU count field must be zero.
    let bytes = file(&[28, 0b0001_1000], Scheme::None);
    let at = (13 + start("1.0", 1000, Some(&[(0, 0); 6])).len() + 1) as u64;
    assert!(matches!(
        drain(&bytes, opts()),
        Err(OasisError::InvalidValue { offset, what: "value count with V set" }) if offset == at
    ));
}

#[test]
fn property_name_by_reference_flag_is_ignored_without_an_explicit_name() {
    // C = 0 reuses the last name, so N (bit 1) means nothing and no name bytes follow.
    // UUUU=1, V=0, C=0, N=1, S=0, then one unsigned integer value.
    let recs = vec![28, 0b0001_0010, 8, 5];
    let bytes = file(&recs, Scheme::None);
    let (mut reader, _) = RecordReader::new(&bytes, opts()).unwrap();
    let Body::Property(p) = reader.next().unwrap().unwrap().body else {
        panic!()
    };
    assert_eq!(p.name, None);
    assert_eq!(p.values.unwrap().len(), 1);
    assert!(reader.next().unwrap().is_none());
}

#[test]
fn out_of_range_strictness_and_offset_flags_are_errors() {
    // START with the offset flag 2.
    let mut start_rec = vec![1];
    astring(&mut start_rec, "1.0");
    real_int(&mut start_rec, 1000);
    let flag_at = (13 + start_rec.len()) as u64;
    start_rec.push(2);
    let mut bytes = MAGIC.to_vec();
    bytes.extend(&start_rec);
    assert!(matches!(
        RecordReader::new(&bytes, opts()),
        Err(OasisError::InvalidValue { offset, what: "offset-flag" }) if offset == flag_at
    ));
    // A table strictness flag of 2 in the START table offsets.
    let mut start_rec = vec![1];
    astring(&mut start_rec, "1.0");
    real_int(&mut start_rec, 1000);
    start_rec.push(0);
    let strict_at = (13 + start_rec.len()) as u64;
    start_rec.extend([2, 0]);
    let mut bytes = MAGIC.to_vec();
    bytes.extend(&start_rec);
    assert!(matches!(
        RecordReader::new(&bytes, opts()),
        Err(OasisError::InvalidValue { offset, what: "table strictness flag" }) if offset == strict_at
    ));
}
