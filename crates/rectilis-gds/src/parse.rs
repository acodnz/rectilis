// SPDX-License-Identifier: MIT OR Apache-2.0
//! Parses a GDSII byte stream into the owned model.

use rectilis_geom::Point;

use crate::error::GdsError;
use crate::model::{
    Aref, Boundary, Element, GdsBox, Library, Node, Path, PathType, Property, Sref, Strans,
    Structure, Text,
};
use crate::record::{Record, RecordIter, RecordType, records};
use crate::scan::shift_offset;

fn next_required<'a>(
    iter: &mut RecordIter<'a>,
    end: u64,
    expected: RecordType,
) -> Result<Record<'a>, GdsError> {
    match iter.next() {
        Some(r) => r,
        None => Err(GdsError::MissingRecord {
            offset: end,
            expected,
        }),
    }
}

fn unexpected(r: &Record<'_>, context: &'static str) -> GdsError {
    GdsError::Unexpected {
        offset: r.offset,
        record: r.rtype,
        context,
    }
}

fn invalid(r: &Record<'_>, what: &'static str) -> GdsError {
    GdsError::InvalidValue {
        offset: r.offset,
        what,
    }
}

fn single_u16(r: &Record<'_>) -> Result<u16, GdsError> {
    match r.u16s()?.as_slice() {
        [v] => Ok(*v),
        _ => Err(invalid(r, "expected exactly one 16-bit value")),
    }
}

fn single_i32(r: &Record<'_>) -> Result<i32, GdsError> {
    match r.i32s()?.as_slice() {
        [v] => Ok(*v),
        _ => Err(invalid(r, "expected exactly one 32-bit value")),
    }
}

fn single_real(r: &Record<'_>) -> Result<f64, GdsError> {
    match r.real8s()?.as_slice() {
        [v] => Ok(*v),
        _ => Err(invalid(r, "expected exactly one real value")),
    }
}

/// Parses a whole library. Reading stops at ENDLIB; any trailing bytes (such as NUL block
/// padding) are ignored.
pub fn parse_library(bytes: &[u8]) -> Result<Library, GdsError> {
    let mut structures = Vec::new();
    let (name, user_units_per_dbu, meters_per_dbu) = walk_library(bytes, |iter, first| {
        structures.push(parse_structure_records(iter, first)?);
        Ok(())
    })?;
    Ok(Library {
        name,
        user_units_per_dbu,
        meters_per_dbu,
        structures,
    })
}

/// Walks the library-level records: HEADER, BGNLIB, LIBNAME, UNITS and the structure
/// boundaries, stopping at ENDLIB. For each BGNSTR, `on_structure` receives the iterator and
/// the BGNSTR record and must consume records through the matching ENDSTR. Returns the library
/// name, user units per dbu and metres per dbu.
pub(crate) fn walk_library<'a>(
    bytes: &'a [u8],
    mut on_structure: impl FnMut(&mut RecordIter<'a>, Record<'a>) -> Result<(), GdsError>,
) -> Result<(String, f64, f64), GdsError> {
    let end = bytes.len() as u64;
    let mut iter = records(bytes);

    let r = next_required(&mut iter, end, RecordType::Header)?;
    if r.rtype != RecordType::Header {
        return Err(unexpected(&r, "expected HEADER"));
    }
    let r = next_required(&mut iter, end, RecordType::BgnLib)?;
    if r.rtype != RecordType::BgnLib {
        return Err(unexpected(&r, "expected BGNLIB"));
    }

    let mut name = None;
    let mut units = None;
    loop {
        let r = next_required(&mut iter, end, RecordType::EndLib)?;
        match r.rtype {
            RecordType::LibName => name = Some(r.ascii()?),
            RecordType::Units => {
                let v = r.real8s()?;
                let [user, meters] = v[..] else {
                    return Err(invalid(&r, "UNITS must hold two real values"));
                };
                units = Some((user, meters));
            }
            RecordType::BgnStr => {
                if units.is_none() {
                    return Err(unexpected(&r, "structure before UNITS"));
                }
                on_structure(&mut iter, r)?;
            }
            RecordType::EndLib => break,
            RecordType::RefLibs
            | RecordType::Fonts
            | RecordType::Generations
            | RecordType::AttrTable
            | RecordType::Other(_) => {}
            _ => return Err(unexpected(&r, "not valid between library records")),
        }
    }
    let name = name.ok_or(GdsError::MissingRecord {
        offset: end,
        expected: RecordType::LibName,
    })?;
    let (user_units_per_dbu, meters_per_dbu) = units.ok_or(GdsError::MissingRecord {
        offset: end,
        expected: RecordType::Units,
    })?;
    Ok((name, user_units_per_dbu, meters_per_dbu))
}

/// Reads records through the ENDSTR matching `first` (a BGNSTR) without decoding elements.
/// Returns the structure name and the byte offset just after ENDSTR.
pub(crate) fn skip_structure_records(
    iter: &mut RecordIter<'_>,
    first: Record<'_>,
) -> Result<(String, u64), GdsError> {
    if first.rtype != RecordType::BgnStr {
        return Err(unexpected(&first, "expected BGNSTR"));
    }
    let r = next_required(iter, first.offset, RecordType::StrName)?;
    if r.rtype != RecordType::StrName {
        return Err(unexpected(&r, "expected STRNAME"));
    }
    let name = r.ascii()?;
    loop {
        let r = next_required(iter, r.offset, RecordType::EndStr)?;
        match r.rtype {
            RecordType::EndStr => return Ok((name, r.offset + 4 + r.data.len() as u64)),
            // Library-level records can never appear inside a structure; hitting one means
            // ENDSTR is missing. Element-level records are skipped undecoded.
            RecordType::Header
            | RecordType::BgnLib
            | RecordType::LibName
            | RecordType::Units
            | RecordType::EndLib
            | RecordType::BgnStr
            | RecordType::StrName
            | RecordType::RefLibs
            | RecordType::Fonts
            | RecordType::Generations
            | RecordType::AttrTable => return Err(unexpected(&r, "not valid between elements")),
            _ => {}
        }
    }
}

/// Reads STRNAME after `first` (a BGNSTR). Returns the structure name and the offset used to
/// report a missing ENDSTR.
fn structure_header(
    iter: &mut RecordIter<'_>,
    first: &Record<'_>,
) -> Result<(String, u64), GdsError> {
    if first.rtype != RecordType::BgnStr {
        return Err(unexpected(first, "expected BGNSTR"));
    }
    let r = next_required(iter, first.offset, RecordType::StrName)?;
    if r.rtype != RecordType::StrName {
        return Err(unexpected(&r, "expected STRNAME"));
    }
    Ok((r.ascii()?, r.offset))
}

/// Reads records up to the next element and parses it; `None` at the matching ENDSTR.
fn next_element(iter: &mut RecordIter<'_>, name_offset: u64) -> Result<Option<Element>, GdsError> {
    loop {
        let r = next_required(iter, name_offset, RecordType::EndStr)?;
        match r.rtype {
            RecordType::EndStr => return Ok(None),
            RecordType::Boundary
            | RecordType::Path
            | RecordType::Sref
            | RecordType::Aref
            | RecordType::Text
            | RecordType::Box
            | RecordType::Node => return parse_element(iter, &r).map(Some),
            RecordType::Other(_) => {}
            _ => return Err(unexpected(&r, "not valid between elements")),
        }
    }
}

/// Yields the elements of one structure in file order and ends at its ENDSTR. After the first
/// error it yields `None`. Created by [`crate::structure_elements`].
#[derive(Debug)]
pub struct ElementIter<'a> {
    iter: RecordIter<'a>,
    name_offset: u64,
    /// Added to every error offset so they are whole-file offsets.
    base: u64,
    done: bool,
}

impl<'a> ElementIter<'a> {
    /// `first` is the BGNSTR record already taken from `iter`. Returns the structure name.
    pub(crate) fn start(
        mut iter: RecordIter<'a>,
        first: &Record<'_>,
        base: u64,
    ) -> Result<(String, Self), GdsError> {
        let (name, name_offset) = structure_header(&mut iter, first)?;
        let it = ElementIter {
            iter,
            name_offset,
            base,
            done: false,
        };
        Ok((name, it))
    }
}

impl std::iter::FusedIterator for ElementIter<'_> {}

impl Iterator for ElementIter<'_> {
    type Item = Result<Element, GdsError>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.done {
            return None;
        }
        match next_element(&mut self.iter, self.name_offset) {
            Ok(Some(e)) => Some(Ok(e)),
            Ok(None) => {
                self.done = true;
                None
            }
            Err(e) => {
                self.done = true;
                Some(Err(shift_offset(e, self.base)))
            }
        }
    }
}

/// Parses one structure. `first` is the BGNSTR record, already taken from `iter`; the
/// function consumes records through the matching ENDSTR.
pub(crate) fn parse_structure_records(
    iter: &mut RecordIter<'_>,
    first: Record<'_>,
) -> Result<Structure, GdsError> {
    let (name, name_offset) = structure_header(iter, &first)?;
    let mut elements = Vec::new();
    while let Some(e) = next_element(iter, name_offset)? {
        elements.push(e);
    }
    Ok(Structure { name, elements })
}

/// Fields gathered from the records of one element.
struct Acc {
    layer: u16,
    /// DATATYPE, TEXTTYPE, BOXTYPE or NODETYPE, whichever the element uses.
    kind: u16,
    pathtype: PathType,
    width: i32,
    bgn_extn: i32,
    end_extn: i32,
    points: Vec<Point>,
    sname: Option<String>,
    strans: Strans,
    colrow: Option<(u16, u16)>,
    string: String,
    presentation: u16,
    properties: Vec<Property>,
    pending_attr: Option<i16>,
    has_layer: bool,
    has_kind: bool,
    has_xy: bool,
    has_string: bool,
}

fn parse_element(iter: &mut RecordIter<'_>, start: &Record<'_>) -> Result<Element, GdsError> {
    let mut a = Acc {
        layer: 0,
        kind: 0,
        pathtype: PathType::Flush,
        width: 0,
        bgn_extn: 0,
        end_extn: 0,
        points: Vec::new(),
        sname: None,
        strans: Strans::default(),
        colrow: None,
        string: String::new(),
        presentation: 0,
        properties: Vec::new(),
        pending_attr: None,
        has_layer: false,
        has_kind: false,
        has_xy: false,
        has_string: false,
    };
    let end_offset = loop {
        let r = next_required(iter, start.offset, RecordType::EndEl)?;
        match r.rtype {
            RecordType::EndEl => break r.offset,
            RecordType::Layer => {
                a.layer = single_u16(&r)?;
                a.has_layer = true;
            }
            RecordType::Datatype
            | RecordType::TextType
            | RecordType::BoxType
            | RecordType::NodeType => {
                a.kind = single_u16(&r)?;
                a.has_kind = true;
            }
            RecordType::PathType => {
                a.pathtype = match single_u16(&r)? {
                    0 => PathType::Flush,
                    1 => PathType::Round,
                    2 => PathType::HalfWidth,
                    4 => PathType::Custom,
                    _ => return Err(invalid(&r, "unknown PATHTYPE")),
                }
            }
            RecordType::Width => a.width = single_i32(&r)?,
            RecordType::BgnExtn => a.bgn_extn = single_i32(&r)?,
            RecordType::EndExtn => a.end_extn = single_i32(&r)?,
            RecordType::Xy => {
                a.has_xy = true;
                let v = r.i32s()?;
                let (pairs, rest) = v.as_chunks::<2>();
                if !rest.is_empty() {
                    return Err(invalid(&r, "XY holds an odd number of coordinates"));
                }
                a.points
                    .extend(pairs.iter().map(|&[x, y]| Point::new(x.into(), y.into())));
            }
            RecordType::SName => a.sname = Some(r.ascii()?),
            RecordType::ColRow => match r.u16s()?[..] {
                [c, w] => a.colrow = Some((c, w)),
                _ => return Err(invalid(&r, "COLROW must hold two values")),
            },
            RecordType::Strans => {
                let bits = r.bits()?;
                a.strans.reflect_x = bits & 0x8000 != 0;
                a.strans.abs_mag = bits & 0x0004 != 0;
                a.strans.abs_angle = bits & 0x0002 != 0;
            }
            RecordType::Mag => a.strans.mag = single_real(&r)?,
            RecordType::Angle => a.strans.angle_deg = single_real(&r)?,
            RecordType::String => {
                a.string = r.ascii()?;
                a.has_string = true;
            }
            RecordType::Presentation => a.presentation = r.bits()?,
            RecordType::PropAttr => {
                a.pending_attr = Some(
                    r.i16s()?
                        .first()
                        .copied()
                        .ok_or_else(|| invalid(&r, "empty PROPATTR"))?,
                )
            }
            RecordType::PropValue => {
                let attr = a
                    .pending_attr
                    .take()
                    .ok_or_else(|| unexpected(&r, "PROPVALUE without PROPATTR"))?;
                a.properties.push(Property {
                    attr,
                    value: r.ascii()?,
                });
            }
            RecordType::ElFlags | RecordType::Plex | RecordType::Other(_) => {}
            _ => return Err(unexpected(&r, "not valid inside an element")),
        }
    };

    let missing = |expected: RecordType| GdsError::MissingRecord {
        offset: start.offset,
        expected,
    };
    let kind_record = match start.rtype {
        RecordType::Boundary | RecordType::Path => Some(RecordType::Datatype),
        RecordType::Text => Some(RecordType::TextType),
        RecordType::Box => Some(RecordType::BoxType),
        RecordType::Node => Some(RecordType::NodeType),
        _ => None,
    };
    if let Some(kind_record) = kind_record {
        if !a.has_layer {
            return Err(missing(RecordType::Layer));
        }
        if !a.has_kind {
            return Err(missing(kind_record));
        }
    }
    if matches!(start.rtype, RecordType::Sref | RecordType::Aref) && a.sname.is_none() {
        return Err(missing(RecordType::SName));
    }
    if start.rtype == RecordType::Aref && a.colrow.is_none() {
        return Err(missing(RecordType::ColRow));
    }
    if start.rtype == RecordType::Text && !a.has_string {
        return Err(missing(RecordType::String));
    }
    if !a.has_xy {
        return Err(missing(RecordType::Xy));
    }
    let bad = |what: &'static str| GdsError::InvalidValue {
        offset: end_offset,
        what,
    };
    let point_at = |i: usize| a.points.get(i).copied();
    Ok(match start.rtype {
        RecordType::Boundary => {
            let mut points = a.points;
            if points.len() > 1 && points.first() == points.last() {
                points.pop();
            }
            Element::Boundary(Boundary {
                layer: a.layer,
                datatype: a.kind,
                points,
                properties: a.properties,
            })
        }
        RecordType::Path => Element::Path(Path {
            layer: a.layer,
            datatype: a.kind,
            pathtype: a.pathtype,
            width: a.width,
            bgn_extn: a.bgn_extn,
            end_extn: a.end_extn,
            points: a.points,
            properties: a.properties,
        }),
        RecordType::Sref => {
            let sname = a.sname.clone().unwrap_or_default();
            if a.points.len() != 1 {
                return Err(bad("SREF needs exactly one XY point"));
            }
            Element::Sref(Sref {
                sname,
                strans: a.strans,
                origin: a.points[0],
                properties: a.properties,
            })
        }
        RecordType::Aref => {
            let sname = a.sname.clone().unwrap_or_default();
            let (cols, rows) = a.colrow.unwrap_or_default();
            if cols == 0 || rows == 0 {
                return Err(bad("AREF column and row counts must be non-zero"));
            }
            let (Some(origin), Some(col_point), Some(row_point), 3) =
                (point_at(0), point_at(1), point_at(2), a.points.len())
            else {
                return Err(bad("AREF needs exactly three XY points"));
            };
            Element::Aref(Aref {
                sname,
                strans: a.strans,
                cols,
                rows,
                origin,
                col_point,
                row_point,
                properties: a.properties,
            })
        }
        RecordType::Text => {
            if a.points.len() != 1 {
                return Err(bad("TEXT needs exactly one XY point"));
            }
            Element::Text(Text {
                layer: a.layer,
                texttype: a.kind,
                string: a.string,
                origin: a.points[0],
                strans: a.strans,
                presentation: a.presentation,
                properties: a.properties,
            })
        }
        RecordType::Box => Element::Box(GdsBox {
            layer: a.layer,
            boxtype: a.kind,
            points: a.points,
            properties: a.properties,
        }),
        _ => Element::Node(Node {
            layer: a.layer,
            nodetype: a.kind,
            points: a.points,
            properties: a.properties,
        }),
    })
}
