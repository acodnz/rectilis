// SPDX-License-Identifier: MIT OR Apache-2.0
//! Owned in-memory model of a GDSII library.

use rectilis_geom::Point;

/// A whole library, as its records said it was.
#[derive(Debug, Clone, PartialEq)]
pub struct Library {
    /// The library's name, from its LIBNAME record.
    pub name: String,
    /// User units per database unit: what a coordinate means to the tool that wrote it.
    pub user_units_per_dbu: f64,
    /// Metres per database unit: the physical size of one coordinate step.
    pub meters_per_dbu: f64,
    /// The structures, in the order the file holds them.
    pub structures: Vec<Structure>,
}

/// One structure, which is what the rest of this engine calls a cell.
#[derive(Debug, Clone, PartialEq)]
pub struct Structure {
    /// The structure's name, from its STRNAME record.
    pub name: String,
    /// Its elements, in the order the file holds them.
    pub elements: Vec<Element>,
}

/// Anything a structure can hold.
#[derive(Debug, Clone, PartialEq)]
pub enum Element {
    /// A filled polygon.
    Boundary(Boundary),
    /// A centreline with a width.
    Path(Path),
    /// One instance of another structure.
    Sref(Sref),
    /// An array of instances of another structure.
    Aref(Aref),
    /// A label.
    Text(Text),
    /// A box, which is a polygon the format gives its own record to.
    Box(GdsBox),
    /// An electrical node, which carries no area.
    Node(Node),
}

impl Element {
    /// The properties attached to the element.
    pub fn properties(&self) -> &[Property] {
        match self {
            Element::Boundary(e) => &e.properties,
            Element::Path(e) => &e.properties,
            Element::Sref(e) => &e.properties,
            Element::Aref(e) => &e.properties,
            Element::Text(e) => &e.properties,
            Element::Box(e) => &e.properties,
            Element::Node(e) => &e.properties,
        }
    }
}

/// A polygon. `points` excludes the closing point. Degenerate polygons (fewer than three
/// distinct points) are accepted as read, because real files contain them.
#[derive(Debug, Clone, PartialEq)]
pub struct Boundary {
    /// The layer number.
    pub layer: u16,
    /// The datatype number.
    pub datatype: u16,
    /// The vertices in order, with no repeated closing point.
    pub points: Vec<Point>,
    /// The properties attached to the element.
    pub properties: Vec<Property>,
}

/// GDS PATHTYPE values 0, 1, 2 and 4.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PathType {
    /// 0: the ends stop at the first and last vertex.
    Flush,
    /// 1: the ends are round.
    Round,
    /// 2: the ends are square and run half a width past the vertex.
    HalfWidth,
    /// 4: the ends are square and run as far past the vertex as `bgn_extn` and `end_extn` say.
    Custom,
}

/// A centreline path. A negative `width` means absolute width. `bgn_extn` and `end_extn` are
/// meaningful only for `PathType::Custom`; the writer omits them for other path types.
#[derive(Debug, Clone, PartialEq)]
pub struct Path {
    /// The layer number.
    pub layer: u16,
    /// The datatype number.
    pub datatype: u16,
    /// How the two ends are drawn.
    pub pathtype: PathType,
    /// The width in database units.
    pub width: i32,
    /// How far the first end runs past its vertex, for `PathType::Custom`.
    pub bgn_extn: i32,
    /// How far the last end runs past its vertex, for `PathType::Custom`.
    pub end_extn: i32,
    /// The centreline's vertices in order.
    pub points: Vec<Point>,
    /// The properties attached to the element.
    pub properties: Vec<Property>,
}

/// Reference transform flags, magnification and rotation.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Strans {
    /// Mirror about the x axis, applied before the rotation.
    pub reflect_x: bool,
    /// The magnification is absolute: a parent's magnification does not multiply it.
    pub abs_mag: bool,
    /// The angle is absolute: a parent's rotation does not add to it.
    pub abs_angle: bool,
    /// The magnification.
    pub mag: f64,
    /// The counter-clockwise rotation, in degrees.
    pub angle_deg: f64,
}

impl Default for Strans {
    fn default() -> Self {
        Self {
            reflect_x: false,
            abs_mag: false,
            abs_angle: false,
            mag: 1.0,
            angle_deg: 0.0,
        }
    }
}

/// One instance of another structure.
#[derive(Debug, Clone, PartialEq)]
pub struct Sref {
    /// The name of the structure being placed.
    pub sname: String,
    /// The placement's mirror, magnification and rotation.
    pub strans: Strans,
    /// Where the placed structure's origin lands.
    pub origin: Point,
    /// The properties attached to the element.
    pub properties: Vec<Property>,
}

/// A regular array of instances of another structure.
#[derive(Debug, Clone, PartialEq)]
pub struct Aref {
    /// The name of the structure being placed.
    pub sname: String,
    /// The placement's mirror, magnification and rotation.
    pub strans: Strans,
    /// How many columns, which is how many steps along `col_point`.
    pub cols: u16,
    /// How many rows, which is how many steps along `row_point`.
    pub rows: u16,
    /// The array's first instance, which is its reference corner.
    pub origin: Point,
    /// Where the column axis ends: `cols` steps from `origin`, not one step.
    pub col_point: Point,
    /// Where the row axis ends: `rows` steps from `origin`, not one step.
    pub row_point: Point,
    /// The properties attached to the element.
    pub properties: Vec<Property>,
}

/// A label.
#[derive(Debug, Clone, PartialEq)]
pub struct Text {
    /// The layer number.
    pub layer: u16,
    /// The texttype number, which is a label's datatype.
    pub texttype: u16,
    /// The text itself.
    pub string: String,
    /// Where the label sits.
    pub origin: Point,
    /// The label's mirror, magnification and rotation.
    pub strans: Strans,
    /// The PRESENTATION bits: the font, and the horizontal and vertical justification.
    pub presentation: u16,
    /// The properties attached to the element.
    pub properties: Vec<Property>,
}

/// A box. Named apart from the format's BOX because `Box` is Rust's own.
#[derive(Debug, Clone, PartialEq)]
pub struct GdsBox {
    /// The layer number.
    pub layer: u16,
    /// The boxtype number, which is a box's datatype.
    pub boxtype: u16,
    /// The five vertices the format asks for, the last repeating the first.
    pub points: Vec<Point>,
    /// The properties attached to the element.
    pub properties: Vec<Property>,
}

/// An electrical node: a set of points with no area.
#[derive(Debug, Clone, PartialEq)]
pub struct Node {
    /// The layer number.
    pub layer: u16,
    /// The nodetype number, which is a node's datatype.
    pub nodetype: u16,
    /// The points of the node.
    pub points: Vec<Point>,
    /// The properties attached to the element.
    pub properties: Vec<Property>,
}

/// One property of an element: a number and a string.
#[derive(Debug, Clone, PartialEq)]
pub struct Property {
    /// The PROPATTR number that says what the property is.
    pub attr: i16,
    /// The PROPVALUE text.
    pub value: String,
}
