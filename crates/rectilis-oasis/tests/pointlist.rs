// SPDX-License-Identifier: MIT OR Apache-2.0
use rectilis_geom::Point;
use rectilis_oasis::{Cursor, OasisError, read_point_list};

fn p(x: i64, y: i64) -> Point {
    Point::new(x, y)
}

fn read(bytes: &[u8], polygon: bool) -> Result<Vec<Point>, OasisError> {
    read_point_list(&mut Cursor::new(bytes, 0), polygon)
}

#[test]
fn type_0_polygon_gets_the_implicit_vertex() {
    // Horizontal first: +6, +4, -8, -2 then the omitted pair returns to x = 0 and then closes.
    let bytes = [0, 4, 12, 8, 17, 5];
    assert_eq!(
        read(&bytes, true).unwrap(),
        vec![p(0, 0), p(6, 0), p(6, 4), p(-2, 4), p(-2, 2), p(0, 2)]
    );
}

#[test]
fn type_0_path_has_no_implicit_vertex() {
    let bytes = [0, 4, 12, 8, 17, 5];
    assert_eq!(
        read(&bytes, false).unwrap(),
        vec![p(0, 0), p(6, 0), p(6, 4), p(-2, 4), p(-2, 2)]
    );
}

#[test]
fn type_0_path_may_have_an_odd_count() {
    assert_eq!(
        read(&[0, 3, 12, 8, 17], false).unwrap(),
        vec![p(0, 0), p(6, 0), p(6, 4), p(-2, 4)]
    );
}

#[test]
fn type_1_polygon_gets_the_implicit_vertex() {
    // Vertical first: +1, +3, ends horizontal, so the implicit vertex has y = 0.
    assert_eq!(
        read(&[1, 2, 2, 6], true).unwrap(),
        vec![p(0, 0), p(0, 1), p(3, 1), p(3, 0)]
    );
}

#[test]
fn type_1_path_has_no_implicit_vertex() {
    assert_eq!(
        read(&[1, 2, 2, 6], false).unwrap(),
        vec![p(0, 0), p(0, 1), p(3, 1)]
    );
}

#[test]
fn types_0_and_1_polygons_need_an_even_count_of_at_least_two() {
    for t in [0u8, 1] {
        assert!(matches!(
            read(&[t, 3, 2, 2, 2], true),
            Err(OasisError::InvalidValue { offset: 1, .. })
        ));
        assert!(matches!(
            read(&[t, 0], true),
            Err(OasisError::InvalidValue { offset: 1, .. })
        ));
    }
}

#[test]
fn type_2_manhattan_deltas() {
    // East 5, north 3, west 5.
    let bytes = [2, 3, 20, 13, 22];
    let expect = vec![p(0, 0), p(5, 0), p(5, 3), p(0, 3)];
    assert_eq!(read(&bytes, true).unwrap(), expect);
    assert_eq!(read(&bytes, false).unwrap(), expect);
}

#[test]
fn type_3_octangular_deltas() {
    // Northeast 4, south 4.
    assert_eq!(
        read(&[3, 2, 36, 35], true).unwrap(),
        vec![p(0, 0), p(4, 4), p(4, 0)]
    );
}

#[test]
fn type_4_any_angle_deltas() {
    // Form 1 east 3, then form 2 (-1, 2).
    assert_eq!(
        read(&[4, 2, 48, 7, 4], true).unwrap(),
        vec![p(0, 0), p(3, 0), p(2, 2)]
    );
}

#[test]
fn type_5_accumulates_the_displacement() {
    // Adjustments (3,0), (3,0), (-1,2) give displacements (3,0), (6,0), (5,2).
    assert_eq!(
        read(&[5, 3, 48, 48, 7, 4], true).unwrap(),
        vec![p(0, 0), p(3, 0), p(9, 0), p(14, 2)]
    );
}

#[test]
fn empty_lists_for_types_2_to_5() {
    for t in 2u8..=5 {
        assert_eq!(read(&[t, 0], false).unwrap(), vec![p(0, 0)]);
    }
}

#[test]
fn type_6_is_an_error() {
    assert!(matches!(
        read(&[6, 0], false),
        Err(OasisError::InvalidValue { offset: 0, .. })
    ));
}

#[test]
fn count_larger_than_input_is_truncated_not_allocated() {
    let mut bytes = vec![2];
    let mut v: u64 = 1_000_000_000;
    while v >= 0x80 {
        bytes.push((v & 0x7F) as u8 | 0x80);
        v >>= 7;
    }
    bytes.push(v as u8);
    bytes.push(20);
    assert!(matches!(
        read(&bytes, false),
        Err(OasisError::Truncated { .. })
    ));
}

#[test]
fn cumulative_overflow_is_an_error() {
    // Type 5 with huge x adjustments: accumulated displacement overflows.
    let first = (((1u64 << 62) - 1) << 2) | 1;
    let mut delta = Vec::new();
    let mut v = first;
    while v >= 0x80 {
        delta.push((v & 0x7F) as u8 | 0x80);
        v >>= 7;
    }
    delta.push(v as u8);
    delta.push(0);
    let mut bytes = vec![5, 3];
    for _ in 0..3 {
        bytes.extend_from_slice(&delta);
    }
    assert!(matches!(
        read(&bytes, false),
        Err(OasisError::IntegerOverflow { .. })
    ));
}

#[test]
fn closing_vector_rules_for_types_2_and_3() {
    // Type 2: east 5, north 3 leaves a closing vector (-5, -3), which is not manhattan.
    assert!(matches!(
        read(&[2, 2, 20, 13], true),
        Err(OasisError::InvalidValue { offset: 0, .. })
    ));
    // The same list as a path is fine.
    assert!(read(&[2, 2, 20, 13], false).is_ok());
    // Exactly along an axis: east 5 closes with (-5, 0).
    assert!(read(&[2, 1, 20], true).is_ok());
    // Type 3: east 4 then north 2 closes with (-4, -2), not octangular.
    assert!(matches!(
        read(&[3, 2, 32, 17], true),
        Err(OasisError::InvalidValue { offset: 0, .. })
    ));
    // Northeast 4 closes with exactly 45 degrees; type 3 accepts it, type 2 data cannot.
    assert!(read(&[3, 1, 36], true).is_ok());
}

#[test]
fn draft_table_7_8_vectors() {
    assert_eq!(
        read(&[0b1, 4, 0b10001, 4, 4, 4], true).unwrap(),
        vec![p(0, 0), p(0, -8), p(2, -8), p(2, -6), p(4, -6), p(4, 0)]
    );
    assert_eq!(
        read(&[2, 5, 0b100000, 0b11001, 0b10010, 0b1011, 0b10010], true).unwrap(),
        vec![p(0, 0), p(8, 0), p(8, 6), p(4, 6), p(4, 4), p(0, 4)]
    );
    assert_eq!(
        read(&[3, 4, 0b10101, 0b100001, 0b110000, 0b10011], true).unwrap(),
        vec![p(0, 0), p(-2, 2), p(-2, 6), p(4, 6), p(4, 4)]
    );
    assert_eq!(
        read(&[4, 2, 0b1000100, 0b1001, 0b1101], true).unwrap(),
        vec![p(0, 0), p(-4, 0), p(-2, -6)]
    );
    let t5 = [
        5, 9, 1, 3, 0b101001, 0, 1, 4, 1, 3, 1, 3, 0b101011, 4, 0b101011, 0, 1, 3, 1, 3,
    ];
    assert_eq!(
        read(&t5, true).unwrap(),
        vec![
            p(0, 0),
            p(0, -1),
            p(10, -2),
            p(20, -1),
            p(30, -1),
            p(40, -2),
            p(40, -1),
            p(30, 0),
            p(20, 0),
            p(10, -1)
        ]
    );
}

#[test]
fn type_2_rejects_an_exact_45_degree_closing_vector() {
    // East 3 then north 3 leaves a closing vector of (-3, -3). Type 2 allows manhattan edges
    // only (§7.7.8), so a diagonal closing edge is refused even at exactly 45 degrees, which
    // type 3 accepts.
    assert!(matches!(
        read(&[2, 2, 12, 13], true),
        Err(OasisError::InvalidValue {
            offset: 0,
            what: "polygon closing vector"
        })
    ));
    // Type 3: east 3 then north 3 closes with the same 45 degree vector and is accepted.
    assert!(read(&[3, 2, 24, 25], true).is_ok());
}

#[test]
fn a_zero_closing_vector_is_accepted() {
    // East 5 then west 5 returns to the start, so the closing vector is (0, 0). The draft is
    // silent on a zero-length closing edge (§7.7.8 speaks of manhattan and octangular
    // directions), so the reader treats it as lying along an axis and accepts it; this test
    // pins that behaviour.
    // Type 2: east 5 (5 << 2), west 5 (5 << 2 | 2). Type 3: the same in 3-delta form (5 << 3).
    for bytes in [[2u8, 2, 20, 22], [3, 2, 40, 42]] {
        assert_eq!(
            read(&bytes, true).unwrap(),
            vec![p(0, 0), p(5, 0), p(0, 0)],
            "type {}",
            bytes[0]
        );
    }
}
