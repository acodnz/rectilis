// SPDX-License-Identifier: MIT OR Apache-2.0
use rectilis_geom::Point;
use rectilis_index::IndexError;
use rectilis_index::blocks::{
    BLOCK_SPLIT_RAW, MAX_BLOCK_RAW, MAX_RECORD_DECODED, compress, inflate,
};
use rectilis_index::iblocks::{BlockEncoder, INSTANCES_PER_BLOCK, admit, decode_instances};
use rectilis_index::model::{CellId, Control, Instance, Placement, Rep};
use rectilis_index::varint::{put_svarint, put_uvarint};

fn at(x: i64, y: i64, angle: f64, mag: f64, mirror: bool) -> Placement {
    Placement {
        at: Point::new(x, y),
        mirror_x: mirror,
        angle_deg: angle,
        magnification: mag,
    }
}

fn decode_all(
    b: rectilis_index::iblocks::EncodedBlock,
    cells: u32,
) -> Result<Vec<Instance>, IndexError> {
    let mut out = Vec::new();
    decode_instances(&b.data, b.raw_len, b.crc32, b.count, cells, &mut |i| {
        out.push(i);
        Control::Continue
    })?;
    Ok(out)
}

#[test]
fn instances_round_trip() {
    let list = vec![
        Instance {
            properties: None,
            child: CellId(0),
            placement: at(0, 0, 0.0, 1.0, false),
            rep: None,
            continues: false,
        },
        Instance {
            properties: None,
            child: CellId(3),
            placement: at(-5_000, 77, 90.0, 1.0, true),
            rep: Some(Rep::Grid {
                cols: 1 << 40,
                rows: 3,
                col_step: Point::new(100, -5),
                row_step: Point::new(0, 250),
            }),
            continues: false,
        },
        Instance {
            properties: None,
            child: CellId(2),
            placement: at(i64::MAX / 2, i64::MIN / 2, 30.0, 1.5, false),
            rep: Some(Rep::Explicit(vec![
                Point::new(0, 0),
                Point::new(-7, 9),
                Point::new(i64::MAX / 3, i64::MIN / 3),
            ])),
            continues: false,
        },
        Instance {
            properties: None,
            child: CellId(1),
            placement: at(10, 10, 270.0, 0.5, false),
            rep: None,
            continues: false,
        },
        Instance {
            properties: None,
            child: CellId(1),
            placement: at(i64::MIN, i64::MAX, -90.0, 1.0, true),
            rep: None,
            continues: false,
        },
        Instance {
            properties: None,
            child: CellId(1),
            placement: at(1, 2, 180.0, 2.0, false),
            rep: Some(Rep::Explicit(Vec::new())),
            continues: false,
        },
    ];
    let mut enc = BlockEncoder::new();
    for i in &list {
        assert!(enc.push(i).unwrap());
    }
    assert_eq!(enc.len(), list.len());
    assert_eq!(decode_all(enc.finish(), 4).unwrap(), list);
}

#[test]
fn block_is_full_at_64_instances() {
    let i = Instance {
        properties: None,
        child: CellId(0),
        placement: at(1, 1, 0.0, 1.0, false),
        rep: None,
        continues: false,
    };
    let mut enc = BlockEncoder::new();
    for _ in 0..INSTANCES_PER_BLOCK {
        assert!(enc.push(&i).unwrap());
    }
    assert!(!enc.push(&i).unwrap());
    assert_eq!(enc.len(), INSTANCES_PER_BLOCK);
}

#[test]
fn stop_ends_decoding() {
    let i = Instance {
        properties: None,
        child: CellId(0),
        placement: at(1, 1, 0.0, 1.0, false),
        rep: None,
        continues: false,
    };
    let mut enc = BlockEncoder::new();
    for _ in 0..5 {
        enc.push(&i).unwrap();
    }
    let b = enc.finish();
    let mut n = 0;
    decode_instances(&b.data, b.raw_len, b.crc32, b.count, 1, &mut |_| {
        n += 1;
        Control::Stop
    })
    .unwrap();
    assert_eq!(n, 1);
}

#[test]
fn child_out_of_range_is_corrupt() {
    let mut enc = BlockEncoder::new();
    enc.push(&Instance {
        properties: None,
        child: CellId(7),
        placement: at(0, 0, 0.0, 1.0, false),
        rep: None,
        continues: false,
    })
    .unwrap();
    let b = enc.finish();
    let r = decode_instances(&b.data, b.raw_len, b.crc32, b.count, 7, &mut |_| {
        Control::Continue
    });
    assert!(matches!(r, Err(IndexError::Corrupt { .. })));
}

#[test]
fn bad_crc_and_count_beyond_data_are_corrupt() {
    let mut enc = BlockEncoder::new();
    enc.push(&Instance {
        properties: None,
        child: CellId(0),
        placement: at(0, 0, 0.0, 1.0, false),
        rep: None,
        continues: false,
    })
    .unwrap();
    let b = enc.finish();
    let r = decode_instances(&b.data, b.raw_len, b.crc32 ^ 1, 1, 1, &mut |_| {
        Control::Continue
    });
    assert!(matches!(r, Err(IndexError::Corrupt { .. })));
    let r = decode_instances(&b.data, b.raw_len, b.crc32, u32::MAX, 1, &mut |_| {
        Control::Continue
    });
    assert!(matches!(r, Err(IndexError::Corrupt { .. })));
}

#[test]
fn huge_explicit_repetition_count_is_corrupt_without_allocating() {
    let mut raw = Vec::new();
    put_uvarint(&mut raw, 0);
    raw.push(2 << 1);
    put_svarint(&mut raw, 0);
    put_svarint(&mut raw, 0);
    put_uvarint(&mut raw, u64::MAX >> 1);
    let (data, crc) = compress(&raw);
    assert_eq!(inflate(&data, raw.len() as u32, crc).unwrap(), raw);
    let r = decode_instances(&data, raw.len() as u32, crc, 1, 1, &mut |_| {
        Control::Continue
    });
    assert!(matches!(r, Err(IndexError::Corrupt { .. })));
}

/// Deltas and steps of a few dozen database units take one byte each; wider ones take more.
#[test]
fn encoded_size_is_small() {
    let mut total = 0usize;
    let mut raw_total = 0u64;
    let mut count = 0;
    let mut enc = BlockEncoder::new();
    for n in 0..1_000i64 {
        let i = Instance {
            properties: None,
            child: CellId((n % 17) as u32),
            placement: at(
                n * 20,
                (n % 3) * 10,
                [0.0, 90.0, 180.0, 270.0][(n % 4) as usize],
                1.0,
                n % 2 == 0,
            ),
            rep: Some(Rep::Grid {
                cols: 4,
                rows: 8,
                col_step: Point::new(50, 0),
                row_step: Point::new(0, 60),
            }),
            continues: false,
        };
        if !enc.push(&i).unwrap() {
            let b = std::mem::take(&mut enc).finish();
            raw_total += u64::from(b.raw_len);
            total += b.data.len();
            count += b.count as usize;
            assert!(enc.push(&i).unwrap());
        }
    }
    let b = enc.finish();
    raw_total += u64::from(b.raw_len);
    total += b.data.len();
    count += b.count as usize;
    assert_eq!(count, 1_000);
    assert!(raw_total < 12 * 1_000, "raw {raw_total} bytes");
    assert!(total < 12 * 1_000, "compressed {total} bytes");
}

#[test]
fn admit_decides_on_plain_numbers() {
    // Empty and fits, including an instance larger than BLOCK_SPLIT_RAW.
    assert!(admit(0, 0, 100, 0, 100).unwrap());
    assert!(admit(0, 0, BLOCK_SPLIT_RAW + 1, 0, 100).unwrap());
    assert!(admit(0, 0, MAX_BLOCK_RAW, 0, 100).unwrap());
    // Empty and over MAX_BLOCK_RAW or MAX_RECORD_DECODED.
    for count in [0, 1] {
        assert!(matches!(
            admit(count, 0, MAX_BLOCK_RAW + 1, 0, 100),
            Err(IndexError::BudgetExceeded {
                what: "instance block"
            })
        ));
        assert!(matches!(
            admit(count, 0, 100, 0, MAX_RECORD_DECODED + 1),
            Err(IndexError::BudgetExceeded {
                what: "instance block"
            })
        ));
    }
    // Non-empty and over the instance count, BLOCK_SPLIT_RAW or MAX_RECORD_DECODED.
    assert!(!admit(INSTANCES_PER_BLOCK, 100, 10, 0, 10).unwrap());
    assert!(!admit(1, 100, BLOCK_SPLIT_RAW, 0, 10).unwrap());
    assert!(!admit(1, BLOCK_SPLIT_RAW, 1, 0, 10).unwrap());
    assert!(!admit(1, 100, 10, MAX_RECORD_DECODED, 1).unwrap());
    // Non-empty and fits.
    assert!(admit(1, 100, 100, 100, 100).unwrap());
    assert!(admit(INSTANCES_PER_BLOCK - 1, 0, BLOCK_SPLIT_RAW, 0, 10).unwrap());
    assert!(admit(1, 0, 10, MAX_RECORD_DECODED - 1, 1).unwrap());
}
