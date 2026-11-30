// SPDX-License-Identifier: MIT OR Apache-2.0
//! Properties survive the index: every kind of element, the cell and the file, in GDSII and in
//! OASIS of every name mode, tiled and read from the source.
use std::fs;
use std::io::Write;

use rectilis_fixtures::library_bytes;
use rectilis_gds::{
    Aref, Boundary, Element as G, GdsBox, Library, Node, Path, PathType, Property as GdsProperty,
    Sref, Strans, Structure, Text,
};
use rectilis_geom::Point;
use rectilis_index::build::IndexOptions;
use rectilis_index::model::{CellId, PropertyRef};
use rectilis_index::properties::{Property, PropertyValue, S_GDS_PROPERTY};
use rectilis_index::query::CellItem;
use rectilis_index::{Index, open_or_build};
use rectilis_oasis::{
    Cell, Element, NameMode, NameRef, OasisLibrary, Placement, PropValue, Rectangle,
    Text as OasisText, Validation, WriteOptions, write_oasis,
};

fn p(x: i64, y: i64) -> Point {
    Point::new(x, y)
}

fn gp(attr: i16, value: &str) -> Vec<GdsProperty> {
    vec![GdsProperty {
        attr,
        value: value.to_string(),
    }]
}

fn square(x: i64) -> Vec<Point> {
    vec![p(x, 0), p(x + 10, 0), p(x + 10, 10), p(x, 10)]
}

/// A library with a property on one element of every kind, and elements without any between
/// them so that a reference that slipped by one would land on the wrong element.
fn gds_library() -> Library {
    let elements = vec![
        G::Boundary(Boundary {
            layer: 1,
            datatype: 0,
            points: square(0),
            properties: gp(1, "boundary"),
        }),
        G::Boundary(Boundary {
            layer: 9,
            datatype: 0,
            points: square(100),
            properties: vec![],
        }),
        G::Path(Path {
            layer: 2,
            datatype: 0,
            pathtype: PathType::Flush,
            width: 4,
            bgn_extn: 0,
            end_extn: 0,
            points: vec![p(0, 50), p(80, 50)],
            properties: gp(2, "path"),
        }),
        G::Box(GdsBox {
            layer: 3,
            boxtype: 0,
            points: vec![p(0, 0), p(5, 0), p(5, 5), p(0, 5), p(0, 0)],
            properties: gp(3, "box"),
        }),
        G::Node(Node {
            layer: 4,
            nodetype: 0,
            points: vec![p(0, 0)],
            properties: gp(4, "node"),
        }),
        G::Text(Text {
            layer: 5,
            texttype: 0,
            string: "VDD".into(),
            origin: p(1, 1),
            strans: Strans::default(),
            presentation: 0,
            properties: vec![
                GdsProperty {
                    attr: 5,
                    value: "text".into(),
                },
                GdsProperty {
                    attr: 6,
                    value: "second".into(),
                },
            ],
        }),
        G::Sref(Sref {
            sname: "SUB".into(),
            strans: Strans::default(),
            origin: p(500, 0),
            properties: gp(7, "sref"),
        }),
        G::Aref(Aref {
            sname: "SUB".into(),
            strans: Strans::default(),
            cols: 2,
            rows: 3,
            origin: p(0, 500),
            col_point: p(200, 500),
            row_point: p(0, 800),
            properties: gp(8, "aref"),
        }),
        G::Sref(Sref {
            sname: "SUB".into(),
            strans: Strans::default(),
            origin: p(900, 0),
            properties: vec![],
        }),
    ];
    Library {
        name: "PROPS".into(),
        user_units_per_dbu: 0.001,
        meters_per_dbu: 1e-9,
        structures: vec![
            Structure {
                name: "TOP".into(),
                elements,
            },
            Structure {
                name: "SUB".into(),
                elements: vec![G::Boundary(Boundary {
                    layer: 1,
                    datatype: 0,
                    points: square(0),
                    properties: gp(1, "sub"),
                })],
            },
        ],
    }
}

fn build(bytes: &[u8], tile_all: bool) -> (tempfile::TempDir, Index) {
    let dir = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let src = dir.path().join("layout");
    fs::write(&src, bytes).unwrap();
    let opts = IndexOptions {
        tile_all,
        ..IndexOptions::default()
    };
    let (idx, _) = open_or_build(&src, None, &opts, &mut |_| {}).unwrap();
    (dir, idx)
}

/// What each element of `cell` carries, by what it is: `(kind, layer or child, properties)`.
fn carried(idx: &Index, cell: CellId) -> Vec<(String, Vec<Property>)> {
    let props = idx.properties(cell).unwrap();
    let mut out = Vec::new();
    let mut take = |what: String, r: Option<PropertyRef>| {
        out.push((
            what,
            r.map(|r| props.element(r).to_vec()).unwrap_or_default(),
        ));
    };
    idx.cell_content_stream(cell, &mut |item| {
        match item {
            CellItem::Shape(s) => take(format!("shape {}", s.key.layer), s.properties),
            CellItem::Text(t) => take(format!("text {}", t.string), t.properties),
            CellItem::Instance(i) => take(
                format!("instance {} at {:?}", i.child, i.placement.at),
                i.properties,
            ),
        }
        rectilis_index::model::Control::Continue
    })
    .unwrap();
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

/// The `S_GDS_PROPERTY` a GDSII attribute is kept as: its number and its value's bytes.
fn gds_prop(attr: u64, value: &[u8]) -> Property {
    Property {
        name: S_GDS_PROPERTY.into(),
        values: vec![
            PropertyValue::UInt(attr),
            PropertyValue::Bytes(value.to_vec()),
        ],
    }
}

fn gds(attr: u64, value: &str) -> Vec<Property> {
    vec![gds_prop(attr, value.as_bytes())]
}

#[test]
fn gds_properties_reach_every_kind_of_element() {
    let bytes = library_bytes(&gds_library()).unwrap();
    for tile_all in [false, true] {
        let (_dir, idx) = build(&bytes, tile_all);
        let top = idx.cell_by_name("TOP").unwrap();
        let sub = idx.cell_by_name("SUB").unwrap();
        let want: Vec<(String, Vec<Property>)> = vec![
            (
                "instance SUB at Point { x: 0, y: 500 }".into(),
                gds(8, "aref"),
            ),
            (
                "instance SUB at Point { x: 500, y: 0 }".into(),
                gds(7, "sref"),
            ),
            ("instance SUB at Point { x: 900, y: 0 }".into(), vec![]),
            ("shape 1".into(), gds(1, "boundary")),
            ("shape 2".into(), gds(2, "path")),
            ("shape 3".into(), gds(3, "box")),
            ("shape 9".into(), vec![]),
            (
                "text VDD".into(),
                vec![gds_prop(5, b"text"), gds_prop(6, b"second")],
            ),
        ];
        assert_eq!(carried(&idx, top), want, "tile_all {tile_all}");
        assert_eq!(carried(&idx, sub), vec![("shape 1".into(), gds(1, "sub"))]);
        // The NODE is not kept, and neither are its properties.
        assert_eq!(idx.properties(top).unwrap().count(), 7);
        assert!(idx.properties(top).unwrap().cell.is_empty());
        assert!(idx.file_properties().unwrap().is_empty());
        let as_gds = idx.properties(top).unwrap().elements[0].1[0].as_gds();
        assert_eq!(as_gds, Some((1, "boundary".to_string())));
    }
}

#[test]
fn gzip_gds_keeps_its_properties() {
    let bytes = library_bytes(&gds_library()).unwrap();
    let mut enc = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    enc.write_all(&bytes).unwrap();
    let (_d, zipped) = build(&enc.finish().unwrap(), false);
    let (_e, plain) = build(&bytes, false);
    let top = |idx: &Index| idx.cell_by_name("TOP").unwrap();
    assert_eq!(carried(&zipped, top(&zipped)), carried(&plain, top(&plain)));
}

fn op(name: &str, values: Vec<PropValue>) -> rectilis_oasis::Property {
    rectilis_oasis::Property {
        name: NameRef::Name(name.into()),
        values,
        standard: name.starts_with("S_"),
    }
}

fn oasis_library() -> OasisLibrary {
    let rect = |x: i64, props: Vec<rectilis_oasis::Property>| {
        Element::Rectangle(Rectangle {
            layer: 1,
            datatype: 0,
            at: p(x, 0),
            width: 10,
            height: 10,
            repetition: None,
            properties: props,
        })
    };
    let top = Cell {
        name: "TOP".into(),
        elements: vec![
            rect(
                0,
                vec![op(
                    "owner",
                    vec![
                        PropValue::AString("team a".into()),
                        PropValue::UInt(7),
                        PropValue::SInt(-2),
                        PropValue::Real(0.25),
                    ],
                )],
            ),
            rect(100, vec![]),
            rect(
                200,
                vec![op(
                    S_GDS_PROPERTY,
                    vec![PropValue::UInt(3), PropValue::BString(b"net\xff".to_vec())],
                )],
            ),
            Element::Text(OasisText {
                string: NameRef::Name("CLK".into()),
                layer: 5,
                texttype: 0,
                at: p(3, 3),
                repetition: None,
                properties: vec![op("pin", vec![PropValue::NString("in".into())])],
            }),
            Element::Placement(Placement {
                cell: NameRef::Name("SUB".into()),
                at: p(400, 0),
                flip: false,
                magnification: 1.0,
                angle_deg: 0.0,
                repetition: None,
                properties: vec![op("inst", vec![PropValue::UInt(1)])],
            }),
        ],
        properties: vec![op("cellprop", vec![PropValue::AString("top".into())])],
        name_properties: vec![],
    };
    let sub = Cell {
        name: "SUB".into(),
        elements: vec![rect(0, vec![])],
        properties: vec![],
        name_properties: vec![],
    };
    OasisLibrary {
        version: "1.0".into(),
        unit: 1000.0,
        cells: vec![top, sub],
        layer_names: vec![],
        properties: vec![op("fileprop", vec![PropValue::UInt(42)])],
        name_table_properties: vec![],
        table_offsets: None,
        was_gzipped: false,
    }
}

fn prop(name: &str, values: Vec<PropertyValue>) -> Property {
    Property {
        name: name.into(),
        values,
    }
}

#[test]
fn oasis_properties_reach_elements_cells_and_the_file() {
    let lib = oasis_library();
    for names in [
        NameMode::Inline,
        NameMode::ImplicitNumbers,
        NameMode::ExplicitNumbers,
    ] {
        for (strict, cblocks) in [(false, false), (true, false), (true, true)] {
            let mut bytes = Vec::new();
            let opts = WriteOptions {
                names,
                strict,
                cblocks,
                validation: Validation::Crc32,
                table_offsets_in_end: strict,
                use_modal: false,
            };
            write_oasis(&lib, &opts, &mut bytes).unwrap();
            for tile_all in [false, true] {
                let label = format!("{names:?} strict {strict} cblocks {cblocks} tiled {tile_all}");
                let (_dir, idx) = build(&bytes, tile_all);
                let top = idx.cell_by_name("TOP").unwrap();
                let want: Vec<(String, Vec<Property>)> = vec![
                    (
                        "instance SUB at Point { x: 400, y: 0 }".into(),
                        vec![prop("inst", vec![PropertyValue::UInt(1)])],
                    ),
                    (
                        "shape 1".into(),
                        vec![prop(
                            "owner",
                            vec![
                                PropertyValue::String("team a".into()),
                                PropertyValue::UInt(7),
                                PropertyValue::SInt(-2),
                                PropertyValue::Real(0.25),
                            ],
                        )],
                    ),
                    ("shape 1".into(), vec![]),
                    (
                        "shape 1".into(),
                        vec![prop(
                            S_GDS_PROPERTY,
                            vec![
                                PropertyValue::UInt(3),
                                PropertyValue::Bytes(b"net\xff".to_vec()),
                            ],
                        )],
                    ),
                    (
                        "text CLK".into(),
                        vec![prop("pin", vec![PropertyValue::String("in".into())])],
                    ),
                ];
                let mut got = carried(&idx, top);
                // Three rectangles share a layer; their order is the tiles', so compare as sets.
                let mut want = want;
                got.sort_by(|a, b| format!("{a:?}").cmp(&format!("{b:?}")));
                want.sort_by(|a, b| format!("{a:?}").cmp(&format!("{b:?}")));
                assert_eq!(got, want, "{label}");
                assert_eq!(
                    idx.properties(top).unwrap().cell,
                    vec![prop("cellprop", vec![PropertyValue::String("top".into())])],
                    "{label}"
                );
                assert_eq!(
                    idx.file_properties().unwrap(),
                    vec![prop("fileprop", vec![PropertyValue::UInt(42)])],
                    "{label}"
                );
            }
        }
    }
}

/// A GDSII string is Latin-1: the byte 0xE9 is kept as that one byte, not as the two of its
/// UTF-8 form, and reads back as the char it was read as.
#[test]
fn a_gds_value_keeps_its_latin1_bytes() {
    let lib = Library {
        name: "LATIN1".into(),
        user_units_per_dbu: 0.001,
        meters_per_dbu: 1e-9,
        structures: vec![Structure {
            name: "TOP".into(),
            elements: vec![G::Boundary(Boundary {
                layer: 1,
                datatype: 0,
                points: square(0),
                properties: gp(4, "\u{e9}t\u{e9}"),
            })],
        }],
    };
    let bytes = library_bytes(&lib).unwrap();
    assert!(bytes.windows(3).any(|w| w == [0xe9, b't', 0xe9]));
    let (_dir, idx) = build(&bytes, false);
    let props = idx.properties(idx.cell_by_name("TOP").unwrap()).unwrap();
    let kept = &props.elements[0].1[0];
    assert_eq!(kept, &gds_prop(4, &[0xe9, b't', 0xe9]));
    assert_eq!(kept.as_gds(), Some((4, "\u{e9}t\u{e9}".to_string())));
}

/// Text GDSII cannot hold has no GDSII form; bytes always have one.
#[test]
fn as_gds_refuses_only_what_gdsii_cannot_hold() {
    let text = |s: &str| Property {
        name: S_GDS_PROPERTY.into(),
        values: vec![PropertyValue::UInt(1), PropertyValue::String(s.into())],
    };
    assert_eq!(text("\u{ff}").as_gds(), Some((1, "\u{ff}".to_string())));
    assert_eq!(text("\u{100}").as_gds(), None);
    assert_eq!(
        gds_prop(1, &[0xff, 0]).as_gds(),
        Some((1, "\u{ff}\u{0}".to_string()))
    );
}
