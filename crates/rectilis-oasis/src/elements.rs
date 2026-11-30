// SPDX-License-Identifier: MIT OR Apache-2.0
//! Decoding of the element records (§22 to §30, §34) and the modal side of PROPERTY (§31),
//! applying the modal variables of §10 and the xy-mode of §21.
//!
//! Errors that come from arithmetic on decoded values rather than from a single field (an
//! absolute vertex or a CTRAPEZOID's implied side that overflows, a dimension rule) carry the
//! offset of the record.

use rectilis_geom::Point;

use crate::cursor::Cursor;
use crate::error::{OasisError, Result};
use crate::modal::{
    ModalState, ModelBudget, PositionKind, field, field_charged, name_cost, need, points_cost,
    repetition_cost, reuse, values_cost,
};
use crate::model::{
    CTrapezoid, Circle, Element, NameRef, Path, Placement, Polygon, Property, Rectangle, Text,
    Trapezoid, XGeometry,
};
use crate::pointlist::read_point_list_within;
use crate::records::{PropNameField, PropertyBody};
use crate::repetition::{Repetition, RepetitionField, read_repetition_within};
use crate::validity::{ctrapezoid_fits, trapezoid_deltas_fit};

/// Decodes one element record body from `rec`, which sits just after the record id. `offset`
/// is the start of the record, used for `ModalUnset` and record-level errors. Any id other than
/// 17 to 27 and 33 is `UnknownRecord`; XYABSOLUTE and XYRELATIVE (15, 16) are applied with
/// `ModalState::set_xy_relative`, not here.
///
/// When this returns an error, `modal` may already hold the values of the fields read before the
/// failure. `parse_oasis` stops at the first error and drops the state, so it never observes
/// that; only a caller driving this function with its own `ModalState` could, and no such
/// recovery path exists.
#[doc(hidden)] // public only for integration tests
pub fn read_element(
    id: u64,
    offset: u64,
    rec: &mut Cursor,
    modal: &mut ModalState,
) -> Result<Element> {
    let mut r = Rec {
        c: rec,
        m: modal,
        offset,
    };
    Ok(match id {
        17 | 18 => Element::Placement(r.placement(id == 18)?),
        19 => Element::Text(r.text()?),
        20 => Element::Rectangle(r.rectangle()?),
        21 => Element::Polygon(r.polygon()?),
        22 => Element::Path(r.path()?),
        23..=25 => Element::Trapezoid(r.trapezoid(id)?),
        26 => Element::CTrapezoid(r.ctrapezoid()?),
        27 => Element::Circle(r.circle()?),
        33 => Element::XGeometry(r.xgeometry()?),
        _ => return Err(OasisError::UnknownRecord { offset, id }),
    })
}

/// Completes a PROPERTY record with modal state (§31.4, §31.5, §31.7). `body` is the decoded
/// record 28, or `None` for record 29, which repeats the last property (§31.2). `offset` is the
/// start of the record.
#[doc(hidden)] // public only for integration tests
pub fn read_property(
    offset: u64,
    body: Option<PropertyBody>,
    modal: &mut ModalState,
) -> Result<Property> {
    let name_var = "last-property-name";
    let values_var = "last-value-list";
    // A name or value list taken from the modal variables is a copy and is charged as it is
    // taken; one the record carries is charged below, with the property.
    let (name, new_name, values, new_values, standard) = match body {
        None => (
            reuse(
                &modal.last_property_name,
                &mut modal.budget,
                name_cost,
                name_var,
                offset,
            )?,
            false,
            reuse(
                &modal.last_value_list,
                &mut modal.budget,
                |v| values_cost(v),
                values_var,
                offset,
            )?,
            false,
            modal.last_property_standard,
        ),
        Some(b) => {
            let (name, new_name) = match b.name {
                Some(PropNameField::Ref(n)) => (NameRef::Number(n), true),
                Some(PropNameField::Name(s)) => (NameRef::Name(s), true),
                None => (
                    reuse(
                        &modal.last_property_name,
                        &mut modal.budget,
                        name_cost,
                        name_var,
                        offset,
                    )?,
                    false,
                ),
            };
            let (values, new_values) = match b.values {
                Some(v) => (v, true),
                None => (
                    reuse(
                        &modal.last_value_list,
                        &mut modal.budget,
                        |v| values_cost(v),
                        values_var,
                        offset,
                    )?,
                    false,
                ),
            };
            (name, new_name, values, new_values, b.standard)
        }
    };
    // The property itself, its offset bookkeeping, and whatever it carries that was not already
    // charged as a reused copy.
    let mut bytes = (std::mem::size_of::<Property>() + std::mem::size_of::<u64>()) as u64;
    if new_name {
        bytes = bytes.saturating_add(name_cost(&name));
    }
    if new_values {
        bytes = bytes.saturating_add(values_cost(&values));
    }
    modal.budget.charge(bytes, offset)?;
    if new_name {
        modal.last_property_name = Some(name.clone());
    }
    if new_values {
        modal.last_value_list = Some(values.clone());
    }
    modal.last_property_standard = standard;
    Ok(Property {
        name,
        values,
        standard,
    })
}

/// Info-byte bits shared by the geometry records.
const L: u8 = 0x01;
const D: u8 = 0x02;
const R: u8 = 0x04;
const Y: u8 = 0x08;
const X: u8 = 0x10;

/// Relative vertices placed at `at`; an overflowing vertex is an error at the record `offset`.
fn absolute(points: &[Point], at: Point, offset: u64) -> Result<Vec<Point>> {
    points
        .iter()
        .map(|p| match (at.x.checked_add(p.x), at.y.checked_add(p.y)) {
            (Some(x), Some(y)) => Ok(Point::new(x, y)),
            _ => Err(OasisError::IntegerOverflow { offset }),
        })
        .collect()
}

/// Charges the copy of a reused point list, or fails when the variable is unset.
fn charge_reuse(
    list: &Option<Vec<Point>>,
    budget: &mut ModelBudget,
    variable: &'static str,
    offset: u64,
) -> Result<()> {
    let list = list
        .as_deref()
        .ok_or(OasisError::ModalUnset { offset, variable })?;
    budget.charge(points_cost(list), offset)
}

/// One record being decoded.
struct Rec<'c, 'a, 'm> {
    c: &'c mut Cursor<'a>,
    m: &'m mut ModalState,
    offset: u64,
}

impl Rec<'_, '_, '_> {
    fn invalid(&self, what: &'static str) -> OasisError {
        OasisError::InvalidValue {
            offset: self.offset,
            what,
        }
    }

    fn overflow(&self) -> OasisError {
        OasisError::IntegerOverflow {
            offset: self.offset,
        }
    }

    /// An unsigned field or its modal variable.
    fn uint_or(
        &mut self,
        present: bool,
        slot: fn(&mut ModalState) -> &mut Option<u64>,
        variable: &'static str,
    ) -> Result<u64> {
        let c = &mut *self.c;
        field(slot(self.m), present, variable, self.offset, || c.uint())
    }

    /// Layer and datatype, bits L and D (geometry records).
    fn layer_datatype(&mut self, info: u8) -> Result<(u64, u64)> {
        let layer = self.uint_or(info & L != 0, |m| &mut m.layer, "layer")?;
        let datatype = self.uint_or(info & D != 0, |m| &mut m.datatype, "datatype")?;
        Ok((layer, datatype))
    }

    /// The x and y fields, bits X and Y, applied to the modal position of `kind` (§21.3 to
    /// §21.5).
    fn position(&mut self, info: u8, kind: PositionKind) -> Result<Point> {
        let relative = self.m.relative;
        let (mx, my) = self.m.position_mut(kind);
        for (present, slot) in [(info & X != 0, mx), (info & Y != 0, my)] {
            if present {
                let at = self.c.offset();
                let v = self.c.sint()?;
                *slot = if relative {
                    slot.checked_add(v)
                        .ok_or(OasisError::IntegerOverflow { offset: at })?
                } else {
                    v
                };
            }
        }
        let (mx, my) = self.m.position_mut(kind);
        Ok(Point::new(*mx, *my))
    }

    /// The repetition field, bit R. Type 0 reuses the modal repetition (§7.6.2, §7.6.14).
    fn repetition(&mut self, info: u8) -> Result<Option<Repetition>> {
        if info & R == 0 {
            return Ok(None);
        }
        match read_repetition_within(self.c, &self.m.budget)? {
            RepetitionField::Reuse => reuse(
                &self.m.repetition,
                &mut self.m.budget,
                repetition_cost,
                "repetition",
                self.offset,
            )
            .map(Some),
            RepetitionField::New(rep) => {
                self.m.budget.charge(repetition_cost(&rep), self.offset)?;
                self.m.repetition = Some(rep.clone());
                Ok(Some(rep))
            }
        }
    }

    /// Records 17 ('CNXYRAAF') and 18 ('CNXYRMAF'), §22.
    fn placement(&mut self, real: bool) -> Result<Placement> {
        let info = self.c.u8()?;
        let c = &mut *self.c;
        let cell = field_charged(
            &mut self.m.placement_cell,
            &mut self.m.budget,
            name_cost,
            info & 0x80 != 0,
            "placement-cell",
            self.offset,
            || {
                Ok(if info & 0x40 != 0 {
                    NameRef::Number(c.uint()?)
                } else {
                    NameRef::Name(c.nstring()?)
                })
            },
        )?;
        let (magnification, angle_deg) = if real {
            let magnification = if info & 0x04 != 0 {
                let at = self.c.offset();
                let v = self.c.real()?;
                if !v.is_finite() || v <= 0.0 {
                    return Err(OasisError::InvalidValue {
                        offset: at,
                        what: "placement magnification",
                    });
                }
                v
            } else {
                1.0
            };
            let angle = if info & 0x02 != 0 {
                let at = self.c.offset();
                let v = self.c.real()?;
                if !v.is_finite() {
                    return Err(OasisError::InvalidValue {
                        offset: at,
                        what: "placement angle",
                    });
                }
                v
            } else {
                0.0
            };
            (magnification, angle)
        } else {
            (1.0, f64::from((info >> 1) & 3) * 90.0)
        };
        // Bits X, Y and R sit one place higher than in the geometry records.
        let at = self.position(info >> 1, PositionKind::Placement)?;
        let repetition = self.repetition(info >> 1)?;
        Ok(Placement {
            cell,
            at,
            flip: info & 0x01 != 0,
            magnification,
            angle_deg,
            repetition,
            properties: Vec::new(),
        })
    }

    /// Record 19, '0CNXYRTL' (§24).
    fn text(&mut self) -> Result<Text> {
        let info = self.c.u8()?;
        let c = &mut *self.c;
        let string = field_charged(
            &mut self.m.text_string,
            &mut self.m.budget,
            name_cost,
            info & 0x40 != 0,
            "text-string",
            self.offset,
            || {
                Ok(if info & 0x20 != 0 {
                    NameRef::Number(c.uint()?)
                } else {
                    NameRef::Name(c.astring()?)
                })
            },
        )?;
        let layer = self.uint_or(info & 0x01 != 0, |m| &mut m.textlayer, "textlayer")?;
        let texttype = self.uint_or(info & 0x02 != 0, |m| &mut m.texttype, "texttype")?;
        // X, Y and R sit where the geometry records have them.
        let at = self.position(info, PositionKind::Text)?;
        let repetition = self.repetition(info)?;
        Ok(Text {
            string,
            layer,
            texttype,
            at,
            repetition,
            properties: Vec::new(),
        })
    }

    /// Record 20, 'SWHXYRDL' (§25).
    fn rectangle(&mut self) -> Result<Rectangle> {
        let info = self.c.u8()?;
        let square = info & 0x80 != 0;
        if square && info & 0x20 != 0 {
            return Err(self.invalid("square rectangle with a height"));
        }
        let (layer, datatype) = self.layer_datatype(info)?;
        let width = self.uint_or(info & 0x40 != 0, |m| &mut m.geometry_w, "geometry-w")?;
        let height = if square {
            self.m.geometry_h = Some(width);
            width
        } else {
            self.uint_or(info & 0x20 != 0, |m| &mut m.geometry_h, "geometry-h")?
        };
        let at = self.position(info, PositionKind::Geometry)?;
        let repetition = self.repetition(info)?;
        Ok(Rectangle {
            layer,
            datatype,
            at,
            width,
            height,
            repetition,
            properties: Vec::new(),
        })
    }

    /// Record 21, '00PXYRDL' (§26).
    fn polygon(&mut self) -> Result<Polygon> {
        let info = self.c.u8()?;
        let (layer, datatype) = self.layer_datatype(info)?;
        let offset = self.offset;
        if info & 0x20 != 0 {
            let points = read_point_list_within(self.c, true, &self.m.budget)?;
            if points.len() < 3 {
                return Err(OasisError::InvalidValue {
                    offset,
                    what: "polygon with fewer than three vertices",
                });
            }
            self.m.budget.charge(points_cost(&points), offset)?;
            self.m.polygon_point_list = Some(points);
        } else {
            charge_reuse(
                &self.m.polygon_point_list,
                &mut self.m.budget,
                "polygon-point-list",
                offset,
            )?;
        }
        let at = self.position(info, PositionKind::Geometry)?;
        let repetition = self.repetition(info)?;
        let relative = self.m.polygon_point_list.as_deref().unwrap_or_default();
        Ok(Polygon {
            layer,
            datatype,
            points: absolute(relative, at, offset)?,
            repetition,
            properties: Vec::new(),
        })
    }

    /// Record 22, 'EWPXYRDL' (§27).
    fn path(&mut self) -> Result<Path> {
        let info = self.c.u8()?;
        let (layer, datatype) = self.layer_datatype(info)?;
        let half_width = self.uint_or(
            info & 0x40 != 0,
            |m| &mut m.path_halfwidth,
            "path-halfwidth",
        )?;
        let (start_extension, end_extension) = if info & 0x80 != 0 {
            let at = self.c.offset();
            let scheme = self.c.uint()?;
            if scheme > 0x0F {
                return Err(OasisError::InvalidValue {
                    offset: at,
                    what: "path extension scheme",
                });
            }
            let start = self.extension(
                (scheme >> 2) & 3,
                half_width,
                |m| &mut m.path_start_extension,
                "path-start-extension",
            )?;
            let end = self.extension(
                scheme & 3,
                half_width,
                |m| &mut m.path_end_extension,
                "path-end-extension",
            )?;
            (start, end)
        } else {
            (
                need(
                    &self.m.path_start_extension,
                    "path-start-extension",
                    self.offset,
                )?,
                need(
                    &self.m.path_end_extension,
                    "path-end-extension",
                    self.offset,
                )?,
            )
        };
        if info & 0x20 != 0 {
            let points = read_point_list_within(self.c, false, &self.m.budget)?;
            self.m.budget.charge(points_cost(&points), self.offset)?;
            self.m.path_point_list = Some(points);
        } else {
            charge_reuse(
                &self.m.path_point_list,
                &mut self.m.budget,
                "path-point-list",
                self.offset,
            )?;
        }
        let at = self.position(info, PositionKind::Geometry)?;
        let repetition = self.repetition(info)?;
        let relative = self.m.path_point_list.as_deref().unwrap_or_default();
        Ok(Path {
            layer,
            datatype,
            half_width,
            start_extension,
            end_extension,
            points: absolute(relative, at, self.offset)?,
            repetition,
            properties: Vec::new(),
        })
    }

    /// One extension of a path, resolved from its two scheme bits (§27.8, Table 27-1).
    fn extension(
        &mut self,
        code: u64,
        half_width: u64,
        slot: fn(&mut ModalState) -> &mut Option<i64>,
        variable: &'static str,
    ) -> Result<i64> {
        let value = match code {
            0 => need(slot(self.m), variable, self.offset)?,
            1 => 0,
            2 => i64::try_from(half_width).map_err(|_| self.overflow())?,
            _ => self.c.sint()?,
        };
        *slot(self.m) = Some(value);
        Ok(value)
    }

    /// Records 23 to 25, 'OWHXYRDL' (§28).
    fn trapezoid(&mut self, id: u64) -> Result<Trapezoid> {
        let info = self.c.u8()?;
        let (layer, datatype) = self.layer_datatype(info)?;
        let width = self.uint_or(info & 0x40 != 0, |m| &mut m.geometry_w, "geometry-w")?;
        let height = self.uint_or(info & 0x20 != 0, |m| &mut m.geometry_h, "geometry-h")?;
        let delta_a = if id != 25 { self.c.sint()? } else { 0 };
        let delta_b = if id != 24 { self.c.sint()? } else { 0 };
        // §28.9: sides that cross or leave the bounding box are fatal.
        if !trapezoid_deltas_fit(width, height, info & 0x80 != 0, delta_a, delta_b) {
            return Err(self.invalid("trapezoid deltas"));
        }
        let at = self.position(info, PositionKind::Geometry)?;
        let repetition = self.repetition(info)?;
        Ok(Trapezoid {
            layer,
            datatype,
            at,
            width,
            height,
            vertical: info & 0x80 != 0,
            delta_a,
            delta_b,
            repetition,
            properties: Vec::new(),
        })
    }

    /// Record 26, 'TWHXYRDL' (§29).
    fn ctrapezoid(&mut self) -> Result<CTrapezoid> {
        let info = self.c.u8()?;
        let (layer, datatype) = self.layer_datatype(info)?;
        let c = &mut *self.c;
        let ctype = field(
            &mut self.m.ctrapezoid_type,
            info & 0x80 != 0,
            "ctrapezoid-type",
            self.offset,
            || {
                let at = c.offset();
                u8::try_from(c.uint()?)
                    .ok()
                    .filter(|&t| t <= 25)
                    .ok_or(OasisError::InvalidValue {
                        offset: at,
                        what: "ctrapezoid type",
                    })
            },
        )?;
        let has_w = info & 0x40 != 0;
        let has_h = info & 0x20 != 0;
        let (width, height) = match ctype {
            // Only the width is used (§29.6); both modal sides take it (§29.7).
            16..=19 | 22 | 23 | 25 => {
                if has_h {
                    return Err(self.invalid("ctrapezoid height for a width-only type"));
                }
                let w = self.uint_or(has_w, |m| &mut m.geometry_w, "geometry-w")?;
                self.m.geometry_h = Some(w);
                let h = if matches!(ctype, 22 | 23) {
                    w.checked_mul(2).ok_or_else(|| self.overflow())?
                } else {
                    w
                };
                (w, h)
            }
            // Only the height is used.
            20 | 21 => {
                if has_w {
                    return Err(self.invalid("ctrapezoid width for a height-only type"));
                }
                let h = self.uint_or(has_h, |m| &mut m.geometry_h, "geometry-h")?;
                self.m.geometry_w = Some(h);
                (h.checked_mul(2).ok_or_else(|| self.overflow())?, h)
            }
            _ => {
                let w = self.uint_or(has_w, |m| &mut m.geometry_w, "geometry-w")?;
                let h = self.uint_or(has_h, |m| &mut m.geometry_h, "geometry-h")?;
                (w, h)
            }
        };
        // §29.8: the slanted sides must fit the box.
        let fits = ctrapezoid_fits(ctype, width, height);
        if !fits {
            return Err(self.invalid("ctrapezoid dimensions for its type"));
        }
        let at = self.position(info, PositionKind::Geometry)?;
        let repetition = self.repetition(info)?;
        Ok(CTrapezoid {
            layer,
            datatype,
            at,
            ctype,
            width,
            height,
            repetition,
            properties: Vec::new(),
        })
    }

    /// Record 27, '00rXYRDL' (§30).
    fn circle(&mut self) -> Result<Circle> {
        let info = self.c.u8()?;
        let (layer, datatype) = self.layer_datatype(info)?;
        let radius = self.uint_or(info & 0x20 != 0, |m| &mut m.circle_radius, "circle-radius")?;
        let centre = self.position(info, PositionKind::Geometry)?;
        let repetition = self.repetition(info)?;
        Ok(Circle {
            layer,
            datatype,
            centre,
            radius,
            repetition,
            properties: Vec::new(),
        })
    }

    /// Record 33, '000XYRDL' (§34).
    fn xgeometry(&mut self) -> Result<XGeometry> {
        let info = self.c.u8()?;
        let attribute = self.c.uint()?;
        let (layer, datatype) = self.layer_datatype(info)?;
        let data = self.c.bstring()?.to_vec();
        self.m.budget.charge(data.len() as u64, self.offset)?;
        let at = self.position(info, PositionKind::Geometry)?;
        let repetition = self.repetition(info)?;
        Ok(XGeometry {
            layer,
            datatype,
            attribute,
            data,
            at,
            repetition,
            properties: Vec::new(),
        })
    }
}
