// SPDX-License-Identifier: MIT OR Apache-2.0
mod common;

use common::*;
use rectilis_geom::Point;
use rectilis_oasis::{
    Body, Cursor, Element, ModalState, NameRef, OasisError, PropNameField, PropValue, Property,
    PropertyBody, ReadOptions, RecordReader, Repetition, read_element, read_property,
};

/// File offset the test bodies pretend to start at; the record id sits one byte earlier.
const BODY_AT: u64 = 100;
const REC_AT: u64 = 99;

fn decode(id: u64, body: &[u8], m: &mut ModalState) -> Result<Element, OasisError> {
    let mut c = Cursor::new(body, BODY_AT);
    let r = read_element(id, REC_AT, &mut c, m);
    if r.is_ok() {
        assert!(c.is_empty(), "record {id} body not fully consumed");
    }
    r
}

fn el(id: u64, body: &[u8], m: &mut ModalState) -> Element {
    decode(id, body, m).unwrap()
}

fn unset(r: Result<Element, OasisError>) -> &'static str {
    match r {
        Err(OasisError::ModalUnset { offset, variable }) => {
            assert_eq!(offset, REC_AT);
            variable
        }
        other => panic!("expected ModalUnset, got {other:?}"),
    }
}

fn line_x(count: u64, step: i64) -> Repetition {
    Repetition::Line {
        count,
        step: Point::new(step, 0),
    }
}

/// RECTANGLE body with every field present except repetition.
fn rect_body(layer: u64, datatype: u64, w: u64, h: u64, x: i64, y: i64) -> Vec<u8> {
    let mut b = vec![0b0111_1011];
    uint(&mut b, layer);
    uint(&mut b, datatype);
    uint(&mut b, w);
    uint(&mut b, h);
    sint(&mut b, x);
    sint(&mut b, y);
    b
}

fn rect(e: Element) -> rectilis_oasis::Rectangle {
    match e {
        Element::Rectangle(r) => r,
        other => panic!("expected a rectangle, got {other:?}"),
    }
}

/// A RECTANGLE that takes everything from modal state: its width and height show what
/// geometry-w and geometry-h hold.
fn modal_rect(m: &mut ModalState) -> rectilis_oasis::Rectangle {
    rect(el(20, &[0], m))
}

#[test]
fn placement_17_angles_and_flip() {
    let mut m = ModalState::new();
    for aa in 0..4u8 {
        for f in 0..2u8 {
            // C=1 N=0 X=1 Y=1 R=0 AA F
            let mut b = vec![0b1011_0000 | (aa << 1) | f];
            astring(&mut b, "SUB");
            sint(&mut b, 3);
            sint(&mut b, -4);
            let Element::Placement(p) = el(17, &b, &mut m) else {
                panic!()
            };
            assert_eq!(p.cell, NameRef::Name("SUB".into()));
            assert_eq!(p.at, Point::new(3, -4));
            assert_eq!(p.angle_deg, f64::from(aa) * 90.0);
            assert_eq!(p.flip, f == 1);
            assert_eq!(p.magnification, 1.0);
            assert_eq!(p.repetition, None);
            assert!(p.properties.is_empty());
        }
    }
    // C=1 N=1: reference number; R=1 with a repetition.
    let mut b = vec![0b1100_1000];
    uint(&mut b, 9);
    rep_line_x(&mut b, 3, 10);
    let Element::Placement(p) = el(17, &b, &mut m) else {
        panic!()
    };
    assert_eq!(p.cell, NameRef::Number(9));
    assert_eq!(p.at, Point::new(3, -4));
    assert_eq!(p.repetition, Some(line_x(3, 10)));
    // C=0: placement-cell is reused.
    let Element::Placement(p) = el(17, &[0], &mut m) else {
        panic!()
    };
    assert_eq!(p.cell, NameRef::Number(9));
    // C=0 with no previous placement.
    assert_eq!(
        unset(decode(17, &[0], &mut ModalState::new())),
        "placement-cell"
    );
}

#[test]
fn placement_18_real_mag_and_angle() {
    let mut m = ModalState::new();
    // C=1 N=1 X=1 Y=0 R=0 M=1 A=1 F=1
    let mut b = vec![0b1110_0111];
    uint(&mut b, 5);
    real_f64(&mut b, 2.5);
    real_f64(&mut b, 45.0);
    sint(&mut b, -7);
    let Element::Placement(p) = el(18, &b, &mut m) else {
        panic!()
    };
    assert_eq!(p.cell, NameRef::Number(5));
    assert_eq!(p.magnification, 2.5);
    assert_eq!(p.angle_deg, 45.0);
    assert!(p.flip);
    assert_eq!(p.at, Point::new(-7, 0));
    // M=0 and A=0: the defaults, not the previous record's values.
    let Element::Placement(p) = el(18, &[0], &mut m) else {
        panic!()
    };
    assert_eq!(p.cell, NameRef::Number(5));
    assert_eq!(p.magnification, 1.0);
    assert_eq!(p.angle_deg, 0.0);
    assert!(!p.flip);
    assert_eq!(p.at, Point::new(-7, 0));
    // Zero magnification and a NaN angle are errors (§22.10).
    let mut b = vec![0b0000_0100];
    real_int(&mut b, 0);
    assert!(matches!(
        decode(18, &b, &mut m),
        Err(OasisError::InvalidValue { .. })
    ));
    let mut b = vec![0b0000_0010];
    real_f64(&mut b, f64::NAN);
    assert!(matches!(
        decode(18, &b, &mut m),
        Err(OasisError::InvalidValue { .. })
    ));
}

#[test]
fn text_with_reference_and_inline_string() {
    let mut m = ModalState::new();
    // 0 C=1 N=1 X=1 Y=1 R=0 T=1 L=1
    let mut b = vec![0b0111_1011];
    uint(&mut b, 3);
    uint(&mut b, 4);
    uint(&mut b, 5);
    sint(&mut b, 10);
    sint(&mut b, 20);
    let Element::Text(t) = el(19, &b, &mut m) else {
        panic!()
    };
    assert_eq!(t.string, NameRef::Number(3));
    assert_eq!((t.layer, t.texttype), (4, 5));
    assert_eq!(t.at, Point::new(10, 20));
    // C=1 N=0 R=1: an inline a-string (spaces allowed); layer, type and position reused.
    let mut b = vec![0b0100_0100];
    astring(&mut b, "hello world");
    rep_line_x(&mut b, 2, 4);
    let Element::Text(t) = el(19, &b, &mut m) else {
        panic!()
    };
    assert_eq!(t.string, NameRef::Name("hello world".into()));
    assert_eq!((t.layer, t.texttype), (4, 5));
    assert_eq!(t.at, Point::new(10, 20));
    assert_eq!(t.repetition, Some(line_x(2, 4)));
    // C=0: text-string reused.
    let Element::Text(t) = el(19, &[0], &mut m) else {
        panic!()
    };
    assert_eq!(t.string, NameRef::Name("hello world".into()));
    assert_eq!(t.repetition, None);
    // Text uses textlayer and texttype, not layer and datatype.
    let mut m = ModalState::new();
    el(20, &rect_body(1, 2, 3, 4, 0, 0), &mut m);
    let mut b = vec![0b0100_0000];
    astring(&mut b, "x");
    assert_eq!(unset(decode(19, &b, &mut m)), "textlayer");
    let mut b = vec![0b0100_0001];
    astring(&mut b, "x");
    uint(&mut b, 1);
    assert_eq!(unset(decode(19, &b, &mut m)), "texttype");
    assert_eq!(
        unset(decode(19, &[0b11], &mut ModalState::new())),
        "text-string"
    );
}

#[test]
fn rectangle_square_flag() {
    let mut m = ModalState::new();
    // S=1 W=1 H=0 X=1 Y=1 R=0 D=1 L=1
    let mut b = vec![0b1101_1011];
    uint(&mut b, 1);
    uint(&mut b, 2);
    uint(&mut b, 50);
    sint(&mut b, 5);
    sint(&mut b, 6);
    let r = rect(el(20, &b, &mut m));
    assert_eq!((r.layer, r.datatype), (1, 2));
    assert_eq!((r.width, r.height), (50, 50));
    assert_eq!(r.at, Point::new(5, 6));
    // S=1 sets both geometry-w and geometry-h.
    let r = modal_rect(&mut m);
    assert_eq!((r.width, r.height), (50, 50));
    // A non-square rectangle sets them separately.
    el(20, &rect_body(1, 2, 7, 9, 0, 0), &mut m);
    // S=1 with W=0 takes geometry-w for both sides.
    let r = rect(el(20, &[0b1000_0000], &mut m));
    assert_eq!((r.width, r.height), (7, 7));
    // S=1 with H=1 is an error (§25.7).
    let mut b = vec![0b1010_0000];
    uint(&mut b, 3);
    assert!(matches!(
        decode(20, &b, &mut m),
        Err(OasisError::InvalidValue { .. })
    ));
    let mut fresh = ModalState::new();
    let mut b = vec![0b0100_0011];
    uint(&mut b, 1);
    uint(&mut b, 1);
    uint(&mut b, 1);
    assert_eq!(unset(decode(20, &b, &mut fresh)), "geometry-h");
}

#[test]
fn polygon_relative_xy_mode() {
    let mut m = ModalState::new();
    m.set_xy_relative(true);
    // 0 0 P=1 X=1 Y=1 R=0 D=1 L=1
    let mut b = vec![0b0011_1011];
    uint(&mut b, 1);
    uint(&mut b, 0);
    uint(&mut b, 0); // point list type 0
    uint(&mut b, 2);
    sint(&mut b, 10);
    sint(&mut b, 5);
    sint(&mut b, 100);
    sint(&mut b, 200);
    let Element::Polygon(p) = el(21, &b, &mut m) else {
        panic!()
    };
    assert_eq!((p.layer, p.datatype), (1, 0));
    assert_eq!(
        p.points,
        vec![
            Point::new(100, 200),
            Point::new(110, 200),
            Point::new(110, 205),
            Point::new(100, 205),
        ]
    );
    // P=0 reuses polygon-point-list; X=1 is relative to geometry-x, y comes from geometry-y.
    let mut b = vec![0b0001_0000];
    sint(&mut b, 50);
    let Element::Polygon(p) = el(21, &b, &mut m) else {
        panic!()
    };
    assert_eq!(p.points[0], Point::new(150, 200));
    assert_eq!(p.points[2], Point::new(160, 205));
    // Back in absolute mode, x is used directly.
    m.set_xy_relative(false);
    let mut b = vec![0b0001_0000];
    sint(&mut b, 1);
    let Element::Polygon(p) = el(21, &b, &mut m) else {
        panic!()
    };
    assert_eq!(p.points[0], Point::new(1, 200));
    // Fewer than three vertices (§26.7).
    let mut b = vec![0b0010_0000];
    uint(&mut b, 2);
    uint(&mut b, 1);
    uint(&mut b, 10 << 2);
    assert!(matches!(
        decode(21, &b, &mut m),
        Err(OasisError::InvalidValue { .. })
    ));
    // Absolute vertices that overflow a coordinate.
    let mut b = vec![0b0011_0000];
    uint(&mut b, 0);
    uint(&mut b, 2);
    sint(&mut b, 10);
    sint(&mut b, 5);
    sint(&mut b, i64::MAX);
    assert!(matches!(
        decode(21, &b, &mut m),
        Err(OasisError::IntegerOverflow { .. })
    ));
    assert_eq!(
        unset(decode(21, &[0b11, 1, 1], &mut ModalState::new())),
        "polygon-point-list"
    );
}

/// PATH body: E and W present, the given scheme and explicit extensions, a two-point list, at
/// (0, 0).
fn path_body(scheme: u64, start: Option<i64>, end: Option<i64>) -> Vec<u8> {
    // E=1 W=1 P=1 X=1 Y=1 R=0 D=1 L=1
    let mut b = vec![0b1111_1011];
    uint(&mut b, 1);
    uint(&mut b, 2);
    uint(&mut b, 5);
    uint(&mut b, scheme);
    if let Some(s) = start {
        sint(&mut b, s);
    }
    if let Some(e) = end {
        sint(&mut b, e);
    }
    uint(&mut b, 0);
    uint(&mut b, 1);
    sint(&mut b, 100);
    sint(&mut b, 0);
    sint(&mut b, 0);
    b
}

fn path(e: Element) -> rectilis_oasis::Path {
    match e {
        Element::Path(p) => p,
        other => panic!("expected a path, got {other:?}"),
    }
}

#[test]
fn path_extension_schemes() {
    let mut m = ModalState::new();
    assert_eq!(
        unset(decode(22, &path_body(0b0000, None, None), &mut m)),
        "path-start-extension"
    );
    // SS=01 flush start, EE=10 half-width end.
    let p = path(el(22, &path_body(0b0110, None, None), &mut m));
    assert_eq!((p.layer, p.datatype, p.half_width), (1, 2, 5));
    assert_eq!((p.start_extension, p.end_extension), (0, 5));
    assert_eq!(p.points, vec![Point::new(0, 0), Point::new(100, 0)]);
    // SS=10 half-width start, EE=01 flush end.
    let p = path(el(22, &path_body(0b1001, None, None), &mut m));
    assert_eq!((p.start_extension, p.end_extension), (5, 0));
    // SS=11 and EE=11: explicit values.
    let p = path(el(22, &path_body(0b1111, Some(-3), Some(7)), &mut m));
    assert_eq!((p.start_extension, p.end_extension), (-3, 7));
    // SS=00 and EE=00: the modal values.
    let p = path(el(22, &path_body(0b0000, None, None), &mut m));
    assert_eq!((p.start_extension, p.end_extension), (-3, 7));
    // Mixed: explicit start, modal end.
    let p = path(el(22, &path_body(0b1100, Some(2), None), &mut m));
    assert_eq!((p.start_extension, p.end_extension), (2, 7));
    // E=0, W=1, P=0, X=1: extensions, layers and point list from modal state.
    let mut b = vec![0b0101_0000];
    uint(&mut b, 9);
    sint(&mut b, 10);
    let p = path(el(22, &b, &mut m));
    assert_eq!(p.half_width, 9);
    assert_eq!((p.start_extension, p.end_extension), (2, 7));
    assert_eq!(p.points, vec![Point::new(10, 0), Point::new(110, 0)]);
    // W=0 reuses path-halfwidth.
    let p = path(el(22, &[0], &mut m));
    assert_eq!(p.half_width, 9);
    // Scheme bits above the low four are invalid.
    let mut b = vec![0b1000_0000];
    uint(&mut b, 0b1_0000);
    assert!(matches!(
        decode(22, &b, &mut m),
        Err(OasisError::InvalidValue { .. })
    ));
    assert_eq!(
        unset(decode(22, &[0b11, 1, 1], &mut ModalState::new())),
        "path-halfwidth"
    );
}

#[test]
fn trapezoid_horizontal_and_vertical() {
    let mut m = ModalState::new();
    // O=0 W=1 H=1 X=1 Y=1 R=0 D=1 L=1
    let mut b = vec![0b0111_1011];
    uint(&mut b, 3);
    uint(&mut b, 4);
    uint(&mut b, 100);
    uint(&mut b, 50);
    sint(&mut b, 10);
    sint(&mut b, -10);
    sint(&mut b, 1);
    sint(&mut b, 2);
    let Element::Trapezoid(t) = el(23, &b, &mut m) else {
        panic!()
    };
    assert_eq!((t.layer, t.datatype), (3, 4));
    assert_eq!((t.width, t.height), (100, 50));
    assert!(!t.vertical);
    assert_eq!((t.delta_a, t.delta_b), (10, -10));
    assert_eq!(t.at, Point::new(1, 2));
    // Record 24: O=1, delta-a only, width and height from modal state, R=1.
    let mut b = vec![0b1000_0100];
    sint(&mut b, 5);
    rep_line_x(&mut b, 4, 3);
    let Element::Trapezoid(t) = el(24, &b, &mut m) else {
        panic!()
    };
    assert!(t.vertical);
    assert_eq!((t.width, t.height), (100, 50));
    assert_eq!((t.delta_a, t.delta_b), (5, 0));
    assert_eq!(t.repetition, Some(line_x(4, 3)));
    // Record 25: delta-b only.
    let mut b = vec![0];
    sint(&mut b, -7);
    let Element::Trapezoid(t) = el(25, &b, &mut m) else {
        panic!()
    };
    assert!(!t.vertical);
    assert_eq!((t.delta_a, t.delta_b), (0, -7));
    // Trapezoids update geometry-w and geometry-h.
    let r = modal_rect(&mut m);
    assert_eq!((r.width, r.height), (100, 50));
}

/// TRAPEZOID body (record 23, or 24/25 with one delta): W=1, H=1, X=1, Y=1, D=1, L=1.
fn trap_body(vertical: bool, w: u64, h: u64, deltas: &[i64]) -> Vec<u8> {
    let mut b = vec![0b0111_1011 | if vertical { 0x80 } else { 0 }];
    uint(&mut b, 1);
    uint(&mut b, 2);
    uint(&mut b, w);
    uint(&mut b, h);
    for &d in deltas {
        sint(&mut b, d);
    }
    sint(&mut b, 3);
    sint(&mut b, 4);
    b
}

#[test]
fn trapezoids_the_draft_calls_fatal_are_errors() {
    // §28.9: sides that cross, or that do not fit diagonally within the bounding box. The box is
    // 10 wide and 4 high.
    for (v, da, db) in [
        (false, 11, 0),  // P outside the box
        (false, 0, -11), // Q outside the box
        (false, -8, 8),  // sides cross: R right of S
        (true, -3, 3),   // sides cross: R above S
        (true, 5, 0),    // P above the box
    ] {
        let r = decode(23, &trap_body(v, 10, 4, &[da, db]), &mut ModalState::new());
        assert!(
            matches!(&r, Err(OasisError::InvalidValue { offset, .. }) if *offset == REC_AT),
            "{v} {da} {db}: {r:?}"
        );
    }
    // The same rule applies to records 24 and 25, which carry one delta.
    let r = decode(24, &trap_body(false, 10, 4, &[11]), &mut ModalState::new());
    assert!(matches!(r, Err(OasisError::InvalidValue { .. })));
    let r = decode(25, &trap_body(false, 10, 4, &[-11]), &mut ModalState::new());
    assert!(matches!(r, Err(OasisError::InvalidValue { .. })));
}

#[test]
fn trapezoids_at_the_edge_of_validity_are_accepted() {
    // A triangle (P at the far corner) and sides that meet at a point are valid, if degenerate.
    for (v, da, db) in [
        (false, 10, 0),
        (false, 0, -10),
        (false, -5, 5),
        (true, 4, 0),
    ] {
        let mut m = ModalState::new();
        let r = decode(23, &trap_body(v, 10, 4, &[da, db]), &mut m);
        assert!(r.is_ok(), "{v} {da} {db}: {r:?}");
    }
}

/// CTRAPEZOID body: T=1, the given W/H fields, X=1, Y=1, D=1, L=1.
fn ctrap_body(ctype: u64, w: Option<u64>, h: Option<u64>) -> Vec<u8> {
    let mut info = 0b1001_1011u8;
    if w.is_some() {
        info |= 0b0100_0000;
    }
    if h.is_some() {
        info |= 0b0010_0000;
    }
    let mut b = vec![info];
    uint(&mut b, 1);
    uint(&mut b, 2);
    uint(&mut b, ctype);
    if let Some(w) = w {
        uint(&mut b, w);
    }
    if let Some(h) = h {
        uint(&mut b, h);
    }
    sint(&mut b, 3);
    sint(&mut b, 4);
    b
}

#[test]
fn ctrapezoid_every_type() {
    for t in 0..=25u8 {
        // (W field, H field, stored width, stored height, geometry-w and -h afterwards)
        let (w, h, sw, sh, gw, gh) = match t {
            0..=7 | 24 => (Some(40), Some(20), 40, 20, 40, 20),
            8..=15 => (Some(20), Some(40), 20, 40, 20, 40),
            16..=19 | 25 => (Some(30), None, 30, 30, 30, 30),
            20 | 21 => (None, Some(30), 60, 30, 30, 30),
            _ => (Some(30), None, 30, 60, 30, 30), // 22, 23
        };
        let mut m = ModalState::new();
        let Element::CTrapezoid(c) = el(26, &ctrap_body(u64::from(t), w, h), &mut m) else {
            panic!()
        };
        assert_eq!(c.ctype, t);
        assert_eq!((c.layer, c.datatype), (1, 2));
        assert_eq!((c.width, c.height), (sw, sh), "type {t}");
        assert_eq!(c.at, Point::new(3, 4));
        let r = modal_rect(&mut m);
        assert_eq!((r.width, r.height), (gw, gh), "type {t} modal");
        // T=0 reuses ctrapezoid-type, everything else modal.
        let Element::CTrapezoid(c) = el(26, &[0], &mut m) else {
            panic!()
        };
        assert_eq!(c.ctype, t);
    }
    let mut m = ModalState::new();
    let invalid = |r: Result<Element, OasisError>| {
        assert!(
            matches!(r, Err(OasisError::InvalidValue { .. })),
            "got {r:?}"
        )
    };
    invalid(decode(26, &ctrap_body(26, Some(1), Some(1)), &mut m));
    invalid(decode(26, &ctrap_body(0, Some(10), Some(20)), &mut m)); // w < h
    invalid(decode(26, &ctrap_body(4, Some(30), Some(20)), &mut m)); // w < 2h
    invalid(decode(26, &ctrap_body(8, Some(20), Some(10)), &mut m)); // h < w
    invalid(decode(26, &ctrap_body(12, Some(20), Some(30)), &mut m)); // h < 2w
    invalid(decode(26, &ctrap_body(16, Some(20), Some(20)), &mut m)); // H set
    invalid(decode(26, &ctrap_body(20, Some(20), Some(20)), &mut m)); // W set
    assert_eq!(
        unset(decode(26, &[0b0000_0011, 1, 1], &mut ModalState::new())),
        "ctrapezoid-type"
    );
}

#[test]
fn circle() {
    let mut m = ModalState::new();
    assert_eq!(unset(decode(27, &[0], &mut m)), "layer");
    let mut b = vec![0b0000_0011];
    uint(&mut b, 1);
    uint(&mut b, 2);
    assert_eq!(unset(decode(27, &b, &mut m)), "circle-radius");
    // 0 0 r=1 X=1 Y=1 R=1 D=1 L=1
    let mut b = vec![0b0011_1111];
    uint(&mut b, 1);
    uint(&mut b, 2);
    uint(&mut b, 25);
    sint(&mut b, -5);
    sint(&mut b, 6);
    rep_line_x(&mut b, 2, 100);
    let Element::Circle(c) = el(27, &b, &mut m) else {
        panic!()
    };
    assert_eq!((c.layer, c.datatype, c.radius), (1, 2, 25));
    assert_eq!(c.centre, Point::new(-5, 6));
    assert_eq!(c.repetition, Some(line_x(2, 100)));
    let Element::Circle(c) = el(27, &[0], &mut m) else {
        panic!()
    };
    assert_eq!(c.radius, 25);
    assert_eq!(c.centre, Point::new(-5, 6));
}

#[test]
fn xgeometry() {
    let mut m = ModalState::new();
    // 0 0 0 X=1 Y=1 R=0 D=1 L=1
    let mut b = vec![0b0001_1011];
    uint(&mut b, 7);
    uint(&mut b, 1);
    uint(&mut b, 2);
    bstring(&mut b, &[0xDE, 0xAD]);
    sint(&mut b, 8);
    sint(&mut b, 9);
    let Element::XGeometry(x) = el(33, &b, &mut m) else {
        panic!()
    };
    assert_eq!((x.layer, x.datatype, x.attribute), (1, 2, 7));
    assert_eq!(x.data, vec![0xDE, 0xAD]);
    assert_eq!(x.at, Point::new(8, 9));
    // The attribute is always present; layer, datatype and position come from modal state.
    let mut b = vec![0];
    uint(&mut b, 3);
    bstring(&mut b, b"");
    let Element::XGeometry(x) = el(33, &b, &mut m) else {
        panic!()
    };
    assert_eq!((x.layer, x.datatype, x.attribute), (1, 2, 3));
    assert_eq!(x.at, Point::new(8, 9));
}

#[test]
fn geometry_reuses_layer_datatype_and_xy() {
    let mut m = ModalState::new();
    el(20, &rect_body(3, 4, 10, 10, 10, 20), &mut m);
    // A polygon with only a point list: layer, datatype and position from the rectangle.
    let mut b = vec![0b0010_0000];
    uint(&mut b, 0);
    uint(&mut b, 2);
    sint(&mut b, 1);
    sint(&mut b, 1);
    let Element::Polygon(p) = el(21, &b, &mut m) else {
        panic!()
    };
    assert_eq!((p.layer, p.datatype), (3, 4));
    assert_eq!(p.points[0], Point::new(10, 20));
    // Y only: x stays at geometry-x.
    let mut b = vec![0b0010_1000];
    uint(&mut b, 5);
    sint(&mut b, -1);
    let Element::Circle(c) = el(27, &b, &mut m) else {
        panic!()
    };
    assert_eq!((c.layer, c.datatype), (3, 4));
    assert_eq!(c.centre, Point::new(10, -1));
}

#[test]
fn xyrelative_accumulates_per_record_kind() {
    let mut m = ModalState::new();
    m.set_xy_relative(true);
    let placement = |m: &mut ModalState, x: i64| {
        let mut b = vec![0b1010_0000];
        astring(&mut b, "A");
        sint(&mut b, x);
        match el(17, &b, m) {
            Element::Placement(p) => p.at,
            _ => panic!(),
        }
    };
    let text = |m: &mut ModalState, x: i64| {
        let mut b = vec![0b0101_0011];
        astring(&mut b, "T");
        uint(&mut b, 1);
        uint(&mut b, 1);
        sint(&mut b, x);
        match el(19, &b, m) {
            Element::Text(t) => t.at,
            _ => panic!(),
        }
    };
    let rectangle = |m: &mut ModalState, x: i64| rect(el(20, &rect_body(1, 1, 1, 1, x, 0), m)).at;
    assert_eq!(placement(&mut m, 10), Point::new(10, 0));
    assert_eq!(text(&mut m, 100), Point::new(100, 0));
    assert_eq!(rectangle(&mut m, 1000), Point::new(1000, 0));
    assert_eq!(placement(&mut m, 10), Point::new(20, 0));
    assert_eq!(text(&mut m, 1), Point::new(101, 0));
    assert_eq!(rectangle(&mut m, 1), Point::new(1001, 0));
    // Every geometry kind shares geometry-x and geometry-y.
    let mut b = vec![0b0011_0000];
    uint(&mut b, 2);
    sint(&mut b, 1);
    let Element::Circle(c) = el(27, &b, &mut m) else {
        panic!()
    };
    assert_eq!(c.centre, Point::new(1002, 0));
    // Relative accumulation that overflows is an error.
    let b = rect_body(1, 1, 1, 1, i64::MAX, 0);
    assert!(matches!(
        decode(20, &b, &mut m),
        Err(OasisError::IntegerOverflow { .. })
    ));
}

#[test]
fn repetition_type_0_reuses_previous() {
    let mut m = ModalState::new();
    // R=1 with type 0 before any repetition (§7.6.14).
    let mut b = rect_body(1, 1, 1, 1, 0, 0);
    b[0] |= 0b100;
    b.push(0);
    assert_eq!(unset(decode(20, &b, &mut m)), "repetition");
    let mut b = rect_body(1, 1, 1, 1, 0, 0);
    b[0] |= 0b100;
    rep_line_x(&mut b, 5, 20);
    assert_eq!(rect(el(20, &b, &mut m)).repetition, Some(line_x(5, 20)));
    // A text reuses the same modal repetition.
    let mut b = vec![0b0100_0111];
    astring(&mut b, "T");
    uint(&mut b, 1);
    uint(&mut b, 1);
    b.push(0);
    let Element::Text(t) = el(19, &b, &mut m) else {
        panic!()
    };
    assert_eq!(t.repetition, Some(line_x(5, 20)));
    // R=0: no repetition, and the modal one is kept.
    assert_eq!(modal_rect(&mut m).repetition, None);
    let r = rect(el(20, &[0b0000_0100, 0], &mut m));
    assert_eq!(r.repetition, Some(line_x(5, 20)));
}

#[test]
fn cell_record_resets_modal_state() {
    // CELL, rectangle, XYRELATIVE, rectangle, CELL, rectangle: the layer, xy-mode and position
    // set in the first cell do not leak into the second (§10.1, §21.2).
    let mut recs = cell("A");
    recs.extend(rec(20, &rect_body(1, 2, 3, 4, 5, 0)));
    recs.extend(rec(16, &[]));
    recs.extend(rec(20, &rect_body(1, 2, 3, 4, 5, 0)));
    recs.extend(cell("B"));
    let mut b = vec![0b0111_1000];
    uint(&mut b, 3);
    uint(&mut b, 4);
    sint(&mut b, 5);
    recs.extend(rec(20, &b));
    let bytes = file(&recs, Scheme::None);
    let (mut reader, _) = RecordReader::new(&bytes, ReadOptions::default()).unwrap();
    let mut m = ModalState::new();
    let mut seen = Vec::new();
    loop {
        let (result, consumed) = {
            let Some(r) = reader.next().unwrap() else {
                break;
            };
            match r.body {
                Body::Cell(_) => {
                    m.reset();
                    continue;
                }
                Body::XyRelative => {
                    m.set_xy_relative(true);
                    continue;
                }
                Body::Element { mut cursor } => {
                    let e = read_element(r.id, r.offset, &mut cursor, &mut m);
                    (e, cursor.pos())
                }
                other => panic!("unexpected {other:?}"),
            }
        };
        let failed = result.is_err();
        seen.push(result);
        if failed {
            // The rest of the body was not read, so the stream cannot be resumed.
            break;
        }
        reader.finish_element(consumed).unwrap();
    }
    assert_eq!(seen.len(), 3);
    let mut seen = seen.into_iter();
    assert_eq!(rect(seen.next().unwrap().unwrap()).at, Point::new(5, 0));
    assert_eq!(rect(seen.next().unwrap().unwrap()).at, Point::new(10, 0));
    // Absolute again, from 0, and the layer is gone.
    assert!(matches!(
        seen.next().unwrap(),
        Err(OasisError::ModalUnset {
            variable: "layer",
            ..
        })
    ));
    m.reset();
    let mut b = vec![0b0111_1011];
    for v in [1u64, 2, 3, 4] {
        uint(&mut b, v);
    }
    sint(&mut b, 5);
    sint(&mut b, 0);
    assert_eq!(rect(el(20, &b, &mut m)).at, Point::new(5, 0));
    assert_eq!(unset(decode(20, &[0b0000_0100, 0], &mut m)), "repetition");
}

#[test]
fn modal_unset_is_an_error() {
    let mut m = ModalState::new();
    let mut b = vec![0b0110_0000];
    uint(&mut b, 10);
    uint(&mut b, 20);
    assert_eq!(unset(decode(20, &b, &mut m)), "layer");
    let mut b = vec![0b0110_0001];
    uint(&mut b, 1);
    uint(&mut b, 10);
    uint(&mut b, 20);
    assert_eq!(unset(decode(20, &b, &mut m)), "datatype");
    assert_eq!(
        unset(decode(20, &[0b0000_0011, 1, 1], &mut m)),
        "geometry-w"
    );
}

#[test]
fn unknown_element_id_is_an_error() {
    assert!(matches!(
        decode(3, &[], &mut ModalState::new()),
        Err(OasisError::UnknownRecord { id: 3, .. })
    ));
}

#[test]
fn property_29_repeats_last() {
    let mut m = ModalState::new();
    assert!(matches!(
        read_property(REC_AT, None, &mut m),
        Err(OasisError::ModalUnset {
            variable: "last-property-name",
            ..
        })
    ));
    let body = |name: Option<PropNameField>, values: Option<Vec<PropValue>>, standard| {
        Some(PropertyBody {
            standard,
            name,
            values,
        })
    };
    assert!(matches!(
        read_property(REC_AT, body(None, Some(vec![]), false), &mut m),
        Err(OasisError::ModalUnset {
            variable: "last-property-name",
            ..
        })
    ));
    assert!(matches!(
        read_property(
            REC_AT,
            body(Some(PropNameField::Ref(1)), None, false),
            &mut m
        ),
        Err(OasisError::ModalUnset {
            variable: "last-value-list",
            ..
        })
    ));
    let first = read_property(
        REC_AT,
        body(
            Some(PropNameField::Name("P".into())),
            Some(vec![PropValue::UInt(1)]),
            true,
        ),
        &mut m,
    )
    .unwrap();
    assert_eq!(
        first,
        Property {
            name: NameRef::Name("P".into()),
            values: vec![PropValue::UInt(1)],
            standard: true,
        }
    );
    assert_eq!(read_property(REC_AT, None, &mut m).unwrap(), first);
    // C=0: last-property-name with a new value list.
    let p = read_property(
        REC_AT,
        body(None, Some(vec![PropValue::SInt(-2)]), false),
        &mut m,
    )
    .unwrap();
    assert_eq!(p.name, NameRef::Name("P".into()));
    assert_eq!(p.values, vec![PropValue::SInt(-2)]);
    // V=1: last-value-list with a new name reference.
    let p = read_property(
        REC_AT,
        body(Some(PropNameField::Ref(4)), None, false),
        &mut m,
    )
    .unwrap();
    assert_eq!(p.name, NameRef::Number(4));
    assert_eq!(p.values, vec![PropValue::SInt(-2)]);
    assert_eq!(read_property(REC_AT, None, &mut m).unwrap(), p);
    // CELL clears both.
    m.reset();
    assert!(read_property(REC_AT, None, &mut m).is_err());
}

// Info bits not covered above: the R bit on every record kind that carries it, Y on record 18,
// and real placement values that are not finite or not positive (§22.10).

#[test]
fn repetition_bit_on_every_element_record() {
    let rep = || {
        let mut b = Vec::new();
        rep_line_x(&mut b, 3, 10);
        b
    };
    let want = Some(line_x(3, 10));
    let mut m = ModalState::new();

    // Record 18: C=1 N=1 X=0 Y=0 R=1 M=0 A=0 F=0.
    let mut b = vec![0b1100_1000];
    uint(&mut b, 4);
    b.extend(rep());
    let Element::Placement(p) = el(18, &b, &mut m) else {
        panic!()
    };
    assert_eq!(p.repetition, want);

    // POLYGON: 0 0 P=1 X=0 Y=0 R=1 D=1 L=1, point list type 2: east, north, west.
    let mut b = vec![0b0010_0111];
    uint(&mut b, 1);
    uint(&mut b, 0);
    b.extend([2, 3, 20, 13, 22]);
    b.extend(rep());
    let Element::Polygon(p) = el(21, &b, &mut m) else {
        panic!()
    };
    assert_eq!(p.repetition, want);

    // PATH, CTRAPEZOID and XGEOMETRY: the shared bodies with R switched on and the repetition
    // after the position.
    let mut b = path_body(0b0101, None, None); // flush at both ends
    b[0] |= 0b100;
    b.extend(rep());
    assert_eq!(path(el(22, &b, &mut m)).repetition, want);

    let mut b = ctrap_body(0, Some(10), Some(10));
    b[0] |= 0b100;
    b.extend(rep());
    let Element::CTrapezoid(t) = el(26, &b, &mut m) else {
        panic!()
    };
    assert_eq!(t.repetition, want);

    let mut b = vec![0b0001_1111];
    uint(&mut b, 7);
    uint(&mut b, 1);
    uint(&mut b, 2);
    bstring(&mut b, &[1]);
    sint(&mut b, 8);
    sint(&mut b, 9);
    b.extend(rep());
    let Element::XGeometry(x) = el(33, &b, &mut m) else {
        panic!()
    };
    assert_eq!(x.repetition, want);
}

#[test]
fn placement_18_y_bit_reads_only_y() {
    let mut m = ModalState::new();
    // C=1 N=1 X=0 Y=1: only y is present; x keeps its modal value, which starts at 0.
    let mut b = vec![0b1101_0000];
    uint(&mut b, 4);
    sint(&mut b, -9);
    let Element::Placement(p) = el(18, &b, &mut m) else {
        panic!()
    };
    assert_eq!(p.at, Point::new(0, -9));
}

#[test]
fn placement_18_rejects_negative_magnification_and_infinite_angle() {
    let mut m = ModalState::new();
    // Give placement-cell a value so C=0 below is not the error.
    let mut b = vec![0b1100_0000];
    uint(&mut b, 4);
    el(18, &b, &mut m);
    let mut b = vec![0b0000_0100];
    real_f64(&mut b, -2.0);
    assert!(matches!(
        decode(18, &b, &mut m),
        Err(OasisError::InvalidValue {
            what: "placement magnification",
            ..
        })
    ));
    for angle in [f64::INFINITY, f64::NEG_INFINITY] {
        let mut b = vec![0b0000_0010];
        real_f64(&mut b, angle);
        assert!(matches!(
            decode(18, &b, &mut m),
            Err(OasisError::InvalidValue {
                what: "placement angle",
                ..
            })
        ));
    }
}
