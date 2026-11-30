// SPDX-License-Identifier: MIT OR Apache-2.0
//! Writer tests: every option combination must round-trip through the real reader.

use rectilis_geom::Point;
use rectilis_oasis::{
    CTrapezoid, Cell, Circle, Element, LayerName, NameMode, NameRef, OasisError, OasisLibrary,
    Path, Placement, Polygon, PropValue, Property, ReadOptions, Rectangle, Repetition,
    TableProperties, Text, Trapezoid, Validation, WriteOptions, XGeometry, parse_oasis,
    write_oasis,
};

fn p(x: i64, y: i64) -> Point {
    Point::new(x, y)
}

fn prop(name: &str, values: Vec<PropValue>) -> Property {
    Property {
        name: NameRef::Name(name.to_string()),
        values,
        standard: false,
    }
}

fn std_prop(name: &str, values: Vec<PropValue>) -> Property {
    Property {
        standard: true,
        ..prop(name, values)
    }
}

fn name(s: &str) -> NameRef {
    NameRef::Name(s.to_string())
}

fn placement(cell: &str, at: Point) -> Placement {
    Placement {
        cell: name(cell),
        at,
        flip: false,
        magnification: 1.0,
        angle_deg: 0.0,
        repetition: None,
        properties: vec![],
    }
}

fn rect(layer: u64, at: Point, width: u64, height: u64) -> Rectangle {
    Rectangle {
        layer,
        datatype: 0,
        at,
        width,
        height,
        repetition: None,
        properties: vec![],
    }
}

fn polygon(layer: u64, points: &[Point]) -> Polygon {
    Polygon {
        layer,
        datatype: 0,
        points: points.to_vec(),
        repetition: None,
        properties: vec![],
    }
}

fn ctrap(ctype: u8, width: u64, height: u64, at: Point) -> CTrapezoid {
    CTrapezoid {
        layer: 4,
        datatype: 0,
        at,
        ctype,
        width,
        height,
        repetition: None,
        properties: vec![],
    }
}

fn all_value_types() -> Vec<PropValue> {
    vec![
        PropValue::Real(1.5),
        PropValue::Real(3.0),
        PropValue::Real(-2.0),
        PropValue::UInt(7),
        PropValue::SInt(-5),
        PropValue::AString("hi there".to_string()),
        PropValue::BString(vec![0, 255, 1]),
        PropValue::NString("name".to_string()),
    ]
}

fn top_cell() -> Cell {
    let grid = Repetition::Grid {
        cols: 3,
        rows: 2,
        col_step: p(10, 0),
        row_step: p(0, 20),
    };
    let skew = Repetition::Grid {
        cols: 2,
        rows: 4,
        col_step: p(10, 5),
        row_step: p(-3, 20),
    };
    let mut els = Vec::new();

    let mut a = placement("SUB", p(100, 200));
    a.angle_deg = 90.0;
    a.repetition = Some(grid.clone());
    a.properties = vec![prop("P1", all_value_types())];
    els.push(Element::Placement(a));
    let mut b = placement("SUB", p(150, 200));
    b.flip = true;
    b.angle_deg = 270.0;
    b.repetition = Some(grid.clone());
    els.push(Element::Placement(b));
    let mut c = placement("EXT", p(-5, -6));
    c.magnification = 1.5;
    c.angle_deg = 33.5;
    c.repetition = Some(skew);
    els.push(Element::Placement(c));
    let mut d = placement("LEAF", p(0, 0));
    d.magnification = 2.0;
    els.push(Element::Placement(d));

    els.push(Element::Text(Text {
        string: name("label"),
        layer: 5,
        texttype: 1,
        at: p(10, 10),
        repetition: Some(Repetition::Line {
            count: 4,
            step: p(4, 0),
        }),
        properties: vec![],
    }));
    els.push(Element::Text(Text {
        string: name("label"),
        layer: 5,
        texttype: 1,
        at: p(20, 10),
        repetition: Some(Repetition::Line {
            count: 3,
            step: p(0, 9),
        }),
        properties: vec![],
    }));
    els.push(Element::Text(Text {
        string: name("other"),
        layer: 5,
        texttype: 2,
        at: p(20, 10),
        repetition: None,
        properties: vec![],
    }));

    let mut r1 = rect(1, p(0, 0), 10, 20);
    r1.repetition = Some(Repetition::Explicit {
        offsets: vec![p(0, 0), p(5, 0), p(12, 0)],
    });
    els.push(Element::Rectangle(r1));
    els.push(Element::Rectangle(rect(1, p(0, 0), 8, 8)));
    let mut r3 = rect(1, p(5, 5), 30, 30);
    r3.repetition = Some(Repetition::Line {
        count: 3,
        step: p(3, 3),
    });
    els.push(Element::Rectangle(r3));
    let mut r4 = rect(1, p(5, 5), 30, 12);
    r4.repetition = Some(Repetition::Explicit {
        offsets: vec![p(0, 0), p(0, 4), p(0, 9)],
    });
    els.push(Element::Rectangle(r4));

    // Manhattan: type 2.
    let l_shape = [p(0, 0), p(10, 0), p(10, 5), p(5, 5), p(5, 10), p(0, 10)];
    els.push(Element::Polygon(polygon(2, &l_shape)));
    // The same shape elsewhere: the point list is reused.
    let moved: Vec<Point> = l_shape.iter().map(|q| p(q.x + 100, q.y + 7)).collect();
    els.push(Element::Polygon(polygon(2, &moved)));
    // Octangular: type 3.
    els.push(Element::Polygon(polygon(
        70000,
        &[p(0, 0), p(10, 0), p(20, 10), p(10, 10)],
    )));
    // Manhattan edges but a closing vector that is not manhattan: needs type 4.
    els.push(Element::Polygon(polygon(
        2,
        &[p(0, 0), p(10, 0), p(10, 10), p(5, 10)],
    )));
    // General.
    let mut g = polygon(2, &[p(0, 0), p(7, 3), p(2, 9)]);
    g.repetition = Some(Repetition::Explicit {
        offsets: vec![p(0, 0), p(30, 4), p(-8, 50)],
    });
    // Two identical properties in a row, then a third: record 29 for the repeat.
    g.properties = vec![
        prop("RP", vec![PropValue::UInt(1)]),
        prop("RP", vec![PropValue::UInt(1)]),
        prop("RP", vec![PropValue::UInt(2)]),
        std_prop(
            "S_GDS_PROPERTY",
            vec![PropValue::UInt(1), PropValue::BString(b"v".to_vec())],
        ),
        prop("LONG", (0..20).map(PropValue::UInt).collect()),
        prop("EMPTY", vec![]),
    ];
    els.push(Element::Polygon(g));

    let path = |hw: u64, s: i64, e: i64, pts: &[Point]| Path {
        layer: 3,
        datatype: 1,
        half_width: hw,
        start_extension: s,
        end_extension: e,
        points: pts.to_vec(),
        repetition: None,
        properties: vec![],
    };
    els.push(Element::Path(path(
        5,
        0,
        0,
        &[p(0, 0), p(10, 0), p(10, 10)],
    )));
    els.push(Element::Path(path(
        5,
        0,
        0,
        &[p(1, 1), p(11, 1), p(11, 11)],
    )));
    let mut pe = path(5, 5, 7, &[p(0, 0), p(10, 0), p(10, 10)]);
    pe.repetition = Some(Repetition::Explicit {
        offsets: vec![p(0, 0), p(3, -4), p(9, 9)],
    });
    els.push(Element::Path(pe));
    els.push(Element::Path(path(0, 3, 0, &[p(0, 0), p(4, 4)])));
    els.push(Element::Path(path(9, 0, 0, &[p(0, 0)])));

    let trap = |delta_a: i64, delta_b: i64, vertical: bool| Trapezoid {
        layer: 6,
        datatype: 0,
        at: p(1, 2),
        width: 20,
        height: 30,
        vertical,
        delta_a,
        delta_b,
        repetition: None,
        properties: vec![],
    };
    els.push(Element::Trapezoid(trap(2, 3, false)));
    els.push(Element::Trapezoid(trap(2, 0, true)));
    els.push(Element::Trapezoid(trap(0, 3, false)));
    els.push(Element::Trapezoid(trap(0, 0, false)));

    els.push(Element::CTrapezoid(ctrap(0, 10, 5, p(0, 0))));
    els.push(Element::CTrapezoid(ctrap(16, 6, 6, p(1, 1))));
    els.push(Element::CTrapezoid(ctrap(20, 8, 4, p(2, 2))));
    els.push(Element::CTrapezoid(ctrap(22, 5, 10, p(3, 3))));
    els.push(Element::CTrapezoid(ctrap(5, 40, 10, p(3, 3))));
    els.push(Element::CTrapezoid(ctrap(0, 10, 5, p(3, 3))));
    // Type 24 has no dimension rule (§29.8): here h < 2w.
    els.push(Element::CTrapezoid(ctrap(24, 10, 12, p(4, 4))));

    els.push(Element::Circle(Circle {
        layer: 7,
        datatype: 2,
        centre: p(50, 50),
        radius: 10,
        repetition: Some(Repetition::Line {
            count: 5,
            step: p(-4, 12),
        }),
        properties: vec![],
    }));
    els.push(Element::Circle(Circle {
        layer: 7,
        datatype: 2,
        centre: p(50, 50),
        radius: 10,
        repetition: None,
        properties: vec![],
    }));
    els.push(Element::XGeometry(XGeometry {
        layer: 8,
        datatype: 1,
        attribute: 3,
        data: vec![1, 2, 3],
        at: p(-1, -1),
        repetition: None,
        properties: vec![],
    }));

    Cell {
        name: "TOP".to_string(),
        elements: els,
        properties: vec![prop("CELLPROP", vec![PropValue::UInt(7)])],
        name_properties: vec![std_prop(
            "S_BOUNDING_BOX",
            vec![
                PropValue::UInt(0),
                PropValue::SInt(-5),
                PropValue::SInt(-6),
                PropValue::UInt(300),
                PropValue::UInt(400),
            ],
        )],
    }
}

fn sample_library() -> OasisLibrary {
    let sub = Cell {
        name: "SUB".to_string(),
        elements: vec![Element::Rectangle(rect(1, p(0, 0), 4, 4))],
        properties: vec![],
        name_properties: vec![],
    };
    let leaf = Cell {
        name: "LEAF".to_string(),
        elements: vec![],
        properties: vec![],
        name_properties: vec![],
    };
    let tp = |table: &'static str, n: &str, v: u64| TableProperties {
        table,
        name: n.to_string(),
        properties: vec![prop("TP", vec![PropValue::UInt(v)])],
    };
    OasisLibrary {
        version: "1.0".to_string(),
        unit: 1000.0,
        cells: vec![top_cell(), sub, leaf],
        layer_names: vec![
            LayerName {
                name: "M1".to_string(),
                text: false,
                layers: (1, 1),
                types: (0, u64::MAX),
            },
            LayerName {
                name: "LBL".to_string(),
                text: true,
                layers: (5, 9),
                types: (0, 3),
            },
            LayerName {
                name: "ALL".to_string(),
                text: false,
                layers: (0, u64::MAX),
                types: (4, u64::MAX),
            },
            LayerName {
                name: "LOW".to_string(),
                text: false,
                layers: (0, 63),
                types: (0, 0),
            },
        ],
        properties: vec![
            prop("FILEPROP", all_value_types()),
            std_prop("S_MAX_SIGNED_INTEGER_WIDTH", vec![PropValue::UInt(4)]),
        ],
        name_table_properties: vec![
            tp("cellname", "EXT", 1),
            tp("textstring", "label", 2),
            tp("propname", "CELLPROP", 3),
            tp("propstring", "hi there", 4),
            tp("layername", "M1", 5),
        ],
        table_offsets: None,
        was_gzipped: false,
    }
}

fn table_rank(t: &str) -> u8 {
    match t {
        "cellname" => 0,
        "textstring" => 1,
        "propname" => 2,
        "propstring" => 3,
        _ => 4,
    }
}

/// Brings a parsed library to the part of the model that must survive a write and read.
///
/// Normalised fields, on both sides:
/// - `table_offsets`: set to `None`; the writer chooses offsets and the input has none.
/// - `was_gzipped`: set to `false`; the writer never gzips.
/// - `S_CELL_OFFSET` in each cell's `name_properties`, and in `cellname` table properties (where
///   strict mode writes 0 for external cells): removed, along with any table entry left empty;
///   strict mode adds it with a value the writer computes.
/// - `name_table_properties` order: sorted by table then name, because the reader orders
///   entries by the writer's table numbering. Sorting is stable, so entries that share a name
///   keep their order.
///
/// Not normalised: `NameRef::Number` and property string references. The model the reader
/// returns has none (it resolves them), and the writer rejects them with `InvalidInput`.
fn normalise(mut lib: OasisLibrary) -> OasisLibrary {
    lib.table_offsets = None;
    lib.was_gzipped = false;
    for cell in &mut lib.cells {
        cell.name_properties
            .retain(|p| !(matches!(&p.name, NameRef::Name(n) if n == "S_CELL_OFFSET")));
    }
    // Strict mode also writes S_CELL_OFFSET 0 for cells that are referenced but not defined.
    for tp in &mut lib.name_table_properties {
        if tp.table == "cellname" {
            tp.properties
                .retain(|p| !matches!(&p.name, NameRef::Name(n) if n == "S_CELL_OFFSET"));
        }
    }
    lib.name_table_properties
        .retain(|tp| !tp.properties.is_empty());
    lib.name_table_properties
        .sort_by(|a, b| (table_rank(a.table), &a.name).cmp(&(table_rank(b.table), &b.name)));
    lib
}

fn write(lib: &OasisLibrary, opts: &WriteOptions) -> Vec<u8> {
    let mut out = Vec::new();
    write_oasis(lib, opts, &mut out).unwrap();
    out
}

fn base_opts() -> WriteOptions {
    WriteOptions {
        names: NameMode::ImplicitNumbers,
        strict: false,
        cblocks: false,
        validation: Validation::Crc32,
        table_offsets_in_end: false,
        use_modal: true,
    }
}

fn all_options() -> Vec<WriteOptions> {
    let mut all = Vec::new();
    for names in [
        NameMode::Inline,
        NameMode::ImplicitNumbers,
        NameMode::ExplicitNumbers,
    ] {
        for strict in [false, true] {
            for cblocks in [false, true] {
                for validation in [Validation::None, Validation::Crc32, Validation::Checksum32] {
                    for use_modal in [false, true] {
                        for table_offsets_in_end in [false, true] {
                            all.push(WriteOptions {
                                names,
                                strict,
                                cblocks,
                                validation,
                                table_offsets_in_end,
                                use_modal,
                            });
                        }
                    }
                }
            }
        }
    }
    all
}

#[test]
fn roundtrip_every_element_kind() {
    let lib = sample_library();
    let expected = normalise(lib.clone());
    // 3 name modes x strict x cblocks x 3 validations x use_modal = 72, each with the table
    // offsets in START and in END.
    let all = all_options();
    assert_eq!(all.len(), 144);
    for opts in all {
        let bytes = write(&lib, &opts);
        let back = parse_oasis(&bytes, &ReadOptions::default())
            .unwrap_or_else(|e| panic!("{opts:?}: {e}"));
        assert_eq!(normalise(back), expected, "{opts:?}");
    }
}

fn record_ids(bytes: &[u8]) -> std::collections::BTreeSet<u64> {
    use rectilis_oasis::{Body, RecordReader};
    let (mut reader, _) = RecordReader::new(bytes, ReadOptions::default()).unwrap();
    let mut ids = std::collections::BTreeSet::new();
    let mut modal = rectilis_oasis::ModalState::new();
    while let Some(rec) = reader.next().unwrap() {
        ids.insert(rec.id);
        if matches!(rec.id, 3..=14) {
            modal.reset();
        }
        let (id, offset) = (rec.id, rec.offset);
        if let Body::Element { mut cursor } = rec.body {
            rectilis_oasis::read_element(id, offset, &mut cursor, &mut modal).unwrap();
            let used = cursor.pos();
            reader.finish_element(used).unwrap();
        }
    }
    ids
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.windows(needle.len()).any(|w| w == needle)
}

fn inline_opts(use_modal: bool) -> WriteOptions {
    WriteOptions {
        names: NameMode::Inline,
        use_modal,
        ..base_opts()
    }
}

fn single_cell(elements: Vec<Element>) -> OasisLibrary {
    OasisLibrary {
        version: "1.0".to_string(),
        unit: 1000.0,
        cells: vec![Cell {
            name: "A".to_string(),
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
fn modal_omission_shrinks_output() {
    let lib = sample_library();
    let with = write(&lib, &base_opts());
    let without = write(
        &lib,
        &WriteOptions {
            use_modal: false,
            ..base_opts()
        },
    );
    assert!(with.len() < without.len());
    // Record 29 (repeat the last property) only appears when modal omission is on.
    assert!(record_ids(&with).contains(&29));
    assert!(!record_ids(&without).contains(&29));

    // Two identical rectangles with a repetition: the second record carries only the R bit
    // (0x04) and repetition type 0 (record 20, then info, then the type).
    let mut r = rect(1, p(0, 0), 4, 6);
    r.repetition = Some(Repetition::Line {
        count: 2,
        step: p(5, 0),
    });
    let lib = single_cell(vec![Element::Rectangle(r.clone()), Element::Rectangle(r)]);
    let with = write(&lib, &inline_opts(true));
    let without = write(&lib, &inline_opts(false));
    assert!(contains(&with, &[0x14, 0x04, 0x00]));
    assert!(!contains(&without, &[0x14, 0x04, 0x00]));
    // Without omission the second record repeats everything: 0x7F is L D W H X Y R.
    assert!(contains(
        &without,
        &[
            0x14, 0x7F, 0x01, 0x00, 0x04, 0x06, 0x00, 0x00, 0x02, 0x00, 0x05
        ]
    ));
}

#[test]
fn non_strict_drops_a_stale_s_cell_offset() {
    let mut lib = sample_library();
    lib.cells[1].name_properties = vec![std_prop("S_CELL_OFFSET", vec![PropValue::UInt(999)])];
    for names in [
        NameMode::Inline,
        NameMode::ImplicitNumbers,
        NameMode::ExplicitNumbers,
    ] {
        let opts = WriteOptions {
            names,
            strict: false,
            ..base_opts()
        };
        let back = parse_oasis(&write(&lib, &opts), &ReadOptions::default()).unwrap();
        assert!(back.cells[1].name_properties.is_empty(), "{names:?}");
    }
}

#[test]
fn non_strict_drops_a_stale_s_cell_offset_on_an_external_cell() {
    // EXT has no CELL record, so its properties live in name_table_properties.
    let mut lib = sample_library();
    let ext = lib
        .name_table_properties
        .iter_mut()
        .find(|t| t.table == "cellname" && t.name == "EXT")
        .unwrap();
    ext.properties
        .insert(0, std_prop("S_CELL_OFFSET", vec![PropValue::UInt(999)]));
    let back = parse_oasis(&write(&lib, &base_opts()), &ReadOptions::default()).unwrap();
    let ext = back
        .name_table_properties
        .iter()
        .find(|t| t.table == "cellname" && t.name == "EXT")
        .unwrap();
    // Only the ordinary property is left.
    assert_eq!(ext.properties.len(), 1);
    assert!(matches!(&ext.properties[0].name, NameRef::Name(n) if n == "TP"));
}

#[test]
fn strict_writes_zero_for_external_cells_and_puts_it_first() {
    let lib = sample_library();
    let back = parse_oasis(
        &write(&lib, &strict_opts(false, false)),
        &ReadOptions::default(),
    )
    .unwrap();
    let ext = back
        .name_table_properties
        .iter()
        .find(|t| t.table == "cellname" && t.name == "EXT")
        .unwrap();
    let first = &ext.properties[0];
    assert!(matches!(&first.name, NameRef::Name(n) if n == "S_CELL_OFFSET"));
    assert_eq!(first.values, vec![PropValue::UInt(0)]);
    // TOP also has an S_BOUNDING_BOX; S_CELL_OFFSET still comes first.
    let top = &back.cells[0].name_properties;
    assert!(matches!(&top[0].name, NameRef::Name(n) if n == "S_CELL_OFFSET"));
    assert_eq!(top.len(), 2);
}

// Golden bytes below are worked out by hand from the draft, not produced by the writer.

fn polygon_record(points: &[Point]) -> Vec<u8> {
    let lib = single_cell(vec![Element::Polygon(polygon(1, points))]);
    let bytes = write(&lib, &inline_opts(false));
    // CELL 14 "A" is 14 01 41; the polygon follows.
    let at = bytes.windows(3).position(|w| w == [14, 1, 0x41]).unwrap() + 3;
    bytes[at..bytes.len() - 256].to_vec()
}

#[test]
fn golden_point_lists_of_table_7_8() {
    // Record 21, info L D P X Y = 0x3B, layer 1, datatype 0, point list, x = 0, y = 0.
    // Type 2 row of Table 7-8: 2, count 5, then 2-deltas east 8 (0x20), north 6 (0x19),
    // west 4 (0x12), south 2 (0x0B), west 4 (0x12).
    let t2 = [p(0, 0), p(8, 0), p(8, 6), p(4, 6), p(4, 4), p(0, 4)];
    assert_eq!(
        polygon_record(&t2),
        [21, 0x3B, 1, 0, 2, 5, 0x20, 0x19, 0x12, 0x0B, 0x12, 0, 0]
    );
    // Type 3 row: 3, count 4, 3-deltas (-2, 2) 0x15, north 4 0x21, east 6 0x30, south 2 0x13.
    let t3 = [p(0, 0), p(-2, 2), p(-2, 6), p(4, 6), p(4, 4)];
    assert_eq!(
        polygon_record(&t3),
        [21, 0x3B, 1, 0, 3, 4, 0x15, 0x21, 0x30, 0x13, 0, 0]
    );
    // Type 4 row: 4, count 2, g-delta form 1 west 4 (0x44), form 2 (2, -6) as 0x09 0x0D.
    let t4 = [p(0, 0), p(-4, 0), p(-2, -6)];
    assert_eq!(
        polygon_record(&t4),
        [21, 0x3B, 1, 0, 4, 2, 0x44, 0x09, 0x0D, 0, 0]
    );
    // Types 0, 1 and 5 of the table are never chosen by the writer.
}

#[test]
fn golden_placement_and_type_8_repetition() {
    let mut pl = placement("A", p(3, -2));
    pl.angle_deg = 90.0;
    let lib = single_cell(vec![Element::Placement(pl.clone())]);
    let bytes = write(&lib, &inline_opts(false));
    // Record 17, info C X Y and quarter turn 1 = 0x80 | 0x20 | 0x10 | 0x02 = 0xB2, n-string
    // "A", x = 3 as 0x06, y = -2 as 0x05.
    assert!(contains(&bytes, &[0x11, 0xB2, 0x01, 0x41, 0x06, 0x05]));

    pl.repetition = Some(Repetition::Grid {
        cols: 3,
        rows: 2,
        col_step: p(2, 1),
        row_step: p(-3, 3),
    });
    let lib = single_cell(vec![Element::Placement(pl)]);
    let bytes = write(&lib, &inline_opts(false));
    // Info gains R (0x08). Type 8, n-dimension 1, m-dimension 0, n-displacement (2, 1) as
    // g-delta form 2 (0x09, 0x02), m-displacement (-3, 3) as form 1 north-west 3 (0x3A).
    assert!(contains(
        &bytes,
        &[
            0x11, 0xBA, 0x01, 0x41, 0x06, 0x05, 0x08, 0x01, 0x00, 0x09, 0x02, 0x3A
        ]
    ));
}

#[test]
fn golden_strict_file_with_end_record() {
    let lib = single_cell(vec![]);
    let opts = WriteOptions {
        names: NameMode::ImplicitNumbers,
        strict: true,
        cblocks: false,
        validation: Validation::Checksum32,
        table_offsets_in_end: true,
        use_modal: true,
    };
    let bytes = write(&lib, &opts);

    let mut want: Vec<u8> = b"%SEMI-OASIS\r\n".to_vec();
    // START: id 1, "1.0", unit 1000 as real type 0 and 0xE8 0x07, offset-flag 1 (in END).
    want.extend([1, 3, b'1', b'.', b'0', 0, 0xE8, 0x07, 1]);
    // CELL by number 0, at file offset 22.
    want.extend([13, 0]);
    // CELLNAME table at 24: CELLNAME "A" (implicit number), then PROPERTY with count 1,
    // name by number, standard (0x17): name 0, value type 8 (unsigned integer) 22.
    want.extend([3, 1, b'A', 28, 0x17, 0, 8, 22]);
    // PROPNAME table at 32: "S_CELL_OFFSET".
    want.extend([7, 13]);
    want.extend(b"S_CELL_OFFSET");
    assert_eq!(want.len(), 47);

    // END at 47: id 2, six (flag, offset) pairs, a padding b-string, scheme 2, 4-byte sum.
    let mut end = vec![2];
    end.extend([1, 24, 1, 0, 1, 32, 1, 0, 1, 0, 1, 0]);
    // 256 - (1 + 12 + 1 scheme + 4 signature) = 238 bytes for the padding string and its
    // length: a two-byte length 236 (0xEC 0x01), then 236 zeros.
    end.extend([0xEC, 0x01]);
    end.extend(std::iter::repeat_n(0, 236));
    end.push(2);
    // The checksum covers everything from the START id to the scheme, inclusive.
    let covered: u32 = want[13..].iter().chain(&end).map(|&b| u32::from(b)).sum();
    end.extend(covered.to_le_bytes());
    assert_eq!(end.len(), 256);
    want.extend(end);
    assert_eq!(bytes, want);
}

#[test]
fn start_offsets_that_grow_a_varint_still_settle() {
    // Many cells push the table offsets across a varint length boundary.
    let mut lib = single_cell(vec![]);
    lib.cells = (0..400)
        .map(|i| Cell {
            name: format!("C{i}"),
            elements: vec![Element::Rectangle(rect(1, p(0, 0), 4, 6))],
            properties: vec![],
            name_properties: vec![],
        })
        .collect();
    for strict in [false, true] {
        for cblocks in [false, true] {
            let opts = WriteOptions {
                strict,
                cblocks,
                ..base_opts()
            };
            let bytes = write(&lib, &opts);
            let back = parse_oasis(&bytes, &ReadOptions::default()).unwrap();
            assert_eq!(back.cells.len(), 400);
            if strict {
                let t = back.table_offsets.unwrap();
                assert_eq!(bytes[t.cellname.1 as usize], if cblocks { 34 } else { 3 });
            }
        }
    }
}

fn strict_opts(cblocks: bool, in_end: bool) -> WriteOptions {
    WriteOptions {
        names: NameMode::ImplicitNumbers,
        strict: true,
        cblocks,
        table_offsets_in_end: in_end,
        ..base_opts()
    }
}

#[test]
fn strict_offsets_point_at_tables() {
    let lib = sample_library();
    for cblocks in [false, true] {
        for in_end in [false, true] {
            let bytes = write(&lib, &strict_opts(cblocks, in_end));
            let back = parse_oasis(&bytes, &ReadOptions::default()).unwrap();
            let t = back.table_offsets.expect("offsets present");
            // The first record id of each table, or the CBLOCK that holds it.
            let tables = [
                (t.cellname, 3u8),
                (t.textstring, 5),
                (t.propname, 7),
                (t.propstring, 9),
                (t.layername, 11),
            ];
            for (i, ((strict, at), id)) in tables.into_iter().enumerate() {
                assert!(strict, "table {i} flagged strict");
                assert_ne!(at, 0, "table {i} present");
                let want = if cblocks { 34 } else { id };
                assert_eq!(bytes[at as usize], want, "table {i}, cblocks={cblocks}");
            }
            assert_eq!(t.xname, (true, 0));
            // The tables are in order, one after another.
            let offs = [
                t.cellname.1,
                t.textstring.1,
                t.propname.1,
                t.propstring.1,
                t.layername.1,
            ];
            assert!(offs.windows(2).all(|w| w[0] < w[1]));
        }
    }
}

#[test]
fn s_cell_offset_points_at_cell_records() {
    let lib = sample_library();
    for cblocks in [false, true] {
        for in_end in [false, true] {
            let bytes = write(&lib, &strict_opts(cblocks, in_end));
            let back = parse_oasis(&bytes, &ReadOptions::default()).unwrap();
            assert_eq!(back.cells.len(), 3);
            for (i, cell) in back.cells.iter().enumerate() {
                let found: Vec<_> = cell
                    .name_properties
                    .iter()
                    .filter(|p| matches!(&p.name, NameRef::Name(n) if n == "S_CELL_OFFSET"))
                    .collect();
                assert_eq!(found.len(), 1, "{}", cell.name);
                assert!(found[0].standard);
                let [PropValue::UInt(off)] = found[0].values[..] else {
                    panic!("S_CELL_OFFSET value list: {:?}", found[0].values);
                };
                // Strict mode refers to cells by number, so the CELL record is record 13, and
                // it is never inside a CBLOCK.
                assert_eq!(bytes[off as usize], 13, "{}", cell.name);
                // The CELL record carries the cell's number, which is its CELLNAME index.
                assert_eq!(bytes[off as usize + 1], i as u8, "{}", cell.name);
            }
        }
    }
}

#[test]
fn strict_replaces_a_stale_s_cell_offset() {
    let mut lib = sample_library();
    lib.cells[1].name_properties = vec![std_prop("S_CELL_OFFSET", vec![PropValue::UInt(12345)])];
    let bytes = write(&lib, &strict_opts(false, false));
    let back = parse_oasis(&bytes, &ReadOptions::default()).unwrap();
    let off = &back.cells[1].name_properties;
    assert_eq!(off.len(), 1);
    assert_ne!(off[0].values, vec![PropValue::UInt(12345)]);
}

#[test]
fn output_is_deterministic() {
    let lib = sample_library();
    for opts in all_options() {
        assert_eq!(write(&lib, &opts), write(&lib, &opts), "{opts:?}");
    }
}

#[test]
fn end_record_is_256_bytes_and_validation_is_checked() {
    let lib = sample_library();
    for validation in [Validation::None, Validation::Crc32, Validation::Checksum32] {
        for in_end in [false, true] {
            let opts = WriteOptions {
                validation,
                table_offsets_in_end: in_end,
                ..base_opts()
            };
            let bytes = write(&lib, &opts);
            assert_eq!(bytes[bytes.len() - 256], 2, "{opts:?}");
        }
    }
    let mut bytes = write(&lib, &base_opts());
    bytes[20] ^= 0x01;
    let err = parse_oasis(&bytes, &ReadOptions::default());
    assert!(err.is_err());
    let mut bytes = write(&lib, &base_opts());
    // Corrupt a byte the signature covers but that stays parseable: the unit's real value.
    let at = 13 + 1 + 4 + 1; // magic, START id, "1.0", real type
    bytes[at] ^= 0x01;
    assert!(matches!(
        parse_oasis(&bytes, &ReadOptions::default()),
        Err(OasisError::Validation { .. })
    ));
}

#[test]
fn cblocks_hold_bodies_not_cell_records() {
    let lib = sample_library();
    let opts = WriteOptions {
        cblocks: true,
        ..base_opts()
    };
    let bytes = write(&lib, &opts);
    // The reader rejects START, END, CELL or CBLOCK inside a CBLOCK, so a clean parse proves
    // the structure; the file must also contain CBLOCK records.
    assert!(parse_oasis(&bytes, &ReadOptions::default()).is_ok());
    let plain = write(&lib, &base_opts());
    assert_ne!(bytes, plain);
}

fn trap(vertical: bool, width: u64, height: u64, delta_a: i64, delta_b: i64) -> Element {
    Element::Trapezoid(Trapezoid {
        layer: 4,
        datatype: 0,
        at: p(0, 0),
        width,
        height,
        vertical,
        delta_a,
        delta_b,
        repetition: None,
        properties: vec![],
    })
}

#[test]
fn fatal_trapezoids_and_ctrapezoids_are_not_written() {
    // §28.9 and §29.8: the writer refuses what a strict reader must reject.
    let bad_elements = [
        trap(false, 10, 4, 11, 0),
        trap(false, 10, 4, 0, -11),
        trap(false, 10, 4, -8, 8),
        trap(true, 10, 4, -3, 3),
        Element::CTrapezoid(ctrap(0, 4, 10, p(0, 0))),
        Element::CTrapezoid(ctrap(4, 15, 8, p(0, 0))),
        Element::CTrapezoid(ctrap(8, 10, 4, p(0, 0))),
        Element::CTrapezoid(ctrap(12, 4, 7, p(0, 0))),
    ];
    for e in bad_elements {
        let mut lib = sample_library();
        lib.cells[0].elements.push(e.clone());
        let mut out = Vec::new();
        let err = write_oasis(&lib, &base_opts(), &mut out).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::InvalidInput, "{e:?}");
    }
    // Valid ones still round-trip.
    let mut lib = sample_library();
    lib.cells[0].elements.push(trap(false, 10, 4, 10, 0));
    lib.cells[0].elements.push(trap(true, 10, 4, 2, -1));
    let bytes = write(&lib, &base_opts());
    assert!(parse_oasis(&bytes, &ReadOptions::default()).is_ok());
}

#[test]
fn unrepresentable_content_is_invalid_input() {
    let invalid = |lib: OasisLibrary| {
        let mut out = Vec::new();
        let err = write_oasis(&lib, &base_opts(), &mut out).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::InvalidInput);
    };
    // An a-string with a byte outside 0x20 to 0x7E.
    let mut lib = sample_library();
    if let Element::Text(t) = &mut lib.cells[0].elements[4] {
        t.string = name("bad\u{7f}");
    } else {
        panic!("expected a text element");
    }
    invalid(lib);
    // An empty n-string.
    let mut lib = sample_library();
    lib.cells[1].name = String::new();
    invalid(lib);
    // An unresolved reference.
    let mut lib = sample_library();
    if let Element::Placement(pl) = &mut lib.cells[0].elements[0] {
        pl.cell = NameRef::Number(0);
    }
    invalid(lib);
    // Two cells with one name.
    let mut lib = sample_library();
    lib.cells[2].name = "SUB".to_string();
    invalid(lib);
    // A repetition of one element.
    let mut lib = sample_library();
    if let Element::Placement(pl) = &mut lib.cells[0].elements[0] {
        pl.repetition = Some(Repetition::Line {
            count: 1,
            step: p(1, 0),
        });
    }
    invalid(lib);
}

#[test]
fn empty_library_roundtrips() {
    let lib = OasisLibrary {
        version: "1.0".to_string(),
        unit: 0.5,
        cells: vec![],
        layer_names: vec![],
        properties: vec![],
        name_table_properties: vec![],
        table_offsets: None,
        was_gzipped: false,
    };
    for opts in all_options() {
        let back = parse_oasis(&write(&lib, &opts), &ReadOptions::default()).unwrap();
        assert_eq!(normalise(back), lib, "{opts:?}");
    }
}

#[test]
fn sample_covers_every_record_kind() {
    use rectilis_oasis::{Body, RecordReader};
    let bytes = write(&sample_library(), &base_opts());
    let (mut reader, _) = RecordReader::new(&bytes, ReadOptions::default()).unwrap();
    let mut ids = std::collections::BTreeSet::new();
    let mut modal = rectilis_oasis::ModalState::new();
    while let Some(rec) = reader.next().unwrap() {
        ids.insert(rec.id);
        if matches!(rec.id, 3..=14) {
            modal.reset();
        }
        let (id, offset) = (rec.id, rec.offset);
        if let Body::Element { mut cursor } = rec.body {
            rectilis_oasis::read_element(id, offset, &mut cursor, &mut modal).unwrap();
            let used = cursor.pos();
            reader.finish_element(used).unwrap();
        }
    }
    let want: Vec<u64> = [
        3, 5, 7, 9, 11, 12, 13, 17, 18, 19, 20, 21, 22, 23, 24, 25, 26, 27, 28, 29, 33,
    ]
    .to_vec();
    for id in want {
        assert!(ids.contains(&id), "record {id} missing from {ids:?}");
    }
}

#[test]
fn negative_zero_survives_a_round_trip() {
    // Type 1 with a zero magnitude is a negative whole number, so -0.0 has a rational form
    // (§7.3.1, Table 7-3) and keeps its sign bit in a property value. A placement angle of -0.0
    // is the same angle as 0.0, so it is written as the quarter-turn field and reads back +0.
    let mut place = placement("A", p(0, 0));
    place.properties = vec![prop("Z", vec![PropValue::Real(-0.0), PropValue::Real(0.0)])];
    // The same name with [0.0] then [-0.0] must not reuse the earlier value list.
    let mut a = placement("A", p(1, 0));
    a.properties = vec![prop("Y", vec![PropValue::Real(0.0)])];
    let mut b = placement("A", p(2, 0));
    b.properties = vec![prop("Y", vec![PropValue::Real(-0.0)])];
    let lib = single_cell(vec![
        Element::Placement(place),
        Element::Placement(a),
        Element::Placement(b),
    ]);
    let back = parse_oasis(&write(&lib, &base_opts()), &ReadOptions::default()).unwrap();
    let sign_of = |i: usize| match &back.cells[0].elements[i] {
        Element::Placement(q) => match q.properties[0].values[..] {
            [PropValue::Real(f)] => f.is_sign_negative(),
            _ => panic!(),
        },
        _ => panic!(),
    };
    assert!(!sign_of(1) && sign_of(2));
    let Element::Placement(q) = &back.cells[0].elements[0] else {
        panic!()
    };
    let signs: Vec<_> = q.properties[0]
        .values
        .iter()
        .map(|v| match v {
            PropValue::Real(f) => f.is_sign_negative(),
            other => panic!("{other:?}"),
        })
        .collect();
    assert_eq!(signs, vec![true, false]);
}

/// A grid with a singleton dimension has no grid encoding (§7.6, types 1 and 8 store each
/// dimension minus two); it is written as the equivalent line. 1 x 1 stays refused.
#[test]
fn grid_with_a_singleton_dimension_is_written_as_a_line() {
    let opts = WriteOptions {
        names: NameMode::Inline,
        strict: false,
        cblocks: false,
        validation: Validation::None,
        table_offsets_in_end: false,
        use_modal: false,
    };
    let grid = |cols, rows, col_step, row_step| Repetition::Grid {
        cols,
        rows,
        col_step,
        row_step,
    };
    let lib_with = |rep: Repetition| {
        let mut r = rect(1, p(0, 0), 4, 4);
        r.repetition = Some(rep);
        OasisLibrary {
            version: "1.0".into(),
            unit: 1000.0,
            cells: vec![Cell {
                name: "TOP".into(),
                elements: vec![Element::Rectangle(r)],
                properties: vec![],
                name_properties: vec![],
            }],
            layer_names: vec![],
            properties: vec![],
            name_table_properties: vec![],
            table_offsets: None,
            was_gzipped: false,
        }
    };
    let cases = [
        (
            grid(1, 5, p(99, 99), p(0, 10)),
            Repetition::Line {
                count: 5,
                step: p(0, 10),
            },
        ),
        (
            grid(5, 1, p(10, 0), p(99, 99)),
            Repetition::Line {
                count: 5,
                step: p(10, 0),
            },
        ),
        (
            grid(1, 3, p(0, 0), p(-7, 3)),
            Repetition::Line {
                count: 3,
                step: p(-7, 3),
            },
        ),
    ];
    for (rep, want) in cases {
        let mut out = Vec::new();
        write_oasis(&lib_with(rep), &opts, &mut out).unwrap();
        let back = parse_oasis(&out, &ReadOptions::default()).unwrap();
        let Element::Rectangle(r) = &back.cells[0].elements[0] else {
            panic!()
        };
        assert_eq!(r.repetition.as_ref(), Some(&want));
    }
    let err = write_oasis(
        &lib_with(grid(1, 1, p(1, 0), p(0, 1))),
        &opts,
        &mut Vec::new(),
    );
    assert_eq!(err.unwrap_err().kind(), std::io::ErrorKind::InvalidInput);
}

/// After a CTRAPEZOID that stores one dimension, section 29.7 sets both modal geometry-w and
/// geometry-h to the stored dimension, but a reader may instead take the trapezoid's derived box.
/// A record after types 20 to 23 that leaves the disputed dimension implied could therefore be
/// read two ways, so the writer states that dimension explicitly. Our reader stays per 29.7.
#[test]
fn ambiguous_dimension_is_stated_after_ctrapezoid_20_to_23() {
    // (type, ctrapezoid width and height, rectangle that would lean on the stored dimension,
    // the info-byte bit that must be set: 0x20 height, 0x40 width)
    let cases = [
        (22u8, (40u64, 80u64), (30u64, 40u64), 0x20u8),
        (23, (40, 80), (30, 40), 0x20),
        (20, (80, 40), (40, 30), 0x40),
        (21, (80, 40), (40, 30), 0x40),
    ];

    for (ctype, (cw, ch), (rw, rh), bit) in cases {
        let lib = OasisLibrary {
            version: "1.0".to_string(),
            unit: 1000.0,
            cells: vec![Cell {
                name: "TOP".to_string(),
                elements: vec![
                    Element::CTrapezoid(CTrapezoid {
                        layer: 1,
                        datatype: 0,
                        at: p(0, 0),
                        ctype,
                        width: cw,
                        height: ch,
                        repetition: None,
                        properties: vec![],
                    }),
                    Element::Rectangle(Rectangle {
                        layer: 1,
                        datatype: 0,
                        at: p(0, 0),
                        width: rw,
                        height: rh,
                        repetition: None,
                        properties: vec![],
                    }),
                ],
                properties: vec![],
                name_properties: vec![],
            }],
            layer_names: vec![],
            properties: vec![],
            name_table_properties: vec![],
            table_offsets: None,
            was_gzipped: false,
        };
        let options = WriteOptions {
            names: NameMode::Inline,
            strict: false,
            cblocks: false,
            validation: Validation::None,
            table_offsets_in_end: false,
            use_modal: true,
        };
        let mut bytes = Vec::new();
        write_oasis(&lib, &options, &mut bytes).unwrap();
        let ctrap = bytes.iter().position(|&b| b == 26).expect("CTRAPEZOID");
        // The type byte (20 is also the RECTANGLE id) is at ctrap + 4; look after it.
        let after = ctrap + 5;
        let rect = after
            + bytes[after..]
                .iter()
                .position(|&b| b == 20)
                .expect("RECTANGLE");
        assert_ne!(
            bytes[rect + 1] & bit,
            0,
            "type {ctype}: {:02x?}",
            &bytes[ctrap..]
        );
        // Read back per 29.7 it is the same layout.
        let back = parse_oasis(&bytes, &ReadOptions::default()).unwrap();
        assert_eq!(
            back.cells[0].elements, lib.cells[0].elements,
            "type {ctype}"
        );
    }
}
