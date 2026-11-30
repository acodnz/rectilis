// SPDX-License-Identifier: MIT OR Apache-2.0
//! The view document: what one client saw, written down so another client sees the same.
//!
//! A view names a file by its content as well as its path, a cell, a box that must be visible, a
//! depth, the layers that differ from their defaults, and the rulers. It never holds geometry: a
//! view of a 10 GB layout is a few hundred bytes, and handing one to a colleague or an agent hands
//! over a place in the layout, not the layout.
//!
//! The box is what must be visible rather than a centre and a scale, because a centre and a
//! scale mean a different picture in every window size. A client fits the box into whatever
//! window it has, so the viewer, `rectilis render` and an agent agree on what is shown and differ
//! only in how much margin surrounds it.
//!
//! The document is versioned and strict. A field this version does not know is refused rather
//! than dropped, so a misspelt `depht` is an error and not a view that silently ignores it; a
//! version newer than this one is refused with the version named. Version 2 adds four fields to
//! version 1: a layer properties file (`layer_properties`), the placements looked into
//! (`context`), the cells hidden (`hidden_cells`) and a grid. A view is written as the oldest
//! version holding its fields ([`View::version`]): one that uses none of the four is written as
//! version 1, the same bytes as before they existed, so a build from then still reads it; one that
//! uses any of them is written as version 2, which such a build refuses by its version rather than
//! by a field it does not know. A field in a version before the one that added it is refused. Both
//! versions are read. The published schemas are `docs/schema/view-v1.json` and
//! `docs/schema/view-v2.json`, and [`View::to_json`] writes its fields in one fixed order so that
//! the same view is the same bytes.
//!
//! A [`ViewHistory`] is the places a client has been, as view documents: back and forward give
//! back the document that was left, whole, so a step back and a step forward return the same
//! bytes.
//!
//! A [`ViewList`] is an ordered list of views, each with a short name and an optional note: a
//! reviewer's bookmarks, or a whole review handed to a colleague, which are the same document. Its
//! entries are view documents whole, not a copy of their fields, so one list can name several
//! layouts and each entry says by its content hash whether its file has changed since. Its schema is
//! `docs/schema/views-v1.json`.

use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::str::FromStr;

use rectilis_geom::{Point, Rect, Transform};
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::error::{ErrorCode, IndexError};
pub use crate::hash::SourceFingerprint;
use crate::model::{CellId, Control, LayerKey, Placement};
use crate::outputs::{Kind, link_end, open_in_place, parent, refuse_other_kind, written_in_place};
use crate::pick::{PathStep, RepCopy, copy_offset};
use crate::reader::Index;
pub use crate::style::Grid;
use crate::style::{LayerTable, UserStyles, colour_text, layer_file, parse_colour};

/// The newest version of the document [`View`] reads and writes. Version 2 adds
/// `layer_properties`, `context`, `hidden_cells` and `grid`; a view is written as the oldest
/// version that holds its fields ([`View::version`]), so a view using none of them is the same
/// bytes as before and reads in a build that knows version 1 only.
pub const VIEW_VERSION: u32 = 2;

/// The oldest version [`View`] reads, and the one it writes a view in that uses none of the
/// fields version 2 added.
pub const VIEW_VERSION_FIRST: u32 = 1;

/// How deep a view opens the hierarchy (`docs/adr/0003`): every level, or that many below the top.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Depth {
    /// Every level.
    #[default]
    All,
    /// This many levels below the top; `0` is the top's own shapes.
    Levels(u32),
}

impl FromStr for Depth {
    type Err = String;

    /// `all`, or a number of levels: the spelling a document and a command line share.
    fn from_str(s: &str) -> Result<Depth, String> {
        match s {
            "all" => Ok(Depth::All),
            n => n
                .parse()
                .map(Depth::Levels)
                .map_err(|_| format!("depth `{n}` is neither `all` nor a number of levels")),
        }
    }
}

/// One layer whose look differs from the default. A field left out keeps the client's default.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LayerView {
    /// The layer and datatype.
    pub key: LayerKey,
    /// Shown or hidden.
    pub visible: Option<bool>,
    /// Fill colour as red, green, blue.
    pub colour: Option<[u8; 3]>,
}

/// The layer properties file a view's layers are drawn from, named as its layout is: by a path and
/// by what it held. The layers the view lists are drawn over what the file gives them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LayerFile {
    /// Where to find it; a relative path is read against the document's folder.
    pub path: String,
    /// What it held when the view was taken.
    pub source: SourceFingerprint,
}

impl LayerFile {
    /// The file at `path`, as it is now; `path` is kept as given. Only a regular file of at most
    /// [`layer_file::MAX_BYTES`] is named (`invalid_input` otherwise), and that is checked before
    /// a byte is read: a FIFO or a device would block or never end.
    pub fn of(path: &str) -> Result<LayerFile, ViewError> {
        Ok(LayerFile::load(path)?.0)
    }

    /// The file at `path` named by its content, with the bytes that were named.
    fn load(path: &str) -> Result<(LayerFile, Vec<u8>), ViewError> {
        let at = Path::new(path);
        // A missing or unreadable file is an `io` failure, as it always was.
        fs::metadata(at).map_err(|e| ViewError::io(at, &e))?;
        let bytes = layer_file::read_bytes(at).map_err(ViewError::invalid)?;
        let source = SourceFingerprint {
            length: bytes.len() as u64,
            hash: crate::hash::content_hash(&bytes),
        };
        Ok((
            LayerFile {
                path: path.to_owned(),
                source,
            },
            bytes,
        ))
    }

    /// Reads the table, refusing a file that no longer holds what the view names as a layout is
    /// refused (`invalid_argument`), and one that cannot be read as a layer properties file
    /// (`invalid_input`). The bytes compared are the bytes parsed.
    pub fn read(&self) -> Result<LayerTable, ViewError> {
        let (now, bytes) = LayerFile::load(&self.path)?;
        if now.source != self.source {
            // As a layout of other bytes is refused: the argument, not the document, is wrong.
            return Err(ViewError::argument(format!(
                "{} is not the layer properties file the view was taken with: the view names {} \
                 bytes with {}, the file holds {} bytes with {}",
                self.path,
                self.source.length,
                self.source.hash_text(),
                now.source.length,
                now.source.hash_text()
            )));
        }
        layer_file::read_text(Path::new(&self.path), bytes).map_err(ViewError::invalid)
    }
}

/// What a view gives each layer, as changes over the defaults: what `table` (the view's layer
/// file, read) gives, then what `layers` lists. `rectilis render` and the viewer both take a
/// view's layers through this, so a layer is drawn alike in both.
pub fn view_styles(table: Option<&LayerTable>, layers: &[LayerView]) -> UserStyles {
    let mut user = UserStyles::default();
    if let Some(t) = table {
        user.apply_table(t);
    }
    for l in layers {
        if let Some(v) = l.visible {
            user.set_visible(l.key, v);
        }
        if let Some(c) = l.colour {
            user.set_colour(l.key, c);
        }
    }
    user
}

/// A measurement kept on the view, in the file's database units.
///
/// A distance is written as it always was, `[x1, y1, x2, y2]`, so a document holding only
/// distances is the same bytes as before the other kinds existed and reads in a build from then.
/// The others are objects tagged by `kind`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Measure {
    /// From one point to another: `[x1, y1, x2, y2]`.
    Distance {
        /// Where it starts.
        a: Point,
        /// Where it ends.
        b: Point,
    },
    /// Segments end to end through two points or more, measured as their summed length:
    /// `{"kind": "chain", "points": [[x, y], ...]}`.
    Chain {
        /// The points in order.
        points: Vec<Point>,
    },
    /// The angle at `vertex` between the rays to `a` and to `b`:
    /// `{"kind": "angle", "a": [x, y], "vertex": [x, y], "b": [x, y]}`.
    Angle {
        /// A point on the first ray.
        a: Point,
        /// Where the rays meet.
        vertex: Point,
        /// A point on the second ray.
        b: Point,
    },
    /// A box, measured by its sides and its area: `{"kind": "box", "box": [x1, y1, x2, y2]}`.
    Box {
        /// The box.
        rect: Rect,
    },
}

/// A second layout the view compares the first against: a later or earlier revision, named as the
/// first is, by a path and by what it held.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Against {
    /// Where to find it; a relative path is read against the document's folder.
    pub path: String,
    /// What it held when the view was taken.
    pub source: SourceFingerprint,
    /// How the two are shown.
    pub show: Show,
}

/// How a view of two layouts shows them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Show {
    /// Both at once: the layout dimmed, and over it what only the first covers in
    /// [`FIRST_ONLY`](crate::style::FIRST_ONLY) and what only the second covers in
    /// [`SECOND_ONLY`](crate::style::SECOND_ONLY), so a reader sees what was removed and what was
    /// added without turning from one layout to the other. Not written, so a document showing it
    /// reads in a build from before it existed.
    #[default]
    Both,
    /// One layout at a time, in its own colours, with the difference outlined in
    /// [`FINDING`](crate::style::FINDING).
    One,
}

impl Show {
    fn is_both(&self) -> bool {
        *self == Show::Both
    }
}

/// One placement on the way down from the view's cell to the cell looked into, named the way a
/// document can name it: the cell placed, where and how it sits in the cell above (the view's
/// cell for the first step, the step before's cell for the others), and which copy of the
/// placement's repetition. It is a [`PathStep`] without the cell ids, which belong to one index;
/// [`Index::context_path`] finds the steps again in an index.
#[derive(Clone, Debug, PartialEq)]
pub struct ContextStep {
    /// The cell placed, by name.
    pub cell: String,
    /// Where and how it sits in the cell above, before the repetition moves it.
    pub placement: Placement,
    /// Which copy of the repetition, if the placement has one.
    pub copy: RepCopy,
}

/// One view of one file, and of the layout it is compared against when there is one.
#[derive(Clone, Debug, PartialEq)]
pub struct View {
    /// The file as it was opened: a path to find it by, and what it held.
    pub path: String,
    /// What the file held when the view was taken.
    pub source: SourceFingerprint,
    /// The top cell shown, by name; `None` is the file's own top.
    pub cell: Option<String>,
    /// The placements from the top cell down to the cell looked into, which is drawn in full
    /// while the rest of the top is drawn dimmed around it; empty when nothing is looked into.
    /// The window and the rulers stay in the top's coordinates.
    pub context: Vec<ContextStep>,
    /// What must be visible, in database units.
    pub window: Rect,
    /// How deep the hierarchy is opened.
    pub depth: Depth,
    /// The cells not drawn, by name, sorted and each once: neither a placement of one nor
    /// anything below it is drawn.
    pub hidden_cells: Vec<String>,
    /// The layers that differ from their defaults, sorted by layer and datatype.
    pub layers: Vec<LayerView>,
    /// The grid shown and snapped to, if there is one.
    pub grid: Option<Grid>,
    /// The rulers, in the order they were drawn.
    pub rulers: Vec<Measure>,
    /// The layout the file is compared against, whose difference from it is drawn over the view.
    pub against: Option<Against>,
    /// The layer properties file the layers are drawn from, under what `layers` lists.
    pub layer_file: Option<LayerFile>,
}

/// Why a view document or a list of views could not be read or written.
#[derive(Debug)]
pub struct ViewError {
    code: ErrorCode,
    message: String,
}

impl ViewError {
    fn invalid(message: impl fmt::Display) -> ViewError {
        ViewError {
            code: ErrorCode::InvalidInput,
            message: message.to_string(),
        }
    }

    fn io(path: &Path, e: &std::io::Error) -> ViewError {
        ViewError {
            code: ErrorCode::Io,
            message: format!("{}: {e}", path.display()),
        }
    }

    fn argument(message: impl fmt::Display) -> ViewError {
        ViewError {
            code: ErrorCode::InvalidArgument,
            message: message.to_string(),
        }
    }

    /// The same failure with the file it was read from in front of its message.
    fn at(self, path: &Path) -> ViewError {
        ViewError {
            message: format!("{}: {}", path.display(), self.message),
            ..self
        }
    }

    /// The machine code of the failure: `invalid_input` for a document that is not one this build
    /// reads, `invalid_argument` for a name or a note that cannot be listed, `io` for a file that
    /// could not be read or written.
    pub fn code(&self) -> ErrorCode {
        self.code
    }
}

impl fmt::Display for ViewError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for ViewError {}

impl View {
    /// A view of `window` on the file `index` describes, found at `path`: its top, every level,
    /// nothing restyled, no rulers.
    pub fn of_index(index: &Index, path: &str, window: Rect) -> View {
        View {
            path: path.to_owned(),
            source: index.source_fingerprint(),
            cell: None,
            context: Vec::new(),
            window,
            depth: Depth::All,
            hidden_cells: Vec::new(),
            layers: Vec::new(),
            grid: None,
            rulers: Vec::new(),
            against: None,
            layer_file: None,
        }
    }

    /// A view of `window` on the file at `path` holding `hash`, for the tests: as
    /// [`View::of_index`] makes one, without an index.
    #[cfg(test)]
    fn of_index_parts(path: &str, hash: [u8; 16], window: Rect) -> View {
        View {
            path: path.to_owned(),
            source: SourceFingerprint { length: 1, hash },
            cell: None,
            context: Vec::new(),
            window,
            depth: Depth::All,
            hidden_cells: Vec::new(),
            layers: Vec::new(),
            grid: None,
            rulers: Vec::new(),
            against: None,
            layer_file: None,
        }
    }

    /// Reads a document, refusing an unknown field, a newer version, a box with no area and a
    /// list of views, which is said to be one.
    pub fn from_json(text: &str) -> Result<View, ViewError> {
        let value: serde_json::Value = serde_json::from_str(text).map_err(ViewError::invalid)?;
        if value.get(LIST_KEY).is_some() {
            return Err(ViewError::invalid(
                "this is a list of views, not a view document; open it as a list (`--views`)",
            ));
        }
        let doc: Doc = serde_json::from_value(value).map_err(ViewError::invalid)?;
        View::try_from(doc).map_err(ViewError::invalid)
    }

    /// The version it is written as: the oldest that holds every field it has, 2 with a layer
    /// file, a context, a hidden cell or a grid, and 1 with none of them.
    pub fn version(&self) -> u32 {
        if self.layer_file.is_some()
            || !self.context.is_empty()
            || !self.hidden_cells.is_empty()
            || self.grid.is_some()
        {
            VIEW_VERSION
        } else {
            VIEW_VERSION_FIRST
        }
    }

    /// The document, pretty-printed with its fields in the schema's order and a final newline,
    /// so the same view is always the same bytes.
    pub fn to_json(&self) -> String {
        let mut s =
            serde_json::to_string_pretty(&Doc::from(self)).expect("a view always serialises");
        s.push('\n');
        s
    }

    /// Reads the view at `path`, with its relative paths read against the document's folder, so
    /// they name files that can be opened from anywhere. Refuses what [`View::from_json`] refuses,
    /// a list of views among it, with the file named.
    pub fn read(path: &Path) -> Result<View, ViewError> {
        let text = fs::read_to_string(path).map_err(|e| ViewError::io(path, &e))?;
        let mut view = View::from_json(&text).map_err(|e| e.at(path))?;
        view.rebase(&from_folder(&real_folder(path)?));
        Ok(view)
    }

    /// Writes the view to `path` as [`ViewList::write`] writes a list: through a temporary file
    /// renamed into place, with a file under the document's folder named relative to it and one
    /// elsewhere by its full path, so a folder of layouts and their views moves whole.
    pub fn write(&self, path: &Path) -> Result<(), ViewError> {
        let real = writable(path, Kind::View)?;
        let dir = folder_of(&real)?;
        let mut view = self.clone();
        view.rebase(&relative_to(&dir));
        write_whole(&real, &dir, &view.to_json())
    }

    /// Every file path, the first layout's, the second's and the layer file's, put through `to`.
    fn rebase(&mut self, to: &impl Fn(&str) -> String) {
        self.path = to(&self.path);
        if let Some(a) = self.against.as_mut() {
            a.path = to(&a.path);
        }
        if let Some(f) = self.layer_file.as_mut() {
            f.path = to(&f.path);
        }
    }
}

impl ContextStep {
    /// The steps of `path`, a chain of placements an index handed out (a pick's, say), named as a
    /// document names them.
    pub fn of_path(index: &Index, path: &[PathStep]) -> Result<Vec<ContextStep>, IndexError> {
        path.iter()
            .map(|s| {
                Ok(ContextStep {
                    cell: index.cell(s.cell)?.name.to_owned(),
                    placement: s.placement,
                    copy: s.copy,
                })
            })
            .collect()
    }
}

impl Index {
    /// The placements `steps` name, found again in this index below `top`: each step's cell
    /// placed in the cell above it with that placement and that copy, with the transform from
    /// the cell to `top`'s coordinates. Refused, naming the step, when a cell is not in the file
    /// or the cell above has no such placement of it, which is a view of another revision or a
    /// document edited by hand.
    pub fn context_path(
        &self,
        top: CellId,
        steps: &[ContextStep],
    ) -> Result<Vec<PathStep>, ViewError> {
        let from_index = |e: IndexError| ViewError {
            code: e.code(),
            message: e.to_string(),
        };
        let mut out: Vec<PathStep> = Vec::with_capacity(steps.len());
        let mut parent = top;
        let mut transform = Transform::IDENTITY;
        for (i, step) in steps.iter().enumerate() {
            let cell = self
                .cell_by_name(&step.cell)
                .ok_or_else(|| from_index(IndexError::UnknownCell(step.cell.clone())))?;
            let mut found = None;
            self.instances(parent, &mut |inst| {
                if inst.child == cell
                    && inst.placement == step.placement
                    && let Some(off) = copy_offset(inst.rep.as_ref(), step.copy)
                {
                    found = Some(off);
                    return Control::Stop;
                }
                Control::Continue
            })
            .map_err(from_index)?;
            let Some(off) = found else {
                let above = self.cell(parent).map_err(from_index)?.name.to_owned();
                return Err(ViewError::invalid(format!(
                    "context step {} looks into a placement of {} at ({}, {}) that {above} does \
                     not hold",
                    i + 1,
                    step.cell,
                    step.placement.at.x,
                    step.placement.at.y
                )));
            };
            transform = step.placement.transform(off).then(&transform);
            out.push(PathStep {
                parent,
                cell,
                placement: step.placement,
                copy: step.copy,
                transform,
            });
            parent = cell;
        }
        Ok(out)
    }
}

/// The places a client has been, newest last, and those it stepped back from, as view documents.
///
/// A client hands over the view it is leaving each time it moves somewhere new
/// ([`ViewHistory::visit`]) and the view it is on when it steps ([`ViewHistory::back`],
/// [`ViewHistory::forward`]), and is handed the view to show. Nothing is rebuilt from a camera on
/// the way: the document left is the document given back, so back then forward returns the view
/// it started on, byte for byte.
#[derive(Clone, Debug, Default)]
pub struct ViewHistory {
    back: Vec<View>,
    forward: Vec<View>,
}

impl ViewHistory {
    /// The most views kept behind; past it the oldest is let go.
    pub const LIMIT: usize = 256;

    /// Moving somewhere new from `left`: it is the newest place behind, and the places stepped
    /// back from are let go. A view equal to the newest place behind is not kept twice.
    pub fn visit(&mut self, left: View) {
        self.forward.clear();
        if self.back.last() != Some(&left) {
            self.back.push(left);
        }
        if self.back.len() > Self::LIMIT {
            self.back.remove(0);
        }
    }

    /// A step back from `current`: the newest place behind, with `current` kept to step forward
    /// to. `None`, keeping nothing, when there is nowhere behind.
    pub fn back(&mut self, current: View) -> Option<View> {
        let to = self.back.pop()?;
        self.forward.push(current);
        Some(to)
    }

    /// A step forward from `current`, undoing the last step back. `None`, keeping nothing, when
    /// no step back is left to undo.
    pub fn forward(&mut self, current: View) -> Option<View> {
        let to = self.forward.pop()?;
        self.back.push(current);
        Some(to)
    }

    /// How many steps back there are.
    pub fn behind(&self) -> usize {
        self.back.len()
    }

    /// How many steps forward there are.
    pub fn ahead(&self) -> usize {
        self.forward.len()
    }
}

/// The version of the document [`ViewList`] reads and writes.
pub const VIEWS_VERSION: u32 = 1;

/// The field that makes a document a view, and the one that makes it a list of views: each reader
/// looks for the other's, so neither document is mistaken for the other.
const VIEW_KEY: &str = "rectilis_view";
const LIST_KEY: &str = "rectilis_views";

/// One place in a list: a view, the short name it is listed by, and a line of note.
#[derive(Clone, Debug, PartialEq)]
pub struct ViewEntry {
    /// What the place is called: one line, not empty. Names need not differ.
    pub name: String,
    /// One line about it, if any.
    pub note: Option<String>,
    /// The place.
    pub view: View,
}

/// An ordered list of views: a reviewer's bookmarks, or a review handed to someone else. Which
/// entry a reader has reached is the reader's, as the size of its window is, so it is not written:
/// the same list is the same bytes wherever the reader stands in it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ViewList {
    /// The places, in the order they are walked.
    pub entries: Vec<ViewEntry>,
}

impl ViewList {
    /// Reads a list, refusing what [`View::from_json`] refuses in any entry (naming the entry), an
    /// unknown field, a newer version, a name that is empty or more than one line, a note of more
    /// than one line, and a single view document, which is said to be one.
    pub fn from_json(text: &str) -> Result<ViewList, ViewError> {
        let value: serde_json::Value = serde_json::from_str(text).map_err(ViewError::invalid)?;
        if value.get(VIEW_KEY).is_some() {
            return Err(ViewError::invalid(
                "this is a view document, not a list of views; open it as a view (`--view`)",
            ));
        }
        let doc: ListDoc = serde_json::from_value(value).map_err(ViewError::invalid)?;
        if doc.rectilis_views != VIEWS_VERSION {
            return Err(ViewError::invalid(format!(
                "list of views version {} is not {VIEWS_VERSION}, the version this build reads",
                doc.rectilis_views
            )));
        }
        let mut entries = Vec::with_capacity(doc.views.len());
        for (i, e) in doc.views.into_iter().enumerate() {
            let entry = (|| {
                let view = View::try_from(e.view)?;
                ViewEntry::checked(e.name, e.note, view)
            })()
            .map_err(|why| ViewError::invalid(format!("view {} of the list: {why}", i + 1)))?;
            entries.push(entry);
        }
        Ok(ViewList { entries })
    }

    /// The list, pretty-printed with every view in its own document's order and a final newline.
    pub fn to_json(&self) -> String {
        let doc = ListDoc {
            rectilis_views: VIEWS_VERSION,
            views: self
                .entries
                .iter()
                .map(|e| EntryDoc {
                    name: e.name.clone(),
                    note: e.note.clone(),
                    view: Doc::from(&e.view),
                })
                .collect(),
        };
        let mut s = serde_json::to_string_pretty(&doc).expect("a list always serialises");
        s.push('\n');
        s
    }

    /// Reads the list at `path`, with every relative path in it read against the list's folder,
    /// so the entries name files that can be opened from anywhere. The folder is the one the list
    /// is in, a link to it followed.
    pub fn read(path: &Path) -> Result<ViewList, ViewError> {
        let text = fs::read_to_string(path).map_err(|e| ViewError::io(path, &e))?;
        let mut list = ViewList::from_json(&text).map_err(|e| e.at(path))?;
        list.rebase(&from_folder(&real_folder(path)?));
        Ok(list)
    }

    /// Writes the list to `path`, through a temporary file renamed into place, with every file
    /// under the list's folder named relative to it: a folder of layouts and their list can be
    /// moved or shared whole. A file elsewhere is named by its full path. A link at `path` is
    /// followed, and the list it names is the one written.
    pub fn write(&self, path: &Path) -> Result<(), ViewError> {
        let real = writable(path, Kind::ViewList)?;
        let dir = folder_of(&real)?;
        let mut list = self.clone();
        list.rebase(&relative_to(&dir));
        write_whole(&real, &dir, &list.to_json())
    }

    /// Adds the entry `entry` makes, given its number from 1, to the end of the list at `path`,
    /// making the list when there is none, and gives the entry's number. The entries already
    /// there are written back as they were read, so adding to a list from another folder, or
    /// while a layout it names is away, changes no other entry.
    ///
    /// A link at `path` is followed to the list it names. Writers that add to one list at once,
    /// by any of its names, each wait for the one before, so no entry is lost: they hold a lock
    /// on `.<list name>.lock` beside the list, which is never deleted, since a writer that
    /// deleted it would let the next two lock different files of the same name. A file at `path`
    /// that is not a list is left as it is.
    pub fn append(path: &Path, entry: impl FnOnce(usize) -> ViewEntry) -> Result<usize, ViewError> {
        let real = writable(path, Kind::ViewList)?;
        let dir = folder_of(&real)?;
        locked(&real, || {
            let mut list = match fs::read_to_string(&real) {
                Ok(text) => ViewList::from_json(&text).map_err(|e| e.at(path))?,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => ViewList::default(),
                Err(e) => return Err(ViewError::io(path, &e)),
            };
            let n = list.entries.len() + 1;
            let mut added = entry(n);
            added.view.rebase(&relative_to(&dir));
            list.entries.push(added);
            write_whole(&real, &dir, &list.to_json())?;
            Ok(n)
        })
    }

    /// Writes `self` to `path` as [`ViewList::write`] does, under the lock [`ViewList::append`]
    /// takes, unless the file has changed since `base` was read from it: what a reader who opened
    /// the list, changed it and saved it needs, while `rectilis view --add` may be adding to the
    /// same file. `base` is the list as read from `path` (`None` when it was not read from it).
    ///
    /// When the file holds `base`, or there is no file, `self` is written. When it holds `base`
    /// and entries after it, which is what adding to it does, those entries are written after
    /// `self`'s, so none is lost. Anything else - an entry of `base` changed, moved or deleted
    /// there, or a list at a path that was not read - writes nothing and gives the list the
    /// file holds, for the reader to look at, or to save over by passing it as `base`.
    pub fn save(&self, path: &Path, base: Option<&ViewList>) -> Result<Saved, ViewError> {
        let real = writable(path, Kind::ViewList)?;
        let dir = folder_of(&real)?;
        locked(&real, || {
            let mut list = self.clone();
            let mut added_elsewhere = 0;
            match fs::read_to_string(&real) {
                Ok(text) => {
                    let mut there = ViewList::from_json(&text).map_err(|e| e.at(path))?;
                    there.rebase(&from_folder(&dir));
                    let read = match base {
                        Some(b) if there.entries.starts_with(&b.entries) => b.entries.len(),
                        None if there.entries.is_empty() => 0,
                        _ => return Ok(Saved::Changed(there)),
                    };
                    let more = &there.entries[read..];
                    added_elsewhere = more.len();
                    list.entries.extend_from_slice(more);
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(ViewError::io(path, &e)),
            }
            let mut written = list;
            written.rebase(&relative_to(&dir));
            let text = written.to_json();
            write_whole(&real, &dir, &text)?;
            written.rebase(&from_folder(&dir));
            Ok(Saved::Written {
                now: written,
                added_elsewhere,
            })
        })
    }

    /// Every entry's file paths put through `to`.
    fn rebase(&mut self, to: &impl Fn(&str) -> String) {
        for e in &mut self.entries {
            e.view.rebase(to);
        }
    }

    /// Adds `view` to the end of the list at `path` as [`ViewList::append`] does, named `name` or,
    /// with none, `view N` after its number, which is how `rectilis view --add` names an entry it
    /// was given no name for. The entry's number from 1 and its name; a name or a note that is not
    /// one line is `invalid_argument`, and the list is not touched.
    pub fn add(
        path: &Path,
        view: View,
        name: Option<String>,
        note: Option<String>,
    ) -> Result<(usize, String), ViewError> {
        let given = name.is_some();
        let mut entry = ViewEntry::checked(name.unwrap_or_else(|| "view".to_owned()), note, view)
            .map_err(ViewError::argument)?;
        let mut named = String::new();
        let n = ViewList::append(path, |n| {
            if !given {
                entry.name = format!("view {n}");
            }
            named.clone_from(&entry.name);
            entry
        })?;
        Ok((n, named))
    }
}

/// What [`ViewList::save`] did.
#[derive(Clone, Debug, PartialEq)]
pub enum Saved {
    /// The list was written.
    Written {
        /// What the file holds now, as [`ViewList::read`] gives it.
        now: ViewList,
        /// How many entries were added to the file after `base` was read from it, and were
        /// written after the list's own.
        added_elsewhere: usize,
    },
    /// The file changed in another way since `base` was read, or holds a list that was not
    /// read, and nothing was written: the list it holds, as [`ViewList::read`] gives it.
    Changed(ViewList),
}

impl ViewEntry {
    /// An entry, or why its name or note cannot be listed. A NUL is refused as well as a line
    /// break, because a C string ends at one and the C surface could not hand the entry back.
    pub fn checked(name: String, note: Option<String>, view: View) -> Result<ViewEntry, String> {
        let one_line = |t: &str| !t.contains(['\n', '\r']);
        if name.trim().is_empty() || !one_line(&name) {
            return Err(format!("the name {name:?} is not one line of text"));
        }
        if let Some(n) = note.as_deref().filter(|n| !one_line(n)) {
            return Err(format!("the note {n:?} is not one line of text"));
        }
        for (what, text) in [("name", Some(&name)), ("note", note.as_ref())] {
            if let Some(t) = text.filter(|t| t.contains('\0')) {
                return Err(format!(
                    "the {what} {t:?} holds a NUL, where a C string ends, so C could not read it \
                     back"
                ));
            }
        }
        Ok(ViewEntry { name, note, view })
    }
}

/// Runs `body` holding the lock on `.<name>.lock` beside the list at `real`.
fn locked<T>(real: &Path, body: impl FnOnce() -> Result<T, ViewError>) -> Result<T, ViewError> {
    let name = real
        .file_name()
        .ok_or_else(|| ViewError::invalid(format!("{} is not a file path", real.display())))?;
    let mut lock_name = std::ffi::OsString::from(".");
    lock_name.push(name);
    lock_name.push(".lock");
    let lock_path = real.with_file_name(lock_name);
    let lock = fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(&lock_path)
        .map_err(|e| ViewError::io(&lock_path, &e))?;
    lock.lock().map_err(|e| ViewError::io(&lock_path, &e))?;
    body()
}

/// The file a write to `path` lands on: `path` with every link in it followed, so one list reached
/// by two names is read, locked and written as one. A file that is not there yet, at the end of
/// a link or not, is its folder's full path and its name. A path written to as it is
/// ([`written_in_place`]), such as `/dev/stdout`, is `path`.
pub fn real_file(path: &Path) -> Result<PathBuf, ViewError> {
    if written_in_place(path) {
        return Ok(path.to_path_buf());
    }
    if let Ok(real) = fs::canonicalize(path) {
        return Ok(real);
    }
    let end = link_end(path);
    let name = end
        .file_name()
        .ok_or_else(|| ViewError::invalid(format!("{} is not a file path", path.display())))?;
    Ok(folder_of(&end)?.join(name))
}

/// The file a document of `kind` is written to at `path` ([`real_file`]), or why a file there that
/// holds something else is not written over, as `invalid_argument` ([`refuse_other_kind`]).
fn writable(path: &Path, kind: Kind) -> Result<PathBuf, ViewError> {
    let real = real_file(path)?;
    refuse_other_kind(&real, kind).map_err(ViewError::argument)?;
    Ok(real)
}

/// The folder the relative paths of the document at `path` are read against: the one the file
/// is in, a link to it followed.
fn real_folder(path: &Path) -> Result<PathBuf, ViewError> {
    folder_of(&real_file(path)?)
}

/// A path as a document in `dir` names it, read back to one that opens from anywhere.
fn from_folder(dir: &Path) -> impl Fn(&str) -> String + '_ {
    move |p| portable_path(&dir.join(p))
}

/// The folder a document at `path` is written in, as its full path.
fn folder_of(path: &Path) -> Result<PathBuf, ViewError> {
    let dir = parent(path);
    fs::canonicalize(dir).map_err(|e| ViewError::io(dir, &e))
}

/// A file path as a document in `dir` writes it: relative to `dir` when the file is under it, and
/// its full path otherwise. A path read from a document in `dir` is `dir` and the text it held,
/// and is written as that text again, `..` and all, so a list that names `../x.gds` still does
/// after it is saved, whether or not the file is there.
fn relative_to(dir: &Path) -> impl Fn(&str) -> String + '_ {
    move |p| {
        let file = Path::new(p);
        if let Ok(held) = file.strip_prefix(dir) {
            return portable_path(held);
        }
        let file = fs::canonicalize(file).unwrap_or_else(|_| file.to_path_buf());
        portable_path(file.strip_prefix(dir).unwrap_or(&file))
    }
}

/// Writes `text` to `path` as the output `kind`, replacing a link at `path` rather than writing
/// through it: a file the call makes new, unlike a document it keeps, is never written into a
/// file the caller did not name. It goes through a temporary file renamed into place, so a reader
/// never sees half of it; a pipe or a device is written to as it is ([`written_in_place`]). A
/// file at `path` that holds something other than `kind` is refused as `invalid_argument`
/// ([`refuse_other_kind`]).
pub fn replace_file(path: &Path, text: &str, kind: Kind) -> Result<(), ViewError> {
    refuse_other_kind(path, kind).map_err(ViewError::argument)?;
    write_whole(path, &folder_of(path)?, text)
}

/// Writes `text` to the file `path`, in the folder `dir`, through a temporary file renamed into
/// place, or as it is when it is a pipe or a device ([`written_in_place`]).
fn write_whole(path: &Path, dir: &Path, text: &str) -> Result<(), ViewError> {
    if written_in_place(path) {
        return open_in_place(path)
            .and_then(|mut file| std::io::Write::write_all(&mut file, text.as_bytes()))
            .map_err(|e| ViewError::io(path, &e));
    }
    let name = path
        .file_name()
        .ok_or_else(|| ViewError::invalid(format!("{} is not a file path", path.display())))?;
    let mut tmp = std::ffi::OsString::from(".");
    tmp.push(name);
    tmp.push(format!(
        ".{}.{}.tmp",
        std::process::id(),
        crate::store::random_u32()
    ));
    let tmp: PathBuf = dir.join(tmp);
    let written = fs::write(&tmp, text).and_then(|()| fs::rename(&tmp, path));
    if let Err(e) = written {
        let _ = fs::remove_file(&tmp);
        return Err(ViewError::io(path, &e));
    }
    Ok(())
}

/// The path a view names `file` by before it is written: its full path, so the view opens the
/// same file from any folder, and [`View::write`] and [`ViewList::write`] make it relative to the
/// document when it is under the document's folder.
pub fn full_path(file: &Path) -> String {
    portable_path(&fs::canonicalize(file).unwrap_or_else(|_| file.to_path_buf()))
}

/// `path` as a view document writes it. On Windows the parts are joined with `/` and the `\\?\`
/// prefix that canonicalising adds is dropped, so a relative path written there opens on macOS
/// and Linux; elsewhere a `\\` is part of a file name and the path is kept as it is.
///
/// Every path a view document holds, and every path a client opens from one, has this form, so a
/// test that compares one with a path the operating system gives (`fs::canonicalize`, say) puts
/// that path through this first.
pub fn portable_path(path: &Path) -> String {
    portable_text(&path.display().to_string(), cfg!(windows))
}

/// [`portable_path`] over the text of a path, told whether it is a Windows path rather than taking
/// that from the build, so the Windows form is tested on every system. A verbatim share
/// (`\\?\UNC\server\share`) becomes the share's ordinary name (`//server/share`), not a relative
/// path that starts at a folder named `UNC`.
fn portable_text(text: &str, windows: bool) -> String {
    if !windows {
        return text.to_string();
    }
    let plain = match text.strip_prefix(r"\\?\UNC\") {
        Some(share) => format!(r"\\{share}"),
        None => text.strip_prefix(r"\\?\").unwrap_or(text).to_string(),
    };
    plain.replace('\\', "/")
}

// ---------------------------------------------------------------------------------------
// The wire form. Kept apart from `View` so the document's shape is written down once, here, and
// the engine's types (`Rect`, `LayerKey`) never have to carry serde for it.
// ---------------------------------------------------------------------------------------

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Doc {
    rectilis_view: u32,
    file: FileDoc,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    cell: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    context: Vec<StepDoc>,
    #[serde(rename = "box")]
    window: [i64; 4],
    #[serde(default)]
    depth: Depth,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    hidden_cells: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    layers: Vec<LayerDoc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    grid: Option<GridDoc>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    rulers: Vec<MeasureDoc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    against: Option<AgainstDoc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    layer_properties: Option<FileDoc>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ListDoc {
    rectilis_views: u32,
    views: Vec<EntryDoc>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct EntryDoc {
    name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    note: Option<String>,
    view: Doc,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct FileDoc {
    path: String,
    length: u64,
    content_hash: String,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct AgainstDoc {
    path: String,
    length: u64,
    content_hash: String,
    #[serde(default, skip_serializing_if = "Show::is_both")]
    show: Show,
}

/// One step of the context: the cell, where it sits and how, each of the last three written only
/// when it is not the plain placement, and the copy of a grid by column and row or of a list of
/// offsets by its offset.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct StepDoc {
    cell: String,
    at: [i64; 2],
    #[serde(default, skip_serializing_if = "is_false")]
    mirror_x: bool,
    #[serde(default, skip_serializing_if = "is_zero")]
    angle: f64,
    #[serde(default = "one", skip_serializing_if = "is_one")]
    magnification: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    copy: Option<[u64; 2]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    offset: Option<[i64; 2]>,
}

fn is_false(b: &bool) -> bool {
    !*b
}

fn is_zero(v: &f64) -> bool {
    *v == 0.0
}

fn one() -> f64 {
    1.0
}

fn is_one(v: &f64) -> bool {
    *v == 1.0
}

fn is_origin(p: &[i64; 2]) -> bool {
    *p == [0, 0]
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct GridDoc {
    step: u64,
    #[serde(default, skip_serializing_if = "is_origin")]
    origin: [i64; 2],
}

impl From<&ContextStep> for StepDoc {
    fn from(c: &ContextStep) -> StepDoc {
        let p = &c.placement;
        StepDoc {
            cell: c.cell.clone(),
            at: [p.at.x, p.at.y],
            mirror_x: p.mirror_x,
            angle: p.angle_deg,
            magnification: p.magnification,
            copy: match c.copy {
                RepCopy::Grid { col, row } => Some([col, row]),
                _ => None,
            },
            offset: match c.copy {
                RepCopy::Listed(o) => Some([o.x, o.y]),
                _ => None,
            },
        }
    }
}

impl TryFrom<StepDoc> for ContextStep {
    type Error = String;

    fn try_from(d: StepDoc) -> Result<ContextStep, String> {
        if d.cell.is_empty() {
            return Err("a context step names no cell".to_owned());
        }
        if !d.angle.is_finite() || !d.magnification.is_finite() || d.magnification <= 0.0 {
            return Err(format!(
                "the context step into {} has an angle of {} and a magnification of {}; both must \
                 be finite and the magnification above 0",
                d.cell, d.angle, d.magnification
            ));
        }
        let copy = match (d.copy, d.offset) {
            (None, None) => RepCopy::Single,
            (Some([col, row]), None) => RepCopy::Grid { col, row },
            (None, Some(o)) => RepCopy::Listed(point_of(o)),
            (Some(_), Some(_)) => {
                return Err(format!(
                    "the context step into {} gives both a grid copy and an offset; a placement \
                     repeats one way",
                    d.cell
                ));
            }
        };
        Ok(ContextStep {
            cell: d.cell,
            placement: Placement {
                at: point_of(d.at),
                mirror_x: d.mirror_x,
                angle_deg: d.angle,
                magnification: d.magnification,
            },
            copy,
        })
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct LayerDoc {
    layer: u64,
    datatype: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    visible: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    colour: Option<String>,
}

/// One ruler as it is written: a distance as the bare array it always was, every other kind as an
/// object tagged by `kind`.
enum MeasureDoc {
    Distance([i64; 4]),
    Tagged(TaggedDoc),
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase", deny_unknown_fields)]
enum TaggedDoc {
    Chain {
        points: Vec<[i64; 2]>,
    },
    Angle {
        a: [i64; 2],
        vertex: [i64; 2],
        b: [i64; 2],
    },
    Box {
        #[serde(rename = "box")]
        rect: [i64; 4],
    },
}

impl Serialize for MeasureDoc {
    fn serialize<S: Serializer>(&self, into: S) -> Result<S::Ok, S::Error> {
        match self {
            MeasureDoc::Distance(v) => v.serialize(into),
            MeasureDoc::Tagged(t) => t.serialize(into),
        }
    }
}

impl<'de> Deserialize<'de> for MeasureDoc {
    fn deserialize<D: Deserializer<'de>>(from: D) -> Result<MeasureDoc, D::Error> {
        struct Either;
        impl<'de> serde::de::Visitor<'de> for Either {
            type Value = MeasureDoc;

            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("a distance `[x1, y1, x2, y2]` or a ruler object with a `kind`")
            }

            fn visit_seq<A: serde::de::SeqAccess<'de>>(
                self,
                seq: A,
            ) -> Result<MeasureDoc, A::Error> {
                <[i64; 4]>::deserialize(serde::de::value::SeqAccessDeserializer::new(seq))
                    .map(MeasureDoc::Distance)
            }

            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                map: A,
            ) -> Result<MeasureDoc, A::Error> {
                TaggedDoc::deserialize(serde::de::value::MapAccessDeserializer::new(map))
                    .map(MeasureDoc::Tagged)
            }
        }
        from.deserialize_any(Either)
    }
}

fn point_of([x, y]: [i64; 2]) -> Point {
    Point { x, y }
}

fn pair_of(p: Point) -> [i64; 2] {
    [p.x, p.y]
}

impl From<&Measure> for MeasureDoc {
    fn from(m: &Measure) -> MeasureDoc {
        match m {
            Measure::Distance { a, b } => MeasureDoc::Distance([a.x, a.y, b.x, b.y]),
            Measure::Chain { points } => MeasureDoc::Tagged(TaggedDoc::Chain {
                points: points.iter().copied().map(pair_of).collect(),
            }),
            Measure::Angle { a, vertex, b } => MeasureDoc::Tagged(TaggedDoc::Angle {
                a: pair_of(*a),
                vertex: pair_of(*vertex),
                b: pair_of(*b),
            }),
            Measure::Box { rect } => MeasureDoc::Tagged(TaggedDoc::Box {
                rect: [rect.min.x, rect.min.y, rect.max.x, rect.max.y],
            }),
        }
    }
}

impl TryFrom<MeasureDoc> for Measure {
    type Error = String;

    fn try_from(d: MeasureDoc) -> Result<Measure, String> {
        Ok(match d {
            MeasureDoc::Distance([x1, y1, x2, y2]) => Measure::Distance {
                a: Point { x: x1, y: y1 },
                b: Point { x: x2, y: y2 },
            },
            MeasureDoc::Tagged(TaggedDoc::Chain { points }) => {
                if points.len() < 2 {
                    return Err(format!(
                        "a chain ruler has {} point{}, and a chain needs two",
                        points.len(),
                        if points.len() == 1 { "" } else { "s" }
                    ));
                }
                Measure::Chain {
                    points: points.into_iter().map(point_of).collect(),
                }
            }
            MeasureDoc::Tagged(TaggedDoc::Angle { a, vertex, b }) => Measure::Angle {
                a: point_of(a),
                vertex: point_of(vertex),
                b: point_of(b),
            },
            MeasureDoc::Tagged(TaggedDoc::Box { rect }) => Measure::Box {
                rect: rect_of(rect),
            },
        })
    }
}

impl Serialize for Depth {
    fn serialize<S: Serializer>(&self, into: S) -> Result<S::Ok, S::Error> {
        match self {
            Depth::All => into.serialize_str("all"),
            Depth::Levels(n) => into.serialize_u32(*n),
        }
    }
}

impl<'de> Deserialize<'de> for Depth {
    fn deserialize<D: Deserializer<'de>>(from: D) -> Result<Depth, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Wire {
            Levels(u32),
            Word(String),
        }
        match Wire::deserialize(from)? {
            Wire::Levels(n) => Ok(Depth::Levels(n)),
            // A number written as a string is refused: the document's spelling is `3`, not `"3"`.
            Wire::Word(w) if w == "all" => Ok(Depth::All),
            Wire::Word(w) => Err(serde::de::Error::custom(format!(
                "depth `{w}` is neither `all` nor a number of levels"
            ))),
        }
    }
}

fn rect_of([x1, y1, x2, y2]: [i64; 4]) -> Rect {
    Rect {
        min: Point {
            x: x1.min(x2),
            y: y1.min(y2),
        },
        max: Point {
            x: x1.max(x2),
            y: y1.max(y2),
        },
    }
}

impl From<&View> for Doc {
    fn from(v: &View) -> Doc {
        let mut hidden_cells = v.hidden_cells.clone();
        hidden_cells.sort();
        hidden_cells.dedup();
        Doc {
            rectilis_view: v.version(),
            file: FileDoc {
                path: v.path.clone(),
                length: v.source.length,
                content_hash: v.source.hash_text(),
            },
            cell: v.cell.clone(),
            context: v.context.iter().map(StepDoc::from).collect(),
            window: [
                v.window.min.x,
                v.window.min.y,
                v.window.max.x,
                v.window.max.y,
            ],
            depth: v.depth,
            hidden_cells,
            layers: {
                let mut layers: Vec<LayerDoc> = v
                    .layers
                    .iter()
                    .map(|l| LayerDoc {
                        layer: l.key.layer,
                        datatype: l.key.datatype,
                        visible: l.visible,
                        colour: l.colour.map(colour_text),
                    })
                    .collect();
                layers.sort_by_key(|l| (l.layer, l.datatype));
                layers
            },
            grid: v.grid.map(|g| GridDoc {
                step: g.step,
                origin: pair_of(g.origin),
            }),
            rulers: v.rulers.iter().map(MeasureDoc::from).collect(),
            against: v.against.as_ref().map(|a| AgainstDoc {
                path: a.path.clone(),
                length: a.source.length,
                content_hash: a.source.hash_text(),
                show: a.show,
            }),
            layer_properties: v.layer_file.as_ref().map(|f| FileDoc {
                path: f.path.clone(),
                length: f.source.length,
                content_hash: f.source.hash_text(),
            }),
        }
    }
}

impl TryFrom<Doc> for View {
    type Error = String;

    fn try_from(d: Doc) -> Result<View, String> {
        if !(VIEW_VERSION_FIRST..=VIEW_VERSION).contains(&d.rectilis_view) {
            return Err(format!(
                "view document version {} is not one this build reads, which are \
                 {VIEW_VERSION_FIRST} to {VIEW_VERSION}",
                d.rectilis_view
            ));
        }
        if d.rectilis_view < VIEW_VERSION {
            let newer = [
                ("context", !d.context.is_empty()),
                ("hidden_cells", !d.hidden_cells.is_empty()),
                ("grid", d.grid.is_some()),
                ("layer_properties", d.layer_properties.is_some()),
            ];
            if let Some((field, _)) = newer.iter().find(|(_, used)| *used) {
                return Err(format!(
                    "`{field}` is a field of view document version {VIEW_VERSION}, and this \
                     document says it is version {}",
                    d.rectilis_view
                ));
            }
        }
        let mut hidden_cells = d.hidden_cells;
        hidden_cells.sort();
        if let Some(w) = hidden_cells.windows(2).find(|w| w[0] == w[1]) {
            return Err(format!("cell {} is hidden twice", w[0]));
        }
        if hidden_cells.iter().any(String::is_empty) {
            return Err("a hidden cell has no name".to_owned());
        }
        let grid = match d.grid {
            Some(GridDoc { step: 0, .. }) => {
                return Err("the grid's step is 0, and a grid needs a step".to_owned());
            }
            Some(g) => Some(Grid {
                step: g.step,
                origin: point_of(g.origin),
            }),
            None => None,
        };
        let window = rect_of(d.window);
        if window.min.x == window.max.x || window.min.y == window.max.y {
            return Err("the view's box has no area".to_owned());
        }
        let mut layers = Vec::with_capacity(d.layers.len());
        for l in d.layers {
            layers.push(LayerView {
                key: LayerKey {
                    layer: l.layer,
                    datatype: l.datatype,
                },
                visible: l.visible,
                colour: l.colour.as_deref().map(parse_colour).transpose()?,
            });
        }
        layers.sort_by_key(|l| l.key);
        if let Some(w) = layers.windows(2).find(|w| w[0].key == w[1].key) {
            return Err(format!(
                "layer {}/{} is listed twice",
                w[0].key.layer, w[0].key.datatype
            ));
        }
        Ok(View {
            path: d.file.path,
            source: SourceFingerprint {
                length: d.file.length,
                hash: crate::hash::parse_hash_text(&d.file.content_hash)?,
            },
            cell: d.cell,
            context: d
                .context
                .into_iter()
                .map(ContextStep::try_from)
                .collect::<Result<_, _>>()?,
            window,
            depth: d.depth,
            hidden_cells,
            layers,
            grid,
            rulers: d
                .rulers
                .into_iter()
                .map(Measure::try_from)
                .collect::<Result<_, _>>()?,
            against: d
                .against
                .map(|a| -> Result<Against, String> {
                    Ok(Against {
                        path: a.path,
                        source: SourceFingerprint {
                            length: a.length,
                            hash: crate::hash::parse_hash_text(&a.content_hash)?,
                        },
                        show: a.show,
                    })
                })
                .transpose()?,
            layer_file: d
                .layer_properties
                .map(|f| -> Result<LayerFile, String> {
                    Ok(LayerFile {
                        path: f.path,
                        source: SourceFingerprint {
                            length: f.length,
                            hash: crate::hash::parse_hash_text(&f.content_hash)?,
                        },
                    })
                })
                .transpose()?,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What `fs::canonicalize` gives on Windows - a verbatim drive path or share - is written as
    /// the drive or share's ordinary name with `/` between the parts; elsewhere a `\` is part of a
    /// file name and nothing changes.
    #[test]
    fn a_windows_path_is_written_with_slashes_and_no_verbatim_prefix() {
        let cases = [
            (
                r"\\?\D:\a\rectilis\target\tmp\.tmpukoULP\boxes_layers.gds",
                "D:/a/rectilis/target/tmp/.tmpukoULP/boxes_layers.gds",
            ),
            (r"D:\a\chip.gds", "D:/a/chip.gds"),
            (r"\\?\UNC\server\share\chip.gds", "//server/share/chip.gds"),
            (r"\\server\share\chip.gds", "//server/share/chip.gds"),
            (r"rev\chip.gds", "rev/chip.gds"),
            ("D:/a/chip.gds", "D:/a/chip.gds"),
        ];
        for (given, written) in cases {
            assert_eq!(portable_text(given, true), written, "{given}");
        }
        assert_eq!(portable_text(r"odd\name.gds", false), r"odd\name.gds");
        assert_eq!(portable_text(r"\\?\D:\x", false), r"\\?\D:\x");
    }

    fn sample() -> View {
        View {
            path: "chip.oas".into(),
            source: SourceFingerprint {
                length: 1234,
                hash: [0xab; 16],
            },
            cell: Some("TOP".into()),
            window: rect_of([-100, -50, 900, 450]),
            depth: Depth::Levels(3),
            context: Vec::new(),
            hidden_cells: Vec::new(),
            grid: None,
            layers: vec![
                LayerView {
                    key: LayerKey {
                        layer: 2,
                        datatype: 0,
                    },
                    visible: Some(false),
                    colour: None,
                },
                LayerView {
                    key: LayerKey {
                        layer: 10,
                        datatype: 5,
                    },
                    visible: None,
                    colour: Some([0x12, 0xab, 0xff]),
                },
            ],
            rulers: vec![Measure::Distance {
                a: Point { x: 0, y: 0 },
                b: Point { x: 300, y: 400 },
            }],
            against: None,
            layer_file: None,
        }
    }

    fn against() -> Against {
        Against {
            path: "chip-rev2.oas".into(),
            source: SourceFingerprint {
                length: 5678,
                hash: [0xcd; 16],
            },
            show: Show::Both,
        }
    }

    /// A view's layer file goes through the document and back, is named relative to the
    /// document's folder like the layout, and is refused once it holds other bytes; the view's
    /// own layers are drawn over what the file gives.
    #[test]
    fn a_layer_file_is_named_by_its_content_and_read_under_the_views_layers() {
        let dir = tempfile::tempdir().unwrap();
        let lyp = dir.path().join("kit.lyp");
        fs::write(
            &lyp,
            "<layer-properties><properties><source>2/0</source><fill-color>#010203</fill-color>\
             <dither-pattern>I3</dither-pattern><visible>false</visible></properties>\
             <properties><source>4/0</source><fill-color>#040404</fill-color></properties>\
             </layer-properties>",
        )
        .unwrap();
        let mut v = sample();
        v.layer_file = Some(LayerFile::of(lyp.to_str().unwrap()).unwrap());
        let doc = dir.path().join("v.json");
        v.write(&doc).unwrap();
        let text = fs::read_to_string(&doc).unwrap();
        assert!(text.contains("\"path\": \"kit.lyp\""), "{text}");
        let back = View::read(&doc).unwrap();
        let file = back.layer_file.clone().unwrap();
        assert_eq!(file.source, v.layer_file.as_ref().unwrap().source);
        let table = file.read().unwrap();
        // 2/0: the view hides it, as the file does, and the file gives its colour and stipple;
        // the view's own colour for a layer wins, which 10/5 shows.
        let user = view_styles(Some(&table), &back.layers);
        let two = LayerKey {
            layer: 2,
            datatype: 0,
        };
        assert_eq!(user.get(two).visible, Some(false));
        assert_eq!(user.get(two).colour, Some([1, 2, 3]));
        assert_eq!(user.get(two).stipple, crate::style::builtin_stipple(3));
        let ten = LayerKey {
            layer: 10,
            datatype: 5,
        };
        assert_eq!(user.get(ten).colour, Some([0x12, 0xab, 0xff]));
        let mut with_colour = back.layers.clone();
        with_colour[0].colour = Some([9, 9, 9]);
        assert_eq!(
            view_styles(Some(&table), &with_colour).get(two).colour,
            Some([9, 9, 9])
        );
        // A changed file is refused, naming it.
        fs::write(&lyp, "<layer-properties/>").unwrap();
        let err = file.read().unwrap_err().to_string();
        assert!(err.contains("not the layer properties file"), "{err}");
    }

    /// A FIFO, a device or an over-size file named as a view's layer file is refused before a byte
    /// is read: hashing first waited for ever on a FIFO and never ended on `/dev/zero`.
    #[test]
    fn a_layer_file_that_is_not_a_small_regular_file_is_refused_before_it_is_read() {
        use std::sync::mpsc;
        use std::time::Duration;
        let dir = tempfile::tempdir().unwrap();
        let big = dir.path().join("big.lyp");
        fs::File::create(&big)
            .unwrap()
            .set_len(layer_file::MAX_BYTES + 1)
            .unwrap();
        let mut named = vec![big.to_str().unwrap().to_owned()];
        #[cfg(unix)]
        {
            let fifo = dir.path().join("pipe.lyp");
            let made = std::process::Command::new("mkfifo")
                .arg(&fifo)
                .status()
                .expect("mkfifo runs");
            assert!(made.success());
            named.push(fifo.to_str().unwrap().to_owned());
            named.push("/dev/zero".to_owned());
        }
        for path in named {
            let (tx, rx) = mpsc::channel();
            let p = path.clone();
            std::thread::spawn(move || {
                let _ = tx.send(LayerFile::of(&p).map(|_| ()).map_err(|e| e.to_string()));
            });
            let got = rx
                .recv_timeout(Duration::from_secs(20))
                .unwrap_or_else(|_| panic!("naming {path} did not return"));
            let err = got.expect_err(&path);
            assert!(
                err.contains("not a regular file") || err.contains("larger than 16 MiB"),
                "{path}: {err}"
            );
        }
    }

    /// A layer file is a field of version 2: a view naming one is written as version 2, and a
    /// version 1 document naming one is refused, since no build that wrote version 1 knew it. A
    /// view without one is still written as version 1, the same bytes as before, and both read.
    #[test]
    fn a_layer_file_makes_the_document_version_2_and_version_1_still_reads() {
        let mut v = sample();
        let one = v.to_json();
        assert!(one.contains("\"rectilis_view\": 1"), "{one}");
        assert_eq!(View::from_json(&one).unwrap(), v);
        v.layer_file = Some(LayerFile {
            path: "kit.lyp".into(),
            source: SourceFingerprint {
                length: 3,
                hash: [2; 16],
            },
        });
        let two = v.to_json();
        assert!(two.contains("\"rectilis_view\": 2"), "{two}");
        assert_eq!(View::from_json(&two).unwrap(), v);
        let e = View::from_json(&two.replace("\"rectilis_view\": 2", "\"rectilis_view\": 1"))
            .unwrap_err()
            .to_string();
        assert!(
            e.contains("layer_properties") && e.contains("version 2"),
            "{e}"
        );
        let e = View::from_json(&two.replace("\"rectilis_view\": 2", "\"rectilis_view\": 3"))
            .unwrap_err()
            .to_string();
        assert!(e.contains("version 3"), "{e}");
    }

    #[test]
    fn a_second_file_round_trips_and_is_written_last() {
        let mut v = sample();
        v.against = Some(against());
        let text = v.to_json();
        let back = View::from_json(&text).unwrap();
        assert_eq!(back, v);
        assert_eq!(back.to_json(), text);
        assert!(
            text.ends_with(
                r#"  "against": {
    "path": "chip-rev2.oas",
    "length": 5678,
    "content_hash": "xxh3-128-chunked:cdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcd"
  }
}
"#
            ),
            "{text}"
        );
    }

    /// A document written before the second file existed reads exactly as it did, and a view
    /// with no second file writes exactly those bytes.
    #[test]
    fn a_document_without_a_second_file_reads_as_before() {
        let v = View::from_json(
            r#"{"rectilis_view":1,"file":{"path":"a.gds","length":1,"content_hash":"xxh3-128-chunked:00000000000000000000000000000000"},"box":[0,0,1,1]}"#,
        )
        .unwrap();
        assert_eq!(v.against, None);
        assert!(!v.to_json().contains("against"));
        let e = refused(&format!(
            r#"{{"rectilis_view":1,{FILE},"box":[0,0,1,1],"against":{{"path":"b","length":1}}}}"#
        ));
        assert!(e.contains("content_hash"), "{e}");
    }

    /// Both at once is how two layouts are shown unless the view says otherwise, and it is not
    /// written, so every document a build from before it wrote or reads is still the same bytes.
    /// One at a time is written, and read back.
    #[test]
    fn how_two_layouts_are_shown_is_written_only_when_it_is_one_at_a_time() {
        let mut v = sample();
        v.against = Some(against());
        assert!(!v.to_json().contains("show"));
        v.against.as_mut().unwrap().show = Show::One;
        let text = v.to_json();
        assert!(text.contains(r#""show": "one""#), "{text}");
        assert_eq!(View::from_json(&text).unwrap(), v);
        let e = refused(&format!(
            r#"{{"rectilis_view":1,{FILE},"box":[0,0,1,1],"against":{{"path":"b","length":1,"content_hash":"xxh3-128-chunked:00000000000000000000000000000000","show":"sideways"}}}}"#
        ));
        assert!(e.contains("sideways"), "{e}");
    }

    #[test]
    fn round_trips_to_the_same_bytes() {
        let v = sample();
        let text = v.to_json();
        let back = View::from_json(&text).unwrap();
        assert_eq!(back, v);
        assert_eq!(back.to_json(), text);
    }

    #[test]
    fn writes_the_schema_shape() {
        let text = sample().to_json();
        let expected = r##"{
  "rectilis_view": 1,
  "file": {
    "path": "chip.oas",
    "length": 1234,
    "content_hash": "xxh3-128-chunked:abababababababababababababababab"
  },
  "cell": "TOP",
  "box": [
    -100,
    -50,
    900,
    450
  ],
  "depth": 3,
  "layers": [
    {
      "layer": 2,
      "datatype": 0,
      "visible": false
    },
    {
      "layer": 10,
      "datatype": 5,
      "colour": "#12abff"
    }
  ],
  "rulers": [
    [
      0,
      0,
      300,
      400
    ]
  ]
}
"##;
        assert_eq!(text, expected);
    }

    #[test]
    fn every_kind_of_ruler_round_trips_and_a_distance_keeps_its_old_spelling() {
        let mut v = sample();
        v.rulers = vec![
            Measure::Distance {
                a: Point { x: 0, y: 0 },
                b: Point { x: 3, y: 4 },
            },
            Measure::Chain {
                points: vec![
                    Point { x: 0, y: 0 },
                    Point { x: 10, y: 0 },
                    Point { x: 10, y: 5 },
                ],
            },
            Measure::Angle {
                a: Point { x: 10, y: 0 },
                vertex: Point { x: 0, y: 0 },
                b: Point { x: 0, y: 10 },
            },
            Measure::Box {
                rect: rect_of([0, 0, 20, 30]),
            },
        ];
        let text = v.to_json();
        assert!(text.contains("\"rulers\": [\n    [\n      0,"), "{text}");
        assert!(text.contains("\"kind\": \"chain\""), "{text}");
        assert!(text.contains("\"kind\": \"angle\""), "{text}");
        assert!(text.contains("\"kind\": \"box\""), "{text}");
        assert_eq!(View::from_json(&text).unwrap(), v);
    }

    #[test]
    fn a_ruler_that_is_no_kind_this_build_knows_is_refused() {
        let doc = |rulers: &str| {
            format!(
                r#"{{"rectilis_view":1,"file":{{"path":"a.gds","length":1,"content_hash":"xxh3-128-chunked:00000000000000000000000000000000"}},"box":[0,0,1,1],"rulers":{rulers}}}"#
            )
        };
        let old = View::from_json(&doc("[[1,2,3,4]]")).unwrap();
        assert_eq!(
            old.rulers,
            vec![Measure::Distance {
                a: Point { x: 1, y: 2 },
                b: Point { x: 3, y: 4 }
            }]
        );
        for (bad, why) in [
            (r#"[{"kind":"radius","r":3}]"#, "radius"),
            (
                r#"[{"kind":"chain","points":[[0,0]]}]"#,
                "a chain needs two",
            ),
            (
                r##"[{"kind":"box","box":[0,0,1,1],"colour":"#fff"}]"##,
                "colour",
            ),
            ("[[1,2,3]]", "4"),
        ] {
            let e = View::from_json(&doc(bad)).unwrap_err().to_string();
            assert!(e.contains(why), "{bad}: {e}");
        }
    }

    #[test]
    fn the_least_document_is_a_file_and_a_box() {
        let v = View::from_json(
            r#"{"rectilis_view":1,"file":{"path":"a.gds","length":1,"content_hash":"xxh3-128-chunked:00000000000000000000000000000000"},"box":[0,0,1,1]}"#,
        )
        .unwrap();
        assert_eq!(v.depth, Depth::All);
        assert!(v.cell.is_none() && v.layers.is_empty() && v.rulers.is_empty());
    }

    #[test]
    fn a_box_is_normalised_whichever_corners_are_given() {
        let mut a = sample();
        a.window = rect_of([900, 450, -100, -50]);
        assert_eq!(a.window, sample().window);
    }

    fn refused(text: &str) -> String {
        View::from_json(text).unwrap_err().to_string()
    }

    const FILE: &str = r#""file":{"path":"a","length":1,"content_hash":"xxh3-128-chunked:00000000000000000000000000000000"}"#;

    #[test]
    fn refuses_what_it_does_not_know() {
        let e = refused(&format!(
            r#"{{"rectilis_view":1,{FILE},"box":[0,0,1,1],"depht":2}}"#
        ));
        assert!(e.contains("depht"), "{e}");
        let e = refused(&format!(r#"{{"rectilis_view":3,{FILE},"box":[0,0,1,1]}}"#));
        assert!(e.contains("version 3"), "{e}");
        let e = refused(&format!(r#"{{"rectilis_view":1,{FILE},"box":[0,0,0,5]}}"#));
        assert!(e.contains("no area"), "{e}");
        let e = refused(&format!(
            r#"{{"rectilis_view":1,{FILE},"box":[0,0,1,1],"depth":"deep"}}"#
        ));
        assert!(e.contains("deep"), "{e}");
        let e = refused(&format!(
            r#"{{"rectilis_view":1,{FILE},"box":[0,0,1,1],"layers":[{{"layer":1,"datatype":0}},{{"layer":1,"datatype":0}}]}}"#
        ));
        assert!(e.contains("twice"), "{e}");
        let e = refused(&format!(
            r#"{{"rectilis_view":1,{FILE},"box":[0,0,1,1],"layers":[{{"layer":1,"datatype":0,"colour":"red"}}]}}"#
        ));
        assert!(e.contains("rrggbb"), "{e}");
        let e = refused(
            r#"{"rectilis_view":1,"file":{"path":"a","length":1,"content_hash":"md5:00"},"box":[0,0,1,1]}"#,
        );
        assert!(e.contains("xxh3-128"), "{e}");
    }
}

#[cfg(test)]
mod second_version {
    use super::*;

    fn plain() -> View {
        View::of_index_parts("chip.gds", [0x11; 16], rect_of([0, 0, 100, 100]))
    }

    fn deep() -> View {
        let mut v = plain();
        v.context = vec![
            ContextStep {
                cell: "BLOCK".into(),
                placement: Placement {
                    at: Point::new(10, 20),
                    mirror_x: false,
                    angle_deg: 0.0,
                    magnification: 1.0,
                },
                copy: RepCopy::Grid { col: 2, row: 0 },
            },
            ContextStep {
                cell: "INV".into(),
                placement: Placement {
                    at: Point::new(-5, 7),
                    mirror_x: true,
                    angle_deg: 270.0,
                    magnification: 1.0,
                },
                copy: RepCopy::Single,
            },
        ];
        v.hidden_cells = vec!["FILL".into(), "DECAP".into()];
        v.grid = Some(Grid {
            step: 50,
            origin: Point::new(5, 0),
        });
        v
    }

    /// A view using none of the new fields is version 1, the bytes a build from before writes.
    #[test]
    fn a_view_without_the_new_fields_is_written_as_the_first_version() {
        let text = plain().to_json();
        assert!(text.contains("\"rectilis_view\": 1,"), "{text}");
        for field in ["context", "hidden_cells", "grid"] {
            assert!(!text.contains(field), "{text}");
        }
    }

    /// Each new field alone makes the document version 2, and every field round-trips to the
    /// same bytes, the hidden cells sorted.
    #[test]
    fn the_new_fields_round_trip_as_the_second_version() {
        let v = deep();
        let text = v.to_json();
        assert!(text.contains("\"rectilis_view\": 2,"), "{text}");
        let back = View::from_json(&text).unwrap();
        assert_eq!(back.hidden_cells, ["DECAP", "FILL"]);
        assert_eq!(back.context, v.context);
        assert_eq!(back.grid, v.grid);
        assert_eq!(back.to_json(), text);
        let mut one = plain();
        one.grid = v.grid;
        assert!(one.to_json().contains("\"rectilis_view\": 2,"));
        let mut one = plain();
        one.hidden_cells = vec!["X".into()];
        assert!(one.to_json().contains("\"rectilis_view\": 2,"));
        let mut one = plain();
        one.context = v.context.clone();
        assert!(one.to_json().contains("\"rectilis_view\": 2,"));
    }

    /// A step's plain placement writes only its cell and point, and its copy one way.
    #[test]
    fn a_step_writes_only_what_differs_from_a_plain_placement() {
        let text = deep().to_json();
        assert!(
            text.contains(
                r#"{
      "cell": "BLOCK",
      "at": [
        10,
        20
      ],
      "copy": [
        2,
        0
      ]
    }"#
            ),
            "{text}"
        );
        assert!(text.contains(r#""mirror_x": true"#), "{text}");
        assert!(text.contains(r#""angle": 270.0"#), "{text}");
        assert!(!text.contains("magnification"), "{text}");
    }

    const FILE: &str = r#""file":{"path":"a","length":1,"content_hash":"xxh3-128-chunked:00000000000000000000000000000000"}"#;

    fn refused(text: &str) -> String {
        View::from_json(text).unwrap_err().to_string()
    }

    /// A version 1 document holding a version 2 field is refused by name; a version 2 document
    /// is refused a hidden cell twice, a grid without a step and a step repeated both ways.
    #[test]
    fn what_the_second_version_refuses() {
        let e = refused(&format!(
            r#"{{"rectilis_view":1,{FILE},"box":[0,0,1,1],"hidden_cells":["A"]}}"#
        ));
        assert!(e.contains("hidden_cells") && e.contains("version 2"), "{e}");
        let e = refused(&format!(
            r#"{{"rectilis_view":2,{FILE},"box":[0,0,1,1],"hidden_cells":["A","A"]}}"#
        ));
        assert!(e.contains("twice"), "{e}");
        let e = refused(&format!(
            r#"{{"rectilis_view":2,{FILE},"box":[0,0,1,1],"grid":{{"step":0}}}}"#
        ));
        assert!(e.contains("step"), "{e}");
        let e = refused(&format!(
            r#"{{"rectilis_view":2,{FILE},"box":[0,0,1,1],"context":[{{"cell":"A","at":[0,0],"copy":[0,0],"offset":[0,0]}}]}}"#
        ));
        assert!(e.contains("one way"), "{e}");
        let e = refused(&format!(
            r#"{{"rectilis_view":2,{FILE},"box":[0,0,1,1],"context":[{{"cell":"A","at":[0,0],"magnification":0}}]}}"#
        ));
        assert!(e.contains("magnification"), "{e}");
        // Version 2 reads a document with none of its own fields.
        View::from_json(&format!(r#"{{"rectilis_view":2,{FILE},"box":[0,0,1,1]}}"#)).unwrap();
    }

    /// Back then forward returns the document it started on, byte for byte, and moving
    /// somewhere new lets the steps back go.
    #[test]
    fn back_then_forward_is_the_same_document() {
        let mut history = ViewHistory::default();
        let first = plain();
        let second = deep();
        let mut third = deep();
        third.window = rect_of([5, 5, 10, 10]);
        third.context.pop();
        history.visit(first.clone());
        history.visit(second.clone());
        let on = third.clone();
        let back = history.back(on).unwrap();
        assert_eq!(back.to_json(), second.to_json());
        let forward = history.forward(back).unwrap();
        assert_eq!(forward.to_json(), third.to_json());
        let back = history.back(forward).unwrap();
        let back2 = history.back(back).unwrap();
        assert_eq!(back2.to_json(), first.to_json());
        assert!(history.back(back2.clone()).is_none());
        assert_eq!((history.behind(), history.ahead()), (0, 2));
        history.visit(back2);
        assert_eq!((history.behind(), history.ahead()), (1, 0));
    }

    #[test]
    fn a_grid_snaps_to_its_nearest_point_and_lists_its_lines() {
        let g = Grid {
            step: 10,
            origin: Point::new(3, -2),
        };
        assert_eq!(g.snap(Point::new(7, 2)), Point::new(3, -2));
        assert_eq!(g.snap(Point::new(9, 4)), Point::new(13, 8));
        assert_eq!(g.snap(Point::new(-8, -13)), Point::new(-7, -12));
        assert_eq!(g.lines(3, 0, 25, 10), Some(vec![3, 13, 23]));
        assert_eq!(g.lines(3, 3, 3, 10), Some(vec![3]));
        assert_eq!(g.lines(3, 4, 12, 10), Some(vec![]));
        assert_eq!(g.lines(3, -100, 100, 5), None);
    }
}

#[cfg(test)]
mod lists {
    use super::*;

    fn view(path: &str) -> View {
        View {
            path: path.into(),
            source: SourceFingerprint {
                length: 10,
                hash: [0x5a; 16],
            },
            cell: None,
            window: rect_of([0, 0, 10, 10]),
            depth: Depth::All,
            context: Vec::new(),
            hidden_cells: Vec::new(),
            grid: None,
            layers: vec![],
            rulers: vec![],
            against: None,
            layer_file: None,
        }
    }

    fn list() -> ViewList {
        let mut second = view("rev/b.gds");
        second.against = Some(Against {
            path: "a.gds".into(),
            source: SourceFingerprint {
                length: 3,
                hash: [1; 16],
            },
            show: Show::Both,
        });
        ViewList {
            entries: vec![
                ViewEntry::checked(
                    "via stack".into(),
                    Some("check the enclosure".into()),
                    view("a.gds"),
                )
                .unwrap(),
                ViewEntry::checked("pad ring".into(), None, second).unwrap(),
            ],
        }
    }

    #[test]
    fn a_list_round_trips_to_the_same_bytes() {
        let text = list().to_json();
        let back = ViewList::from_json(&text).unwrap();
        assert_eq!(back, list());
        assert_eq!(back.to_json(), text);
        assert!(
            text.starts_with("{\n  \"rectilis_views\": 1,\n  \"views\": [\n"),
            "{text}"
        );
    }

    /// Each entry is a view document whole: taken out of the list, it is read as one.
    #[test]
    fn each_entry_is_a_view_document() {
        let doc: serde_json::Value = serde_json::from_str(&list().to_json()).unwrap();
        let first = View::from_json(&doc["views"][0]["view"].to_string()).unwrap();
        assert_eq!(first, view("a.gds"));
    }

    #[test]
    fn a_view_and_a_list_are_not_mistaken_for_each_other() {
        let e = ViewList::from_json(&view("a.gds").to_json()).unwrap_err();
        assert_eq!(e.code(), ErrorCode::InvalidInput);
        assert!(
            e.to_string().contains("is a view document, not a list"),
            "{e}"
        );
        let e = View::from_json(&list().to_json()).unwrap_err();
        assert_eq!(e.code(), ErrorCode::InvalidInput);
        assert!(
            e.to_string()
                .contains("is a list of views, not a view document"),
            "{e}"
        );
    }

    #[test]
    fn refuses_what_it_does_not_know() {
        let refused = |text: &str| ViewList::from_json(text).unwrap_err().to_string();
        let good = list().to_json();
        let e = refused(&good.replace("\"rectilis_views\": 1", "\"rectilis_views\": 2"));
        assert!(e.contains("version 2"), "{e}");
        let e = refused(&good.replace("\"name\": \"pad ring\"", "\"name\": \" \""));
        assert!(
            e.starts_with("view 2 of the list") && e.contains("one line"),
            "{e}"
        );
        let e = refused(&good.replace("\"note\": \"check", "\"note\": \"two\\nlines, check"));
        assert!(
            e.starts_with("view 1 of the list") && e.contains("note"),
            "{e}"
        );
        let e = refused(&good.replace("\"name\": \"pad ring\"", "\"nmae\": \"pad ring\""));
        assert!(e.contains("nmae"), "{e}");
        let e = refused(&good.replace(
            "\"box\": [\n          0,\n          0,",
            "\"box\": [\n          0,\n          10,",
        ));
        assert!(
            e.contains("view 1 of the list") && e.contains("no area"),
            "{e}"
        );
    }

    /// A list written beside its layouts names them relative to its folder, so the folder moved
    /// whole opens the same files from its new place; a file elsewhere keeps its full path.
    #[test]
    fn paths_stay_relative_to_the_list_when_it_moves() {
        let root = tempfile::tempdir().unwrap();
        let here = root.path().join("here");
        let elsewhere = tempfile::tempdir().unwrap();
        fs::create_dir_all(here.join("rev")).unwrap();
        for f in ["a.gds", "rev/b.gds"] {
            fs::write(here.join(f), b"x").unwrap();
        }
        let outside = elsewhere.path().join("c.gds");
        fs::write(&outside, b"x").unwrap();
        let mut l = list();
        for e in &mut l.entries {
            e.view.rebase(&|p| portable_path(&here.join(p)));
        }
        l.entries.push(
            ViewEntry::checked("outside".into(), None, view(&portable_path(&outside))).unwrap(),
        );
        let at = here.join("review.views.json");
        l.write(&at).unwrap();
        let written = ViewList::from_json(&fs::read_to_string(&at).unwrap()).unwrap();
        let paths: Vec<&str> = written
            .entries
            .iter()
            .map(|e| e.view.path.as_str())
            .collect();
        let canonical_outside = portable_path(&fs::canonicalize(&outside).unwrap());
        assert_eq!(paths, ["a.gds", "rev/b.gds", canonical_outside.as_str()]);
        assert_eq!(
            written.entries[1].view.against.as_ref().unwrap().path,
            "a.gds"
        );

        let moved = root.path().join("moved");
        fs::rename(&here, &moved).unwrap();
        let read = ViewList::read(&moved.join("review.views.json")).unwrap();
        for e in &read.entries {
            assert!(Path::new(&e.view.path).is_file(), "{}", e.view.path);
        }
        assert!(Path::new(&read.entries[1].view.against.as_ref().unwrap().path).is_file());
        assert!(
            read.entries[0]
                .view
                .path
                .starts_with(&portable_path(&fs::canonicalize(&moved).unwrap()))
        );
    }

    /// A path a list holds that leads out of its folder, such as `../x.gds`, is written back as it
    /// was held when the list is read and written in the same place, whether or not the file is
    /// there, so a folder that holds both the list's folder and the layout still moves whole.
    #[test]
    fn a_path_out_of_the_list_folder_is_written_back_as_it_was_held() {
        let root = tempfile::tempdir().unwrap();
        let lists = root.path().join("lists");
        fs::create_dir(&lists).unwrap();
        fs::write(root.path().join("x.gds"), b"x").unwrap();
        let held = ["../x.gds", "../gone.gds"];
        let mut l = ViewList::default();
        for path in held {
            l.entries
                .push(ViewEntry::checked(path.into(), None, view(path)).unwrap());
        }
        let at = lists.join("l.views.json");
        fs::write(&at, l.to_json()).unwrap();
        let paths = || -> Vec<String> {
            ViewList::from_json(&fs::read_to_string(&at).unwrap())
                .unwrap()
                .entries
                .into_iter()
                .map(|e| e.view.path)
                .collect()
        };
        let read = ViewList::read(&at).unwrap();
        read.write(&at).unwrap();
        assert_eq!(paths(), held);
        let read = ViewList::read(&at).unwrap();
        read.save(&at, Some(&read)).unwrap();
        assert_eq!(paths(), held);
    }

    /// A view is written as a list is: the layout beside it named relative to it, so the folder
    /// moves whole, and read back with that path made whole again. A list given to the view's
    /// reader is refused with the file named.
    #[test]
    fn a_view_written_beside_its_layout_reads_back_from_anywhere() {
        let root = tempfile::tempdir().unwrap();
        let here = root.path().join("here");
        fs::create_dir_all(&here).unwrap();
        fs::write(here.join("a.gds"), b"x").unwrap();
        let mut v = view(&full_path(&here.join("a.gds")));
        v.against = Some(Against {
            path: full_path(&here.join("a.gds")),
            source: v.source,
            show: Show::Both,
        });
        let at = here.join("place.view.json");
        v.write(&at).unwrap();
        let written = View::from_json(&fs::read_to_string(&at).unwrap()).unwrap();
        assert_eq!(written.path, "a.gds");
        assert_eq!(written.against.unwrap().path, "a.gds");

        let moved = root.path().join("moved");
        fs::rename(&here, &moved).unwrap();
        let read = View::read(&moved.join("place.view.json")).unwrap();
        assert!(Path::new(&read.path).is_file(), "{}", read.path);
        assert_eq!(read.window, v.window);

        list().write(&moved.join("l.json")).unwrap();
        let e = View::read(&moved.join("l.json")).unwrap_err();
        assert_eq!(e.code(), ErrorCode::InvalidInput);
        assert!(
            e.to_string().contains("l.json: this is a list of views"),
            "{e}"
        );
    }

    /// A view written to a link is written through it, and one written to a device goes to the
    /// device: neither is replaced by a file, as a rename into place would replace it.
    #[cfg(unix)]
    #[test]
    fn a_view_written_to_a_link_or_a_device_leaves_it_what_it_was() {
        let dir = tempfile::tempdir().unwrap();
        let real = dir.path().join("real.view.json");
        let link = dir.path().join("link.view.json");
        fs::write(&real, b"").unwrap();
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let v = view("a.gds");
        v.write(&link).unwrap();
        assert!(fs::symlink_metadata(&link).unwrap().is_symlink());
        assert_eq!(View::read(&real).unwrap().window, v.window);

        let null = Path::new("/dev/null");
        v.write(null).unwrap();
        assert!(!fs::symlink_metadata(null).unwrap().is_file());
    }

    /// An entry added with no name is named after its number, and a name that is not one line is
    /// the caller's argument, refused before the list is made.
    #[test]
    fn an_entry_added_without_a_name_is_numbered() {
        let dir = tempfile::tempdir().unwrap();
        let at = dir.path().join("l.views.json");
        let added =
            |name: Option<&str>| ViewList::add(&at, view("a.gds"), name.map(str::to_owned), None);
        assert_eq!(added(None).unwrap(), (1, "view 1".to_owned()));
        assert_eq!(added(Some("pad")).unwrap(), (2, "pad".to_owned()));
        assert_eq!(added(None).unwrap(), (3, "view 3".to_owned()));
        let e = added(Some("two\nlines")).unwrap_err();
        assert_eq!(e.code(), ErrorCode::InvalidArgument);
        assert_eq!(ViewList::read(&at).unwrap().entries.len(), 3);
    }

    /// Writers adding to one list at once each keep their entry, and a file that is not a list is
    /// never written over.
    #[test]
    fn writers_adding_at_once_lose_no_entry() {
        let dir = tempfile::tempdir().unwrap();
        let at = dir.path().join("l.views.json");
        std::thread::scope(|s| {
            for i in 0..16 {
                let at = &at;
                s.spawn(move || {
                    ViewList::append(at, |_| {
                        ViewEntry::checked(format!("v{i}"), None, view("a.gds")).unwrap()
                    })
                    .unwrap()
                });
            }
        });
        let mut names: Vec<String> = ViewList::read(&at)
            .unwrap()
            .entries
            .into_iter()
            .map(|e| e.name)
            .collect();
        names.sort();
        let mut want: Vec<String> = (0..16).map(|i| format!("v{i}")).collect();
        want.sort();
        assert_eq!(names, want);

        let single = dir.path().join("v.json");
        fs::write(&single, view("a.gds").to_json()).unwrap();
        let e = ViewList::append(&single, |_| list().entries[0].clone()).unwrap_err();
        assert_eq!(e.code(), ErrorCode::InvalidArgument);
        assert_eq!(
            fs::read_to_string(&single).unwrap(),
            view("a.gds").to_json()
        );
    }

    #[test]
    fn a_list_that_cannot_be_read_says_why_with_its_code() {
        let dir = tempfile::tempdir().unwrap();
        let e = ViewList::read(&dir.path().join("none.json")).unwrap_err();
        assert_eq!(e.code(), ErrorCode::Io);
        let bad = dir.path().join("bad.json");
        fs::write(&bad, "{").unwrap();
        let e = ViewList::read(&bad).unwrap_err();
        assert_eq!(e.code(), ErrorCode::InvalidInput);
        assert!(e.to_string().starts_with(&bad.display().to_string()), "{e}");
    }
}

#[cfg(test)]
mod schema {
    use super::*;
    use serde_json::Value;

    fn schema_of(version: u32) -> Value {
        let path = format!(
            "{}/../../docs/schema/view-v{version}.json",
            env!("CARGO_MANIFEST_DIR")
        );
        serde_json::from_str(&std::fs::read_to_string(path).expect("the published schema"))
            .expect("the schema is JSON")
    }

    fn schema() -> Value {
        schema_of(VIEW_VERSION_FIRST)
    }

    fn keys(v: &Value) -> Vec<String> {
        let mut k: Vec<String> = v.as_object().unwrap().keys().cloned().collect();
        k.sort();
        k
    }

    /// Every field the writer can produce is in the published schema, and the schema names no
    /// field the reader would refuse: the two are held to each other, not to a reviewer's eye.
    #[test]
    fn the_published_schema_names_the_fields_written() {
        let s = schema();
        assert_eq!(
            s["properties"]["rectilis_view"]["const"],
            VIEW_VERSION_FIRST
        );
        let full = View {
            path: "a".into(),
            source: SourceFingerprint {
                length: 1,
                hash: [0; 16],
            },
            cell: Some("T".into()),
            window: rect_of([0, 0, 1, 1]),
            depth: Depth::Levels(1),
            context: Vec::new(),
            hidden_cells: Vec::new(),
            grid: None,
            layers: vec![LayerView {
                key: LayerKey {
                    layer: 1,
                    datatype: 0,
                },
                visible: Some(true),
                colour: Some([0, 0, 0]),
            }],
            rulers: vec![Measure::Distance {
                a: Point { x: 0, y: 0 },
                b: Point { x: 1, y: 1 },
            }],
            against: Some(Against {
                path: "b".into(),
                source: SourceFingerprint {
                    length: 2,
                    hash: [1; 16],
                },
                show: Show::One,
            }),
            layer_file: None,
        };
        let doc: Value = serde_json::from_str(&full.to_json()).unwrap();
        assert_eq!(keys(&doc), keys(&s["properties"]));
        assert_eq!(
            keys(&doc["file"]),
            keys(&s["properties"]["file"]["properties"])
        );
        assert_eq!(
            keys(&doc["against"]),
            keys(&s["properties"]["against"]["properties"])
        );
        assert_eq!(
            s["properties"]["against"]["required"],
            s["properties"]["file"]["required"]
        );
        assert_eq!(
            s["properties"]["against"]["properties"]["show"]["enum"],
            serde_json::json!(["both", "one"])
        );
        assert_eq!(
            keys(&doc["layers"][0]),
            keys(&s["properties"]["layers"]["items"]["properties"])
        );
        let required: Vec<&str> = s["required"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap())
            .collect();
        // The least document the reader takes is exactly the required fields.
        let least: Value = serde_json::json!({
            "rectilis_view": 1,
            "file": doc["file"],
            "box": [0, 0, 1, 1],
        });
        assert_eq!(keys(&least), {
            let mut r: Vec<String> = required.iter().map(|s| s.to_string()).collect();
            r.sort();
            r
        });
        View::from_json(&least.to_string()).expect("the required fields are enough");
    }

    /// The version 1 schema is version 2's without the fields version 2 added: every other field
    /// is described the same, and a view without any of them is written as version 1.
    #[test]
    fn the_version_1_schema_is_version_2_without_its_new_fields() {
        let one = schema();
        let two = schema_of(VIEW_VERSION);
        assert_eq!(one["properties"]["rectilis_view"]["const"], 1);
        let mut without = two["properties"].as_object().unwrap().clone();
        for field in ["layer_properties", "context", "hidden_cells", "grid"] {
            assert!(without.remove(field).is_some(), "{field}");
        }
        without.remove("rectilis_view");
        let mut theirs = one["properties"].as_object().unwrap().clone();
        theirs.remove("rectilis_view");
        assert_eq!(Value::Object(theirs), Value::Object(without));
        assert_eq!(one["required"], two["required"]);
    }
}

#[cfg(test)]
mod schema_v2 {
    use super::*;
    use serde_json::Value;

    fn schema() -> Value {
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../docs/schema/view-v2.json"
        );
        serde_json::from_str(&std::fs::read_to_string(path).expect("the published schema"))
            .expect("the schema is JSON")
    }

    fn keys(v: &Value) -> Vec<String> {
        let mut k: Vec<String> = v.as_object().unwrap().keys().cloned().collect();
        k.sort();
        k
    }

    /// Version 2's schema names every field a view using all of them writes, its steps and its
    /// grid included; and version 1's fields are all in it, so it describes both.
    #[test]
    fn the_second_schema_names_the_fields_written() {
        let s = schema();
        let v1: Value = serde_json::from_str(
            &std::fs::read_to_string(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../../docs/schema/view-v1.json"
            ))
            .unwrap(),
        )
        .unwrap();
        assert_eq!(s["properties"]["rectilis_view"]["const"], VIEW_VERSION);
        let mut full = View::of_index_parts("a", [0; 16], rect_of([0, 0, 1, 1]));
        full.cell = Some("T".into());
        full.depth = Depth::Levels(1);
        full.layers = vec![LayerView {
            key: LayerKey {
                layer: 1,
                datatype: 0,
            },
            visible: Some(true),
            colour: Some([0, 0, 0]),
        }];
        full.rulers = vec![Measure::Distance {
            a: Point { x: 0, y: 0 },
            b: Point { x: 1, y: 1 },
        }];
        full.against = Some(Against {
            path: "b".into(),
            source: SourceFingerprint {
                length: 2,
                hash: [1; 16],
            },
            show: Show::One,
        });
        full.context = vec![
            ContextStep {
                cell: "A".into(),
                placement: Placement {
                    at: Point::new(1, 2),
                    mirror_x: true,
                    angle_deg: 90.0,
                    magnification: 2.0,
                },
                copy: RepCopy::Grid { col: 1, row: 2 },
            },
            ContextStep {
                cell: "B".into(),
                placement: Placement {
                    at: Point::new(3, 4),
                    mirror_x: false,
                    angle_deg: 0.0,
                    magnification: 1.0,
                },
                copy: RepCopy::Listed(Point::new(5, 6)),
            },
        ];
        full.hidden_cells = vec!["FILL".into()];
        full.layer_file = Some(LayerFile {
            path: "kit.lyp".into(),
            source: SourceFingerprint {
                length: 3,
                hash: [2; 16],
            },
        });
        full.grid = Some(Grid {
            step: 5,
            origin: Point::new(1, 1),
        });
        let doc: Value = serde_json::from_str(&full.to_json()).unwrap();
        assert_eq!(doc["rectilis_view"], VIEW_VERSION);
        assert_eq!(keys(&doc), keys(&s["properties"]));
        let step = &s["properties"]["context"]["items"]["properties"];
        let mut written: Vec<String> = keys(&doc["context"][0]);
        written.extend(keys(&doc["context"][1]));
        written.sort();
        written.dedup();
        assert_eq!(written, keys(step));
        assert_eq!(
            keys(&doc["grid"]),
            keys(&s["properties"]["grid"]["properties"])
        );
        assert_eq!(
            keys(&doc["layer_properties"]),
            keys(&s["properties"]["layer_properties"]["properties"])
        );
        assert_eq!(
            s["properties"]["layer_properties"]["required"],
            s["properties"]["file"]["required"]
        );
        for k in keys(&v1["properties"]) {
            if k != "rectilis_view" {
                assert_eq!(s["properties"][&k], v1["properties"][&k], "{k}");
            }
        }
        assert_eq!(s["required"], v1["required"]);
    }
}

/// The list's schema is held to its writer and reader as the view's is.
#[cfg(test)]
mod list_schema {
    use super::*;
    use serde_json::Value;

    fn keys(v: &Value) -> Vec<String> {
        let mut k: Vec<String> = v.as_object().unwrap().keys().cloned().collect();
        k.sort();
        k
    }

    #[test]
    fn the_published_schema_names_the_fields_written() {
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../docs/schema/views-v1.json"
        );
        let s: Value = serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap();
        assert_eq!(s["properties"]["rectilis_views"]["const"], VIEWS_VERSION);
        let entry = ViewEntry::checked(
            "a".into(),
            Some("b".into()),
            View::from_json(
                r#"{"rectilis_view":1,"file":{"path":"a","length":1,"content_hash":"xxh3-128-chunked:00000000000000000000000000000000"},"box":[0,0,1,1]}"#,
            )
            .unwrap(),
        )
        .unwrap();
        let doc: Value = serde_json::from_str(
            &ViewList {
                entries: vec![entry],
            }
            .to_json(),
        )
        .unwrap();
        assert_eq!(keys(&doc), keys(&s["properties"]));
        assert_eq!(
            s["required"],
            serde_json::json!(["rectilis_views", "views"])
        );
        let items = &s["properties"]["views"]["items"];
        assert_eq!(keys(&doc["views"][0]), keys(&items["properties"]));
        assert_eq!(items["required"], serde_json::json!(["name", "view"]));
        assert_eq!(
            items["properties"]["view"]["anyOf"],
            serde_json::json!([{ "$ref": "view-v1.json" }, { "$ref": "view-v2.json" }])
        );
        let least = serde_json::json!({
            "rectilis_views": 1,
            "views": [{ "name": "a", "view": doc["views"][0]["view"] }],
        });
        ViewList::from_json(&least.to_string()).expect("the required fields are enough");
    }
}

#[cfg(test)]
mod hash_as_documented {
    use xxhash_rust::xxh3::xxh3_128;

    use crate::hash::content_hash;

    /// The content hash is what `docs/view.md` and the schema say it is, computed here from that
    /// description alone, so a script that follows the document gets the document's value.
    #[test]
    fn the_content_hash_is_the_one_documented() {
        for bytes in [&b""[..], b"x", &[7u8; 1000][..]] {
            let mut outer = (bytes.len() as u64).to_le_bytes().to_vec();
            if !bytes.is_empty() {
                outer.extend_from_slice(&xxh3_128(bytes).to_le_bytes());
            }
            assert_eq!(
                content_hash(bytes),
                xxh3_128(&outer).to_le_bytes(),
                "{} bytes",
                bytes.len()
            );
        }
    }
}
