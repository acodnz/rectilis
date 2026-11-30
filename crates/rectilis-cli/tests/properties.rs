// SPDX-License-Identifier: MIT OR Apache-2.0
//! `filter` and `clip` write back the properties the index keeps, in either output format, and
//! count the ones a format has no place for.
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use rectilis_fixtures::library_bytes;
use rectilis_gds::{
    Aref, Boundary, Element as G, GdsBox, Library, Path as GdsPath, PathType,
    Property as GdsProperty, Sref, Strans, Structure, Text, parse_library,
};
use rectilis_geom::Point;
use rectilis_oasis::{
    Cell, Element, NameMode, NameRef, OasisLibrary, Placement, PropValue, Property, ReadOptions,
    Rectangle, Text as OasisText, Validation, WriteOptions, parse_oasis, write_oasis,
};
use serde_json::Value;

fn s(p: &Path) -> &str {
    p.to_str().expect("utf-8 path")
}

fn rectilis(args: &[&str]) -> Value {
    let out = Command::new(env!("CARGO_BIN_EXE_rectilis"))
        .args(args)
        .output()
        .expect("run rectilis");
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).expect("json")
}

fn p(x: i64, y: i64) -> Point {
    Point::new(x, y)
}

fn gp(attr: i16, value: &str) -> Vec<GdsProperty> {
    vec![GdsProperty {
        attr,
        value: value.to_string(),
    }]
}

fn square(x: i64, y: i64) -> Vec<Point> {
    vec![p(x, y), p(x + 10, y), p(x + 10, y + 10), p(x, y + 10)]
}

/// A property on an element of every kind GDSII has, and elements without any between them.
fn gds_library() -> Library {
    let top = vec![
        G::Boundary(Boundary {
            layer: 1,
            datatype: 0,
            points: square(0, 0),
            properties: gp(1, "boundary"),
        }),
        G::Boundary(Boundary {
            layer: 1,
            datatype: 0,
            points: square(40, 0),
            properties: vec![],
        }),
        G::Path(GdsPath {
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
    ];
    Library {
        name: "PROPS".into(),
        user_units_per_dbu: 0.001,
        meters_per_dbu: 1e-9,
        structures: vec![
            Structure {
                name: "TOP".into(),
                elements: top,
            },
            Structure {
                name: "SUB".into(),
                elements: vec![G::Boundary(Boundary {
                    layer: 1,
                    datatype: 0,
                    points: square(0, 0),
                    properties: gp(9, "sub"),
                })],
            },
        ],
    }
}

/// A structure's name and its elements' properties as `(attribute, value)` lists.
type GdsCarried = (String, Vec<Vec<(i16, String)>>);

/// A cell's name, its own properties and its elements', each written out by `plain`.
type OasisCarried = (String, Vec<String>, Vec<Vec<String>>);

/// Each structure's element properties, as sorted lists: the kind of an element may change on
/// the way (a path is written as its outline, a box as a boundary) but what it carries may not.
fn gds_carried(lib: &Library) -> Vec<GdsCarried> {
    let mut out: Vec<_> = lib
        .structures
        .iter()
        .map(|st| {
            let mut props: Vec<Vec<(i16, String)>> = st
                .elements
                .iter()
                .map(|e| {
                    e.properties()
                        .iter()
                        .map(|p| (p.attr, p.value.clone()))
                        .collect()
                })
                .collect();
            props.sort();
            (st.name.clone(), props)
        })
        .collect();
    out.sort();
    out
}

/// A property as it reads back from OASIS, with its string kinds folded together: the writer
/// chooses an a-string for text an a-string can hold.
fn plain(p: &Property) -> String {
    let values: Vec<String> = p
        .values
        .iter()
        .map(|v| match v {
            PropValue::AString(s) | PropValue::NString(s) => format!("{s:?}"),
            other => format!("{other:?}"),
        })
        .collect();
    format!("{:?} {} {values:?}", p.name, p.standard)
}

fn oasis_carried(lib: &OasisLibrary) -> Vec<OasisCarried> {
    let mut out: Vec<_> = lib
        .cells
        .iter()
        .map(|c| {
            let mut els: Vec<Vec<String>> = c
                .elements
                .iter()
                .map(|e| e.properties().iter().map(plain).collect())
                .collect();
            els.sort();
            (
                c.name.clone(),
                c.properties.iter().map(plain).collect(),
                els,
            )
        })
        .collect();
    out.sort();
    out
}

fn write(dir: &Path, name: &str, bytes: &[u8]) -> PathBuf {
    let path = dir.join(name);
    fs::write(&path, bytes).unwrap();
    path
}

const ALL: &str = "1,2,3,5";

#[test]
fn gds_properties_survive_filter_into_either_format() {
    let dir = tempfile::tempdir().unwrap();
    let lib = gds_library();
    let input = write(dir.path(), "in.gds", &library_bytes(&lib).unwrap());

    let out = dir.path().join("out.gds");
    let v = rectilis(&[
        "--json",
        "filter",
        s(&input),
        "--layers",
        ALL,
        "-o",
        s(&out),
    ]);
    assert_eq!(v["dropped"]["properties"], 0, "{v}");
    let back = parse_library(&fs::read(&out).unwrap()).unwrap();
    assert_eq!(gds_carried(&back), gds_carried(&lib));

    let out = dir.path().join("out.oas");
    let v = rectilis(&[
        "--json",
        "filter",
        s(&input),
        "--layers",
        ALL,
        "-o",
        s(&out),
    ]);
    assert_eq!(v["dropped"]["properties"], 0, "{v}");
    let back = parse_oasis(&fs::read(&out).unwrap(), &ReadOptions::default()).unwrap();
    let top = back.cells.iter().find(|c| c.name == "TOP").unwrap();
    let mut carried: Vec<String> = top
        .elements
        .iter()
        .flat_map(|e| e.properties().iter().map(plain))
        .collect();
    carried.sort();
    let mut want: Vec<String> = lib.structures[0]
        .elements
        .iter()
        .flat_map(|e| e.properties())
        .map(|g| plain(&rectilis_oasis::gds_property(g)))
        .collect();
    want.sort();
    assert_eq!(carried, want);
}

fn op(name: &str, values: Vec<PropValue>) -> Property {
    Property {
        name: NameRef::Name(name.into()),
        values,
        standard: name.starts_with("S_"),
    }
}

fn oasis_library() -> OasisLibrary {
    let rect = |x: i64, properties: Vec<Property>| {
        Element::Rectangle(Rectangle {
            layer: 1,
            datatype: 0,
            at: p(x, 0),
            width: 10,
            height: 10,
            repetition: None,
            properties,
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
                    "S_GDS_PROPERTY",
                    vec![PropValue::UInt(3), PropValue::BString(b"net".to_vec())],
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
        elements: vec![rect(0, vec![op("leaf", vec![PropValue::UInt(2)])])],
        properties: vec![],
        name_properties: vec![],
    };
    OasisLibrary {
        version: "1.0".into(),
        unit: 1000.0,
        cells: vec![top, sub],
        layer_names: vec![],
        properties: vec![
            op("fileprop", vec![PropValue::UInt(42)]),
            op("S_TOP_CELL", vec![PropValue::NString("TOP".into())]),
        ],
        name_table_properties: vec![],
        table_offsets: None,
        was_gzipped: false,
    }
}

fn oasis_input(dir: &Path) -> PathBuf {
    oasis_file(dir, &oasis_library())
}

fn oasis_file(dir: &Path, lib: &OasisLibrary) -> PathBuf {
    let mut bytes = Vec::new();
    let opts = WriteOptions {
        names: NameMode::ImplicitNumbers,
        strict: true,
        cblocks: true,
        validation: Validation::Crc32,
        table_offsets_in_end: true,
        use_modal: false,
    };
    write_oasis(lib, &opts, &mut bytes).unwrap();
    write(dir, "in.oas", &bytes)
}

#[test]
fn oasis_properties_survive_filter_and_gdsii_counts_what_it_cannot_hold() {
    let dir = tempfile::tempdir().unwrap();
    let lib = oasis_library();
    let input = oasis_input(dir.path());

    let out = dir.path().join("out.oas");
    let v = rectilis(&[
        "--json",
        "filter",
        s(&input),
        "--layers",
        ALL,
        "-o",
        s(&out),
    ]);
    // The file's S_TOP_CELL describes the input, not the output, and is left out.
    assert_eq!(v["dropped"]["properties"], 1, "{v}");
    let back = parse_oasis(&fs::read(&out).unwrap(), &ReadOptions::default()).unwrap();
    assert_eq!(oasis_carried(&back), oasis_carried(&lib));
    let file: Vec<String> = back.properties.iter().map(plain).collect();
    assert_eq!(file, vec![plain(&lib.properties[0])]);

    // GDSII holds the numbered attribute and nothing else: the four other element properties,
    // the cell's and both of the file's are counted.
    let out = dir.path().join("out.gds");
    let v = rectilis(&[
        "--json",
        "filter",
        s(&input),
        "--layers",
        ALL,
        "-o",
        s(&out),
    ]);
    assert_eq!(v["dropped"]["properties"], 4 + 1 + 2, "{v}");
    let back = parse_library(&fs::read(&out).unwrap()).unwrap();
    let carried: Vec<(i16, String)> = back
        .structures
        .iter()
        .flat_map(|st| &st.elements)
        .flat_map(|e| e.properties())
        .map(|p| (p.attr, p.value.clone()))
        .collect();
    assert_eq!(carried, vec![(3, "net".to_string())]);
}

#[test]
fn clip_keeps_the_properties_of_the_cells_it_copies() {
    let dir = tempfile::tempdir().unwrap();
    let input = oasis_input(dir.path());
    let out = dir.path().join("clip.oas");
    let v = rectilis(&[
        "--json",
        "clip",
        s(&input),
        "--box",
        "-1000,-1000,1000,1000",
        "-o",
        s(&out),
    ]);
    // The top's own elements come from queries: their four properties are counted, and the
    // file's S_TOP_CELL with them.
    assert_eq!(v["dropped"]["properties"], 4 + 1, "{v}");
    let back = parse_oasis(&fs::read(&out).unwrap(), &ReadOptions::default()).unwrap();
    let carried = oasis_carried(&back);
    let want = oasis_carried(&oasis_library());
    let sub = |c: &[OasisCarried]| c.iter().find(|(n, ..)| n == "SUB").cloned().unwrap();
    let top = |c: &[OasisCarried]| c.iter().find(|(n, ..)| n == "TOP").unwrap().1.clone();
    assert_eq!(sub(&carried), sub(&want));
    assert_eq!(top(&carried), top(&want));
}

/// A b-string GDSII property with a byte that is not UTF-8 is written to GDSII as that byte, and
/// a GDSII value comes back through `filter` byte for byte.
#[test]
fn gds_property_bytes_survive_filter_into_gdsii() {
    let dir = tempfile::tempdir().unwrap();
    let mut lib = oasis_library();
    lib.cells[0].elements[2] = Element::Rectangle(Rectangle {
        layer: 1,
        datatype: 0,
        at: p(200, 0),
        width: 10,
        height: 10,
        repetition: None,
        properties: vec![op(
            "S_GDS_PROPERTY",
            vec![PropValue::UInt(3), PropValue::BString(vec![b'n', 0xff])],
        )],
    });
    let input = oasis_file(dir.path(), &lib);
    let out = dir.path().join("out.gds");
    let v = rectilis(&[
        "--json",
        "filter",
        s(&input),
        "--layers",
        ALL,
        "-o",
        s(&out),
    ]);
    assert_eq!(v["dropped"]["properties"], 4 + 1 + 2, "{v}");
    let written = fs::read(&out).unwrap();
    let back = parse_library(&written).unwrap();
    let carried: Vec<(i16, String)> = back.structures[0]
        .elements
        .iter()
        .flat_map(|e| e.properties())
        .map(|p| (p.attr, p.value.clone()))
        .collect();
    assert_eq!(carried, vec![(3, "n\u{ff}".to_string())]);

    // And back again: the GDSII file's byte 0xFF is still the one byte.
    let again = dir.path().join("again.gds");
    rectilis(&[
        "--json",
        "filter",
        s(&out),
        "--layers",
        ALL,
        "-o",
        s(&again),
    ]);
    assert_eq!(
        gds_carried(&parse_library(&fs::read(&again).unwrap()).unwrap()),
        gds_carried(&back)
    );
    assert!(
        fs::read(&again)
            .unwrap()
            .windows(2)
            .any(|w| w == [b'n', 0xff])
    );
}
