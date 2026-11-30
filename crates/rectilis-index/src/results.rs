// SPDX-License-Identifier: MIT OR Apache-2.0
//! Results: another tool's check results, read in as findings and written back out.
//!
//! An engineer's errors come from a sign-off run, not from this engine's checks, so a browser
//! that opens only its own findings is not the one that gets used. This module reads the open
//! report-database XML into [`Finding`]s and the [`Review`] a reader made of them, and writes them
//! back, so that every client - the command line, the viewer and the libraries - opens another
//! tool's run with the same reader, and `compare` can set two imported runs side by side.
//!
//! The format is read from its public description alone; `PROVENANCE.md` records which, and what
//! was taken from it. In outline: a `report-database` root holds a tree of `categories`, a list of
//! `cells` and a list of `items`, and an item names its category by a path of names joined with
//! dots, its cell, whether it was visited, its tags and a comment, and holds its geometry as typed
//! value strings in micrometres.
//!
//! # What a finding is made of
//!
//! - **Category and rule.** The last name of an item's category path is its rule and the names
//!   above it are its [`Finding::category`], so the tree a reader browses is the path whole.
//! - **Cell.** An item drawn in the top cell is a finding with no cell, which is what this
//!   engine's own findings are; one in another cell keeps its name, and its coordinates stay in
//!   that cell's frame. A cell variant is not carried: an item of `A:1` is an item of `A`.
//! - **Source.** The database's generator, when it names one.
//! - **Coordinates.** Micrometres are read exactly, from their decimal digits, and a coordinate
//!   that is not a whole number of database units is refused - not snapped, by any tolerance.
//! - **Piece.** A box or a polygon is its rings as written, one bracketed point list each. A
//!   polygon with an edge that is neither level nor upright is the box its points span, and
//!   counted ([`Results::boxed`]): every use a finding is put to - `compare`, a waiver, the
//!   viewer's outline, `render --annotate` - reads its piece as rectilinear, so a ring at any angle
//!   kept as written would be refused by each of them in turn. The box holds the whole violation,
//!   which is what a waiver must cover. A value whose geometry is a line or a point - an edge, a
//!   path's centre line, a label, or a kind of value the description names without spelling - is
//!   the box its points span, a path's grown by half its width, and a side of no width is given
//!   one database unit, so that it has an area to compare and to waive. An item with several
//!   geometric values is their union. A value with no points, such as a message
//!   text, adds nothing, and an item with no geometry at all is counted and left out.
//! - **Review.** An item tagged `waived` or `important` is reviewed so, and one only visited is
//!   reviewed `visited`; its comment is the review's note.
//!
//! # Round trip
//!
//! Writing then reading gives the same findings and reviews whenever each piece is one outline
//! with its holes, the outline first - which is every piece a check writes and every one read from
//! an item with one rectilinear value. Reading then writing keeps the tree, the counts, the cells
//! and the review, and drops what a finding does not hold: message texts, images, a cell's
//! variants and placements, and a multiplicity.
//!
//! # Hostile input
//!
//! A results file comes from elsewhere and is read as untrusted: its size, its node count, the
//! depth of its category tree, the items it holds and the points in a value are each held to a
//! limit ([`ReadLimits`]), and a document type declaration is refused, so an entity cannot expand
//! the file past what was measured. A root element in a namespace is another format's, and is
//! refused. A value is every text node in it, so a comment inside one does not cut it short.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use rectilis_geom::{Point, Polygon, Rect, Region, merge};

use crate::error::{ErrorCode, Limit};
use crate::findings::{Finding, Flag, Review};

/// What a results file may hold before it is refused rather than read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReadLimits {
    /// Bytes in the file.
    pub bytes: u64,
    /// XML nodes, elements and text together.
    pub nodes: u32,
    /// Items.
    pub items: u64,
    /// Levels of the category tree.
    pub depth: u32,
    /// Points in one value.
    pub points: u64,
}

impl Default for ReadLimits {
    /// One GiB, a hundred million nodes, ten million items, 64 levels, a million points per value:
    /// far past a full-chip sign-off run, and short of what exhausts a laptop.
    fn default() -> ReadLimits {
        ReadLimits {
            bytes: 1 << 30,
            nodes: 100_000_000,
            items: 10_000_000,
            depth: 64,
            points: 1_000_000,
        }
    }
}

/// How a results file is read.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ReadOptions {
    /// Micrometres per database unit of the layout the results are of: the file is in
    /// micrometres and a finding in database units.
    pub um_per_dbu: f64,
    /// What the file may hold.
    pub limits: ReadLimits,
}

/// One category the database declares, by its full path, with its description.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Category {
    /// The names from the root down, the last being the category itself.
    pub path: Vec<String>,
    /// What the database says of it, empty when it says nothing.
    pub description: String,
}

/// A run read from a results file, or to be written to one.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Results {
    /// The database's own description of the run.
    pub description: String,
    /// The tool that made it, as it named itself; every finding's [`Finding::source`].
    pub generator: Option<String>,
    /// The layout the run was made over, as the database names it.
    pub original_file: Option<String>,
    /// The top cell the run was made over: an item in it is a finding with no cell.
    pub top: Option<String>,
    /// Every category declared, parents before children, in the order the file declares them.
    pub categories: Vec<Category>,
    /// The findings, in the order of the items.
    pub findings: Vec<Finding>,
    /// What a reader decided, one per finding reviewed.
    pub reviews: Vec<Review>,
    /// Per category path, the items that held no geometry and are not findings, in the order
    /// first met.
    pub without_geometry: Vec<(Vec<String>, u64)>,
    /// The findings whose geometry was not rectilinear and is held as the box it spans.
    pub boxed: u64,
}

/// Why a results file could not be read or written.
#[derive(Debug, thiserror::Error)]
pub enum ResultsError {
    /// The file itself could not be read.
    #[error("{}: {source}", path.display())]
    Io {
        /// The file.
        path: PathBuf,
        /// What the file system said.
        source: std::io::Error,
    },
    /// The file holds more than a limit allows.
    #[error("the results file holds more {what} than the limit of {limit}")]
    OverLimit {
        /// What there is too much of, as the limit is named.
        what: &'static str,
        /// The limit.
        limit: u64,
    },
    /// The file is not a report database, or a part of it is not what the format says.
    #[error("line {line}: {what}")]
    Invalid {
        /// The line, counting from one; 0 when the trouble is not at one place.
        line: u32,
        /// What is wrong.
        what: String,
    },
    /// The findings cannot be written as a report database; the message says which and why.
    #[error("{0}")]
    Unwritable(String),
}

impl ResultsError {
    /// The machine code of this failure.
    pub fn code(&self) -> ErrorCode {
        match self {
            ResultsError::Io { .. } => ErrorCode::Io,
            ResultsError::OverLimit { .. } => ErrorCode::InputOverLimit,
            ResultsError::Invalid { .. } => ErrorCode::InvalidInput,
            ResultsError::Unwritable(_) => ErrorCode::InvalidArgument,
        }
    }

    /// The limit that was passed, when one was.
    pub fn limit(&self) -> Option<Limit> {
        match self {
            ResultsError::OverLimit { what, limit } => Some(Limit::of(what, *limit)),
            _ => None,
        }
    }
}

fn invalid(line: u32, what: impl Into<String>) -> ResultsError {
    ResultsError::Invalid {
        line,
        what: what.into(),
    }
}

/// Reads the results file at `path`.
pub fn read(path: &Path, options: &ReadOptions) -> Result<Results, ResultsError> {
    use std::io::Read;
    let io = |source| ResultsError::Io {
        path: path.to_path_buf(),
        source,
    };
    let file = std::fs::File::open(path).map_err(io)?;
    let mut bytes = Vec::new();
    // One byte past the limit is enough to know it was passed, and nothing past that is read.
    file.take(options.limits.bytes.saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(io)?;
    if bytes.len() as u64 > options.limits.bytes {
        return Err(ResultsError::OverLimit {
            what: "bytes",
            limit: options.limits.bytes,
        });
    }
    let text = String::from_utf8(bytes).map_err(|e| {
        invalid(
            0,
            format!(
                "not UTF-8 text: the byte at offset {} is not",
                e.utf8_error().valid_up_to()
            ),
        )
    })?;
    parse(&text, options)
}

/// Reads a report database held in `text`.
pub fn parse(text: &str, options: &ReadOptions) -> Result<Results, ResultsError> {
    let limits = &options.limits;
    if text.len() as u64 > limits.bytes {
        return Err(ResultsError::OverLimit {
            what: "bytes",
            limit: limits.bytes,
        });
    }
    if !(options.um_per_dbu.is_finite() && options.um_per_dbu > 0.0) {
        return Err(ResultsError::Unwritable(format!(
            "the database unit must be a positive number of micrometres, not {}",
            options.um_per_dbu
        )));
    }
    let doc = roxmltree::Document::parse_with_options(
        text,
        roxmltree::ParsingOptions {
            allow_dtd: false,
            nodes_limit: limits.nodes,
            entity_resolver: None,
        },
    )
    .map_err(|e| match e {
        roxmltree::Error::NodesLimitReached => ResultsError::OverLimit {
            what: "nodes",
            limit: u64::from(limits.nodes),
        },
        e => invalid(e.pos().row, format!("not well-formed XML: {e}")),
    })?;
    let line = |node: roxmltree::Node<'_, '_>| doc.text_pos_at(node.range().start).row;
    let root = doc.root_element();
    if let Some(ns) = root.tag_name().namespace() {
        return Err(invalid(
            line(root),
            format!(
                "the root element is in the namespace `{ns}`, and a report database's is in none"
            ),
        ));
    }
    if root.tag_name().name() != "report-database" {
        return Err(invalid(
            line(root),
            format!(
                "the root element is `{}`, and a report database's is `report-database`",
                root.tag_name().name()
            ),
        ));
    }

    let mut out = Results {
        description: child_text(root, "description").unwrap_or_default(),
        generator: child_text(root, "generator").filter(|s| !s.is_empty()),
        original_file: child_text(root, "original-file").filter(|s| !s.is_empty()),
        top: child_text(root, "top-cell").filter(|s| !s.is_empty()),
        ..Results::default()
    };

    let mut declared: HashSet<Vec<String>> = HashSet::new();
    if let Some(list) = child(root, "categories") {
        declare(
            list,
            &mut Vec::new(),
            &mut Declared {
                into: &mut out.categories,
                seen: &mut declared,
            },
            limits.depth,
            &line,
        )?;
    }

    // A qualified cell name is a name and a variant; the declared cells say which colon is the
    // variant's, so a cell whose own name holds one is not cut in two.
    let mut variants: HashMap<String, String> = HashMap::new();
    if let Some(cells) = child(root, "cells") {
        for cell in elements(cells, "cell") {
            let name = child_text(cell, "name").unwrap_or_default();
            if let Some(variant) = child_text(cell, "variant").filter(|v| !v.is_empty()) {
                variants.entry(format!("{name}:{variant}")).or_insert(name);
            }
        }
    }
    let mut missing: HashMap<Vec<String>, usize> = HashMap::new();

    let scale = Scale {
        um_per_dbu: options.um_per_dbu,
        points: limits.points,
    };
    let mut items = 0u64;
    for list in elements(root, "items") {
        for item in elements(list, "item") {
            items += 1;
            if items > limits.items {
                return Err(ResultsError::OverLimit {
                    what: "items",
                    limit: limits.items,
                });
            }
            // The line is worked out only for a message: finding it walks the text from the
            // start, which done for every item is a walk of the file per item.
            let at = || line(item);
            let path_text = child_text(item, "category")
                .ok_or_else(|| invalid(at(), "an item needs a `category`"))?;
            let path = category_path(&path_text)
                .map_err(|what| invalid(at(), format!("the category `{path_text}`: {what}")))?;
            // The depth limit holds for a path an item names as for one the tree declares: an
            // item's path is a branch of the tree, made when it is not declared.
            if path.len() as u64 > u64::from(limits.depth) {
                return Err(ResultsError::OverLimit {
                    what: "category_depth",
                    limit: u64::from(limits.depth),
                });
            }
            if !declared.contains(&path) {
                for depth in 1..=path.len() {
                    if declared.insert(path[..depth].to_vec()) {
                        out.categories.push(Category {
                            path: path[..depth].to_vec(),
                            description: String::new(),
                        });
                    }
                }
            }
            let qualified = child_text(item, "cell").unwrap_or_default();
            let cell_name = variants.get(&qualified).cloned().unwrap_or(qualified);
            let cell = match (&out.top, cell_name.is_empty()) {
                (_, true) => None,
                (Some(top), false) if *top == cell_name => None,
                _ => Some(cell_name),
            };

            let mut pieces: Vec<Vec<Polygon>> = Vec::new();
            let mut boxed = false;
            if let Some(values) = child(item, "values") {
                for value in elements(values, "value") {
                    let text = text_of(value);
                    let read = scale.value(&text).map_err(|bad| match bad {
                        Bad::Points(limit) => ResultsError::OverLimit {
                            what: "points",
                            limit,
                        },
                        Bad::What(what) => invalid(
                            line(value),
                            format!("the value `{}`: {what}", clipped(&text)),
                        ),
                    })?;
                    if let Some((rings, as_box)) = read {
                        pieces.push(rings);
                        boxed |= as_box;
                    }
                }
            }
            let piece = match pieces.len() {
                0 => {
                    match missing.get(&path) {
                        Some(&i) => out.without_geometry[i].1 += 1,
                        None => {
                            missing.insert(path.clone(), out.without_geometry.len());
                            out.without_geometry.push((path, 1));
                        }
                    }
                    continue;
                }
                1 => pieces.pop().unwrap_or_default(),
                _ => joined(&pieces),
            };
            if boxed {
                out.boxed += 1;
            }
            let mut category = path;
            let rule = category.pop().unwrap_or_default();
            let finding = Finding {
                rule,
                piece,
                category,
                cell,
                source: out.generator.clone(),
            };

            let tags: Vec<String> = child_text(item, "tags")
                .unwrap_or_default()
                .split(',')
                .map(|t| t.trim().to_string())
                .filter(|t| !t.is_empty())
                .collect();
            let visited = child_text(item, "visited").is_some_and(|v| v.trim() == "true");
            let flag = if tags.iter().any(|t| t == Flag::Waived.name()) {
                Some(Flag::Waived)
            } else if tags.iter().any(|t| t == Flag::Important.name()) {
                Some(Flag::Important)
            } else if visited {
                Some(Flag::Visited)
            } else {
                None
            };
            let note = child_text(item, "comment").filter(|c| !c.is_empty());
            if let Some(flag) = flag {
                out.reviews.push(Review {
                    finding: Finding {
                        source: None,
                        ..finding.clone()
                    },
                    flag,
                    note,
                    decider: None,
                    date: None,
                });
            }
            out.findings.push(finding);
        }
    }
    Ok(out)
}

/// The first 80 characters of a value, for a message: a value can be a million points long.
fn clipped(text: &str) -> String {
    const SHOWN: usize = 80;
    match text.char_indices().nth(SHOWN) {
        Some((at, _)) => format!("{}...", &text[..at]),
        None => text.to_string(),
    }
}

/// The categories declared so far, and their paths in a set, so a category declared twice is
/// found in one lookup.
struct Declared<'a> {
    into: &'a mut Vec<Category>,
    seen: &'a mut HashSet<Vec<String>>,
}

/// The categories under `list`, parents first, with their full paths.
fn declare(
    list: roxmltree::Node<'_, '_>,
    above: &mut Vec<String>,
    into: &mut Declared<'_>,
    depth: u32,
    line: &dyn Fn(roxmltree::Node<'_, '_>) -> u32,
) -> Result<(), ResultsError> {
    for category in elements(list, "category") {
        if above.len() as u64 >= u64::from(depth) {
            return Err(ResultsError::OverLimit {
                what: "category_depth",
                limit: u64::from(depth),
            });
        }
        let name = child_text(category, "name")
            .ok_or_else(|| invalid(line(category), "a category needs a `name`"))?;
        above.push(name);
        if into.seen.insert(above.clone()) {
            into.into.push(Category {
                path: above.clone(),
                description: child_text(category, "description").unwrap_or_default(),
            });
        }
        // The description's sample nests the list as `categories` and its class diagram names it
        // `sub-categories`; either is read.
        for sub in category.children().filter(|n| {
            n.is_element() && matches!(n.tag_name().name(), "categories" | "sub-categories")
        }) {
            declare(sub, above, into, depth, line)?;
        }
        above.pop();
    }
    Ok(())
}

fn elements<'a, 'input>(
    node: roxmltree::Node<'a, 'input>,
    name: &'static str,
) -> impl Iterator<Item = roxmltree::Node<'a, 'input>> {
    node.children()
        .filter(move |n| n.is_element() && n.tag_name().name() == name)
}

fn child<'a, 'input>(
    node: roxmltree::Node<'a, 'input>,
    name: &'static str,
) -> Option<roxmltree::Node<'a, 'input>> {
    elements(node, name).next()
}

/// The text of the child element `name`, every text node in it joined; `Some("")` for an empty
/// element and `None` for none.
fn child_text(node: roxmltree::Node<'_, '_>, name: &'static str) -> Option<String> {
    child(node, name).map(text_of)
}

/// Every text node of `node` joined: a comment or a CDATA section between two parts of a value
/// is passed over rather than ending it.
fn text_of(node: roxmltree::Node<'_, '_>) -> String {
    node.children()
        .filter(|c| c.is_text())
        .filter_map(|c| c.text())
        .collect()
}

/// A category path: names joined with dots, a name quoted in single or double quotes when it
/// holds a dot.
pub fn category_path(text: &str) -> Result<Vec<String>, String> {
    let mut names = Vec::new();
    let mut rest = text.trim();
    if rest.is_empty() {
        return Err("a category path names at least one category".to_string());
    }
    loop {
        let (name, after) = match rest.chars().next() {
            Some(q @ ('\'' | '"')) => {
                let body = &rest[1..];
                let end = body
                    .find(q)
                    .ok_or_else(|| format!("a name opened with {q} is not closed"))?;
                (body[..end].to_string(), &body[end + 1..])
            }
            _ => {
                let end = rest.find('.').unwrap_or(rest.len());
                (rest[..end].to_string(), &rest[end..])
            }
        };
        names.push(name);
        match after.strip_prefix('.') {
            Some(next) => rest = next,
            None if after.is_empty() => return Ok(names),
            None => return Err(format!("`{after}` follows a quoted name without a dot")),
        }
    }
}

/// `path` as a category path, each name quoted when it must be.
pub fn category_text(path: &[String]) -> Result<String, ResultsError> {
    let mut out = String::new();
    for (i, name) in path.iter().enumerate() {
        if i > 0 {
            out.push('.');
        }
        let plain = !name.is_empty()
            && !name.contains('.')
            && !name.starts_with(['\'', '"'])
            && name.trim() == name;
        if plain {
            out.push_str(name);
        } else if !name.contains('\'') {
            out.push_str(&format!("'{name}'"));
        } else if !name.contains('"') {
            out.push_str(&format!("\"{name}\""));
        } else {
            return Err(ResultsError::Unwritable(format!(
                "the category name {name:?} holds both kinds of quote and a character that needs \
                 quoting, and the format has no way to write it"
            )));
        }
    }
    Ok(out)
}

/// Why a value could not be read: what is wrong with it, or that it holds more points than the
/// limit, which is a limit and not a fault of the value.
enum Bad {
    What(String),
    Points(u64),
}

impl From<String> for Bad {
    fn from(what: String) -> Bad {
        Bad::What(what)
    }
}

impl From<&str> for Bad {
    fn from(what: &str) -> Bad {
        Bad::What(what.to_string())
    }
}

/// Micrometres to database units, and the limit on a value's points.
struct Scale {
    um_per_dbu: f64,
    points: u64,
}

/// The largest coordinate read, in database units: 2^53, the range a coordinate written as text
/// has always been held to here, which leaves the geometry's arithmetic room to work in.
const COORD_RANGE: i128 = 1 << 53;

impl Scale {
    /// One coordinate in database units, worked out exactly from its decimal digits: refused when
    /// it is not a whole number of units, however near one, or is past [`COORD_RANGE`]. There is
    /// no tolerance and nothing is snapped, since a coordinate moved to the grid without a word
    /// is a marker in the wrong place; a value off the grid says the unit given is not the
    /// layout's.
    fn dbu(&self, text: &str) -> Result<i64, Bad> {
        let written = text.trim();
        let (m, e) = decimal(written).ok_or_else(|| format!("`{written}` is not a number"))?;
        let (um, ue) = unit_decimal(self.um_per_dbu)
            .ok_or_else(|| format!("the unit {} um is not a decimal", self.um_per_dbu))?;
        let range = || format!("{written} um is outside the coordinate range");
        let off = || format!("{written} um is not on the grid of {} um", self.um_per_dbu);
        if m == 0 {
            return Ok(0);
        }
        // value / unit = m 10^e / (um 10^ue) = m 10^k / um.
        let k = e - ue;
        let (num, den) = if k >= 0 {
            let scaled = pow10(k).and_then(|p| m.checked_mul(p)).ok_or_else(range)?;
            (scaled, um)
        } else {
            // A denominator past i128 is past every mantissa, so the value is under one unit.
            let den = pow10(-k).and_then(|p| um.checked_mul(p)).ok_or_else(off)?;
            (m, den)
        };
        if num % den != 0 {
            return Err(off().into());
        }
        let whole = num / den;
        if whole.abs() > COORD_RANGE {
            return Err(range().into());
        }
        Ok(whole as i64)
    }

    /// The point lists of a value's body: every bracketed list of `x,y` pairs separated by `;`,
    /// a `/` starting the next ring.
    fn rings(&self, body: &str, count: &mut u64) -> Result<Vec<Vec<Point>>, Bad> {
        let open = body.find('(').ok_or("no bracketed point list")?;
        let close = body[open..]
            .find(')')
            .map(|c| open + c)
            .ok_or("the point list is not closed")?;
        let mut rings = Vec::new();
        for ring in body[open + 1..close].split('/') {
            let mut points = Vec::new();
            for pair in ring.split(';').filter(|p| !p.trim().is_empty()) {
                *count += 1;
                if *count > self.points {
                    return Err(Bad::Points(self.points));
                }
                let (x, y) = pair
                    .split_once(',')
                    .ok_or_else(|| format!("`{}` is not an x,y pair", pair.trim()))?;
                points.push(Point::new(self.dbu(x)?, self.dbu(y)?));
            }
            rings.push(points);
        }
        Ok(rings)
    }

    /// Every `x,y` pair anywhere in a value of a kind the description does not spell, in every
    /// bracketed list it holds.
    fn any_points(&self, body: &str) -> Result<Vec<Point>, Bad> {
        let mut points = Vec::new();
        let mut count = 0u64;
        let mut rest = body;
        while let Some(open) = rest.find('(') {
            let close = rest[open..]
                .find(')')
                .map(|c| open + c)
                .ok_or("a point list is not closed")?;
            for ring in self.rings(&rest[open..=close], &mut count)? {
                points.extend(ring);
            }
            rest = &rest[close + 1..];
        }
        Ok(points)
    }

    /// The rings one value adds to its item, or `None` for a value with no geometry, and whether
    /// they are the box of a polygon that is not rectilinear.
    fn value(&self, text: &str) -> Result<Option<(Vec<Polygon>, bool)>, Bad> {
        let plain = |rings: Option<Vec<Polygon>>| rings.map(|r| (r, false));
        let Some((kind, body)) = text.split_once(':') else {
            // Not a typed value: the description gives every value a type, so this one carries
            // nothing a finding can hold.
            return Ok(None);
        };
        match kind.trim() {
            "text" => Ok(None),
            "box" => {
                one_list(body, "box")?;
                let rings = self.rings(body, &mut 0)?;
                let [corners] = &rings[..] else {
                    return Err("a box is one pair of corners".into());
                };
                let [a, b] = corners[..] else {
                    return Err("a box is one pair of corners".into());
                };
                // A box with a side of no width has no area to compare or to waive, so it is
                // given one database unit there, as a marker is.
                Ok(plain(marker(&[a, b], 0)))
            }
            "polygon" => {
                one_list(body, "polygon")?;
                let rings = self.rings(body, &mut 0)?;
                if rings.iter().any(|r| r.len() < 3) {
                    return Err("a polygon's outline and each hole need three points".into());
                }
                let polygons: Vec<Polygon> =
                    rings.into_iter().map(|points| Polygon { points }).collect();
                let points: Vec<Point> = polygons
                    .iter()
                    .flat_map(|r| r.points.iter().copied())
                    .collect();
                match Region::from_rings(&polygons) {
                    Ok(region) if region.area() > 0 => Ok(Some((polygons, false))),
                    // Rectilinear and of no area, as a polygon drawn along a line is: a marker,
                    // as an edge is.
                    Ok(_) => Ok(plain(marker(&points, 0))),
                    Err(_) => Ok(marker(&points, 0).map(|r| (r, true))),
                }
            }
            "path" => {
                let points = self.any_points(body)?;
                let width = body
                    .split_whitespace()
                    .find_map(|w| w.strip_prefix("w="))
                    .map(|w| self.dbu(w))
                    .transpose()?
                    .unwrap_or(0);
                Ok(plain(marker(&points, width.unsigned_abs().div_ceil(2))))
            }
            _ => Ok(plain(marker(&self.any_points(body)?, 0))),
        }
    }
}

/// Refuses a box or a polygon whose body is anything but one bracketed point list: a second list
/// would be dropped without a word, and a reader has no way to say which of the two was meant.
fn one_list(body: &str, kind: &str) -> Result<(), Bad> {
    let (Some(open), Some(close)) = (body.find('('), body.find(')')) else {
        return Ok(());
    };
    if !body[..open].trim().is_empty() || !body[close + 1..].trim().is_empty() {
        return Err(format!("a {kind} is one bracketed point list, with nothing beside it").into());
    }
    Ok(())
}

/// The box `points` span grown by `by`, with a side of no width given one database unit.
fn marker(points: &[Point], by: u64) -> Option<Vec<Polygon>> {
    let seen = Rect::bounding(points.iter().copied())?;
    let by = i64::try_from(by).unwrap_or(i64::MAX);
    let mut r = Rect::from_points(
        Point::new(seen.min.x.saturating_sub(by), seen.min.y.saturating_sub(by)),
        Point::new(seen.max.x.saturating_add(by), seen.max.y.saturating_add(by)),
    );
    if r.max.x == r.min.x {
        r.max.x = r.max.x.saturating_add(1);
    }
    if r.max.y == r.min.y {
        r.max.y = r.max.y.saturating_add(1);
    }
    Some(vec![box_ring(r)])
}

fn box_ring(r: Rect) -> Polygon {
    Polygon {
        points: vec![
            r.min,
            Point::new(r.max.x, r.min.y),
            r.max,
            Point::new(r.min.x, r.max.y),
        ],
    }
}

/// The union of several values' rings: each value is a filled area of its own, so the item is
/// what any of them covers. Every value is rectilinear by now, a polygon that was not having been
/// taken as its box; one that still fails is taken as its box here, so nothing is lost.
fn joined(pieces: &[Vec<Polygon>]) -> Vec<Polygon> {
    let mut rects: Vec<Polygon> = Vec::new();
    for piece in pieces {
        match Region::from_rings(piece) {
            Ok(region) => rects.extend(region.rects().iter().map(|r| box_ring(*r))),
            Err(_) => {
                let points = piece.iter().flat_map(|r| r.points.iter().copied());
                if let Some(seen) = Rect::bounding(points) {
                    rects.push(box_ring(seen));
                }
            }
        }
    }
    merge(&rects)
        .map(|region| region.rings_through_pinches())
        .unwrap_or_default()
}

/// How a results file is written.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WriteOptions {
    /// Micrometres per database unit of the layout the findings are of.
    pub um_per_dbu: f64,
}

/// `results` as a report database.
///
/// A finding with no cell is written in [`Results::top`], which is then needed. Each review is
/// written onto its finding: the flag as the item's tag and visited mark, the note as its
/// comment. A review's decider and date have no place in the format and are not written.
pub fn write(results: &Results, options: &WriteOptions) -> Result<String, ResultsError> {
    if !(options.um_per_dbu.is_finite() && options.um_per_dbu > 0.0) {
        return Err(ResultsError::Unwritable(format!(
            "the database unit must be a positive number of micrometres, not {}",
            options.um_per_dbu
        )));
    }
    let top = results.top.as_deref();
    if top.is_none() && results.findings.iter().any(|f| f.cell.is_none()) {
        return Err(ResultsError::Unwritable(
            "a finding is in the top cell, and the top cell's name is needed to write it; \
             name it"
                .to_string(),
        ));
    }
    let mut x = String::from("<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<report-database>\n");
    element(&mut x, 1, "description", &results.description);
    element(
        &mut x,
        1,
        "original-file",
        results.original_file.as_deref().unwrap_or(""),
    );
    element(
        &mut x,
        1,
        "generator",
        results.generator.as_deref().unwrap_or(""),
    );
    element(&mut x, 1, "top-cell", top.unwrap_or(""));

    x.push_str(" <tags>\n");
    for flag in [Flag::Waived, Flag::Important] {
        x.push_str("  <tag>\n");
        element(&mut x, 3, "name", flag.name());
        x.push_str("  </tag>\n");
    }
    x.push_str(" </tags>\n");

    // The tree: what was declared, then every path a finding names that was not.
    let mut tree: Vec<Category> = results.categories.clone();
    let mut known: HashSet<Vec<String>> = tree.iter().map(|c| c.path.clone()).collect();
    for f in &results.findings {
        let mut path = f.category.clone();
        path.push(f.rule.clone());
        for depth in 1..=path.len() {
            if known.insert(path[..depth].to_vec()) {
                tree.push(Category {
                    path: path[..depth].to_vec(),
                    description: String::new(),
                });
            }
        }
    }
    x.push_str(" <categories>\n");
    write_tree(&mut x, &tree);
    x.push_str(" </categories>\n");

    let mut cells: Vec<&str> = top.into_iter().collect();
    let mut named: HashSet<&str> = cells.iter().copied().collect();
    for f in &results.findings {
        if let Some(cell) = f.cell.as_deref()
            && named.insert(cell)
        {
            cells.push(cell);
        }
    }
    x.push_str(" <cells>\n");
    for cell in cells {
        x.push_str("  <cell>\n");
        element(&mut x, 3, "name", cell);
        x.push_str("  </cell>\n");
    }
    x.push_str(" </cells>\n");

    let reviewed: HashMap<String, &Review> = results.reviews.iter().map(|r| (r.key(), r)).collect();
    x.push_str(" <items>\n");
    for f in &results.findings {
        let mut path = f.category.clone();
        path.push(f.rule.clone());
        let key = crate::findings::review_key(f);
        let review = reviewed.get(&key);
        let tag = review
            .map(|r| r.flag)
            .filter(|flag| *flag != Flag::Visited)
            .map_or("", Flag::name);
        x.push_str("  <item>\n");
        element(&mut x, 3, "tags", tag);
        element(&mut x, 3, "category", &category_text(&path)?);
        element(&mut x, 3, "cell", f.cell.as_deref().or(top).unwrap_or(""));
        element(
            &mut x,
            3,
            "visited",
            if review.is_some() { "true" } else { "false" },
        );
        element(&mut x, 3, "multiplicity", "1");
        if let Some(note) = review.and_then(|r| r.note.as_deref()) {
            element(&mut x, 3, "comment", note);
        }
        x.push_str("   <values>\n");
        for value in polygon_values(&f.piece, options.um_per_dbu) {
            element(&mut x, 4, "value", &value);
        }
        x.push_str("   </values>\n");
        x.push_str("  </item>\n");
    }
    x.push_str(" </items>\n</report-database>\n");
    Ok(x)
}

/// The tree, each category with its children nested in it, parents in the order given and each
/// one's children in the order given. Each category finds its parent by its path in a hash map,
/// and the walk keeps its own stack, so neither a wide tree nor a deep one costs more than its
/// size. A category whose parent is not in the tree is not reached, and not written.
fn write_tree(x: &mut String, tree: &[Category]) {
    let mut index: HashMap<&[String], usize> = HashMap::new();
    for (i, c) in tree.iter().enumerate() {
        index.entry(c.path.as_slice()).or_insert(i);
    }
    let mut children: Vec<Vec<usize>> = vec![Vec::new(); tree.len()];
    let mut roots: Vec<usize> = Vec::new();
    for (i, c) in tree.iter().enumerate() {
        match c.path.len() {
            0 => {}
            1 => roots.push(i),
            n => {
                if let Some(&p) = index.get(&c.path[..n - 1]) {
                    children[p].push(i);
                }
            }
        }
    }
    enum Step {
        Open(usize, usize),
        Close(usize),
    }
    let mut stack: Vec<Step> = roots.iter().rev().map(|&i| Step::Open(i, 2)).collect();
    while let Some(step) = stack.pop() {
        match step {
            Step::Open(i, depth) => {
                let c = &tree[i];
                let pad = " ".repeat(depth);
                x.push_str(&format!("{pad}<category>\n"));
                element(
                    x,
                    depth + 1,
                    "name",
                    c.path.last().map_or("", String::as_str),
                );
                element(x, depth + 1, "description", &c.description);
                if children[i].is_empty() {
                    x.push_str(&format!("{pad}</category>\n"));
                } else {
                    x.push_str(&format!("{pad} <categories>\n"));
                    stack.push(Step::Close(depth));
                    stack.extend(children[i].iter().rev().map(|&k| Step::Open(k, depth + 2)));
                }
            }
            Step::Close(depth) => {
                let pad = " ".repeat(depth);
                x.push_str(&format!("{pad} </categories>\n{pad}</category>\n"));
            }
        }
    }
}

/// A piece as polygon values: one value of its outline and holes when one ring holds every
/// other, written in the piece's own order with that ring first; otherwise one value per
/// connected part.
fn polygon_values(piece: &[Polygon], um_per_dbu: f64) -> Vec<String> {
    let bbox = |ring: &Polygon| Rect::bounding(ring.points.iter().copied());
    let holds = |outer: &Rect, inner: Option<Rect>| {
        inner.is_some_and(|i| {
            outer.min.x <= i.min.x
                && outer.min.y <= i.min.y
                && outer.max.x >= i.max.x
                && outer.max.y >= i.max.y
        })
    };
    let outer = piece.iter().position(|ring| {
        bbox(ring).is_some_and(|b| piece.iter().all(|other| holds(&b, bbox(other))))
    });
    let groups: Vec<Vec<Polygon>> = match outer {
        Some(i) => {
            let mut rings = vec![piece[i].clone()];
            rings.extend(
                piece
                    .iter()
                    .enumerate()
                    .filter(|(j, _)| *j != i)
                    .map(|(_, r)| r.clone()),
            );
            vec![rings]
        }
        None => match Region::from_rings(piece) {
            Ok(region) => region
                .components()
                .into_iter()
                .map(|part| part.rings_through_pinches())
                .collect(),
            Err(_) => vec![piece.to_vec()],
        },
    };
    groups
        .iter()
        .map(|rings| {
            let body: Vec<String> = rings
                .iter()
                .map(|ring| {
                    ring.points
                        .iter()
                        .map(|p| {
                            format!("{},{}", um_text(p.x, um_per_dbu), um_text(p.y, um_per_dbu))
                        })
                        .collect::<Vec<_>>()
                        .join(";")
                })
                .collect();
            format!("polygon: ({})", body.join("/"))
        })
        .collect()
}

/// `dbu` database units as micrometres, exactly: the unit is taken as the decimal it is written as
/// (`0.00025`, not the binary fraction nearest it), so the text is the product of two decimals and
/// reads back to `dbu` with no rounding - where a float product would print `1.2340000000000002`.
pub fn um_text(dbu: i64, um_per_dbu: f64) -> String {
    match unit_decimal(um_per_dbu).and_then(|(m, e)| Some((i128::from(dbu).checked_mul(m)?, e))) {
        Some((value, e)) => decimal_text(value, e),
        None => format!("{}", dbu as f64 * um_per_dbu),
    }
}

/// A unit of micrometres as the decimal it prints as, which is the one it was given as.
fn unit_decimal(um_per_dbu: f64) -> Option<(i128, i64)> {
    decimal(&format!("{um_per_dbu}")).filter(|(m, _)| *m > 0)
}

/// A decimal number written in text, as a whole mantissa and a power of ten (`1.25e-3` is
/// `(125, -5)`), trailing zeros of the mantissa moved into the power. `None` for text that is not
/// a decimal number, or one with more significant digits than an `i128` holds.
fn decimal(text: &str) -> Option<(i128, i64)> {
    let (negative, t) = match text.as_bytes().first() {
        Some(b'-') => (true, &text[1..]),
        Some(b'+') => (false, &text[1..]),
        _ => (false, text),
    };
    let (number, power) = match t.find(['e', 'E']) {
        Some(at) => (&t[..at], t[at + 1..].parse::<i64>().ok()?),
        None => (t, 0),
    };
    let (whole, part) = number.split_once('.').unwrap_or((number, ""));
    if whole.is_empty() && part.is_empty() {
        return None;
    }
    if !whole
        .bytes()
        .chain(part.bytes())
        .all(|b| b.is_ascii_digit())
    {
        return None;
    }
    let digits = format!("{whole}{part}");
    let significant = digits.trim_start_matches('0');
    let trimmed = significant.trim_end_matches('0');
    let power = power
        .checked_sub(i64::try_from(part.len()).ok()?)?
        .checked_add(i64::try_from(significant.len() - trimmed.len()).ok()?)?;
    if trimmed.is_empty() {
        return Some((0, 0));
    }
    // 10^38 is the last power of ten an i128 holds.
    if trimmed.len() > 38 {
        return None;
    }
    let m: i128 = trimmed.parse().ok()?;
    Some((if negative { -m } else { m }, power))
}

/// 10^k, when an `i128` holds it.
fn pow10(k: i64) -> Option<i128> {
    10i128.checked_pow(u32::try_from(k).ok()?)
}

/// `value` 10^`power` in plain decimal digits, with no exponent and no trailing zeros after the
/// point.
fn decimal_text(value: i128, power: i64) -> String {
    let sign = if value < 0 { "-" } else { "" };
    let digits = value.unsigned_abs().to_string();
    if value == 0 {
        return "0".to_string();
    }
    if power >= 0 {
        return format!("{sign}{digits}{}", "0".repeat(power as usize));
    }
    let places = power.unsigned_abs() as usize;
    let digits = format!("{digits:0>width$}", width = places + 1);
    let (whole, part) = digits.split_at(digits.len() - places);
    let part = part.trim_end_matches('0');
    if part.is_empty() {
        format!("{sign}{whole}")
    } else {
        format!("{sign}{whole}.{part}")
    }
}

fn element(x: &mut String, depth: usize, name: &str, text: &str) {
    for _ in 0..depth {
        x.push(' ');
    }
    if text.is_empty() {
        x.push_str(&format!("<{name}/>\n"));
        return;
    }
    x.push_str(&format!("<{name}>"));
    for c in text.chars() {
        match c {
            '&' => x.push_str("&amp;"),
            '<' => x.push_str("&lt;"),
            '>' => x.push_str("&gt;"),
            '"' => x.push_str("&quot;"),
            '\'' => x.push_str("&apos;"),
            // A control character XML 1.0 cannot hold at all; written as a space rather than
            // making a file nothing reads.
            c if (c as u32) < 0x20 && !matches!(c, '\t' | '\n' | '\r') => x.push(' '),
            c => x.push(c),
        }
    }
    x.push_str(&format!("</{name}>\n"));
}

/// Each full category path - a finding's category followed by its rule - with how many findings
/// it holds, in the order first met: the leaves of the tree a reader browses.
pub fn counts(findings: &[Finding]) -> Vec<(Vec<String>, u64)> {
    let mut out: Vec<(Vec<String>, u64)> = Vec::new();
    let mut place: HashMap<Vec<String>, usize> = HashMap::new();
    for f in findings {
        let mut path = f.category.clone();
        path.push(f.rule.clone());
        match place.get(&path) {
            Some(&i) => out[i].1 += 1,
            None => {
                place.insert(path.clone(), out.len());
                out.push((path, 1));
            }
        }
    }
    out
}
