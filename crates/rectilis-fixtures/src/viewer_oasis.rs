// SPDX-License-Identifier: MIT OR Apache-2.0
//! Small strict OASIS files for the viewer's layer panel tests, which may not depend on
//! `rectilis-oasis` themselves (the viewer is a client of the query API only). They are outside
//! [`oasis_cases`](crate::oasis_cases) and the manifest.
use std::io;

use rectilis_geom::Point;
use rectilis_oasis::{
    Cell, Element, LayerName, NameMode, NameRef, OasisLibrary, Placement, Rectangle, Repetition,
    Text, Validation, WriteOptions, write_oasis,
};

fn rect(layer: u64, x: i64, y: i64) -> Element {
    Element::Rectangle(Rectangle {
        layer,
        datatype: 0,
        at: Point::new(x, y),
        width: 40,
        height: 30,
        repetition: None,
        properties: vec![],
    })
}

fn place(cell: &str, x: i64, y: i64, repetition: Option<Repetition>) -> Element {
    Element::Placement(Placement {
        cell: NameRef::Name(cell.into()),
        at: Point::new(x, y),
        flip: false,
        magnification: 1.0,
        angle_deg: 0.0,
        repetition,
        properties: vec![],
    })
}

fn cell(name: &str, elements: Vec<Element>) -> Cell {
    Cell {
        name: name.into(),
        elements,
        properties: vec![],
        name_properties: vec![],
    }
}

fn library(cells: Vec<Cell>, layer_names: Vec<LayerName>) -> OasisLibrary {
    OasisLibrary {
        version: "1.0".into(),
        unit: 1000.0,
        cells,
        layer_names,
        properties: vec![],
        name_table_properties: vec![],
        table_offsets: None,
        was_gzipped: false,
    }
}

fn strict_bytes(lib: &OasisLibrary) -> io::Result<Vec<u8>> {
    let opts = WriteOptions {
        names: NameMode::ImplicitNumbers,
        strict: true,
        cblocks: false,
        validation: Validation::Crc32,
        table_offsets_in_end: true,
        use_modal: false,
    };
    let mut bytes = Vec::new();
    write_oasis(lib, &opts, &mut bytes)?;
    Ok(bytes)
}

/// A hierarchy whose expanded counts differ from the shapes of any one cell, with LAYERNAME
/// records: LEAF (two rectangles on 1/0, one on 2/0) is placed by MID as a 3 x 2 grid, MID is
/// placed twice by TOP, and TOP has a rectangle of its own on 1/0 and on 3/0 and a text on 1/0.
/// 1/0 is named `METAL1`, 2/0 `METAL2`; 3/0 has no name. Expanded shapes under TOP: 25 on 1/0,
/// 12 on 2/0 and 1 on 3/0.
pub fn named_layers_oasis() -> io::Result<Vec<u8>> {
    let grid = Repetition::Grid {
        cols: 3,
        rows: 2,
        col_step: Point::new(100, 0),
        row_step: Point::new(0, 100),
    };
    let name = |name: &str, layer: u64| LayerName {
        name: name.into(),
        text: false,
        layers: (layer, layer),
        types: (0, 0),
    };
    strict_bytes(&library(
        vec![
            cell("LEAF", vec![rect(1, 0, 0), rect(1, 50, 0), rect(2, 0, 40)]),
            cell("MID", vec![place("LEAF", 0, 0, Some(grid))]),
            cell(
                "TOP",
                vec![
                    place("MID", 0, 0, None),
                    place("MID", 1000, 0, None),
                    rect(1, -200, -200),
                    rect(3, -300, -300),
                    Element::Text(Text {
                        string: NameRef::Name("label".into()),
                        layer: 1,
                        texttype: 0,
                        at: Point::new(0, 0),
                        repetition: None,
                        properties: vec![],
                    }),
                ],
            ),
        ],
        vec![name("METAL1", 1), name("METAL2", 2)],
    ))
}

/// One cell, `TOP`, with a rectangle on each of `layers` (datatype 0), side by side.
pub fn layers_oasis(layers: &[u64]) -> io::Result<Vec<u8>> {
    let elements = layers
        .iter()
        .zip(0i64..)
        .map(|(&l, i)| rect(l, i * 100, 0))
        .collect();
    strict_bytes(&library(vec![cell("TOP", elements)], vec![]))
}

fn sized_rect(layer: u64, x: i64, y: i64, width: u64, height: u64) -> Element {
    Element::Rectangle(Rectangle {
        layer,
        datatype: 0,
        at: Point::new(x, y),
        width,
        height,
        repetition: None,
        properties: vec![],
    })
}

fn place_turned(cell: &str, x: i64, y: i64, angle_deg: f64, flip: bool) -> Element {
    Element::Placement(Placement {
        cell: NameRef::Name(cell.into()),
        at: Point::new(x, y),
        flip,
        magnification: 1.0,
        angle_deg,
        repetition: None,
        properties: vec![],
    })
}

/// A chain of `levels` cells for the cell tree's deep walks: `C0` (the top) places `C1` once,
/// `C1` places `C2`, and so on. Every cell has a 20 x 10 rectangle, on layer 1 except the last,
/// whose rectangle is the only shape on layer 2; every fifth placement is turned a right angle
/// and every seventh mirrored, so a placement's box depends on every transform above it.
pub fn cell_chain_oasis(levels: usize) -> io::Result<Vec<u8>> {
    let cells = (0..levels)
        .map(|i| {
            let layer = if i + 1 == levels { 2 } else { 1 };
            let mut elements = vec![sized_rect(layer, 0, 0, 20, 10)];
            if i + 1 < levels {
                let angle = if i % 5 == 4 { 90.0 } else { 0.0 };
                elements.push(place_turned(
                    &format!("C{}", i + 1),
                    25,
                    5,
                    angle,
                    i % 7 == 6,
                ));
            }
            cell(&format!("C{i}"), elements)
        })
        .collect();
    strict_bytes(&library(cells, vec![]))
}

/// A hierarchy for placement search, with `LEAF` (a 40 x 30 rectangle, the only shape on layer
/// 9) placed 421 times under `TOP`:
/// - `MID` places `LEAF` as a 3 x 2 grid from its origin (steps 100 and 100), and once turned a
///   right angle at (400, 0): 7 copies;
/// - `TOP` places `MID` as a 10 x 6 grid (steps 1,000 and 1,000), 420 copies of `LEAF`, and
///   `LEAF` once itself at (-500, -500), mirrored;
/// - `OTHER` (a rectangle on layer 1, no `LEAF`) is placed by `TOP` as a 50 x 50 grid, and
///   `SPARE` is placed by nothing (a second top).
pub fn placements_oasis() -> io::Result<Vec<u8>> {
    let grid = |cols, rows, step: i64| Repetition::Grid {
        cols,
        rows,
        col_step: Point::new(step, 0),
        row_step: Point::new(0, step),
    };
    strict_bytes(&library(
        vec![
            cell("LEAF", vec![sized_rect(9, 0, 0, 40, 30)]),
            cell("OTHER", vec![sized_rect(1, 0, 0, 10, 10)]),
            cell(
                "MID",
                vec![
                    place("LEAF", 0, 0, Some(grid(3, 2, 100))),
                    place_turned("LEAF", 400, 0, 90.0, false),
                ],
            ),
            cell(
                "TOP",
                vec![
                    place("MID", 0, 0, Some(grid(10, 6, 1000))),
                    place_turned("LEAF", -500, -500, 0.0, true),
                    place("OTHER", 20_000, 0, Some(grid(50, 50, 20))),
                ],
            ),
            cell("SPARE", vec![sized_rect(2, 0, 0, 10, 10)]),
        ],
        vec![],
    ))
}

/// `TOP` placing `n` small cells once each, in a row, for searches over many names. Cell `i` is
/// `Block_{i:06}`, except that every hundredth is `MuxCell_{i:06}`, so that a search for `mux`
/// finds `n / 100` cells (rounded up) by their name in mixed case.
pub fn many_cells_oasis(n: usize) -> io::Result<Vec<u8>> {
    let name = |i: usize| {
        if i.is_multiple_of(100) {
            format!("MuxCell_{i:06}")
        } else {
            format!("Block_{i:06}")
        }
    };
    let mut cells: Vec<Cell> = (0..n)
        .map(|i| cell(&name(i), vec![sized_rect(1 + (i % 4) as u64, 0, 0, 8, 8)]))
        .collect();
    let row = (0..n)
        .map(|i| {
            place(
                &name(i),
                (i as i64 % 1000) * 10,
                (i as i64 / 1000) * 10,
                None,
            )
        })
        .collect();
    cells.push(cell("TOP", row));
    strict_bytes(&library(cells, vec![]))
}

fn place_with(
    cell: &str,
    x: i64,
    y: i64,
    angle_deg: f64,
    magnification: f64,
    flip: bool,
    repetition: Option<Repetition>,
) -> Element {
    Element::Placement(Placement {
        cell: NameRef::Name(cell.into()),
        at: Point::new(x, y),
        flip,
        magnification,
        angle_deg,
        repetition,
        properties: vec![],
    })
}

/// How many offsets the explicit repetition of [`transforms_oasis`] has: more than the index
/// build keeps in one instance record (2^18), so the build cuts it into pieces.
pub const LONG_EXPLICIT: usize = (1 << 18) + 5;

/// `LEAF` (a 40 x 30 rectangle, the only shape on layer 9) placed under `TOP` by every kind of
/// placement:
/// - magnified 2.5 at (1,000, 0);
/// - turned 30 degrees at (2,000, 0);
/// - turned 30 degrees, magnified 1.5 and mirrored at (3,000, 500);
/// - a skewed 3 x 2 grid (steps (100, 20) and (-30, 90)) from (0, 2,000);
/// - an explicit repetition of five offsets from (5,000, 0);
/// - through `MID` (which places `LEAF` turned 45 degrees and magnified 1.25 at (10, 10)),
///   itself turned 30 degrees at (0, 6,000);
/// - an explicit repetition of [`LONG_EXPLICIT`] offsets on a 7-wide lattice of pitch 50 from
///   (0, 20,000), which the build cuts into pieces.
///
/// Every single (unrepeated) placement of `LEAF` directly in `TOP` is one of the first three.
pub fn transforms_oasis() -> io::Result<Vec<u8>> {
    let explicit = |n: usize, cols: usize, pitch: i64| Repetition::Explicit {
        offsets: (0..n)
            .map(|i| Point::new((i % cols) as i64 * pitch, (i / cols) as i64 * pitch))
            .collect(),
    };
    let skewed = Repetition::Grid {
        cols: 3,
        rows: 2,
        col_step: Point::new(100, 20),
        row_step: Point::new(-30, 90),
    };
    strict_bytes(&library(
        vec![
            cell("LEAF", vec![sized_rect(9, 0, 0, 40, 30)]),
            cell(
                "MID",
                vec![place_with("LEAF", 10, 10, 45.0, 1.25, false, None)],
            ),
            cell(
                "TOP",
                vec![
                    place_with("LEAF", 1000, 0, 0.0, 2.5, false, None),
                    place_with("LEAF", 2000, 0, 30.0, 1.0, false, None),
                    place_with("LEAF", 3000, 500, 30.0, 1.5, true, None),
                    place_with("LEAF", 0, 2000, 0.0, 1.0, false, Some(skewed)),
                    place_with("LEAF", 5000, 0, 0.0, 1.0, false, Some(explicit(5, 5, 70))),
                    place_with("MID", 0, 6000, 30.0, 1.0, false, None),
                    place_with(
                        "LEAF",
                        0,
                        20_000,
                        0.0,
                        1.0,
                        false,
                        Some(explicit(LONG_EXPLICIT, 7, 50)),
                    ),
                ],
            ),
        ],
        vec![],
    ))
}

/// `TOP` placing `LEAF` (a 10 x 10 rectangle on layer 9) `n` times, each placement its own
/// record, on a 100-wide lattice of pitch 20: one cell with many instance records, spread over
/// many instance blocks.
pub fn flat_placements_oasis(n: usize) -> io::Result<Vec<u8>> {
    let row = (0..n)
        .map(|i| place("LEAF", (i % 100) as i64 * 20, (i / 100) as i64 * 20, None))
        .collect();
    strict_bytes(&library(
        vec![
            cell("LEAF", vec![sized_rect(9, 0, 0, 10, 10)]),
            cell("TOP", row),
        ],
        vec![],
    ))
}
