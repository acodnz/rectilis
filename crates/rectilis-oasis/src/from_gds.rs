// SPDX-License-Identifier: MIT OR Apache-2.0
//! GDSII structures as OASIS cells, element by element.
//!
//! Decisions (the mapping is the inverse of `convert.rs`, so a round trip flattens the same):
//!
//! * A boundary or box becomes a RECTANGLE (§25) when it is exactly an axis-aligned rectangle,
//!   else a POLYGON (§26). A box takes its boxtype as the datatype, as the flattener does. Fewer
//!   than three distinct points is skipped, as the flattener skips it.
//! * A path becomes a PATH (§27) with `half_width = |width| / 2` and the extensions its path type
//!   implies (flush 0, half-width extended by the half-width, custom as given). An odd width has
//!   no integer half-width and a round path has no OASIS form, so both become the outline as a
//!   POLYGON, computed in the structure's own coordinates. A path with zero width or fewer than
//!   two distinct points is skipped.
//! * SREF becomes a PLACEMENT (§22, §23). The absolute magnification and angle flags are ignored,
//!   as widely used readers ignore them. The GDSII manual defines them as absolute and
//!   `rectilis_gds::flatten` honours them, so this conversion differs from the flattener on purpose.
//! * AREF becomes a PLACEMENT with a repetition (§7.6): a grid (type 1 or 8) when the corner
//!   offsets divide exactly by the counts, else the explicit per-instance offsets that the
//!   flattener computes. An array of one instance has no repetition.
//! * NODE has no OASIS form and is dropped, with its properties.
//! * Each GDSII property becomes the standard `S_GDS_PROPERTY` the OASIS specification gives
//!   for one: the attribute number as an unsigned integer and the value as a b-string of its
//!   bytes as the file holds them. `rectilis_gds` reads a GDSII string as Latin-1, one char per
//!   byte, so each char goes back to the one byte it came from.

use std::collections::BTreeSet;

use rectilis_gds as gds;
use rectilis_geom::{Point, Polygon as GeomPolygon};

use crate::error::{OasisError, Result};
use crate::library::Cell;
use crate::model::{Element, NameRef, Path, Placement, Polygon, Property, Rectangle, Text};
use crate::property::PropValue;
use crate::repetition::Repetition;

/// The most instances an AREF with non-integral spacing is expanded to.
const MAX_EXPLICIT_INSTANCES: u128 = 1 << 20;

fn invalid(what: &'static str) -> OasisError {
    OasisError::InvalidValue { offset: 0, what }
}

/// The repetition of an AREF: a grid when `(col_point - origin)` divides exactly by `cols` and
/// `(row_point - origin)` by `rows`, else the per-instance offsets from the origin as the
/// flattener computes them (steps in `f64`, each offset rounded half away from zero), refused
/// beyond 2^20 instances. The flattener rounds the transformed points, not the offsets, so an
/// explicit array can differ from it by one database unit at a tie or under rotation; such an
/// array is only approximately equal. An array with no columns or rows is `InvalidValue`.
pub fn aref_repetition(a: &gds::Aref) -> Result<Repetition> {
    if a.cols == 0 || a.rows == 0 {
        return Err(invalid("AREF with no columns or rows"));
    }
    let (cols, rows) = (i128::from(a.cols), i128::from(a.rows));
    let span = |to: Point| {
        (
            i128::from(to.x) - i128::from(a.origin.x),
            i128::from(to.y) - i128::from(a.origin.y),
        )
    };
    let (dc, dr) = (span(a.col_point), span(a.row_point));
    let step = |d: (i128, i128), n: i128| {
        if d.0 % n != 0 || d.1 % n != 0 {
            return None;
        }
        Some(Point::new(
            i64::try_from(d.0 / n).ok()?,
            i64::try_from(d.1 / n).ok()?,
        ))
    };
    if let (Some(col_step), Some(row_step)) = (step(dc, cols), step(dr, rows)) {
        return Ok(Repetition::Grid {
            cols: u64::from(a.cols),
            rows: u64::from(a.rows),
            col_step,
            row_step,
        });
    }
    if (cols * rows) as u128 > MAX_EXPLICIT_INSTANCES {
        return Err(invalid(
            "AREF with non-integral spacing and more than 2^20 instances",
        ));
    }
    let (cf, rf) = (f64::from(a.cols), f64::from(a.rows));
    let col_step = (dc.0 as f64 / cf, dc.1 as f64 / cf);
    let row_step = (dr.0 as f64 / rf, dr.1 as f64 / rf);
    let mut offsets = Vec::with_capacity((cols * rows) as usize);
    for c in 0..a.cols {
        for r in 0..a.rows {
            let (c, r) = (f64::from(c), f64::from(r));
            offsets.push(Point::new(
                (c * col_step.0 + r * row_step.0).round() as i64,
                (c * col_step.1 + r * row_step.1).round() as i64,
            ));
        }
    }
    Ok(Repetition::Explicit { offsets })
}

fn polygon_element(layer: u16, datatype: u16, points: &[Point]) -> Option<Element> {
    if points.iter().collect::<BTreeSet<_>>().len() < 3 {
        return None;
    }
    let mut pts = points;
    if pts.len() > 1 && pts.first() == pts.last() {
        pts = &pts[..pts.len() - 1];
    }
    let poly = GeomPolygon {
        points: pts.to_vec(),
    };
    let (layer, datatype) = (u64::from(layer), u64::from(datatype));
    Some(match poly.as_axis_aligned_rect() {
        Some(r) => Element::Rectangle(Rectangle {
            layer,
            datatype,
            at: r.min,
            width: r.width(),
            height: r.height(),
            repetition: None,
            properties: vec![],
        }),
        None => Element::Polygon(Polygon {
            layer,
            datatype,
            points: poly.points,
            repetition: None,
            properties: vec![],
        }),
    })
}

fn path_element(p: &gds::Path, round_segments: u32) -> Result<Option<Element>> {
    let width = i64::from(p.width).abs();
    if width == 0 || p.points.iter().collect::<BTreeSet<_>>().len() < 2 {
        return Ok(None);
    }
    let (layer, datatype) = (u64::from(p.layer), u64::from(p.datatype));
    if width % 2 != 0 || p.pathtype == gds::PathType::Round {
        return match gds::path_outline(p, round_segments) {
            Ok(poly) => Ok(Some(Element::Polygon(Polygon {
                layer,
                datatype,
                points: poly.points,
                repetition: None,
                properties: vec![],
            }))),
            Err(gds::GdsError::DegeneratePath(_)) => Ok(None),
            Err(_) => Err(invalid("path outline")),
        };
    }
    let half = width / 2;
    let (start_extension, end_extension) = match p.pathtype {
        gds::PathType::Flush | gds::PathType::Round => (0, 0),
        gds::PathType::HalfWidth => (half, half),
        gds::PathType::Custom => (i64::from(p.bgn_extn), i64::from(p.end_extn)),
    };
    Ok(Some(Element::Path(Path {
        layer,
        datatype,
        half_width: half as u64,
        start_extension,
        end_extension,
        points: p.points.clone(),
        repetition: None,
        properties: vec![],
    })))
}

fn placement(
    sname: &str,
    strans: &gds::Strans,
    at: Point,
    repetition: Option<Repetition>,
) -> Element {
    Element::Placement(Placement {
        cell: NameRef::Name(sname.to_string()),
        at,
        flip: strans.reflect_x,
        magnification: strans.mag,
        angle_deg: strans.angle_deg,
        repetition,
        properties: vec![],
    })
}

/// One GDSII element as an OASIS element, or `None` where the flattener would emit nothing
/// (a node, a degenerate shape; the two are not told apart, so a caller that counts nodes matches
/// `gds::Element::Node` itself). `round_segments` is the segment count of round path ends. See
/// the module documentation for the mapping.
pub fn element_from_gds(e: &gds::Element, round_segments: u32) -> Result<Option<Element>> {
    let mut out = element_geometry(e, round_segments)?;
    if let Some(el) = &mut out {
        *el.properties_mut() = e.properties().iter().map(gds_property).collect();
    }
    Ok(out)
}

/// The standard property name of a GDSII property carried in OASIS.
pub const S_GDS_PROPERTY: &str = "S_GDS_PROPERTY";

/// A GDSII PROPATTR and PROPVALUE as the standard `S_GDS_PROPERTY`: the value's chars as the
/// Latin-1 bytes they were read from. A char above U+00FF, which no GDSII file can hold, keeps
/// its UTF-8 bytes.
pub fn gds_property(p: &gds::Property) -> Property {
    let attr = match u64::try_from(p.attr) {
        Ok(n) => PropValue::UInt(n),
        Err(_) => PropValue::SInt(i64::from(p.attr)),
    };
    let value = p
        .value
        .chars()
        .map(u8::try_from)
        .collect::<std::result::Result<Vec<u8>, _>>()
        .unwrap_or_else(|_| p.value.as_bytes().to_vec());
    Property {
        name: NameRef::Name(S_GDS_PROPERTY.to_string()),
        values: vec![attr, PropValue::BString(value)],
        standard: true,
    }
}

fn element_geometry(e: &gds::Element, round_segments: u32) -> Result<Option<Element>> {
    Ok(match e {
        gds::Element::Boundary(b) => polygon_element(b.layer, b.datatype, &b.points),
        gds::Element::Box(b) => polygon_element(b.layer, b.boxtype, &b.points),
        gds::Element::Path(p) => path_element(p, round_segments)?,
        gds::Element::Text(t) => Some(Element::Text(Text {
            string: NameRef::Name(t.string.clone()),
            layer: u64::from(t.layer),
            texttype: u64::from(t.texttype),
            at: t.origin,
            repetition: None,
            properties: vec![],
        })),
        gds::Element::Sref(s) => Some(placement(&s.sname, &s.strans, s.origin, None)),
        gds::Element::Aref(a) => match u32::from(a.cols) * u32::from(a.rows) {
            0 => None,
            1 => Some(placement(&a.sname, &a.strans, a.origin, None)),
            _ => Some(placement(
                &a.sname,
                &a.strans,
                a.origin,
                Some(aref_repetition(a)?),
            )),
        },
        gds::Element::Node(_) => None,
    })
}

/// A structure as a cell: every element through [`element_from_gds`].
pub fn cell_from_gds(s: &gds::Structure, round_segments: u32) -> Result<Cell> {
    let mut elements = Vec::with_capacity(s.elements.len());
    for e in &s.elements {
        elements.extend(element_from_gds(e, round_segments)?);
    }
    Ok(Cell {
        name: s.name.clone(),
        elements,
        properties: vec![],
        name_properties: vec![],
    })
}
