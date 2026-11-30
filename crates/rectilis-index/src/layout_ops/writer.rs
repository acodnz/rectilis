// SPDX-License-Identifier: MIT OR Apache-2.0
//! Streaming OASIS and GDSII output: one writer over both formats, and the staging of an output
//! file - a temporary file beside it, renamed over the path only when it is whole, and only when
//! the rules over outputs ([`crate::outputs`]) let it replace what is there.
use std::fs::{self, File};
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};

use rectilis_gds::{
    Aref, Boundary, Element as GdsElement, GdsWriter, Property as GdsProperty, Sref, Strans,
    Text as GdsText,
};
use rectilis_geom::{Point, Rect};
use rectilis_oasis::{
    Element as OasisElement, NameRef, OasisStreamWriter, Placement as OasisPlacement,
    Polygon as OasisPolygon, Property as OasisProperty, Rectangle, Repetition, StreamWriteOptions,
    Text as OasisText,
};

use super::OpError;
use crate::model::{Geometry, InstanceRef, Placement, Rep, Shape, TextItem};
use crate::outputs::{Kind, refuse_other_kind, writes_over_its_kind};
use crate::properties::Property;
use crate::query::offsets_in;
use crate::source::oasis_property;

/// The most GDSII elements one repetition is expanded into when the format cannot hold it.
pub(crate) const MAX_EXPANDED: u64 = 1 << 20;
/// The most columns or rows of a GDSII `Aref`.
const MAX_AREF_SIDE: u64 = 65_535;

/// The two formats a layout is written in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OutputKind {
    /// Strict-mode OASIS.
    Oasis,
    /// GDSII.
    Gds,
}

impl OutputKind {
    /// By extension: `.oas` and `.oasis` are OASIS, `.gds`, `.gds2` and `.gdsii` are GDSII, in
    /// any letter case.
    pub fn of(path: &Path) -> Option<OutputKind> {
        let ext = path.extension()?.to_str()?.to_ascii_lowercase();
        match ext.as_str() {
            "oas" | "oasis" => Some(OutputKind::Oasis),
            "gds" | "gds2" | "gdsii" => Some(OutputKind::Gds),
            _ => None,
        }
    }
}

/// The output and what it could not hold. One value exists per run, so the size difference
/// between the formats costs nothing.
pub struct OutputWriter {
    out: Format,
    /// Properties the format has no place for: in GDSII, a cell's, the file's and any element
    /// property that is not a numbered attribute.
    pub dropped_properties: u64,
}

#[allow(clippy::large_enum_variant)]
enum Format {
    Oasis(OasisStreamWriter<BufWriter<File>>),
    Gds(GdsWriter<BufWriter<File>>),
}

fn oasis_properties(props: &[Property]) -> Vec<OasisProperty> {
    props.iter().map(oasis_property).collect()
}

fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message.into())
}

fn gds_coord(v: i64, what: &str) -> io::Result<i64> {
    i32::try_from(v)
        .map(i64::from)
        .map_err(|_| invalid(format!("{what} {v} does not fit a GDSII coordinate")))
}

fn gds_point(p: Point) -> io::Result<Point> {
    Ok(Point::new(gds_coord(p.x, "x")?, gds_coord(p.y, "y")?))
}

fn gds_layer(v: u64, what: &str) -> io::Result<u16> {
    u16::try_from(v).map_err(|_| invalid(format!("{what} {v} does not fit GDSII (at most 65535)")))
}

fn oasis_rep(rep: &Rep) -> Repetition {
    match rep {
        Rep::Grid {
            cols,
            rows,
            col_step,
            row_step,
        } => Repetition::Grid {
            cols: *cols,
            rows: *rows,
            col_step: *col_step,
            row_step: *row_step,
        },
        Rep::Explicit(offsets) => Repetition::Explicit {
            offsets: offsets.clone(),
        },
    }
}

/// Every offset of `rep`, refusing more than `MAX_EXPANDED`.
fn expand(rep: &Rep) -> io::Result<Vec<Point>> {
    if rep.count() > MAX_EXPANDED {
        return Err(invalid(format!(
            "a repetition of {} copies cannot be written to GDSII (at most {MAX_EXPANDED} are expanded)",
            rep.count()
        )));
    }
    let zero = Rect {
        min: Point::new(0, 0),
        max: Point::new(0, 0),
    };
    Ok(offsets_in(&zero, Some(rep), None).collect())
}

fn shifted(p: Point, o: Point) -> io::Result<Point> {
    let add = |a: i64, b: i64| {
        a.checked_add(b)
            .ok_or_else(|| invalid("coordinate overflow"))
    };
    Ok(Point::new(add(p.x, o.x)?, add(p.y, o.y)?))
}

fn gds_strans(p: &Placement) -> Strans {
    Strans {
        reflect_x: p.mirror_x,
        mag: p.magnification,
        angle_deg: p.angle_deg,
        ..Strans::default()
    }
}

impl OutputWriter {
    /// Creates `path` (which must not exist) as OASIS or GDSII by its extension; anything else is
    /// `InvalidInput`. OASIS is strict-mode with CBLOCKs and its unit is `1e-6 / meters_per_dbu`
    /// grid steps per micron; the GDSII library is named `RECTILIS`.
    pub fn create(path: &Path, meters_per_dbu: f64, user_units_per_dbu: f64) -> io::Result<Self> {
        let kind = OutputKind::of(path).ok_or_else(|| {
            invalid(format!(
                "{}: the output extension must be .oas, .oasis, .gds, .gds2 or .gdsii",
                path.display()
            ))
        })?;
        let sink = BufWriter::with_capacity(
            1 << 20,
            File::options().write(true).create_new(true).open(path)?,
        );
        let out = match kind {
            OutputKind::Oasis => Format::Oasis(OasisStreamWriter::new(
                sink,
                "1.0",
                1e-6 / meters_per_dbu,
                StreamWriteOptions::default(),
            )?),
            OutputKind::Gds => Format::Gds(GdsWriter::new(
                sink,
                "RECTILIS",
                user_units_per_dbu,
                meters_per_dbu,
            )?),
        };
        Ok(OutputWriter {
            out,
            dropped_properties: 0,
        })
    }

    /// The input's own file properties, before any cell. A standard one (`S_`) describes the
    /// input as a whole - its top cell, its boxes, its widths - and is not true of a part of it,
    /// so it is not written, and nor is any in GDSII; both are counted as dropped.
    pub fn file_properties(&mut self, props: &[Property]) -> io::Result<()> {
        for p in props {
            match &mut self.out {
                Format::Oasis(w) if !p.name.starts_with("S_") => {
                    w.file_property(&oasis_property(p))?
                }
                _ => self.dropped_properties += 1,
            }
        }
        Ok(())
    }

    /// Opens the cell `name` with its own properties; GDSII has no place for them, so they are
    /// counted as dropped there.
    pub fn begin_cell(&mut self, name: &str, props: &[Property]) -> io::Result<()> {
        match &mut self.out {
            Format::Oasis(w) => w.begin_cell(name, &oasis_properties(props)).map(drop),
            Format::Gds(w) => {
                self.dropped_properties += props.len() as u64;
                w.begin_structure(name)
            }
        }
    }

    /// Closes the cell [`begin_cell`](Self::begin_cell) opened.
    pub fn end_cell(&mut self) -> io::Result<()> {
        match &mut self.out {
            Format::Oasis(w) => w.end_cell(),
            Format::Gds(w) => w.end_structure(),
        }
    }

    /// The GDSII form of `props`: the numbered attributes, the others counted as dropped.
    fn gds_properties(&mut self, props: &[Property]) -> Vec<GdsProperty> {
        let kept: Vec<GdsProperty> = props
            .iter()
            .filter_map(Property::as_gds)
            .map(|(attr, value)| GdsProperty { attr, value })
            .collect();
        self.dropped_properties += (props.len() - kept.len()) as u64;
        kept
    }

    /// A rectangle as `Rectangle` (OASIS) or a four-point `Boundary` (GDSII), a polygon as
    /// `Polygon` or `Boundary`. GDSII has no shape repetition, so each copy is written.
    pub fn shape(&mut self, s: &Shape, props: &[Property]) -> io::Result<()> {
        let gds_props = match &self.out {
            Format::Gds(_) => self.gds_properties(props),
            Format::Oasis(_) => Vec::new(),
        };
        match &mut self.out {
            Format::Oasis(w) => {
                let repetition = s.rep.as_ref().map(oasis_rep);
                w.element(&match &s.geometry {
                    Geometry::Rect(r) => OasisElement::Rectangle(Rectangle {
                        layer: s.key.layer,
                        datatype: s.key.datatype,
                        at: r.min,
                        width: r.width(),
                        height: r.height(),
                        repetition,
                        properties: oasis_properties(props),
                    }),
                    Geometry::Polygon(points) => OasisElement::Polygon(OasisPolygon {
                        layer: s.key.layer,
                        datatype: s.key.datatype,
                        points: points.clone(),
                        repetition,
                        properties: oasis_properties(props),
                    }),
                })
            }
            Format::Gds(w) => {
                let layer = gds_layer(s.key.layer, "layer")?;
                let datatype = gds_layer(s.key.datatype, "datatype")?;
                let points: Vec<Point> = match &s.geometry {
                    Geometry::Rect(r) => vec![
                        r.min,
                        Point::new(r.max.x, r.min.y),
                        r.max,
                        Point::new(r.min.x, r.max.y),
                    ],
                    Geometry::Polygon(points) => points.clone(),
                };
                let offsets = match &s.rep {
                    Some(rep) => expand(rep)?,
                    None => vec![Point::new(0, 0)],
                };
                for o in offsets {
                    let points = points
                        .iter()
                        .map(|&p| shifted(p, o).and_then(gds_point))
                        .collect::<io::Result<Vec<_>>>()?;
                    w.element(&GdsElement::Boundary(Boundary {
                        layer,
                        datatype,
                        points,
                        properties: gds_props.clone(),
                    }))?;
                }
                Ok(())
            }
        }
    }

    /// A text with its repetition; in GDSII each copy is written.
    pub fn text(&mut self, t: &TextItem, props: &[Property]) -> io::Result<()> {
        let gds_props = match &self.out {
            Format::Gds(_) => self.gds_properties(props),
            Format::Oasis(_) => Vec::new(),
        };
        match &mut self.out {
            Format::Oasis(w) => w.element(&OasisElement::Text(OasisText {
                string: NameRef::Name(t.string.clone()),
                layer: t.key.layer,
                texttype: t.key.datatype,
                at: t.at,
                repetition: t.rep.as_ref().map(oasis_rep),
                properties: oasis_properties(props),
            })),
            Format::Gds(w) => {
                let layer = gds_layer(t.key.layer, "layer")?;
                let texttype = gds_layer(t.key.datatype, "texttype")?;
                let offsets = match &t.rep {
                    Some(rep) => expand(rep)?,
                    None => vec![Point::new(0, 0)],
                };
                for o in offsets {
                    w.element(&GdsElement::Text(GdsText {
                        layer,
                        texttype,
                        string: t.string.clone(),
                        origin: gds_point(shifted(t.at, o)?)?,
                        strans: Strans::default(),
                        presentation: 0,
                        properties: gds_props.clone(),
                    }))?;
                }
                Ok(())
            }
        }
    }

    /// A placement with its repetition. In GDSII a grid of at most 65,535 columns and rows is
    /// one `Aref`; anything else is one `Sref` per copy, up to 2^20.
    pub fn instance(&mut self, i: &InstanceRef, props: &[Property]) -> io::Result<()> {
        let gds_props = match &self.out {
            Format::Gds(_) => self.gds_properties(props),
            Format::Oasis(_) => Vec::new(),
        };
        match &mut self.out {
            Format::Oasis(w) => {
                if i.rep.as_ref().is_some_and(|r| r.count() == 0) {
                    return Ok(());
                }
                w.element(&OasisElement::Placement(OasisPlacement {
                    cell: NameRef::Name(i.child.clone()),
                    at: i.placement.at,
                    flip: i.placement.mirror_x,
                    magnification: i.placement.magnification,
                    angle_deg: i.placement.angle_deg,
                    repetition: i.rep.as_ref().map(oasis_rep),
                    properties: oasis_properties(props),
                }))
            }
            Format::Gds(w) => {
                let strans = gds_strans(&i.placement);
                let sref = |origin: Point| {
                    Ok::<_, io::Error>(GdsElement::Sref(Sref {
                        sname: i.child.clone(),
                        strans,
                        origin: gds_point(origin)?,
                        properties: gds_props.clone(),
                    }))
                };
                match &i.rep {
                    None => w.element(&sref(i.placement.at)?),
                    Some(Rep::Grid {
                        cols,
                        rows,
                        col_step,
                        row_step,
                    }) if *cols >= 1
                        && *rows >= 1
                        && *cols <= MAX_AREF_SIDE
                        && *rows <= MAX_AREF_SIDE =>
                    {
                        let at = i.placement.at;
                        let end = |n: u64, s: Point| {
                            let n = i128::from(n);
                            let x = i128::from(at.x) + n * i128::from(s.x);
                            let y = i128::from(at.y) + n * i128::from(s.y);
                            match (i64::try_from(x), i64::try_from(y)) {
                                (Ok(x), Ok(y)) => gds_point(Point::new(x, y)),
                                _ => Err(invalid("array extent does not fit GDSII")),
                            }
                        };
                        w.element(&GdsElement::Aref(Aref {
                            sname: i.child.clone(),
                            strans,
                            cols: *cols as u16,
                            rows: *rows as u16,
                            origin: gds_point(at)?,
                            col_point: end(*cols, *col_step)?,
                            row_point: end(*rows, *row_step)?,
                            properties: gds_props.clone(),
                        }))
                    }
                    Some(rep) => {
                        for o in expand(rep)? {
                            w.element(&sref(shifted(i.placement.at, o)?)?)?;
                        }
                        Ok(())
                    }
                }
            }
        }
    }

    /// Writes the trailer and flushes.
    pub fn finish(self) -> io::Result<()> {
        let mut sink = match self.out {
            Format::Oasis(w) => w.finish()?,
            Format::Gds(w) => w.finish()?,
        };
        sink.flush()
    }
}

/// The partial output: next to `out` so the rename stays on one file system, and ending in the
/// same extension so the writer picks the same format.
pub fn temp_path(out: &Path) -> PathBuf {
    let name = out
        .file_name()
        .map_or_else(|| "out".to_string(), |n| n.to_string_lossy().into_owned());
    out.with_file_name(format!(".rectilis-{}-{name}", std::process::id()))
}

/// The usage error about an output path, before any work is done: a format the extension does
/// not name.
pub fn check_output(out: &Path) -> Result<(), OpError> {
    if OutputKind::of(out).is_none() {
        return Err(OpError::usage(format!(
            "{}: the output extension must be .oas, .oasis, .gds, .gds2 or .gdsii",
            out.display()
        )));
    }
    Ok(())
}

/// Refuses to put an output of `kind` at `path` over a file the rules keep: the library's
/// ([`refuse_other_kind`]), and for a layout one more, that a layout already at the path is
/// replaced only when the call says so (`overwrite`, which is `--overwrite` on the command line
/// and `overwrite` in a recipe's output). A layout is the one output whose loss nothing in the
/// call can make good, and a path a script built that names one it meant to keep looks like any
/// other.
pub fn refuse_write(path: &Path, kind: Kind, overwrite: bool) -> Result<(), String> {
    refuse_other_kind(path, kind)?;
    if kind == Kind::Layout && !overwrite && writes_over_its_kind(path, kind) {
        return Err(format!(
            "{} is a layout already, and a layout output replaces one only when the call passes \
             --overwrite; remove it, name another path or pass --overwrite",
            path.display()
        ));
    }
    Ok(())
}

/// Renames the finished temporary file `tmp` over `path`, asking again right before that the
/// file there may be written over ([`refuse_write`]): the work before can take minutes, and a
/// file put at the path in that time is kept as one there at the start would be. On a refusal or
/// a failure `tmp` is removed and `path` is left as it was.
pub fn rename_into_place(
    tmp: &Path,
    path: &Path,
    kind: Kind,
    overwrite: bool,
) -> Result<(), OpError> {
    let done = refuse_write(path, kind, overwrite)
        .map_err(OpError::usage)
        .and_then(|()| {
            fs::rename(tmp, path).map_err(|e| OpError::io(format!("{}: {e}", path.display())))
        });
    if done.is_err() {
        let _ = fs::remove_file(tmp);
    }
    done
}

/// Runs `body` against a writer on a temporary file next to `out`, and renames the file over
/// `out` only when `body` and the trailer succeed and a layout there may be replaced
/// ([`rename_into_place`]). On any error the temporary file is removed and `out` is untouched. A
/// link at `out` is replaced, not written through.
pub fn write_output<T>(
    out: &Path,
    overwrite: bool,
    meters_per_dbu: f64,
    user_units_per_dbu: f64,
    body: impl FnOnce(&mut OutputWriter) -> Result<T, OpError>,
) -> Result<T, OpError> {
    check_output(out)?;
    let tmp = temp_path(out);
    let mut writer =
        OutputWriter::create(&tmp, meters_per_dbu, user_units_per_dbu).map_err(|e| {
            OpError::io(format!(
                "{}: cannot create {}: {e}",
                out.display(),
                tmp.display()
            ))
        })?;
    let result = body(&mut writer).and_then(|value| {
        writer
            .finish()
            .map_err(|e| OpError::io(format!("{}: {e}", out.display())))?;
        rename_into_place(&tmp, out, Kind::Layout, overwrite)?;
        Ok(value)
    });
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

/// An error from a writer: a value the format cannot hold is a problem with the input, anything
/// else is I/O.
pub fn write_err(e: io::Error) -> OpError {
    if e.kind() == io::ErrorKind::InvalidInput {
        OpError::input(e.to_string())
    } else {
        OpError::io(e.to_string())
    }
}
