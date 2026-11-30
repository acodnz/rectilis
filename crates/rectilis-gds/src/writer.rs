// SPDX-License-Identifier: MIT OR Apache-2.0
//! Deterministic GDSII stream writer.

use std::io::{self, Write};

use rectilis_geom::Point;

use crate::model::{Element, Library, PathType, Property, Strans, Structure};
use crate::real8::encode_real8;
use crate::record::{DataType, RecordType};

/// Largest payload a single record can carry: the 16-bit length covers the 4-byte header too,
/// and the length must be even, so the record is at most 65,534 bytes.
const MAX_PAYLOAD: usize = 65_530;
/// Points per XY record: 8 bytes each, so 8,191 fills 65,528 bytes.
const MAX_XY_POINTS: usize = 8_191;

fn invalid(msg: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, msg)
}

fn record(out: &mut impl Write, rtype: RecordType, dtype: DataType, data: &[u8]) -> io::Result<()> {
    if data.len() > MAX_PAYLOAD {
        return Err(invalid("record payload exceeds the 65,530-byte limit"));
    }
    out.write_all(&((data.len() + 4) as u16).to_be_bytes())?;
    out.write_all(&[rtype.to_u8(), dtype as u8])?;
    out.write_all(data)
}

fn nodata(out: &mut impl Write, rtype: RecordType) -> io::Result<()> {
    record(out, rtype, DataType::NoData, &[])
}

fn int16s(out: &mut impl Write, rtype: RecordType, vals: &[i16]) -> io::Result<()> {
    let d: Vec<u8> = vals.iter().flat_map(|v| v.to_be_bytes()).collect();
    record(out, rtype, DataType::Int16, &d)
}

fn uint16(out: &mut impl Write, rtype: RecordType, v: u16) -> io::Result<()> {
    record(out, rtype, DataType::Int16, &v.to_be_bytes())
}

fn int32(out: &mut impl Write, rtype: RecordType, v: i32) -> io::Result<()> {
    record(out, rtype, DataType::Int32, &v.to_be_bytes())
}

fn real8s(out: &mut impl Write, rtype: RecordType, vals: &[f64]) -> io::Result<()> {
    let d: Vec<u8> = vals.iter().flat_map(|v| encode_real8(*v)).collect();
    record(out, rtype, DataType::Real8, &d)
}

/// ASCII records are padded with one NUL byte when the length is odd. Each char is written as
/// one Latin-1 byte, the inverse of [`crate::Record::ascii`]; a char above U+00FF is an error.
fn ascii(out: &mut impl Write, rtype: RecordType, s: &str) -> io::Result<()> {
    let mut d = s
        .chars()
        .map(|c| {
            u8::try_from(c).map_err(|_| invalid("GDSII strings must be Latin-1 (U+0000 to U+00FF)"))
        })
        .collect::<io::Result<Vec<u8>>>()?;
    if d.len() % 2 == 1 {
        d.push(0);
    }
    record(out, rtype, DataType::Ascii, &d)
}

fn coord(v: i64) -> io::Result<i32> {
    i32::try_from(v).map_err(|_| invalid("coordinate does not fit in 32 bits"))
}

/// Writes `points` as consecutive XY records of at most 8,191 points each. `close` repeats
/// the first point at the end. An empty list still yields one empty XY record.
fn xy(out: &mut impl Write, points: &[Point], close: bool) -> io::Result<()> {
    let mut flat = Vec::with_capacity((points.len() + 1) * 8);
    let closing = if close { points.first() } else { None };
    for p in points.iter().chain(closing) {
        flat.extend_from_slice(&coord(p.x)?.to_be_bytes());
        flat.extend_from_slice(&coord(p.y)?.to_be_bytes());
    }
    if flat.is_empty() {
        return record(out, RecordType::Xy, DataType::Int32, &[]);
    }
    for chunk in flat.chunks(MAX_XY_POINTS * 8) {
        record(out, RecordType::Xy, DataType::Int32, chunk)?;
    }
    Ok(())
}

fn strans(out: &mut impl Write, s: &Strans) -> io::Result<()> {
    if *s == Strans::default() {
        return Ok(());
    }
    let mut bits = 0u16;
    if s.reflect_x {
        bits |= 0x8000;
    }
    if s.abs_mag {
        bits |= 0x0004;
    }
    if s.abs_angle {
        bits |= 0x0002;
    }
    record(
        out,
        RecordType::Strans,
        DataType::BitArray,
        &bits.to_be_bytes(),
    )?;
    if s.mag != 1.0 {
        real8s(out, RecordType::Mag, &[s.mag])?;
    }
    if s.angle_deg != 0.0 {
        real8s(out, RecordType::Angle, &[s.angle_deg])?;
    }
    Ok(())
}

fn properties(out: &mut impl Write, props: &[Property]) -> io::Result<()> {
    for p in props {
        int16s(out, RecordType::PropAttr, &[p.attr])?;
        ascii(out, RecordType::PropValue, &p.value)?;
    }
    Ok(())
}

fn layer_kind(out: &mut impl Write, layer: u16, kind: RecordType, v: u16) -> io::Result<()> {
    uint16(out, RecordType::Layer, layer)?;
    uint16(out, kind, v)
}

fn element(out: &mut impl Write, e: &Element) -> io::Result<()> {
    match e {
        Element::Boundary(b) => {
            nodata(out, RecordType::Boundary)?;
            layer_kind(out, b.layer, RecordType::Datatype, b.datatype)?;
            xy(out, &b.points, true)?;
            properties(out, &b.properties)?;
        }
        Element::Path(p) => {
            nodata(out, RecordType::Path)?;
            layer_kind(out, p.layer, RecordType::Datatype, p.datatype)?;
            let pathtype = match p.pathtype {
                PathType::Flush => 0,
                PathType::Round => 1,
                PathType::HalfWidth => 2,
                PathType::Custom => 4,
            };
            if p.pathtype != PathType::Flush {
                uint16(out, RecordType::PathType, pathtype)?;
            }
            int32(out, RecordType::Width, p.width)?;
            if p.pathtype == PathType::Custom {
                if p.bgn_extn != 0 {
                    int32(out, RecordType::BgnExtn, p.bgn_extn)?;
                }
                if p.end_extn != 0 {
                    int32(out, RecordType::EndExtn, p.end_extn)?;
                }
            }
            xy(out, &p.points, false)?;
            properties(out, &p.properties)?;
        }
        Element::Sref(s) => {
            nodata(out, RecordType::Sref)?;
            ascii(out, RecordType::SName, &s.sname)?;
            strans(out, &s.strans)?;
            xy(out, &[s.origin], false)?;
            properties(out, &s.properties)?;
        }
        Element::Aref(a) => {
            nodata(out, RecordType::Aref)?;
            ascii(out, RecordType::SName, &a.sname)?;
            strans(out, &a.strans)?;
            int16s(out, RecordType::ColRow, &[a.cols as i16, a.rows as i16])?;
            xy(out, &[a.origin, a.col_point, a.row_point], false)?;
            properties(out, &a.properties)?;
        }
        Element::Text(t) => {
            nodata(out, RecordType::Text)?;
            layer_kind(out, t.layer, RecordType::TextType, t.texttype)?;
            if t.presentation != 0 {
                record(
                    out,
                    RecordType::Presentation,
                    DataType::BitArray,
                    &t.presentation.to_be_bytes(),
                )?;
            }
            strans(out, &t.strans)?;
            xy(out, &[t.origin], false)?;
            ascii(out, RecordType::String, &t.string)?;
            properties(out, &t.properties)?;
        }
        Element::Box(b) => {
            nodata(out, RecordType::Box)?;
            layer_kind(out, b.layer, RecordType::BoxType, b.boxtype)?;
            xy(out, &b.points, false)?;
            properties(out, &b.properties)?;
        }
        Element::Node(n) => {
            nodata(out, RecordType::Node)?;
            layer_kind(out, n.layer, RecordType::NodeType, n.nodetype)?;
            xy(out, &n.points, false)?;
            properties(out, &n.properties)?;
        }
    }
    nodata(out, RecordType::EndEl)
}

/// Writes a GDSII stream one structure and one element at a time, so a caller never needs the
/// whole library in memory. Timestamps are zeroed so output is deterministic. Calls made in the
/// wrong order are `InvalidInput`.
///
/// After an error from a write the stream may hold a partial element, so every later call
/// returns an error and the writer should be discarded. [`GdsWriter::finish`] does not flush;
/// flush the returned sink.
pub struct GdsWriter<W: Write> {
    out: W,
    in_structure: bool,
    failed: bool,
}

impl<W: Write> GdsWriter<W> {
    /// Writes HEADER, BGNLIB, LIBNAME and UNITS.
    pub fn new(
        mut out: W,
        name: &str,
        user_units_per_dbu: f64,
        meters_per_dbu: f64,
    ) -> io::Result<Self> {
        int16s(&mut out, RecordType::Header, &[600])?;
        int16s(&mut out, RecordType::BgnLib, &[0; 12])?;
        ascii(&mut out, RecordType::LibName, name)?;
        real8s(
            &mut out,
            RecordType::Units,
            &[user_units_per_dbu, meters_per_dbu],
        )?;
        Ok(GdsWriter {
            out,
            in_structure: false,
            failed: false,
        })
    }

    fn check_usable(&self) -> io::Result<()> {
        if self.failed {
            return Err(invalid("writer unusable after an earlier error"));
        }
        Ok(())
    }

    /// Marks the writer failed when `r` is an error.
    fn track(&mut self, r: io::Result<()>) -> io::Result<()> {
        self.failed |= r.is_err();
        r
    }

    /// Writes BGNSTR and STRNAME.
    pub fn begin_structure(&mut self, name: &str) -> io::Result<()> {
        self.check_usable()?;
        if self.in_structure {
            return Err(invalid("begin_structure inside a structure"));
        }
        let r = int16s(&mut self.out, RecordType::BgnStr, &[0; 12])
            .and_then(|()| ascii(&mut self.out, RecordType::StrName, name));
        self.track(r)?;
        self.in_structure = true;
        Ok(())
    }

    /// Writes one element of the open structure.
    pub fn element(&mut self, e: &Element) -> io::Result<()> {
        self.check_usable()?;
        if !self.in_structure {
            return Err(invalid("element outside a structure"));
        }
        let r = element(&mut self.out, e);
        self.track(r)
    }

    /// Writes ENDSTR.
    pub fn end_structure(&mut self) -> io::Result<()> {
        self.check_usable()?;
        if !self.in_structure {
            return Err(invalid("end_structure outside a structure"));
        }
        let r = nodata(&mut self.out, RecordType::EndStr);
        self.track(r)?;
        self.in_structure = false;
        Ok(())
    }

    /// Writes a whole structure: begin, every element, end.
    pub fn write_structure(&mut self, s: &Structure) -> io::Result<()> {
        self.begin_structure(&s.name)?;
        for e in &s.elements {
            self.element(e)?;
        }
        self.end_structure()
    }

    /// Writes ENDLIB and returns the sink.
    pub fn finish(mut self) -> io::Result<W> {
        self.check_usable()?;
        if self.in_structure {
            return Err(invalid("finish inside a structure"));
        }
        nodata(&mut self.out, RecordType::EndLib)?;
        Ok(self.out)
    }
}

/// Writes `lib` as a GDSII stream. Timestamps are zeroed so output is deterministic.
pub fn write_library(lib: &Library, out: &mut impl Write) -> io::Result<()> {
    let mut w = GdsWriter::new(out, &lib.name, lib.user_units_per_dbu, lib.meters_per_dbu)?;
    for s in &lib.structures {
        w.write_structure(s)?;
    }
    w.finish().map(drop)
}
