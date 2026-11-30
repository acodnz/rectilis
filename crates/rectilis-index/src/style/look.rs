// SPDX-License-Identifier: MIT OR Apache-2.0
//! How each layer looks: the table a layer properties file holds ([`LayerTable`]), the look it
//! gives one layer ([`LayerLook`]), and what a surface draws a layer with once the defaults, the
//! table and the user's own changes are taken together ([`LayerStyles`]).
//!
//! **The table.** A [`LayerTable`] is a list of [`Tab`]s, each a list of [`Node`]s. A node is a
//! layer, or a group when it has members; either way it carries a look of its own. The table
//! also holds the file's own stipples and line styles, which a look names by [`StippleId`] and
//! [`LineStyleId`]. Every field of a look is optional: `None` is "the file says nothing", and a
//! member of a group takes what its group says for every field it leaves out
//! ([`LayerTable::layers`]).
//!
//! **What is drawn.** [`LayerStyles::for_layers`] gives every layer of a layout, by its slot in the
//! layout's layer list, a [`LayerStyle`] with every field decided: the slot's default
//! ([`default_colour`], solid, no frame), then what the user changed of that layer
//! ([`UserStyles`]), which is where a table's looks are recorded when it is loaded
//! ([`UserStyles::apply_table`]). `rectilis render` and the viewer both draw from it, so a layer
//! looks the same in a picture and in the window.

use std::collections::BTreeMap;

use crate::model::LayerKey;

use super::default_colour;

/// The widest and tallest a stipple may be, in pixels.
pub const MAX_STIPPLE_SIDE: u32 = 32;

/// The longest a line style may be, in pixels.
pub const MAX_LINE_LENGTH: u32 = 32;

/// The widest a frame is drawn, in pixels. A wider one is drawn this wide.
pub const MAX_FRAME_WIDTH: u32 = 16;

/// A bitmap repeated over a layer's fill: the pixels whose bit is set are filled and the others
/// are left as they are. Up to [`MAX_STIPPLE_SIDE`] pixels each way. It is laid from the top left
/// pixel of the picture, so the same pixel of a window and of a rendered picture of the same view
/// is filled or left alike.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Stipple {
    width: u32,
    /// One word a row, top row first; bit `x` (least significant first) is column `x`.
    rows: Vec<u32>,
}

impl Stipple {
    /// A stipple `width` pixels wide whose rows, top first, are `rows`; bit `x` of a row is its
    /// column `x`. `None` when either side is 0 or over [`MAX_STIPPLE_SIDE`].
    pub fn new(width: u32, rows: Vec<u32>) -> Option<Stipple> {
        let sides = 1..=MAX_STIPPLE_SIDE;
        if !sides.contains(&width) || !sides.contains(&(rows.len() as u32)) {
            return None;
        }
        let mask = if width == 32 {
            u32::MAX
        } else {
            (1 << width) - 1
        };
        Some(Stipple {
            width,
            rows: rows.into_iter().map(|r| r & mask).collect(),
        })
    }

    /// Every pixel filled.
    pub fn solid() -> Stipple {
        Stipple {
            width: 1,
            rows: vec![1],
        }
    }

    /// From rows of text, top first, `*` (or `x`) for a filled pixel and `.` (or a space) for one
    /// left: the form a layer properties file writes. `None` when the rows differ in length, hold
    /// another character, or are too many or too long.
    pub fn from_text<'a>(lines: impl IntoIterator<Item = &'a str>) -> Option<Stipple> {
        let mut width = None;
        let mut rows = Vec::new();
        for line in lines {
            let n = line.chars().count() as u32;
            if *width.get_or_insert(n) != n || rows.len() as u32 == MAX_STIPPLE_SIDE {
                return None;
            }
            let mut row = 0u32;
            for (x, c) in line.chars().enumerate() {
                match c {
                    '*' | 'x' if x < 32 => row |= 1 << x,
                    '.' | ' ' => {}
                    _ => return None,
                }
            }
            rows.push(row);
        }
        Stipple::new(width?, rows)
    }

    /// The rows as text, `*` for a filled pixel and `.` for one left; [`Stipple::from_text`]
    /// reads them back.
    pub fn to_text(&self) -> Vec<String> {
        self.rows
            .iter()
            .map(|r| {
                (0..self.width)
                    .map(|x| if r >> x & 1 == 1 { '*' } else { '.' })
                    .collect()
            })
            .collect()
    }

    /// Its width in pixels.
    pub fn width(&self) -> u32 {
        self.width
    }

    /// Its height in pixels.
    pub fn height(&self) -> u32 {
        self.rows.len() as u32
    }

    /// Its rows, top first, bit `x` being column `x`.
    pub fn rows(&self) -> &[u32] {
        &self.rows
    }

    /// Whether the pixel `x` across and `y` down from the picture's top left is filled.
    pub fn covers(&self, x: u32, y: u32) -> bool {
        self.rows[(y % self.height()) as usize] >> (x % self.width) & 1 == 1
    }

    /// Whether it fills every pixel.
    pub fn is_solid(&self) -> bool {
        let full = if self.width == 32 {
            u32::MAX
        } else {
            (1 << self.width) - 1
        };
        self.rows.iter().all(|&r| r == full)
    }

    /// Whether it fills none.
    pub fn is_hollow(&self) -> bool {
        self.rows.iter().all(|&r| r == 0)
    }
}

/// The stipples every table has without naming them, by number: `0` solid, `1` hollow (the fill
/// is left out and only a frame is drawn), and then a small set drawn in this repository. A file
/// names them `I0`, `I1` and so on.
pub fn builtin_stipple(n: u32) -> Option<Stipple> {
    let text: &[&str] = match n {
        0 => &["*"],
        1 => &["."],
        // Dots, one pixel in four each way.
        2 => &["*...", "....", "..*.", "...."],
        // A fine checker.
        3 => &["*.", ".*"],
        // Diagonal lines rising to the right.
        4 => &["...*", "..*.", ".*..", "*..."],
        // Diagonal lines falling to the right.
        5 => &["*...", ".*..", "..*.", "...*"],
        // Both diagonals.
        6 => &["*..*", ".**.", ".**.", "*..*"],
        // Horizontal lines.
        7 => &["****", "....", "....", "...."],
        // Vertical lines.
        8 => &["*...", "*...", "*...", "*..."],
        // A grid.
        9 => &["****", "*...", "*...", "*..."],
        _ => return None,
    };
    Stipple::from_text(text.iter().copied())
}

/// How many stipples [`builtin_stipple`] knows.
pub const BUILTIN_STIPPLES: u32 = 10;

/// A stipple a look names: one of the built-in set, or one of the file's own.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum StippleId {
    /// [`builtin_stipple`]`(n)`; written `In`.
    Builtin(u32),
    /// The file's own stipple at `n`; written `Cn`. See [`CustomStipple::order`].
    Custom(u32),
}

/// A dash pattern a frame is drawn with: the pixels along the edge whose bit is set are drawn.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct LineStyle {
    length: u32,
    bits: u32,
}

impl LineStyle {
    /// A pattern of `length` pixels, bit `i` (least significant first) being pixel `i`. `None`
    /// when `length` is 0 or over [`MAX_LINE_LENGTH`].
    pub fn new(length: u32, bits: u32) -> Option<LineStyle> {
        if !(1..=MAX_LINE_LENGTH).contains(&length) {
            return None;
        }
        let mask = if length == 32 {
            u32::MAX
        } else {
            (1 << length) - 1
        };
        Some(LineStyle {
            length,
            bits: bits & mask,
        })
    }

    /// A line with no gaps.
    pub fn solid() -> LineStyle {
        LineStyle { length: 1, bits: 1 }
    }

    /// From text, `*` for a drawn pixel and `.` (or a space) for a gap.
    pub fn from_text(text: &str) -> Option<LineStyle> {
        let mut bits = 0u32;
        let mut length = 0u32;
        for c in text.chars() {
            if length == MAX_LINE_LENGTH {
                return None;
            }
            match c {
                '*' | 'x' => bits |= 1 << length,
                '.' | ' ' => {}
                _ => return None,
            }
            length += 1;
        }
        LineStyle::new(length, bits)
    }

    /// As text; [`LineStyle::from_text`] reads it back.
    pub fn to_text(&self) -> String {
        (0..self.length)
            .map(|i| if self.bits >> i & 1 == 1 { '*' } else { '.' })
            .collect()
    }

    /// Its length in pixels.
    pub fn length(&self) -> u32 {
        self.length
    }

    /// Its pattern, bit `i` being pixel `i`.
    pub fn bits(&self) -> u32 {
        self.bits
    }

    /// Whether it draws every pixel.
    pub fn is_solid(&self) -> bool {
        self.bits.count_ones() == self.length
    }
}

/// The line styles every table has: `0` solid, then dashes, dots and a dash and dot, drawn in
/// this repository. A file names them `I0` and so on.
pub fn builtin_line(n: u32) -> Option<LineStyle> {
    LineStyle::from_text(match n {
        0 => "*",
        1 => "****....",
        2 => "*.",
        3 => "******..*..",
        _ => return None,
    })
}

/// A line style a look names: built in, or the file's own.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum LineStyleId {
    /// [`builtin_line`]`(n)`; written `In`.
    Builtin(u32),
    /// The file's own line style at `n`; written `Cn`.
    Custom(u32),
}

/// One of a file's own stipples.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CustomStipple {
    /// Where it is in the file's list, counted from 1. A look names the stipple of order `n + 1`
    /// as `Cn`: in the layer properties files public design kits ship, the first pattern of the
    /// list has order 1 and `C0` names it (every boundary layer of the sky130 kit's file names
    /// `C0`, the pattern called "blank").
    pub order: u32,
    /// Its name, where the file gives one.
    pub name: Option<String>,
    /// The bitmap.
    pub stipple: Stipple,
}

/// One of a file's own line styles, numbered as [`CustomStipple`]s are.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CustomLine {
    /// Where it is in the file's list, counted from 1; `Cn` names order `n + 1`.
    pub order: u32,
    /// Its name, where the file gives one.
    pub name: Option<String>,
    /// The pattern.
    pub line: LineStyle,
}

/// How one layer (or group) looks, as a table gives it. `None` is "not given": a layer takes its
/// group's, and past that the default.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LayerLook {
    /// The layer, `None` for a group (or for a source that names no single layer, such as `*/*`).
    pub key: Option<LayerKey>,
    /// The name to show for it.
    pub name: Option<String>,
    /// The fill colour.
    pub fill: Option<[u8; 3]>,
    /// The colour of the outline drawn round every shape; with none, no outline is drawn.
    pub frame: Option<[u8; 3]>,
    /// The fill's stipple; solid when none is given.
    pub stipple: Option<StippleId>,
    /// The outline's dash pattern; solid when none is given.
    pub line: Option<LineStyleId>,
    /// The outline's width in pixels.
    pub width: Option<u32>,
    /// Whether the fill lets what is under it through; kept and written, drawn the same either
    /// way for now (every fill is blended at `FILL_ALPHA`).
    pub transparent: Option<bool>,
    /// Whether the layer is drawn.
    pub visible: Option<bool>,
    /// Whether its shapes may be picked; kept and written, not yet used by a pick.
    pub selectable: Option<bool>,
}

impl LayerLook {
    /// This look with each field it leaves out taken from `group`'s. The key and the name are
    /// never inherited: they are what tells a member from its group. A hidden group hides its
    /// members whatever they say of themselves, as hiding a group in the kit hides its layers;
    /// a shown group leaves each member's own visibility alone.
    pub fn under(&self, group: &LayerLook) -> LayerLook {
        LayerLook {
            key: self.key,
            name: self.name.clone(),
            fill: self.fill.or(group.fill),
            frame: self.frame.or(group.frame),
            stipple: self.stipple.or(group.stipple),
            line: self.line.or(group.line),
            width: self.width.or(group.width),
            transparent: self.transparent.or(group.transparent),
            visible: if group.visible == Some(false) {
                Some(false)
            } else {
                self.visible.or(group.visible)
            },
            selectable: self.selectable.or(group.selectable),
        }
    }
}

/// One entry of a tab: a layer, or a group of entries when `members` is not empty.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Node {
    /// Its own look.
    pub look: LayerLook,
    /// The entries of a group, in order; empty for a layer.
    pub members: Vec<Node>,
}

impl Node {
    /// Whether it is a group.
    pub fn is_group(&self) -> bool {
        !self.members.is_empty()
    }

    /// How many entries it is, itself and every member at every depth.
    pub fn count(&self) -> usize {
        1 + self.members.iter().map(Node::count).sum::<usize>()
    }
}

/// One tab of a table: a named list of entries.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Tab {
    /// Its name, where the file gives one.
    pub name: Option<String>,
    /// Its entries, in order.
    pub nodes: Vec<Node>,
}

/// A layer, as [`LayerTable::layers`] lists it: its look with its groups' taken in, and where it
/// sits.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlacedLook {
    /// The look, with every field the layer leaves out taken from its groups, nearest first.
    pub look: LayerLook,
    /// The names of the groups it is in, outermost first (`None` for a group without a name).
    pub groups: Vec<Option<String>>,
}

/// Every look a layer properties file gives, in its tabs and groups, and the stipples and line
/// styles of its own that those looks name.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LayerTable {
    /// The tabs, in order. A file without tabs is one tab.
    pub tabs: Vec<Tab>,
    /// The file's own stipples, by order.
    pub stipples: Vec<CustomStipple>,
    /// The file's own line styles, by order.
    pub lines: Vec<CustomLine>,
}

impl LayerTable {
    /// How many entries the table has, over every tab and at every depth.
    pub fn count(&self) -> usize {
        self.tabs
            .iter()
            .flat_map(|t| &t.nodes)
            .map(Node::count)
            .sum()
    }

    /// The bitmap `id` names: a built-in one, or the file's own of that order. `None` when there
    /// is none.
    pub fn stipple(&self, id: StippleId) -> Option<Stipple> {
        match id {
            StippleId::Builtin(n) => builtin_stipple(n),
            StippleId::Custom(n) => self
                .stipples
                .iter()
                .find(|s| Some(s.order) == n.checked_add(1))
                .map(|s| s.stipple.clone()),
        }
    }

    /// The pattern `id` names, as [`LayerTable::stipple`] does.
    pub fn line(&self, id: LineStyleId) -> Option<LineStyle> {
        match id {
            LineStyleId::Builtin(n) => builtin_line(n),
            LineStyleId::Custom(n) => self
                .lines
                .iter()
                .find(|s| Some(s.order) == n.checked_add(1))
                .map(|s| s.line),
        }
    }

    /// The layers of tab `tab`, in order, each a leaf (not a group), with its groups' looks taken
    /// in. Empty past the last tab.
    pub fn layers(&self, tab: usize) -> Vec<PlacedLook> {
        let mut out = Vec::new();
        let Some(tab) = self.tabs.get(tab) else {
            return out;
        };
        // Depth first with a stack of its own; the reader bounds the depth, the stack does not
        // depend on it.
        let mut stack: Vec<(&Node, LayerLook, Vec<Option<String>>)> = tab
            .nodes
            .iter()
            .rev()
            .map(|n| (n, n.look.clone(), Vec::new()))
            .collect();
        while let Some((node, look, groups)) = stack.pop() {
            if node.is_group() {
                let mut inner = groups.clone();
                inner.push(node.look.name.clone());
                for m in node.members.iter().rev() {
                    stack.push((m, m.look.under(&look), inner.clone()));
                }
            } else {
                out.push(PlacedLook { look, groups });
            }
        }
        out
    }
}

/// What one layer is drawn with, every field decided.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LayerStyle {
    /// Whether the layer is drawn.
    pub visible: bool,
    /// The fill colour, as red, green and blue.
    pub colour: [u8; 3],
    /// The colour of the outline drawn round each shape; `None` draws none.
    pub frame: Option<[u8; 3]>,
    /// The outline's width in pixels, from 1 to [`MAX_FRAME_WIDTH`].
    pub width: u32,
    /// The fill's stipple.
    pub stipple: Stipple,
    /// The outline's dash pattern.
    pub line: LineStyle,
    /// See [`LayerLook::transparent`].
    pub transparent: bool,
    /// See [`LayerLook::selectable`].
    pub selectable: bool,
    /// The name to show for it, where something gave one.
    pub name: Option<String>,
}

impl LayerStyle {
    /// The default of the layer at `slot`: visible, solid, no outline, in the default palette.
    pub fn default_at(slot: usize) -> LayerStyle {
        LayerStyle {
            visible: true,
            colour: default_colour(slot),
            frame: None,
            width: 1,
            stipple: Stipple::solid(),
            line: LineStyle::solid(),
            transparent: false,
            selectable: true,
            name: None,
        }
    }

    /// Whether the fill draws anything: visible and not hollow.
    pub fn fills(&self) -> bool {
        self.visible && !self.stipple.is_hollow()
    }
}

/// The style of every layer, by the layer's slot in a layout's layer list.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LayerStyles {
    styles: Vec<LayerStyle>,
}

impl LayerStyles {
    /// `count` layers, each its slot's default.
    pub fn new(count: usize) -> LayerStyles {
        LayerStyles {
            styles: (0..count).map(LayerStyle::default_at).collect(),
        }
    }

    /// The styles of `layers`, in their order: each slot's default, then what `user` changed for
    /// that layer; the name is `user`'s for the layer, else the one `names` gives for the same
    /// position (`None` past its end).
    pub fn for_layers(
        layers: &[LayerKey],
        names: &[Option<String>],
        user: &UserStyles,
    ) -> LayerStyles {
        LayerStyles::after(layers, names, user, &[])
    }

    /// As [`LayerStyles::for_layers`], each layer `palette` lists taking the default colour of its
    /// slot there, and the rest the slots after it in their own order: a second layout compared
    /// against a first is coloured as the first is, layer for layer, whatever layers each lacks.
    pub fn after(
        layers: &[LayerKey],
        names: &[Option<String>],
        user: &UserStyles,
        palette: &[LayerKey],
    ) -> LayerStyles {
        let mut extra = palette.len();
        let colour_slots: Vec<usize> = layers
            .iter()
            .map(|key| {
                palette.iter().position(|p| p == key).unwrap_or_else(|| {
                    extra += 1;
                    extra - 1
                })
            })
            .collect();
        LayerStyles {
            styles: layers
                .iter()
                .enumerate()
                .map(|(slot, key)| {
                    let mut s = LayerStyle::default_at(colour_slots[slot]);
                    let c = user.get(*key);
                    s.visible = c.visible.unwrap_or(s.visible);
                    s.colour = c.colour.unwrap_or(s.colour);
                    s.frame = c.frame.or(s.frame);
                    s.width = c.width.unwrap_or(s.width).clamp(1, MAX_FRAME_WIDTH);
                    if let Some(stipple) = c.stipple {
                        s.stipple = stipple;
                    }
                    s.line = c.line.unwrap_or(s.line);
                    s.transparent = c.transparent.unwrap_or(s.transparent);
                    s.selectable = c.selectable.unwrap_or(s.selectable);
                    s.name = user
                        .name(*key)
                        .map(str::to_string)
                        .or_else(|| names.get(slot).cloned().flatten());
                    s
                })
                .collect(),
        }
    }

    /// How many layers have a style.
    pub fn len(&self) -> usize {
        self.styles.len()
    }

    /// Whether none do.
    pub fn is_empty(&self) -> bool {
        self.styles.is_empty()
    }

    /// One layer's style by slot.
    pub fn get(&self, slot: usize) -> Option<&LayerStyle> {
        self.styles.get(slot)
    }

    /// One layer's style by slot, to change.
    pub fn get_mut(&mut self, slot: usize) -> Option<&mut LayerStyle> {
        self.styles.get_mut(slot)
    }

    /// Every layer's style, by slot.
    pub fn iter(&self) -> impl Iterator<Item = &LayerStyle> {
        self.styles.iter()
    }

    /// The colour of `slot`: its style's, or the default palette's for a slot with no style.
    pub fn colour(&self, slot: usize) -> [u8; 3] {
        self.get(slot)
            .map_or_else(|| default_colour(slot), |s| s.colour)
    }

    /// Whether `slot` is drawn; a slot with no style is.
    pub fn visible(&self, slot: usize) -> bool {
        self.get(slot).is_none_or(|s| s.visible)
    }
}

/// `value` into `slot` when it is something.
fn set<T>(slot: &mut Option<T>, value: Option<T>) {
    if value.is_some() {
        *slot = value;
    }
}

/// What the user (or a table loaded for them) changed of one layer; `None` keeps the default.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct StyleChange {
    /// Whether the layer is shown.
    pub visible: Option<bool>,
    /// Its fill colour.
    pub colour: Option<[u8; 3]>,
    /// Its outline colour.
    pub frame: Option<[u8; 3]>,
    /// Its outline width.
    pub width: Option<u32>,
    /// Its fill's stipple.
    pub stipple: Option<Stipple>,
    /// Its outline's dash pattern.
    pub line: Option<LineStyle>,
    /// See [`LayerLook::transparent`].
    pub transparent: Option<bool>,
    /// See [`LayerLook::selectable`].
    pub selectable: Option<bool>,
}

/// The user's changes, by layer, kept for as long as a document is open: across every source of
/// it, so a choice made in a preview holds in the index. A table's looks are recorded here too
/// ([`UserStyles::apply_table`]), as if the user had made them when it was loaded.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct UserStyles {
    changes: BTreeMap<LayerKey, StyleChange>,
    /// Names given to layers, shown instead of the layout's own.
    names: BTreeMap<LayerKey, String>,
}

impl UserStyles {
    /// What was changed for one layer.
    pub fn get(&self, key: LayerKey) -> StyleChange {
        self.changes.get(&key).cloned().unwrap_or_default()
    }

    /// Shows or hides one layer.
    pub fn set_visible(&mut self, key: LayerKey, visible: bool) {
        self.changes.entry(key).or_default().visible = Some(visible);
    }

    /// Gives one layer a fill colour.
    pub fn set_colour(&mut self, key: LayerKey, colour: [u8; 3]) {
        self.changes.entry(key).or_default().colour = Some(colour);
    }

    /// The name given to `key`, if any.
    pub fn name(&self, key: LayerKey) -> Option<&str> {
        self.names.get(&key).map(String::as_str)
    }

    /// Gives one layer a name, which is shown instead of the layout's own.
    pub fn set_name(&mut self, key: LayerKey, name: &str) {
        self.names.insert(key, name.to_string());
    }

    /// Records the looks of the first tab of `table` as changes: each layer with a key sets what
    /// its look gives (with its groups' taken in) and leaves the rest as it was. A later entry for
    /// the same layer wins. Entries with no key are skipped, as is a stipple or line style the
    /// table cannot find. Layers the current layout does not list are kept, and apply when a
    /// layout lists them.
    pub fn apply_table(&mut self, table: &LayerTable) {
        for placed in table.layers(0) {
            let look = &placed.look;
            let Some(key) = look.key else { continue };
            let c = self.changes.entry(key).or_default();
            set(&mut c.visible, look.visible);
            set(&mut c.colour, look.fill);
            set(&mut c.frame, look.frame);
            set(&mut c.width, look.width);
            set(
                &mut c.stipple,
                look.stipple.and_then(|id| table.stipple(id)),
            );
            set(&mut c.line, look.line.and_then(|id| table.line(id)));
            set(&mut c.transparent, look.transparent);
            set(&mut c.selectable, look.selectable);
            if let Some(name) = &look.name {
                self.names.insert(key, name.clone());
            }
        }
    }

    /// Every layer changed, in layer order.
    pub fn changes(&self) -> impl Iterator<Item = (LayerKey, &StyleChange)> + '_ {
        self.changes.iter().map(|(k, c)| (*k, c))
    }

    /// Whether nothing was changed.
    pub fn is_empty(&self) -> bool {
        self.changes.is_empty() && self.names.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(layer: u64) -> LayerKey {
        LayerKey { layer, datatype: 0 }
    }

    #[test]
    fn a_stipple_is_read_from_text_and_written_back() {
        let s = Stipple::from_text(["*..", ".*.", "..*", "..."]).unwrap();
        assert_eq!((s.width(), s.height()), (3, 4));
        assert!(s.covers(0, 0) && s.covers(1, 1) && s.covers(2, 2));
        assert!(!s.covers(0, 1) && !s.covers(0, 3));
        // It repeats from the top left.
        assert!(s.covers(3, 4) && s.covers(4, 5));
        assert_eq!(s.to_text(), ["*..", ".*.", "..*", "..."]);
        assert_eq!(
            Stipple::from_text(s.to_text().iter().map(String::as_str)),
            Some(s)
        );
        // Rows of different lengths, another character, nothing, or too big.
        assert_eq!(Stipple::from_text(["*.", "*"]), None);
        assert_eq!(Stipple::from_text(["*o"]), None);
        assert_eq!(Stipple::from_text([] as [&str; 0]), None);
        let wide = "*".repeat(33);
        assert_eq!(Stipple::from_text([wide.as_str()]), None);
        let full = "*".repeat(32);
        let max = Stipple::from_text(std::iter::repeat_n(full.as_str(), 32)).unwrap();
        assert!(max.is_solid());
        assert_eq!(
            Stipple::from_text(std::iter::repeat_n(full.as_str(), 33)),
            None
        );
    }

    #[test]
    fn the_builtin_set_starts_solid_then_hollow_and_every_one_reads() {
        assert!(builtin_stipple(0).unwrap().is_solid());
        assert!(builtin_stipple(1).unwrap().is_hollow());
        for n in 2..BUILTIN_STIPPLES {
            let s = builtin_stipple(n).unwrap();
            assert!(!s.is_solid() && !s.is_hollow(), "{n}");
        }
        assert_eq!(builtin_stipple(BUILTIN_STIPPLES), None);
        assert!(builtin_line(0).unwrap().is_solid());
        assert!(!builtin_line(1).unwrap().is_solid());
    }

    #[test]
    fn a_line_style_is_read_from_text_and_written_back() {
        let l = LineStyle::from_text("**..*").unwrap();
        assert_eq!((l.length(), l.bits()), (5, 0b10011));
        assert_eq!(l.to_text(), "**..*");
        assert_eq!(LineStyle::from_text(""), None);
        assert_eq!(LineStyle::from_text(&"*".repeat(33)), None);
        assert_eq!(LineStyle::from_text("*-"), None);
    }

    fn table() -> LayerTable {
        let look = |key: Option<u64>, name: &str| LayerLook {
            key: key.map(self::key),
            name: Some(name.to_string()),
            ..LayerLook::default()
        };
        LayerTable {
            tabs: vec![Tab {
                name: Some("first".into()),
                nodes: vec![
                    Node {
                        look: LayerLook {
                            fill: Some([1, 1, 1]),
                            ..look(Some(1), "one")
                        },
                        members: vec![],
                    },
                    Node {
                        look: LayerLook {
                            fill: Some([2, 2, 2]),
                            frame: Some([3, 3, 3]),
                            visible: Some(false),
                            stipple: Some(StippleId::Custom(0)),
                            ..look(None, "group")
                        },
                        members: vec![
                            Node {
                                look: LayerLook {
                                    fill: Some([4, 4, 4]),
                                    ..look(Some(2), "two")
                                },
                                members: vec![],
                            },
                            Node {
                                look: LayerLook {
                                    visible: Some(true),
                                    ..look(Some(3), "three")
                                },
                                members: vec![],
                            },
                        ],
                    },
                ],
            }],
            stipples: vec![CustomStipple {
                order: 1,
                name: None,
                stipple: builtin_stipple(3).unwrap(),
            }],
            lines: vec![],
        }
    }

    #[test]
    fn a_member_takes_what_its_group_gives_and_it_leaves_out() {
        let t = table();
        assert_eq!(t.count(), 4);
        let layers = t.layers(0);
        assert_eq!(layers.len(), 3, "the group is not a layer");
        let two = &layers[1];
        assert_eq!(two.look.fill, Some([4, 4, 4]), "its own fill");
        assert_eq!(two.look.frame, Some([3, 3, 3]), "the group's frame");
        assert_eq!(two.look.visible, Some(false));
        assert_eq!(
            two.look.name.as_deref(),
            Some("two"),
            "never the group's name"
        );
        assert_eq!(two.groups, vec![Some("group".to_string())]);
        // A hidden group hides its members, whatever a member says of itself: the kit hides a
        // group's layers with it.
        assert_eq!(layers[2].look.visible, Some(false), "the group hides it");
        assert!(layers[0].groups.is_empty());
        assert_eq!(
            t.stipple(StippleId::Custom(0)),
            builtin_stipple(3),
            "C0 is the pattern of order 1"
        );
        assert_eq!(t.stipple(StippleId::Custom(1)), None);
        assert!(t.layers(1).is_empty());
    }

    #[test]
    fn a_table_is_recorded_as_changes_and_drawn_by_key() {
        let mut user = UserStyles::default();
        user.set_colour(key(9), [9, 9, 9]);
        user.apply_table(&table());
        let layers = [key(3), key(9), key(2), key(5)];
        let s = LayerStyles::for_layers(&layers, &[], &user);
        let three = s.get(0).unwrap();
        assert_eq!(three.colour, [2, 2, 2]);
        assert_eq!(three.frame, Some([3, 3, 3]));
        assert!(!three.visible, "its group is hidden");
        assert_eq!(three.stipple, builtin_stipple(3).unwrap());
        assert_eq!(three.name.as_deref(), Some("three"));
        assert_eq!(
            s.colour(1),
            [9, 9, 9],
            "a change the table does not touch stays"
        );
        assert!(!s.visible(2));
        // A layer the table does not name keeps its slot's default.
        assert_eq!(s.get(3).unwrap(), &LayerStyle::default_at(3));
        assert_eq!(
            LayerStyles::for_layers(&layers, &[], &UserStyles::default()),
            LayerStyles::new(4)
        );
    }

    #[test]
    fn changes_follow_the_key_and_defaults_follow_the_slot() {
        let mut user = UserStyles::default();
        user.set_visible(key(7), false);
        user.set_colour(key(3), [1, 2, 3]);
        let index = [key(1), key(7), key(3)];
        let names = [Some("M1".to_string())];
        let s = LayerStyles::for_layers(&index, &names, &user);
        assert_eq!(s.get(0).unwrap().name.as_deref(), Some("M1"));
        assert_eq!(s.get(1).unwrap().name, None);
        assert_eq!(s.colour(1), default_colour(1));
        assert!(!s.visible(1));
        assert_eq!(s.colour(2), [1, 2, 3]);
    }
}
