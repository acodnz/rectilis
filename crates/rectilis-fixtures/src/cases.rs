// SPDX-License-Identifier: MIT OR Apache-2.0
//! The named, hand-built fixture cases.

use rectilis_gds::{
    Aref, Boundary, Element, Library, Path, PathType, Property, Sref, Strans, Structure, Text,
};
use rectilis_geom::Point;
use serde::Serialize;

/// Whether our flatten and the oracle should agree on an identical region with no rounding.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Exactness {
    /// The two must agree exactly.
    Exact,
    /// Rounding is allowed, because the case holds geometry that cannot land on
    /// the grid.
    Approx,
}

/// One hand-built GDSII fixture: the library, and how closely the oracle must agree.
pub struct FixtureCase {
    /// The case's name, which is also its file's.
    pub name: &'static str,
    /// The cell a reader should start from.
    pub top: String,
    /// How closely a comparison against the oracle must agree.
    pub exactness: Exactness,
    /// The library itself.
    pub library: Library,
}

fn p(x: i64, y: i64) -> Point {
    Point::new(x, y)
}

fn pts(v: &[(i64, i64)]) -> Vec<Point> {
    v.iter().map(|&(x, y)| p(x, y)).collect()
}

fn poly(layer: u16, datatype: u16, points: Vec<Point>) -> Element {
    Element::Boundary(Boundary {
        layer,
        datatype,
        points,
        properties: vec![],
    })
}

fn rect(layer: u16, datatype: u16, x0: i64, y0: i64, x1: i64, y1: i64) -> Element {
    poly(
        layer,
        datatype,
        pts(&[(x0, y0), (x1, y0), (x1, y1), (x0, y1)]),
    )
}

fn path(
    layer: u16,
    pathtype: PathType,
    width: i32,
    (bgn_extn, end_extn): (i32, i32),
    points: &[(i64, i64)],
) -> Element {
    Element::Path(Path {
        layer,
        datatype: 0,
        pathtype,
        width,
        bgn_extn,
        end_extn,
        points: pts(points),
        properties: vec![],
    })
}

fn rotated(angle_deg: f64, reflect_x: bool) -> Strans {
    Strans {
        reflect_x,
        angle_deg,
        ..Strans::default()
    }
}

fn sref(sname: &str, strans: Strans, x: i64, y: i64) -> Element {
    Element::Sref(Sref {
        sname: sname.to_string(),
        strans,
        origin: p(x, y),
        properties: vec![],
    })
}

fn aref(
    sname: &str,
    strans: Strans,
    (cols, rows): (u16, u16),
    origin: (i64, i64),
    col_step: (i64, i64),
    row_step: (i64, i64),
) -> Element {
    let (c, r) = (i64::from(cols), i64::from(rows));
    Element::Aref(Aref {
        sname: sname.to_string(),
        strans,
        cols,
        rows,
        origin: p(origin.0, origin.1),
        col_point: p(origin.0 + c * col_step.0, origin.1 + c * col_step.1),
        row_point: p(origin.0 + r * row_step.0, origin.1 + r * row_step.1),
        properties: vec![],
    })
}

fn structure(name: &str, elements: Vec<Element>) -> Structure {
    Structure {
        name: name.to_string(),
        elements,
    }
}

fn library(name: &str, structures: Vec<Structure>) -> Library {
    Library {
        name: name.to_string(),
        user_units_per_dbu: 1e-3,
        meters_per_dbu: 1e-9,
        structures,
    }
}

fn case(
    name: &'static str,
    top: &str,
    exactness: Exactness,
    structures: Vec<Structure>,
) -> FixtureCase {
    FixtureCase {
        name,
        top: top.to_string(),
        exactness,
        library: library(&name.to_uppercase(), structures),
    }
}

/// An asymmetric L shape, so every rotation and mirror gives a distinct region.
fn l_shape(layer: u16) -> Element {
    poly(
        layer,
        0,
        pts(&[(0, 0), (40, 0), (40, 10), (10, 10), (10, 30), (0, 30)]),
    )
}

fn boxes_layers() -> FixtureCase {
    let mut elements = Vec::new();
    let mut x = 0;
    for layer in [0u16, 1, 255, 32768, 65535] {
        for (row, datatype) in [0u16, 1, 255].into_iter().enumerate() {
            let y = row as i64 * 150;
            elements.push(rect(layer, datatype, x, y, x + 100, y + 100));
        }
        x += 150;
    }
    case(
        "boxes_layers",
        "TOP",
        Exactness::Exact,
        vec![structure("TOP", elements)],
    )
}

/// 1,200 small rectangles on three layers in one cell: enough for a tile part to carry fine
/// coverage grids when the cell is tiled.
fn dense_tile() -> FixtureCase {
    let mut elements = Vec::new();
    for i in 0..400i64 {
        for layer in 1..=3u16 {
            let (x, y) = ((i % 20) * 30 + i64::from(layer) * 3, (i / 20) * 30);
            elements.push(rect(layer, 0, x, y, x + 12, y + 9));
        }
    }
    case(
        "dense_tile",
        "TOP",
        Exactness::Exact,
        vec![structure("TOP", elements)],
    )
}

fn polygons_45() -> FixtureCase {
    let octagon = |ox: i64, oy: i64, layer: u16| {
        let q = [
            (10, 0),
            (20, 0),
            (30, 10),
            (30, 20),
            (20, 30),
            (10, 30),
            (0, 20),
            (0, 10),
        ];
        poly(
            layer,
            0,
            q.iter()
                .map(|&(x, y)| p(ox + x * 10, oy + y * 10))
                .collect(),
        )
    };
    let elements = vec![
        octagon(0, 0, 1),
        octagon(400, 0, 2),
        // A diamond.
        poly(
            3,
            0,
            pts(&[(900, 150), (1050, 300), (900, 450), (750, 300)]),
        ),
        // A right triangle with a 45 degree hypotenuse.
        poly(4, 0, pts(&[(0, 500), (300, 500), (300, 800)])),
        // A parallelogram with 45 degree sides.
        poly(5, 0, pts(&[(400, 500), (700, 500), (800, 600), (500, 600)])),
    ];
    case(
        "polygons_45",
        "TOP",
        Exactness::Exact,
        vec![structure("TOP", elements)],
    )
}

fn polygons_any_angle() -> FixtureCase {
    let elements = vec![
        poly(
            1,
            0,
            pts(&[(0, 0), (300, 40), (420, 260), (150, 380), (-60, 200)]),
        ),
        // A thin sliver triangle.
        poly(2, 0, pts(&[(600, 0), (1600, 3), (1100, 40)])),
        // A concave arrowhead.
        poly(3, 0, pts(&[(0, 600), (700, 700), (0, 800), (210, 700)])),
        // A skewed quadrilateral with irrational-looking slopes.
        poly(
            4,
            0,
            pts(&[(900, 500), (1313, 611), (1207, 997), (871, 803)]),
        ),
    ];
    case(
        "polygons_any_angle",
        "TOP",
        Exactness::Exact,
        vec![structure("TOP", elements)],
    )
}

fn paths_manhattan() -> FixtureCase {
    let shape: &[(i64, i64)] = &[(0, 0), (200, 0), (200, 150), (400, 150), (400, 0)];
    let at = |dy: i64| -> Vec<(i64, i64)> { shape.iter().map(|&(x, y)| (x, y + dy)).collect() };
    let elements = vec![
        path(1, PathType::Flush, 20, (0, 0), &at(0)),
        path(2, PathType::HalfWidth, 20, (0, 0), &at(400)),
        path(3, PathType::Custom, 20, (5, 15), &at(800)),
        // A negative width is absolute: 30 database units whatever the magnification.
        path(4, PathType::Flush, -30, (0, 0), &at(1200)),
        path(5, PathType::Custom, 40, (30, 0), &[(600, 0), (600, 300)]),
    ];
    case(
        "paths_manhattan",
        "TOP",
        Exactness::Exact,
        vec![structure("TOP", elements)],
    )
}

fn paths_round_and_diagonal() -> FixtureCase {
    let elements = vec![
        path(1, PathType::Round, 40, (0, 0), &[(0, 0), (300, 0)]),
        path(
            2,
            PathType::Round,
            40,
            (0, 0),
            &[(0, 200), (200, 200), (200, 400)],
        ),
        // A 45 degree bend.
        path(
            3,
            PathType::Flush,
            30,
            (0, 0),
            &[(0, 600), (200, 600), (400, 800)],
        ),
        // A 30 degree bend.
        path(
            4,
            PathType::Flush,
            30,
            (0, 0),
            &[(500, 0), (700, 0), (873, 100)],
        ),
        path(
            5,
            PathType::Custom,
            30,
            (10, 20),
            &[(500, 300), (700, 500), (900, 500)],
        ),
    ];
    case(
        "paths_round_and_diagonal",
        "TOP",
        Exactness::Approx,
        vec![structure("TOP", elements)],
    )
}

fn sref_orthogonal() -> FixtureCase {
    let mut top = Vec::new();
    for (col, angle) in [0.0, 90.0, 180.0, 270.0].into_iter().enumerate() {
        for (row, mirror) in [false, true].into_iter().enumerate() {
            top.push(sref(
                "CELL",
                rotated(angle, mirror),
                col as i64 * 200,
                row as i64 * 200,
            ));
        }
    }
    case(
        "sref_orthogonal",
        "TOP",
        Exactness::Exact,
        vec![
            structure("CELL", vec![l_shape(1), rect(2, 0, 50, 0, 60, 60)]),
            structure("TOP", top),
        ],
    )
}

fn sref_mag_angle() -> FixtureCase {
    let at = |mag: f64, angle_deg: f64, reflect_x: bool| Strans {
        reflect_x,
        mag,
        angle_deg,
        ..Strans::default()
    };
    let top = vec![
        sref("CELL", at(0.5, 0.0, false), 0, 0),
        sref("CELL", at(2.0, 0.0, false), 200, 0),
        sref("CELL", at(1.0, 30.0, false), 500, 0),
        sref("CELL", at(1.5, 30.0, true), 800, 0),
    ];
    case(
        "sref_mag_angle",
        "TOP",
        Exactness::Approx,
        vec![structure("CELL", vec![l_shape(1)]), structure("TOP", top)],
    )
}

fn aref_grid() -> FixtureCase {
    let top = vec![
        aref("UNIT", Strans::default(), (4, 3), (0, 0), (40, 0), (0, 40)),
        // Rotated 90 degrees: the lattice runs along y then -x.
        aref(
            "UNIT",
            rotated(90.0, false),
            (4, 3),
            (500, 0),
            (0, 40),
            (-40, 0),
        ),
        // Mirrored about the x axis: rows run downwards.
        aref(
            "UNIT",
            rotated(0.0, true),
            (4, 3),
            (0, 500),
            (40, 0),
            (0, -40),
        ),
        // Rotated 180 degrees and mirrored.
        aref(
            "UNIT",
            rotated(180.0, true),
            (3, 2),
            (500, 500),
            (-50, 0),
            (0, 50),
        ),
        // A 1 x N array.
        aref(
            "UNIT",
            Strans::default(),
            (1, 6),
            (900, 0),
            (40, 0),
            (0, 40),
        ),
    ];
    case(
        "aref_grid",
        "TOP",
        Exactness::Exact,
        vec![structure("UNIT", vec![l_shape(1)]), structure("TOP", top)],
    )
}

fn aref_skewed() -> FixtureCase {
    let top = vec![
        aref(
            "UNIT",
            Strans::default(),
            (3, 3),
            (0, 0),
            (30, 10),
            (-10, 30),
        ),
        aref(
            "UNIT",
            rotated(90.0, false),
            (4, 2),
            (400, 0),
            (35, 35),
            (-35, 35),
        ),
    ];
    case(
        "aref_skewed",
        "TOP",
        Exactness::Approx,
        vec![structure("UNIT", vec![l_shape(1)]), structure("TOP", top)],
    )
}

fn texts() -> FixtureCase {
    let text = |string: &str, presentation: u16, strans: Strans, x: i64, y: i64| {
        Element::Text(Text {
            layer: 10,
            texttype: 0,
            string: string.to_string(),
            origin: p(x, y),
            strans,
            presentation,
            properties: vec![],
        })
    };
    let leaf = structure(
        "LEAF",
        vec![
            text("leaf", 0x0005, Strans::default(), 10, 20),
            text("leaf_rot", 0x000A, rotated(90.0, true), -30, 40),
        ],
    );
    let mid = structure(
        "MID",
        vec![
            text("mid", 0x0020, rotated(180.0, false), 100, 0),
            sref("LEAF", rotated(90.0, false), 200, 50),
            sref("LEAF", rotated(0.0, true), -200, 50),
        ],
    );
    let top = structure(
        "TOP",
        vec![
            text("top", 0x0000, Strans::default(), 0, 0),
            text("top_mirror", 0x000F, rotated(270.0, true), 500, 500),
            sref("MID", rotated(90.0, true), 1000, 0),
            rect(1, 0, 0, 0, 10, 10),
        ],
    );
    case("texts", "TOP", Exactness::Exact, vec![leaf, mid, top])
}

/// A simple zigzag-topped polygon with exactly `n` distinct vertices (no closing point).
fn zigzag(n: usize) -> Element {
    let k = n - 2;
    let mut points = vec![p(0, 0), p(2 * (k as i64 - 1), 0)];
    for i in (0..k).rev() {
        points.push(p(2 * i as i64, 100 + 10 * (i as i64 % 2)));
    }
    poly(1, 0, points)
}

fn big_polygon_8191() -> FixtureCase {
    case(
        "big_polygon_8191",
        "TOP",
        Exactness::Exact,
        vec![structure("TOP", vec![zigzag(8190)])],
    )
}

fn big_polygon_multi_xy() -> FixtureCase {
    case(
        "big_polygon_multi_xy",
        "TOP",
        Exactness::Exact,
        vec![structure("TOP", vec![zigzag(20_000)])],
    )
}

fn deep_hierarchy() -> FixtureCase {
    const LEVELS: usize = 40;
    let name = |i: usize| format!("L{i:02}");
    let structures = (0..LEVELS)
        .map(|i| {
            let mut elements = vec![rect(i as u16, 0, 0, 0, 20, 10)];
            if i + 1 < LEVELS {
                let strans = if i % 7 == 3 {
                    rotated(90.0, false)
                } else {
                    Strans::default()
                };
                elements.push(sref(&name(i + 1), strans, 25, 5));
            }
            structure(&name(i), elements)
        })
        .collect();
    case("deep_hierarchy", "L00", Exactness::Exact, structures)
}

fn multi_top_unused() -> FixtureCase {
    case(
        "multi_top_unused",
        "TOP_A",
        Exactness::Exact,
        vec![
            structure("SHARED", vec![l_shape(1)]),
            structure(
                "TOP_A",
                vec![
                    rect(2, 0, 0, 0, 100, 100),
                    sref("SHARED", Strans::default(), 200, 0),
                ],
            ),
            structure(
                "TOP_B",
                vec![
                    rect(3, 0, 0, 0, 50, 50),
                    sref("SHARED", rotated(90.0, false), 0, 200),
                ],
            ),
            structure("ZZ_EMPTY", vec![]),
        ],
    )
}

fn properties() -> FixtureCase {
    const LONG: &str = "a property value that is rather long, to exercise string padding rules";
    let props = |pairs: &[(i16, &str)]| -> Vec<Property> {
        pairs
            .iter()
            .map(|&(attr, value)| Property {
                attr,
                value: value.to_string(),
            })
            .collect()
    };
    let boundary = Boundary {
        layer: 1,
        datatype: 0,
        points: pts(&[(0, 0), (100, 0), (100, 100), (0, 100)]),
        properties: props(&[(1, "net_a"), (127, "second"), (2, LONG)]),
    };
    let wire = Path {
        layer: 2,
        datatype: 0,
        pathtype: PathType::Flush,
        width: 20,
        bgn_extn: 0,
        end_extn: 0,
        points: pts(&[(200, 0), (400, 0)]),
        properties: props(&[(5, ""), (6, "wire")]),
    };
    let inst = Sref {
        sname: "CELL".to_string(),
        strans: Strans::default(),
        origin: p(0, 300),
        properties: props(&[(10, "inst_1"), (11, "inst_2"), (12, "inst_3")]),
    };
    case(
        "properties",
        "TOP",
        Exactness::Exact,
        vec![
            structure("CELL", vec![l_shape(3)]),
            structure(
                "TOP",
                vec![
                    Element::Boundary(boundary),
                    Element::Path(wire),
                    Element::Sref(inst),
                ],
            ),
        ],
    )
}

fn units_quarter_nm() -> FixtureCase {
    let mut c = case(
        "units_quarter_nm",
        "TOP",
        Exactness::Exact,
        vec![structure(
            "TOP",
            vec![
                rect(1, 0, 0, 0, 4000, 2000),
                poly(2, 0, pts(&[(0, 3000), (1000, 3000), (500, 4000)])),
            ],
        )],
    );
    c.library.meters_per_dbu = 2.5e-10;
    c.library.user_units_per_dbu = 2.5e-4;
    c
}

/// Children placed with absolute magnification, absolute angle and both, under parents that
/// are magnified, rotated (by 30, 45 and 90 degrees) and mirrored. Each flag gets its own leaf
/// and layer so a difference shows which flag it comes from.
fn strans_abs_flags() -> FixtureCase {
    let flags = |abs_mag: bool, abs_angle: bool, mag: f64, angle_deg: f64| Strans {
        reflect_x: false,
        abs_mag,
        abs_angle,
        mag,
        angle_deg,
    };
    let mid = vec![
        sref("LEAF_MAG", flags(true, false, 1.5, 0.0), 0, 0),
        sref("LEAF_ANGLE", flags(false, true, 1.0, 30.0), 300, 0),
        sref("LEAF_BOTH", flags(true, true, 0.5, 60.0), 600, 0),
        sref(
            "LEAF_BOTH",
            Strans {
                reflect_x: true,
                ..flags(true, true, 2.0, 90.0)
            },
            900,
            0,
        ),
    ];
    let parent = |mag: f64, angle_deg: f64, reflect_x: bool| Strans {
        reflect_x,
        mag,
        angle_deg,
        ..Strans::default()
    };
    let top = vec![
        sref("MID", parent(2.0, 30.0, true), 0, 0),
        sref("MID", parent(2.0, 90.0, true), 5000, 0),
        sref("MID", parent(3.0, 90.0, false), 0, 5000),
        sref("MID", parent(1.0, 45.0, false), 5000, 5000),
        sref("MID", parent(0.5, 0.0, true), 10000, 0),
    ];
    case(
        "strans_abs_flags",
        "TOP",
        Exactness::Approx,
        vec![
            structure("LEAF_ANGLE", vec![l_shape(2)]),
            structure("LEAF_BOTH", vec![l_shape(3)]),
            structure("LEAF_MAG", vec![l_shape(1)]),
            structure("MID", mid),
            structure("TOP", top),
        ],
    )
}

/// Two structures share the name `DUP` with different geometry; the top references `DUP`.
fn duplicate_structure_names() -> FixtureCase {
    case(
        "duplicate_structure_names",
        "TOP",
        Exactness::Exact,
        vec![
            structure("DUP", vec![rect(1, 0, 0, 0, 100, 100)]),
            structure("DUP", vec![rect(2, 0, 200, 0, 300, 50)]),
            structure("TOP", vec![sref("DUP", Strans::default(), 0, 0)]),
        ],
    )
}

/// Every fixture case, in a fixed order.
pub fn cases() -> Vec<FixtureCase> {
    vec![
        boxes_layers(),
        polygons_45(),
        polygons_any_angle(),
        paths_manhattan(),
        paths_round_and_diagonal(),
        sref_orthogonal(),
        sref_mag_angle(),
        aref_grid(),
        aref_skewed(),
        texts(),
        big_polygon_8191(),
        big_polygon_multi_xy(),
        deep_hierarchy(),
        multi_top_unused(),
        properties(),
        units_quarter_nm(),
        strans_abs_flags(),
        duplicate_structure_names(),
        dense_tile(),
    ]
}

/// Cases for the viewer's golden images (`rectilis-viewer/tests/golden`). They are written beside the
/// others but are not in `cases()` or the manifest, so the oracle and conversion tests, which walk
/// those, do not meet them.
///
/// `summary_blocks` is solid area made of many small things, so that a view far enough out for the
/// index to answer with cell boxes and densities still has plenty of pixels that differ from an
/// empty picture: a 512 x 512 array of solid 8 dbu cells on layer 1, a second of cells holding
/// layers 2 and 3 in a 4 dbu checkerboard beside it, and 160 x 160 flat squares of 16 dbu at a pitch of 20 on layer 4
/// below them. The layout is 8,192 dbu wide and 7,596 high.
///
/// `fine_lattice` is 257 x 257 squares of 8 dbu at a pitch of 10 on layer 1, five 100 x 100 squares
/// on layer 2 and a 1,000 x 400 rectangle on layer 3, in one cell: with 66,049 shapes the cell is tiled by default and
/// its tile parts carry fine coverage grids, so a view far enough out is answered with
/// `CoverageGrid`s without decoding the shapes.
pub fn viewer_cases() -> Vec<FixtureCase> {
    let mut lattice = Vec::new();
    for i in 0..257i64 {
        for j in 0..257i64 {
            lattice.push(rect(1, 0, i * 10, j * 10, i * 10 + 8, j * 10 + 8));
        }
    }
    for (x, y) in [(0, 0), (700, 100), (1500, 1500), (2300, 300), (100, 2300)] {
        lattice.push(rect(2, 0, x, y, x + 100, y + 100));
    }
    // One more, off to one side, so that the picture is not the same upside down.
    lattice.push(rect(3, 0, 100, 100, 1100, 500));
    let mut squares = Vec::new();
    for i in 0..160i64 {
        for j in 0..160i64 {
            let (x, y) = (2496 + i * 20, 4400 + j * 20);
            squares.push(rect(4, 0, x, y, x + 16, y + 16));
        }
    }
    let mut top = vec![
        aref(
            "SOLID",
            Strans::default(),
            (512, 512),
            (0, 0),
            (8, 0),
            (0, 8),
        ),
        aref(
            "PAIR",
            Strans::default(),
            (512, 512),
            (4096, 0),
            (8, 0),
            (0, 8),
        ),
    ];
    top.extend(squares);
    vec![
        case(
            "fine_lattice",
            "TOP",
            Exactness::Exact,
            vec![structure("TOP", lattice)],
        ),
        case(
            "summary_blocks",
            "TOP",
            Exactness::Exact,
            vec![
                structure("SOLID", vec![rect(1, 0, 0, 0, 8, 8)]),
                structure(
                    "PAIR",
                    vec![
                        rect(2, 0, 0, 0, 4, 4),
                        rect(2, 0, 4, 4, 8, 8),
                        rect(3, 0, 4, 0, 8, 4),
                        rect(3, 0, 0, 4, 4, 8),
                    ],
                ),
                structure("TOP", top),
            ],
        ),
    ]
}

/// The box (`x1, y1, x2, y2`, dbu) of [`coarse_flat_case`]'s coarse view: 512 x 2^14 dbu, so 32 dbu
/// a pixel at 512 px, centred on the cell.
pub const COARSE_FLAT_VIEW: [i64; 4] = [-2_192, -2_192, 14_192, 14_192];

/// One flat cell, `TOP`, of 120 x 120 sites at a pitch of 100: at each a square of 20 to 80 units
/// on layer 1 (its size changing in bands), and on layer 2 an 80 x 80 square at the sites of a
/// checkerboard of 8 x 8 site blocks. Indexed with every cell tiled into parts of about 64 shapes
/// (`tile_all`, `leaf_target_shapes` 64), [`COARSE_FLAT_VIEW`] shows the parts at 8 to 32 pixels
/// with coverage cells of a pixel or two: a coarse window drawn from the parts' stored coverage
/// grids. Not in [`cases`] or [`viewer_cases`]; the tests that use it build their own index.
pub fn coarse_flat_case() -> FixtureCase {
    let mut els = Vec::new();
    for i in 0..120i64 {
        for j in 0..120i64 {
            let s = 20 + 15 * ((i / 4 + j / 6) % 5);
            els.push(rect(1, 0, 100 * i, 100 * j, 100 * i + s, 100 * j + s));
            if (i / 8 + j / 8) % 2 == 0 {
                let (x, y) = (100 * i + 10, 100 * j + 10);
                els.push(rect(2, 0, x, y, x + 80, y + 80));
            }
        }
    }
    case(
        "coarse_flat",
        "TOP",
        Exactness::Exact,
        vec![structure("TOP", els)],
    )
}

/// The box (`x1, y1, x2, y2`, dbu) of [`dense_rects_case`]'s view: 512 dbu square, one dbu a pixel
/// at 512 px.
pub const DENSE_RECTS_VIEW: [i64; 4] = [0, 0, 512, 512];

/// One flat cell, `TOP`, of 3 x 3 rectangles at a pitch of 4 on eight layers (each layer's
/// lattice shifted a unit, so they overlap in part), over about 515 x 515 dbu: at
/// [`DENSE_RECTS_VIEW`] every rectangle is drawn as two triangles, and the view's scenes come to
/// more than one frame's upload allowance in the viewer. Not in [`cases`] or [`viewer_cases`].
pub fn dense_rects_case() -> FixtureCase {
    let mut els = Vec::new();
    for layer in 0..8u16 {
        let o = i64::from(layer);
        for i in 0..128i64 {
            for j in 0..128i64 {
                let (x, y) = (4 * i + o % 4, 4 * j + (o / 2) % 4);
                els.push(rect(layer + 1, 0, x, y, x + 3, y + 3));
            }
        }
    }
    case(
        "dense_rects",
        "TOP",
        Exactness::Exact,
        vec![structure("TOP", els)],
    )
}
