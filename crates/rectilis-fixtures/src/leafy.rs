// SPDX-License-Identifier: MIT OR Apache-2.0
//! A strict OASIS file of a few big leaf cells under one top, written as a stream so that making
//! it takes little memory whatever the size of a leaf. For tests of what a build and a preview
//! do with cells too big to decode.
use std::fs::File;
use std::io::{self, BufWriter};
use std::path::Path;

use rectilis_geom::{Point, Rect};
use rectilis_oasis::{
    Element, NameRef, OasisStreamWriter, Placement, PropValue, Property, Rectangle, SBoundingBox,
    StreamWriteOptions, s_bounding_box,
};

use crate::LargeReport;

/// What one rectangle of a leaf takes in the file, about.
const BYTES_PER_RECTANGLE: u64 = 6;
/// Rectangles in a row of a leaf, and the pitch of the grid they sit on.
const ROW: u64 = 1_000;
const PITCH: i64 = 200;
const SIDE: u64 = 100;
/// The space between leaves under the top.
const LEAF_GAP: i64 = 100_000;

fn other_error(e: impl std::fmt::Display) -> io::Error {
    io::Error::other(e.to_string())
}

/// Writes `path`: cells `LEAF_0` to `LEAF_{leaves - 1}` of about `leaf_bytes` of rectangles each
/// (written before the top, as a strict file orders them), each with its `S_BOUNDING_BOX`, and a
/// `TOP` placing them side by side. The report counts the leaves and the top as cells and the
/// copies of the leaves as copies.
pub fn generate_leafy(path: &Path, leaves: usize, leaf_bytes: u64) -> io::Result<LargeReport> {
    let mut w = OasisStreamWriter::new(
        BufWriter::new(File::create(path)?),
        "1.0",
        1000.0,
        StreamWriteOptions {
            cblocks: false,
            ..StreamWriteOptions::default()
        },
    )
    .map_err(other_error)?;
    w.file_property(&Property {
        name: NameRef::Name("S_BOUNDING_BOXES_AVAILABLE".to_string()),
        values: vec![PropValue::UInt(2)],
        standard: true,
    })
    .map_err(other_error)?;
    let n = (leaf_bytes / BYTES_PER_RECTANGLE).max(1);
    let at = |i: u64| Point::new((i % ROW) as i64 * PITCH, (i / ROW) as i64 * PITCH);
    // The box of every leaf is the same, and the last rectangle is the farthest along.
    let far = at(n - 1);
    let leaf_box = Rect {
        min: Point::new(0, 0),
        max: Point::new(
            (ROW.min(n) as i64 - 1) * PITCH + SIDE as i64,
            far.y + SIDE as i64,
        ),
    };
    for k in 0..leaves {
        let name = format!("LEAF_{k}");
        w.begin_cell(&name, &[]).map_err(other_error)?;
        for i in 0..n {
            w.element(&Element::Rectangle(Rectangle {
                layer: 1 + i % 3,
                datatype: 0,
                at: at(i),
                width: SIDE,
                height: SIDE,
                repetition: None,
                properties: vec![],
            }))
            .map_err(other_error)?;
        }
        w.end_cell().map_err(other_error)?;
        w.cell_name_properties(&name, &[s_bounding_box(&SBoundingBox::Known(leaf_box))])
            .map_err(other_error)?;
    }
    let step = leaf_box.max.x + LEAF_GAP;
    let mut top_box: Option<Rect> = None;
    w.begin_cell("TOP", &[]).map_err(other_error)?;
    for k in 0..leaves {
        let x = k as i64 * step;
        w.element(&Element::Placement(Placement {
            cell: NameRef::Name(format!("LEAF_{k}")),
            at: Point::new(x, 0),
            flip: false,
            magnification: 1.0,
            angle_deg: 0.0,
            repetition: None,
            properties: vec![],
        }))
        .map_err(other_error)?;
        let placed = Rect {
            min: Point::new(x, 0),
            max: Point::new(x + leaf_box.max.x, leaf_box.max.y),
        };
        top_box = Some(top_box.map_or(placed, |b| b.union(&placed)));
    }
    w.end_cell().map_err(other_error)?;
    let property = match top_box {
        Some(r) => s_bounding_box(&SBoundingBox::Known(r)),
        None => s_bounding_box(&SBoundingBox::Empty),
    };
    w.cell_name_properties("TOP", &[property])
        .map_err(other_error)?;
    w.finish().map_err(other_error)?;
    Ok(LargeReport {
        bytes: std::fs::metadata(path)?.len(),
        cells: leaves as u64 + 1,
        copies: leaves as u64,
    })
}
