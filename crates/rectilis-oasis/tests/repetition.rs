// SPDX-License-Identifier: MIT OR Apache-2.0
use rectilis_geom::Point;
use rectilis_oasis::{Cursor, OasisError, Repetition, RepetitionField, read_repetition};

fn p(x: i64, y: i64) -> Point {
    Point::new(x, y)
}

fn read(bytes: &[u8]) -> Result<RepetitionField, OasisError> {
    read_repetition(&mut Cursor::new(bytes, 0))
}

fn new(bytes: &[u8]) -> Repetition {
    match read(bytes).unwrap() {
        RepetitionField::New(r) => r,
        RepetitionField::Reuse => panic!("expected a new repetition"),
    }
}

#[test]
fn type_0_reuses_the_modal_repetition() {
    assert!(matches!(read(&[0]).unwrap(), RepetitionField::Reuse));
}

#[test]
fn type_1_is_a_matrix() {
    // x-dimension 1, y-dimension 0, x-space 10, y-space 20.
    assert_eq!(
        new(&[1, 1, 0, 10, 20]),
        Repetition::Grid {
            cols: 3,
            rows: 2,
            col_step: p(10, 0),
            row_step: p(0, 20)
        }
    );
}

#[test]
fn type_2_is_a_horizontal_line() {
    assert_eq!(
        new(&[2, 3, 7]),
        Repetition::Line {
            count: 5,
            step: p(7, 0)
        }
    );
}

#[test]
fn type_3_is_a_vertical_line() {
    assert_eq!(
        new(&[3, 0, 9]),
        Repetition::Line {
            count: 2,
            step: p(0, 9)
        }
    );
}

#[test]
fn type_4_accumulates_horizontal_spacings() {
    // x-dimension 1 means three columns and two spacings.
    assert_eq!(
        new(&[4, 1, 5, 7]),
        Repetition::Explicit {
            offsets: vec![p(0, 0), p(5, 0), p(12, 0)]
        }
    );
}

#[test]
fn type_5_multiplies_by_grid() {
    assert_eq!(
        new(&[5, 1, 10, 5, 7]),
        Repetition::Explicit {
            offsets: vec![p(0, 0), p(50, 0), p(120, 0)]
        }
    );
}

#[test]
fn type_6_accumulates_vertical_spacings() {
    assert_eq!(
        new(&[6, 0, 4]),
        Repetition::Explicit {
            offsets: vec![p(0, 0), p(0, 4)]
        }
    );
}

#[test]
fn type_7_multiplies_by_grid() {
    assert_eq!(
        new(&[7, 0, 3, 4]),
        Repetition::Explicit {
            offsets: vec![p(0, 0), p(0, 12)]
        }
    );
}

#[test]
fn type_8_is_a_diagonal_matrix() {
    // n-dimension 1, m-dimension 0; n-displacement is a form 2 g-delta (3, -2),
    // m-displacement a form 1 g-delta heading north by 5.
    // form 2: first = (3 << 2) | 1 = 13, second = (2 << 1) | 1 = 5. form 1 north 5: (5 << 4) | (1 << 1) = 82.
    assert_eq!(
        new(&[8, 1, 0, 13, 5, 82]),
        Repetition::Grid {
            cols: 3,
            rows: 2,
            col_step: p(3, -2),
            row_step: p(0, 5)
        }
    );
}

#[test]
fn type_9_is_a_diagonal_line() {
    // dimension 2 means four elements; displacement east 6 is (6 << 4) = 96.
    assert_eq!(
        new(&[9, 2, 96]),
        Repetition::Line {
            count: 4,
            step: p(6, 0)
        }
    );
}

#[test]
fn type_10_accumulates_arbitrary_displacements() {
    // dimension 1: three elements, two displacements: east 2 (32) and north 3 (3 << 4 | 2 = 50).
    assert_eq!(
        new(&[10, 1, 32, 50]),
        Repetition::Explicit {
            offsets: vec![p(0, 0), p(2, 0), p(2, 3)]
        }
    );
}

#[test]
fn type_11_multiplies_by_grid() {
    assert_eq!(
        new(&[11, 1, 10, 32, 50]),
        Repetition::Explicit {
            offsets: vec![p(0, 0), p(20, 0), p(20, 30)]
        }
    );
}

#[test]
fn type_12_is_an_error() {
    assert!(matches!(
        read(&[12]),
        Err(OasisError::InvalidValue { offset: 0, .. })
    ));
}

#[test]
fn count_is_the_element_total() {
    assert_eq!(new(&[1, 1, 0, 10, 20]).count(), 6);
    assert_eq!(new(&[2, 3, 7]).count(), 5);
    assert_eq!(new(&[10, 1, 32, 50]).count(), 3);
}

#[test]
fn huge_matrix_is_stored_not_expanded() {
    // Both dimensions 2^40: 0x80 x5 then 0x20 encodes 2^40 in seven-bit groups (40 = 5*7 + 5).
    let big = [0x80, 0x80, 0x80, 0x80, 0x80, 0x20];
    let mut bytes = vec![1];
    bytes.extend_from_slice(&big);
    bytes.extend_from_slice(&big);
    bytes.extend_from_slice(&[1, 1]);
    match new(&bytes) {
        r @ Repetition::Grid { cols, rows, .. } => {
            assert_eq!(cols, (1 << 40) + 2);
            assert_eq!(rows, (1 << 40) + 2);
            assert_eq!(r.count(), u64::MAX);
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn dimension_that_cannot_add_two_is_an_overflow() {
    let mut bytes = vec![2];
    bytes.extend_from_slice(&[0xFF; 9]);
    bytes.extend_from_slice(&[0x01, 1]);
    assert!(matches!(
        read(&bytes),
        Err(OasisError::IntegerOverflow { .. })
    ));
}

#[test]
fn explicit_count_larger_than_input_is_truncated_not_allocated() {
    // dimension 10^9 - 1 in seven-bit groups, then a single displacement byte.
    let mut bytes = vec![10];
    let mut v: u64 = 999_999_999;
    while v >= 0x80 {
        bytes.push((v & 0x7F) as u8 | 0x80);
        v >>= 7;
    }
    bytes.push(v as u8);
    bytes.push(32);
    assert_eq!(bytes.len(), 7);
    assert!(matches!(read(&bytes), Err(OasisError::Truncated { .. })));
}

#[test]
fn cumulative_offsets_that_overflow_are_an_error() {
    // Three form 2 g-deltas of x = 2^62 - 1 sum past i64::MAX.
    let first = (((1u64 << 62) - 1) << 2) | 1;
    let mut disp = Vec::new();
    let mut v = first;
    while v >= 0x80 {
        disp.push((v & 0x7F) as u8 | 0x80);
        v >>= 7;
    }
    disp.push(v as u8);
    disp.push(0);
    let mut bytes = vec![10, 2];
    for _ in 0..3 {
        bytes.extend_from_slice(&disp);
    }
    assert!(matches!(
        read(&bytes),
        Err(OasisError::IntegerOverflow { .. })
    ));
}

#[test]
fn grid_multiplication_overflow_is_an_error() {
    // Type 5: grid 2^62, one spacing of 4 columns apart, overflows i64 on multiply.
    let mut bytes = vec![5, 0];
    let mut v: u64 = 1u64 << 62;
    while v >= 0x80 {
        bytes.push((v & 0x7F) as u8 | 0x80);
        v >>= 7;
    }
    bytes.push(v as u8);
    bytes.push(4);
    assert!(matches!(
        read(&bytes),
        Err(OasisError::IntegerOverflow { .. })
    ));
}

#[test]
fn grid_overflow_points_at_the_grid_byte() {
    // Type 5, dimension 0, grid 2^63 (does not fit i64): error offset is the grid's first byte.
    let mut bytes = vec![5, 0];
    let mut v: u64 = 1u64 << 63;
    while v >= 0x80 {
        bytes.push((v & 0x7F) as u8 | 0x80);
        v >>= 7;
    }
    bytes.push(v as u8);
    bytes.push(4);
    assert!(matches!(
        read(&bytes),
        Err(OasisError::IntegerOverflow { offset: 2 })
    ));
}
