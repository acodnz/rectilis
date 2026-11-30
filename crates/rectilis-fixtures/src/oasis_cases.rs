// SPDX-License-Identifier: MIT OR Apache-2.0
//! The named OASIS fixture cases. Each is an [`OasisLibrary`] with the [`WriteOptions`] that
//! shape its bytes, built to exercise one group of record kinds from the draft (§22 to §34) or
//! one file structure (§13, §14, §35).
//!
//! The writer picks point list and repetition types by content, so a case reaches a type by
//! giving it geometry that only that type fits. It writes point list types 2, 3 and 4 and
//! repetition types 1, 2, 3, 4, 6, 8, 9 and 10 only. Point list types 0, 1 and 5, repetition types
//! 5, 7 and 11, and XNAME records (the model has none) come from the hand-assembled byte streams
//! in `oasis_raw.rs`.

use rectilis_geom::Point;
use rectilis_oasis::{
    CTrapezoid, Cell, Circle, Element, NameMode, NameRef, OasisLibrary, Path, Placement, Polygon,
    PropValue, Property, Rectangle, Repetition, Text, Trapezoid, Validation, WriteOptions,
    XGeometry,
};

use crate::Exactness;

/// One OASIS fixture: the library, how to write it, and how closely the oracle must agree.
pub struct OasisFixtureCase {
    /// The case's name, which is also its file's.
    pub name: &'static str,
    /// The cell a reader should start from.
    pub top: String,
    /// How closely a comparison against the oracle must agree.
    pub exactness: Exactness,
    /// The library itself.
    pub library: OasisLibrary,
    /// The options its bytes are written with.
    pub options: WriteOptions,
}

fn p(x: i64, y: i64) -> Point {
    Point::new(x, y)
}

fn pts(v: &[(i64, i64)]) -> Vec<Point> {
    v.iter().map(|&(x, y)| p(x, y)).collect()
}

fn name(s: &str) -> NameRef {
    NameRef::Name(s.to_string())
}

fn plain_options() -> WriteOptions {
    WriteOptions {
        names: NameMode::Inline,
        strict: false,
        cblocks: false,
        validation: Validation::None,
        table_offsets_in_end: false,
        use_modal: false,
    }
}

fn cell(name: &str, elements: Vec<Element>) -> Cell {
    Cell {
        name: name.to_string(),
        elements,
        properties: vec![],
        name_properties: vec![],
    }
}

fn library(cells: Vec<Cell>) -> OasisLibrary {
    OasisLibrary {
        version: "1.0".to_string(),
        unit: 1000.0,
        cells,
        layer_names: vec![],
        properties: vec![],
        name_table_properties: vec![],
        table_offsets: None,
        was_gzipped: false,
    }
}

fn case(
    name: &'static str,
    exactness: Exactness,
    options: WriteOptions,
    cells: Vec<Cell>,
) -> OasisFixtureCase {
    OasisFixtureCase {
        name,
        top: "TOP".to_string(),
        exactness,
        library: library(cells),
        options,
    }
}

fn rect(layer: u64, at: (i64, i64), width: u64, height: u64) -> Rectangle {
    Rectangle {
        layer,
        datatype: 0,
        at: p(at.0, at.1),
        width,
        height,
        repetition: None,
        properties: vec![],
    }
}

fn polygon(layer: u64, points: &[(i64, i64)]) -> Polygon {
    Polygon {
        layer,
        datatype: 0,
        points: pts(points),
        repetition: None,
        properties: vec![],
    }
}

fn path(layer: u64, half_width: u64, ext: (i64, i64), points: &[(i64, i64)]) -> Path {
    Path {
        layer,
        datatype: 0,
        half_width,
        start_extension: ext.0,
        end_extension: ext.1,
        points: pts(points),
        repetition: None,
        properties: vec![],
    }
}

fn text(layer: u64, texttype: u64, s: &str, at: (i64, i64)) -> Text {
    Text {
        string: name(s),
        layer,
        texttype,
        at: p(at.0, at.1),
        repetition: None,
        properties: vec![],
    }
}

fn place(cell: &str, at: (i64, i64), flip: bool, mag: f64, angle: f64) -> Placement {
    Placement {
        cell: name(cell),
        at: p(at.0, at.1),
        flip,
        magnification: mag,
        angle_deg: angle,
        repetition: None,
        properties: vec![],
    }
}

fn prop(key: &str, values: Vec<PropValue>) -> Property {
    Property {
        name: name(key),
        values,
        standard: false,
    }
}

/// An asymmetric L shape, so every rotation and mirror gives a distinct region.
fn l_shape(layer: u64) -> Element {
    Element::Polygon(polygon(
        layer,
        &[(0, 0), (40, 0), (40, 10), (10, 10), (10, 30), (0, 30)],
    ))
}

fn sub_l() -> Cell {
    cell("SUB", vec![l_shape(1)])
}

fn rect_square_and_plain() -> OasisFixtureCase {
    let elements = vec![
        Element::Rectangle(rect(1, (0, 0), 100, 100)),
        Element::Rectangle(rect(1, (200, 0), 100, 60)),
        Element::Rectangle(rect(2, (-300, -200), 50, 400)),
        Element::Rectangle(rect(3, (0, 300), 1, 1)),
        Element::Rectangle(Rectangle {
            datatype: 7,
            ..rect(4, (200, 300), 80, 80)
        }),
    ];
    case(
        "rect_square_and_plain",
        Exactness::Exact,
        plain_options(),
        vec![cell("TOP", elements)],
    )
}

fn polygons_pointlist_types() -> OasisFixtureCase {
    let elements = vec![
        // Manhattan, closing vector manhattan: list type 2.
        Element::Polygon(polygon(
            1,
            &[(0, 0), (100, 0), (100, 50), (50, 50), (50, 100), (0, 100)],
        )),
        // Octangular edges and closing vector: type 3.
        Element::Polygon(polygon(
            2,
            &[(200, 0), (260, 0), (300, 40), (300, 100), (260, 100)],
        )),
        // The closing vector of this octangular list is not octangular, so it needs type 4.
        Element::Polygon(polygon(3, &[(400, 0), (500, 0), (500, 50), (450, 100)])),
        // Any angle: type 4.
        Element::Polygon(polygon(4, &[(0, 300), (110, 310), (97, 389), (13, 371)])),
        // Large and negative deltas.
        Element::Polygon(polygon(
            5,
            &[(-5000, -5000), (6000, -4000), (5000, 7000), (-4500, 6500)],
        )),
        // A triangle.
        Element::Polygon(polygon(6, &[(700, 300), (900, 300), (700, 460)])),
    ];
    case(
        "polygons_pointlist_types",
        Exactness::Exact,
        plain_options(),
        vec![cell("TOP", elements)],
    )
}

fn paths_extension_schemes() -> OasisFixtureCase {
    let elements = vec![
        // Flush ends (scheme 1).
        Element::Path(path(1, 10, (0, 0), &[(0, 0), (200, 0)])),
        // Both ends extended by the half-width (scheme 2).
        Element::Path(path(1, 10, (10, 10), &[(0, 100), (200, 100)])),
        // Explicit extensions, different at each end (scheme 3).
        Element::Path(path(1, 10, (25, 5), &[(0, 200), (200, 200)])),
        // Negative extension at the start.
        Element::Path(path(1, 10, (-5, 30), &[(0, 300), (200, 300)])),
        // A new width after a half-width scheme, with the end back at flush.
        Element::Path(path(2, 20, (20, 0), &[(300, 0), (300, 200)])),
        Element::Path(path(2, 5, (0, 5), &[(400, 0), (400, 200), (550, 200)])),
        // A single-vertex path is degenerate; keep a bent one with 90 degree corners.
        Element::Path(path(
            3,
            15,
            (15, 15),
            &[(0, 500), (200, 500), (200, 700), (400, 700)],
        )),
    ];
    case(
        "paths_extension_schemes",
        Exactness::Exact,
        plain_options(),
        vec![cell("TOP", elements)],
    )
}

fn trapezoids_both_orientations() -> OasisFixtureCase {
    let trap = |layer, at: (i64, i64), w, h, vertical, a, b| {
        Element::Trapezoid(Trapezoid {
            layer,
            datatype: 0,
            at: p(at.0, at.1),
            width: w,
            height: h,
            vertical,
            delta_a: a,
            delta_b: b,
            repetition: None,
            properties: vec![],
        })
    };
    let elements = vec![
        // Horizontal pair (record 23 with both deltas).
        trap(1, (0, 0), 100, 60, false, 20, 30),
        // Delta-b of 0 (record 24) and delta-a of 0 (record 25).
        trap(1, (200, 0), 100, 60, false, 20, 0),
        trap(1, (400, 0), 100, 60, false, 0, 30),
        // Vertical orientation of the same three.
        trap(2, (0, 200), 100, 80, true, 20, 30),
        trap(2, (200, 200), 100, 80, true, 20, 0),
        trap(2, (400, 200), 100, 80, true, 0, 30),
        // Negative deltas.
        trap(3, (0, 400), 100, 60, false, -20, -30),
        trap(3, (200, 400), 100, 80, true, -20, 10),
    ];
    case(
        "trapezoids_both_orientations",
        Exactness::Exact,
        plain_options(),
        vec![cell("TOP", elements)],
    )
}

fn ctrapezoid_all_types() -> OasisFixtureCase {
    ctrapezoid_case("ctrapezoid_all_types", plain_options())
}

/// The same records written with modal variables, which leave the dimensions of the records after
/// types 20 to 23 to the writer's choice (see the writer's notes on section 29.7).
fn ctrapezoid_modal() -> OasisFixtureCase {
    let options = WriteOptions {
        use_modal: true,
        ..plain_options()
    };
    ctrapezoid_case("ctrapezoid_modal", options)
}

fn ctrapezoid_case(name: &'static str, options: WriteOptions) -> OasisFixtureCase {
    let mut elements = Vec::new();
    for ctype in 0u8..=25 {
        let col = i64::from(ctype % 7);
        let row = i64::from(ctype / 7);
        // Each type's box rules (§29.6, §29.8).
        let (w, h) = match ctype {
            0..=3 => (80, 40),
            4..=7 => (100, 40),
            8..=11 => (40, 80),
            12..=15 => (40, 100),
            16..=19 | 25 => (60, 60),
            20 | 21 => (80, 40),
            22 | 23 => (40, 80),
            _ => (60, 40),
        };
        elements.push(Element::CTrapezoid(CTrapezoid {
            layer: 1 + u64::from(ctype % 3),
            datatype: 0,
            at: p(col * 200, row * 200),
            ctype,
            width: w,
            height: h,
            repetition: None,
            properties: vec![],
        }));
    }
    case(name, Exactness::Exact, options, vec![cell("TOP", elements)])
}

fn circles() -> OasisFixtureCase {
    let circle = |layer, c: (i64, i64), radius| {
        Element::Circle(Circle {
            layer,
            datatype: 0,
            centre: p(c.0, c.1),
            radius,
            repetition: None,
            properties: vec![],
        })
    };
    let elements = vec![
        circle(1, (0, 0), 500),
        circle(1, (1500, 0), 200),
        circle(2, (0, 1500), 50),
        // Tiny radii: the converted polygon may repeat vertices.
        circle(3, (1000, 1000), 1),
        circle(3, (1100, 1000), 2),
        circle(3, (1200, 1000), 3),
    ];
    case(
        "circles",
        Exactness::Approx,
        plain_options(),
        vec![cell("TOP", elements)],
    )
}

fn texts() -> OasisFixtureCase {
    let child = cell(
        "SUB",
        vec![Element::Text(text(5, 0, "in_child", (10, 20))), l_shape(1)],
    );
    let top = cell(
        "TOP",
        vec![
            Element::Text(text(1, 0, "alpha", (0, 0))),
            Element::Text(text(1, 3, "beta", (-100, 250))),
            Element::Text(text(7, 9, "gamma", (5000, -5000))),
            Element::Text(text(1, 0, "alpha", (300, 300))),
            Element::Placement(place("SUB", (1000, 0), false, 1.0, 0.0)),
            Element::Placement(place("SUB", (2000, 0), true, 1.0, 90.0)),
        ],
    );
    case("texts", Exactness::Exact, plain_options(), vec![child, top])
}

fn placements_90() -> OasisFixtureCase {
    let mut elements = Vec::new();
    for (i, angle) in [0.0, 90.0, 180.0, 270.0].into_iter().enumerate() {
        for (j, flip) in [false, true].into_iter().enumerate() {
            elements.push(Element::Placement(place(
                "SUB",
                (i as i64 * 200, j as i64 * 200),
                flip,
                1.0,
                angle,
            )));
        }
    }
    case(
        "placements_90",
        Exactness::Exact,
        plain_options(),
        vec![sub_l(), cell("TOP", elements)],
    )
}

fn placements_real() -> OasisFixtureCase {
    let mut elements = Vec::new();
    for (i, (mag, angle, flip)) in [
        (0.5, 0.0, false),
        (2.0, 0.0, false),
        (0.5, 30.0, false),
        (2.0, 30.0, true),
        (1.0, 30.0, false),
        (2.0, 45.0, false),
        (1.0, 90.5, true),
    ]
    .into_iter()
    .enumerate()
    {
        elements.push(Element::Placement(place(
            "SUB",
            (i as i64 * 300, 0),
            flip,
            mag,
            angle,
        )));
    }
    case(
        "placements_real",
        Exactness::Approx,
        plain_options(),
        vec![sub_l(), cell("TOP", elements)],
    )
}

/// One repetition of each kind the writer emits: grid (types 1 and 8), line (2, 3 and 9) and
/// explicit offsets (4, 6 and 10).
fn all_repetitions() -> Vec<Repetition> {
    vec![
        Repetition::Grid {
            cols: 3,
            rows: 2,
            col_step: p(60, 0),
            row_step: p(0, 50),
        },
        Repetition::Grid {
            cols: 2,
            rows: 3,
            col_step: p(60, 20),
            row_step: p(-15, 70),
        },
        Repetition::Line {
            count: 4,
            step: p(70, 0),
        },
        Repetition::Line {
            count: 3,
            step: p(0, 80),
        },
        Repetition::Line {
            count: 3,
            step: p(40, 55),
        },
        Repetition::Explicit {
            offsets: pts(&[(0, 0), (50, 0), (170, 0), (200, 0)]),
        },
        Repetition::Explicit {
            offsets: pts(&[(0, 0), (0, 40), (0, 130)]),
        },
        Repetition::Explicit {
            offsets: pts(&[(0, 0), (30, 40), (-20, 90), (60, -10)]),
        },
    ]
}

fn repetitions_all_types_on_placements() -> OasisFixtureCase {
    let mut elements = Vec::new();
    for (i, rep) in all_repetitions().into_iter().enumerate() {
        let mut pl = place("SUB", (0, i as i64 * 600), false, 1.0, 0.0);
        pl.repetition = Some(rep);
        elements.push(Element::Placement(pl));
    }
    case(
        "repetitions_all_types_on_placements",
        Exactness::Exact,
        plain_options(),
        vec![sub_l(), cell("TOP", elements)],
    )
}

fn repetitions_all_types_on_geometry() -> OasisFixtureCase {
    let mut elements = Vec::new();
    for (i, rep) in all_repetitions().into_iter().enumerate() {
        let y = i as i64 * 600;
        let layer = 1 + (i as u64 % 4);
        elements.push(Element::Rectangle(Rectangle {
            repetition: Some(rep.clone()),
            ..rect(layer, (0, y), 20, 15)
        }));
        elements.push(Element::Polygon(Polygon {
            repetition: Some(rep.clone()),
            ..polygon(
                5,
                &[(0, y + 100), (30, y + 100), (30, y + 120), (0, y + 140)],
            )
        }));
        elements.push(Element::Path(Path {
            repetition: Some(rep.clone()),
            ..path(6, 4, (0, 0), &[(0, y + 200), (25, y + 200), (25, y + 230)])
        }));
        elements.push(Element::Text(Text {
            repetition: Some(rep),
            ..text(7, 0, "rep", (0, y + 300))
        }));
    }
    case(
        "repetitions_all_types_on_geometry",
        Exactness::Exact,
        plain_options(),
        vec![cell("TOP", elements)],
    )
}

/// The content shared by the three naming cases: cell, text and property names.
fn names_cells() -> Vec<Cell> {
    let mut leaf = cell(
        "LEAF",
        vec![l_shape(1), Element::Text(text(9, 0, "leaf_label", (5, 5)))],
    );
    leaf.properties = vec![prop("note", vec![PropValue::AString("leaf".to_string())])];
    let mid = cell(
        "MID",
        vec![
            Element::Placement(place("LEAF", (0, 0), false, 1.0, 0.0)),
            Element::Placement(place("LEAF", (100, 0), true, 1.0, 90.0)),
            Element::Text(text(9, 0, "mid_label", (0, 200))),
        ],
    );
    let mut rect_with_props = rect(2, (0, 0), 30, 30);
    rect_with_props.properties = vec![
        prop("count", vec![PropValue::UInt(3)]),
        prop(
            "pair",
            vec![PropValue::AString("a".to_string()), PropValue::SInt(-4)],
        ),
    ];
    let top = cell(
        "TOP",
        vec![
            Element::Placement(place("MID", (0, 0), false, 1.0, 0.0)),
            Element::Placement(place("MID", (500, 0), false, 1.0, 180.0)),
            Element::Text(text(9, 0, "mid_label", (0, -100))),
            Element::Text(text(9, 1, "top_label", (50, -100))),
            Element::Rectangle(rect_with_props),
        ],
    );
    vec![leaf, mid, top]
}

fn names_inline() -> OasisFixtureCase {
    case(
        "names_inline",
        Exactness::Exact,
        plain_options(),
        names_cells(),
    )
}

fn names_implicit() -> OasisFixtureCase {
    case(
        "names_implicit",
        Exactness::Exact,
        WriteOptions {
            names: NameMode::ImplicitNumbers,
            ..plain_options()
        },
        names_cells(),
    )
}

fn names_explicit_forward_refs() -> OasisFixtureCase {
    case(
        "names_explicit_forward_refs",
        Exactness::Exact,
        WriteOptions {
            names: NameMode::ExplicitNumbers,
            ..plain_options()
        },
        // Defined in reverse, so placements name cells defined later in the file, and the name
        // tables follow every cell (§13.7).
        names_cells().into_iter().rev().collect(),
    )
}

fn strict_cblock() -> OasisFixtureCase {
    let mut cells = names_cells();
    cells.push(cell(
        "BIG",
        (0..200)
            .map(|i| Element::Rectangle(rect(1 + (i % 5) as u64, (i * 40, (i % 7) * 30), 25, 20)))
            .collect(),
    ));
    cells.push(cell(
        "TOP2",
        vec![
            Element::Placement(place("TOP", (0, 0), false, 1.0, 0.0)),
            Element::Placement(place("BIG", (0, 2000), false, 1.0, 0.0)),
        ],
    ));
    let mut c = case(
        "strict_cblock",
        Exactness::Exact,
        WriteOptions {
            names: NameMode::ExplicitNumbers,
            strict: true,
            cblocks: true,
            validation: Validation::Crc32,
            table_offsets_in_end: false,
            use_modal: false,
        },
        cells,
    );
    c.top = "TOP2".to_string();
    c
}

fn modal_heavy() -> OasisFixtureCase {
    let mut top = Vec::new();
    // Runs of equal layer, datatype, size, position steps and repetitions, so that most fields
    // are omitted in favour of the modal variables (§10).
    for i in 0..6 {
        top.push(Element::Rectangle(rect(1, (i * 100, 0), 40, 40)));
    }
    for i in 0..4 {
        top.push(Element::Rectangle(Rectangle {
            repetition: Some(Repetition::Line {
                count: 3,
                step: p(50, 0),
            }),
            ..rect(2, (i * 300, 200), 20, 20)
        }));
    }
    for i in 0..3 {
        let sq = [(0, 0), (60, 0), (60, 60), (0, 60)];
        top.push(Element::Polygon(polygon(
            3,
            &sq.map(|(x, y)| (x + i * 100, y + 400)),
        )));
    }
    // Same width and extensions with a new width in the middle, then back.
    top.push(Element::Path(path(
        4,
        10,
        (10, 10),
        &[(0, 600), (200, 600)],
    )));
    top.push(Element::Path(path(
        4,
        10,
        (10, 10),
        &[(0, 650), (200, 650)],
    )));
    top.push(Element::Path(path(
        4,
        25,
        (25, 25),
        &[(0, 720), (200, 720)],
    )));
    top.push(Element::Path(path(4, 25, (0, 0), &[(0, 800), (200, 800)])));
    top.push(Element::Path(path(
        4,
        10,
        (10, 10),
        &[(0, 900), (200, 900)],
    )));
    top.push(Element::Text(text(5, 0, "m", (0, 1000))));
    top.push(Element::Text(text(5, 0, "m", (100, 1000))));
    for i in 0..3 {
        top.push(Element::Placement(place(
            "SUB",
            (i * 100, 1100),
            false,
            1.0,
            0.0,
        )));
    }
    top.push(Element::Placement(Placement {
        repetition: Some(Repetition::Grid {
            cols: 2,
            rows: 2,
            col_step: p(80, 0),
            row_step: p(0, 80),
        }),
        ..place("SUB", (0, 1300), false, 1.0, 0.0)
    }));
    top.push(Element::Placement(Placement {
        repetition: Some(Repetition::Grid {
            cols: 2,
            rows: 2,
            col_step: p(80, 0),
            row_step: p(0, 80),
        }),
        ..place("SUB", (400, 1300), false, 1.0, 0.0)
    }));
    case(
        "modal_heavy",
        Exactness::Exact,
        WriteOptions {
            use_modal: true,
            validation: Validation::Checksum32,
            ..plain_options()
        },
        vec![sub_l(), cell("TOP", top)],
    )
}

fn xgeometry_and_xname_ignored() -> OasisFixtureCase {
    let elements = vec![
        Element::Rectangle(rect(1, (0, 0), 100, 100)),
        Element::XGeometry(XGeometry {
            layer: 1,
            datatype: 0,
            attribute: 7,
            data: vec![1, 2, 3, 4],
            at: p(500, 500),
            repetition: None,
            properties: vec![],
        }),
        Element::Rectangle(rect(2, (200, 0), 100, 100)),
    ];
    case(
        "xgeometry_and_xname_ignored",
        Exactness::Exact,
        plain_options(),
        vec![cell("TOP", elements)],
    )
}

/// Shapes kept with their repetitions, for the tests that compare repeated shapes with their
/// copies (Task 19): grids along the axes and skewed, lines, explicit offsets, overlapping copies,
/// Manhattan and any-angle polygons and paths, placed with every kind of transform the query can
/// keep exact (right angles, mirrors, whole magnifications) and two it cannot (30 degrees, a
/// magnification of 1.5), and once more inside a skewed array of placements. Some steps are
/// multiples of 8 and some are not, so a viewer drawing at a coarse level sees both. Not part of
/// [`oasis_cases`]: the oracle and conversion tests do not need it.
pub fn instancing_case() -> OasisFixtureCase {
    // Offsets of the explicit repetition: scattered, on a lattice of 4, in a fixed order, from
    // the origin as OASIS requires.
    let mut explicit = vec![p(0, 0)];
    let mut s: u64 = 0x9e37_79b9_7f4a_7c15;
    for _ in 0..149 {
        s ^= s << 13;
        s ^= s >> 7;
        s ^= s << 17;
        let x = (s % 1500) as i64 * 4;
        let y = ((s >> 20) % 500) as i64 * 4;
        explicit.push(p(x, y));
    }
    let rep = vec![
        Element::Rectangle(Rectangle {
            repetition: Some(Repetition::Grid {
                cols: 40,
                rows: 30,
                col_step: p(128, 0),
                row_step: p(0, 96),
            }),
            ..rect(1, (0, 0), 96, 64)
        }),
        Element::Rectangle(rect(2, (1000, 1000), 3000, 300)),
        Element::Rectangle(Rectangle {
            repetition: Some(Repetition::Grid {
                cols: 20,
                rows: 12,
                col_step: p(200, 24),
                row_step: p(-40, 176),
            }),
            ..rect(2, (32, 16), 40, 40)
        }),
        Element::Polygon(Polygon {
            repetition: Some(Repetition::Line {
                count: 30,
                step: p(150, 0),
            }),
            ..polygon(3, &[(0, 3200), (60, 3200), (60, 3240), (20, 3270)])
        }),
        Element::Polygon(Polygon {
            repetition: Some(Repetition::Explicit { offsets: explicit }),
            ..polygon(
                4,
                &[
                    (0, 3400),
                    (80, 3400),
                    (80, 3430),
                    (30, 3430),
                    (30, 3490),
                    (0, 3490),
                ],
            )
        }),
        Element::Path(Path {
            repetition: Some(Repetition::Grid {
                cols: 12,
                rows: 8,
                col_step: p(200, 0),
                row_step: p(0, 180),
            }),
            ..path(5, 8, (0, 0), &[(0, 5800), (120, 5800), (120, 5900)])
        }),
        Element::Rectangle(Rectangle {
            repetition: Some(Repetition::Line {
                count: 40,
                step: p(12, 0),
            }),
            ..rect(1, (0, 7600), 50, 20)
        }),
        Element::Rectangle(Rectangle {
            repetition: Some(Repetition::Grid {
                cols: 25,
                rows: 4,
                col_step: p(60, 0),
                row_step: p(0, 60),
            }),
            ..rect(6, (10, 7800), 30, 30)
        }),
        Element::Text(Text {
            repetition: Some(Repetition::Line {
                count: 5,
                step: p(300, 0),
            }),
            ..text(7, 0, "rep", (0, 8200))
        }),
    ];
    let placed = |at: (i64, i64), flip: bool, mag: f64, angle: f64| {
        Element::Placement(place("REP", at, flip, mag, angle))
    };
    let top = vec![
        placed((0, 0), false, 1.0, 0.0),
        placed((20_000, 0), false, 1.0, 90.0),
        placed((0, 24_000), true, 1.0, 180.0),
        placed((30_000, 30_000), false, 2.0, 270.0),
        placed((-40_000, 0), false, 3.0, 0.0),
        placed((60_000, 0), false, 1.0, 30.0),
        placed((0, -20_000), false, 1.5, 0.0),
        Element::Placement(Placement {
            repetition: Some(Repetition::Grid {
                cols: 2,
                rows: 2,
                col_step: p(16_000, 2_000),
                row_step: p(-2_000, 16_000),
            }),
            ..place("REP", (80_000, 0), false, 1.0, 90.0)
        }),
        Element::Rectangle(Rectangle {
            repetition: Some(Repetition::Grid {
                cols: 10,
                rows: 10,
                col_step: p(400, 0),
                row_step: p(0, 300),
            }),
            ..rect(9, (-5_000, -5_000), 200, 100)
        }),
    ];
    case(
        "instancing",
        Exactness::Exact,
        plain_options(),
        vec![cell("REP", rep), cell("TOP", top)],
    )
}

/// Every OASIS fixture case, in a stable order.
pub fn oasis_cases() -> Vec<OasisFixtureCase> {
    vec![
        rect_square_and_plain(),
        polygons_pointlist_types(),
        paths_extension_schemes(),
        trapezoids_both_orientations(),
        ctrapezoid_all_types(),
        circles(),
        texts(),
        placements_90(),
        placements_real(),
        repetitions_all_types_on_placements(),
        repetitions_all_types_on_geometry(),
        names_inline(),
        names_implicit(),
        names_explicit_forward_refs(),
        strict_cblock(),
        ctrapezoid_modal(),
        modal_heavy(),
        xgeometry_and_xname_ignored(),
    ]
}
