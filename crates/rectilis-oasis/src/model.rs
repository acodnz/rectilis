// SPDX-License-Identifier: MIT OR Apache-2.0
//! The decoded OASIS elements (§22 to §34) and properties (§31). Positions are absolute: the
//! xy-mode and modal variables of §10 and §21 have already been applied.

use rectilis_geom::Point;

use crate::property::PropValue;
use crate::repetition::Repetition;

/// A name given either in place or as a reference number into a name table, resolved later.
#[derive(Clone, Debug, PartialEq)]
pub enum NameRef {
    /// The name itself, given in place.
    Name(String),
    /// A reference number into the matching name table, resolved later.
    Number(u64),
}

/// A property (§31) with every modal default applied.
#[derive(Clone, Debug, PartialEq)]
pub struct Property {
    /// Which property this is, in place or as a reference number.
    pub name: NameRef,
    /// The property's values, in order (§31.5).
    pub values: Vec<PropValue>,
    /// The S bit: a standard property (§31.6).
    pub standard: bool,
}

/// PLACEMENT, records 17 and 18 (§22, §23). Record 17's quarter-turn codes are given in degrees.
#[derive(Clone, Debug, PartialEq)]
pub struct Placement {
    /// The cell being placed.
    pub cell: NameRef,
    /// Where the placed cell's origin lands.
    pub at: Point,
    /// Reflection about the x-axis, applied before rotation (§23.1).
    pub flip: bool,
    /// The magnification applied about `at`.
    pub magnification: f64,
    /// Counterclockwise.
    pub angle_deg: f64,
    /// The repetition that copies the element across the cell, if it has one (§7.6).
    pub repetition: Option<Repetition>,
    /// The properties attached to the element (§31).
    pub properties: Vec<Property>,
}

/// TEXT, record 19 (§24).
#[derive(Clone, Debug, PartialEq)]
pub struct Text {
    /// The text itself, in place or as a reference number.
    pub string: NameRef,
    /// The layer number.
    pub layer: u64,
    /// The texttype number, which is a text's datatype.
    pub texttype: u64,
    /// Where the text sits.
    pub at: Point,
    /// The repetition that copies the element across the cell, if it has one (§7.6).
    pub repetition: Option<Repetition>,
    /// The properties attached to the element (§31).
    pub properties: Vec<Property>,
}

/// RECTANGLE, record 20 (§25). `at` is the lower-left corner; a square has `height == width`.
#[derive(Clone, Debug, PartialEq)]
pub struct Rectangle {
    /// The layer number.
    pub layer: u64,
    /// The datatype number.
    pub datatype: u64,
    /// The lower-left corner.
    pub at: Point,
    /// The full width of the bounding box.
    pub width: u64,
    /// The full height of the bounding box.
    pub height: u64,
    /// The repetition that copies the element across the cell, if it has one (§7.6).
    pub repetition: Option<Repetition>,
    /// The properties attached to the element (§31).
    pub properties: Vec<Property>,
}

/// POLYGON, record 21 (§26). `points` are absolute and start with the initial vertex; the
/// closing edge back to it is implicit.
#[derive(Clone, Debug, PartialEq)]
pub struct Polygon {
    /// The layer number.
    pub layer: u64,
    /// The datatype number.
    pub datatype: u64,
    /// The absolute vertices, starting at the initial one, with the closing
    /// edge implicit.
    pub points: Vec<Point>,
    /// The repetition that copies the element across the cell, if it has one (§7.6).
    pub repetition: Option<Repetition>,
    /// The properties attached to the element (§31).
    pub properties: Vec<Property>,
}

/// PATH, record 22 (§27). `points` are the absolute centreline vertices. The extension scheme
/// is resolved: flush is 0 and the half-width scheme is `half_width`.
#[derive(Clone, Debug, PartialEq)]
pub struct Path {
    /// The layer number.
    pub layer: u64,
    /// The datatype number.
    pub datatype: u64,
    /// Half the path's width.
    pub half_width: u64,
    /// How far the first end runs past its vertex.
    pub start_extension: i64,
    /// How far the last end runs past its vertex.
    pub end_extension: i64,
    /// The absolute centreline vertices.
    pub points: Vec<Point>,
    /// The repetition that copies the element across the cell, if it has one (§7.6).
    pub repetition: Option<Repetition>,
    /// The properties attached to the element (§31).
    pub properties: Vec<Property>,
}

/// TRAPEZOID, records 23 to 25 (§28), as parameters. `at` is the lower-left corner of the
/// bounding box; a delta omitted by record 24 or 25 is 0.
#[derive(Clone, Debug, PartialEq)]
pub struct Trapezoid {
    /// The layer number.
    pub layer: u64,
    /// The datatype number.
    pub datatype: u64,
    /// The lower-left corner of the bounding box.
    pub at: Point,
    /// The full width of the bounding box.
    pub width: u64,
    /// The full height of the bounding box.
    pub height: u64,
    /// The O bit: left and right sides parallel to the y-axis.
    pub vertical: bool,
    /// The first side's offset from the bounding box, as the record gives it (§28.9).
    pub delta_a: i64,
    /// The second side's offset from the bounding box, as the record gives it (§28.9).
    pub delta_b: i64,
    /// The repetition that copies the element across the cell, if it has one (§7.6).
    pub repetition: Option<Repetition>,
    /// The properties attached to the element (§31).
    pub properties: Vec<Property>,
}

/// CTRAPEZOID, record 26 (§29), as parameters. `width` and `height` are the full bounding box,
/// including the dimension a type implies from the other (§29.6).
#[derive(Clone, Debug, PartialEq)]
pub struct CTrapezoid {
    /// The layer number.
    pub layer: u64,
    /// The datatype number.
    pub datatype: u64,
    /// The lower-left corner of the bounding box.
    pub at: Point,
    /// 0 to 25.
    pub ctype: u8,
    /// The full width of the bounding box.
    pub width: u64,
    /// The full height of the bounding box.
    pub height: u64,
    /// The repetition that copies the element across the cell, if it has one (§7.6).
    pub repetition: Option<Repetition>,
    /// The properties attached to the element (§31).
    pub properties: Vec<Property>,
}

/// CIRCLE, record 27 (§30).
#[derive(Clone, Debug, PartialEq)]
pub struct Circle {
    /// The layer number.
    pub layer: u64,
    /// The datatype number.
    pub datatype: u64,
    /// The centre.
    pub centre: Point,
    /// The radius.
    pub radius: u64,
    /// The repetition that copies the element across the cell, if it has one (§7.6).
    pub repetition: Option<Repetition>,
    /// The properties attached to the element (§31).
    pub properties: Vec<Property>,
}

/// XGEOMETRY, record 33 (§34): user-defined geometry kept as raw bytes.
#[derive(Clone, Debug, PartialEq)]
pub struct XGeometry {
    /// The layer number.
    pub layer: u64,
    /// The datatype number.
    pub datatype: u64,
    /// The application-defined attribute number (§34.3).
    pub attribute: u64,
    /// The geometry's bytes, which this reader does not interpret.
    pub data: Vec<u8>,
    /// The position the record carries.
    pub at: Point,
    /// The repetition that copies the element across the cell, if it has one (§7.6).
    pub repetition: Option<Repetition>,
    /// The properties attached to the element (§31).
    pub properties: Vec<Property>,
}

/// One decoded element record.
#[derive(Clone, Debug, PartialEq)]
pub enum Element {
    /// A cell placed in another cell.
    Placement(Placement),
    /// A text.
    Text(Text),
    /// A rectangle.
    Rectangle(Rectangle),
    /// A polygon.
    Polygon(Polygon),
    /// A centreline with a width.
    Path(Path),
    /// A trapezoid, as parameters.
    Trapezoid(Trapezoid),
    /// A trapezoid of one of the twenty-six fixed shapes.
    CTrapezoid(CTrapezoid),
    /// A circle.
    Circle(Circle),
    /// User-defined geometry, kept as bytes.
    XGeometry(XGeometry),
}

impl Element {
    /// The properties attached to this element (§31.8).
    pub fn properties(&self) -> &[Property] {
        match self {
            Element::Placement(e) => &e.properties,
            Element::Text(e) => &e.properties,
            Element::Rectangle(e) => &e.properties,
            Element::Polygon(e) => &e.properties,
            Element::Path(e) => &e.properties,
            Element::Trapezoid(e) => &e.properties,
            Element::CTrapezoid(e) => &e.properties,
            Element::Circle(e) => &e.properties,
            Element::XGeometry(e) => &e.properties,
        }
    }

    /// Mutable access to the properties attached to this element.
    pub fn properties_mut(&mut self) -> &mut Vec<Property> {
        match self {
            Element::Placement(e) => &mut e.properties,
            Element::Text(e) => &mut e.properties,
            Element::Rectangle(e) => &mut e.properties,
            Element::Polygon(e) => &mut e.properties,
            Element::Path(e) => &mut e.properties,
            Element::Trapezoid(e) => &mut e.properties,
            Element::CTrapezoid(e) => &mut e.properties,
            Element::Circle(e) => &mut e.properties,
            Element::XGeometry(e) => &mut e.properties,
        }
    }
}
