// SPDX-License-Identifier: MIT OR Apache-2.0
//! `outline_of` against the GDSII conversion that shares its vertex rules.
use rectilis_geom::{Point, Rect};
use rectilis_oasis::{
    CTrapezoid, Cell, Circle, ConvertOptions, Element, NameRef, OasisLibrary, Outline, Path,
    Placement, Polygon, Rectangle, Text, Trapezoid, XGeometry, outline_of, to_gds_library,
};

fn lib_of(e: Element) -> OasisLibrary {
    OasisLibrary {
        version: "1.0".into(),
        unit: 1000.0,
        cells: vec![Cell {
            name: "TOP".into(),
            elements: vec![e],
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

fn boundaries(lib: &rectilis_gds::Library) -> Vec<Vec<Point>> {
    lib.structures[0]
        .elements
        .iter()
        .filter_map(|e| match e {
            rectilis_gds::Element::Boundary(b) => Some(b.points.clone()),
            _ => None,
        })
        .collect()
}

fn p(x: i64, y: i64) -> Point {
    Point::new(x, y)
}

const SEGMENTS: u32 = 16;

fn opts() -> ConvertOptions {
    ConvertOptions {
        circle_segments: SEGMENTS,
        ..ConvertOptions::default()
    }
}

/// The outline and the converted boundary points of a one-element library.
fn both(e: &Element) -> (Option<Outline>, Option<Vec<Point>>) {
    let outline = outline_of(e, SEGMENTS).unwrap();
    let gds = to_gds_library(&lib_of(e.clone()), &opts()).unwrap();
    let mut b = boundaries(&gds);
    assert!(b.len() <= 1);
    (outline, b.pop())
}

/// The corner order `to_gds_library` gives a rectangle.
fn rect_points(r: Rect) -> Vec<Point> {
    vec![r.min, p(r.max.x, r.min.y), r.max, p(r.min.x, r.max.y)]
}

#[test]
fn outline_of_agrees_with_convert() {
    let mut polygons = 0;
    let rectangle = Element::Rectangle(Rectangle {
        layer: 1,
        datatype: 0,
        at: p(-5, 7),
        width: 30,
        height: 12,
        repetition: None,
        properties: vec![],
    });
    let (o, b) = both(&rectangle);
    let Some(Outline::Rect(r)) = o else {
        panic!("{o:?}")
    };
    assert_eq!(r, Rect::from_points(p(-5, 7), p(25, 19)));
    assert_eq!(Some(rect_points(r)), b);

    let polygon = Element::Polygon(Polygon {
        layer: 1,
        datatype: 0,
        points: vec![p(0, 0), p(10, 0), p(10, 10), p(5, 15), p(0, 10)],
        repetition: None,
        properties: vec![],
    });
    let (o, b) = both(&polygon);
    assert_eq!(o, Some(Outline::Polygon(b.clone().unwrap())));
    polygons += 1;

    for (vertical, da, db) in [(false, 3, -2), (true, -4, 5), (false, 0, 0), (true, 0, 2)] {
        let t = Element::Trapezoid(Trapezoid {
            layer: 1,
            datatype: 0,
            at: p(2, 3),
            width: 20,
            height: 30,
            vertical,
            delta_a: da,
            delta_b: db,
            repetition: None,
            properties: vec![],
        });
        let (o, b) = both(&t);
        assert_eq!(o, b.map(Outline::Polygon), "{vertical} {da} {db}");
        polygons += 1;
    }

    // Every ctrapezoid type with the first of these boxes the type accepts.
    let mut fitted = 0;
    for ctype in 0..=25u8 {
        for (w, h) in [(10, 20), (10, 10), (20, 10), (20, 40), (40, 20)] {
            let t = Element::CTrapezoid(CTrapezoid {
                layer: 1,
                datatype: 0,
                at: p(-3, 4),
                ctype,
                width: w,
                height: h,
                repetition: None,
                properties: vec![],
            });
            let converted = to_gds_library(&lib_of(t.clone()), &opts());
            let outline = outline_of(&t, SEGMENTS);
            assert_eq!(converted.is_ok(), outline.is_ok(), "type {ctype} {w}x{h}");
            if let Ok(converted) = converted {
                let b = boundaries(&converted).pop();
                assert_eq!(outline.unwrap(), b.map(Outline::Polygon), "type {ctype}");
                fitted += 1;
                break;
            }
        }
    }
    assert_eq!(fitted, 26);

    for radius in [1u64, 2, 50, 1000] {
        let c = Element::Circle(Circle {
            layer: 1,
            datatype: 0,
            centre: p(100, -100),
            radius,
            repetition: None,
            properties: vec![],
        });
        let (o, b) = both(&c);
        assert_eq!(o, b.map(Outline::Polygon), "radius {radius}");
    }
    assert!(polygons > 0);
}

#[test]
fn degenerate_shapes_have_no_outline() {
    let flat = Element::Rectangle(Rectangle {
        layer: 1,
        datatype: 0,
        at: p(0, 0),
        width: 0,
        height: 10,
        repetition: None,
        properties: vec![],
    });
    assert_eq!(both(&flat), (None, None));
    let dot = Element::Circle(Circle {
        layer: 1,
        datatype: 0,
        centre: p(0, 0),
        radius: 0,
        repetition: None,
        properties: vec![],
    });
    assert_eq!(both(&dot), (None, None));
}

#[test]
fn path_and_non_geometry_elements() {
    let path = Element::Path(Path {
        layer: 1,
        datatype: 0,
        half_width: 5,
        start_extension: 5,
        end_extension: 0,
        points: vec![p(0, 0), p(100, 0)],
        repetition: None,
        properties: vec![],
    });
    assert_eq!(
        outline_of(&path, SEGMENTS).unwrap(),
        Some(Outline::Path {
            points: vec![p(0, 0), p(100, 0)],
            half_width: 5,
            start_extension: 5,
            end_extension: 0,
        })
    );
    let placement = Element::Placement(Placement {
        cell: NameRef::Name("SUB".into()),
        at: p(0, 0),
        flip: false,
        magnification: 1.0,
        angle_deg: 0.0,
        repetition: None,
        properties: vec![],
    });
    let text = Element::Text(Text {
        string: NameRef::Name("t".into()),
        layer: 1,
        texttype: 0,
        at: p(0, 0),
        repetition: None,
        properties: vec![],
    });
    let x = Element::XGeometry(XGeometry {
        layer: 1,
        datatype: 0,
        attribute: 3,
        data: vec![1, 2],
        at: p(0, 0),
        repetition: None,
        properties: vec![],
    });
    for e in [placement, text, x] {
        assert_eq!(outline_of(&e, SEGMENTS).unwrap(), None);
    }
}

#[test]
fn circle_with_too_few_segments_is_an_error() {
    let c = Element::Circle(Circle {
        layer: 1,
        datatype: 0,
        centre: p(0, 0),
        radius: 10,
        repetition: None,
        properties: vec![],
    });
    assert!(outline_of(&c, 2).is_err());
}
