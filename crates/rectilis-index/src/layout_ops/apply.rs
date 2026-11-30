// SPDX-License-Identifier: MIT OR Apache-2.0
//! Running a [`Recipe`]: its inputs merged into one layout, its operations applied, the result
//! written cell by cell.
//!
//! Nothing is loaded whole. The inputs are merged as a table of names, and each operation is a
//! layer over the one before it that changes what a cell holds as the cell is read: a cell's
//! content is asked for when the writer reaches it, streamed from its index one tile or block at
//! a time and passed up through the operations, each item on its way to the writer. A cell the
//! output's top cells no longer place is never read.
//!
//! What is kept: every shape, text and placement, element properties, cell properties, and the
//! first input's file properties but for the standard ones (`S_`), which describe that input as a
//! whole. What is lost, as everywhere a layout is written from an index: text orientation and
//! presentation, GDSII NODE elements and the form of a path, which the index holds as its outline.
//! What the output format cannot hold is counted in [`ApplyReport::dropped_properties`], with the
//! properties of placements flattened away.
use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};

use rectilis_geom::{Point, Polygon, Rect, Transform};
use xxhash_rust::xxh3::{Xxh3, xxh3_128};

use super::clip::{Copies, classify, cut};
use super::recipe::{Format, Op, Recipe, Rename, TransformOp, clip_box};
use super::writer::{MAX_EXPANDED, OutputWriter, write_err, write_output};
use super::{OpError, index_err};
use crate::build::{IndexOptions, IndexReport, Progress, open_or_build};
use crate::error::{ErrorCode, IndexError};
use crate::layer_map::LayerRules;
use crate::model::{CellId, Control, Geometry, InstanceRef, Placement, Rep, Shape, TextItem};
use crate::outputs::{Kind, refuse_other_kind, same_file, writes_over_its_kind};
use crate::properties::{Property, PropertyValue};
use crate::query::{CellItem, offsets_in};
use crate::reader::Index;

/// Opens or builds the index of every input of `recipe`, in order. `index_for` names the index
/// file of a layout, or `None` to leave it to [`open_or_build`]. A recipe that cannot be run, or
/// whose output may not be written, is refused first ([`check_recipe`]), so no index is built for
/// a run that would be refused at the end.
pub fn open_inputs(
    recipe: &Recipe,
    options: &IndexOptions,
    index_for: &dyn Fn(&Path) -> Result<Option<PathBuf>, OpError>,
    progress: &mut dyn FnMut(Progress),
) -> Result<Vec<(Index, IndexReport)>, OpError> {
    check_recipe(recipe)?;
    recipe
        .inputs
        .iter()
        .map(|input| {
            let named = index_for(&input.path)?;
            open_or_build(&input.path, named.as_deref(), options, progress)
                .map_err(index_err(&input.path))
        })
        .collect()
}

/// Refuses, before anything is read, a recipe [`Recipe::check`] refuses and an output that may
/// not be written: one that is an input, a file of another kind, or a layout already there when
/// the recipe's `overwrite` is false. [`apply`] asks again at the end, when the output is renamed
/// into place.
pub fn check_recipe(recipe: &Recipe) -> Result<(), OpError> {
    recipe.check()?;
    recipe.format()?;
    let out = &recipe.output.path;
    if let Some(input) = recipe.inputs.iter().find(|i| same_file(out, &i.path)) {
        return Err(OpError::usage(format!(
            "{} is an input, and the output would overwrite it; give the output another path",
            input.path.display()
        )));
    }
    refuse_other_kind(out, Kind::Layout).map_err(OpError::usage)?;
    if !recipe.output.overwrite && writes_over_its_kind(out, Kind::Layout) {
        return Err(OpError::usage(format!(
            "{} is a layout already, and a recipe's output replaces one only when its \
             \"overwrite\" is true; remove it, name another path or set \"overwrite\"",
            out.display()
        )));
    }
    Ok(())
}

/// A cell named apart from its first name because another input defined that name with other
/// content, or dropped because one defined it with the same.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Settled {
    /// The input it is in, counted from 1.
    pub input: usize,
    /// Its name with the input's prefix.
    pub name: String,
    /// Its new name, or the name of the cell it is one with.
    pub to: String,
}

/// One input as the run read it.
#[derive(Clone, Debug, PartialEq)]
pub struct InputReport {
    /// The layout.
    pub path: PathBuf,
    /// The cells read from it: its top cells, or the one named, with what they place.
    pub cells: u64,
    /// What its coordinates were multiplied by to reach the output's unit.
    pub scale: i64,
}

/// What a run wrote.
#[derive(Clone, Debug, PartialEq)]
pub struct ApplyReport {
    /// The output.
    pub out: PathBuf,
    /// Its format.
    pub format: Format,
    /// Its database unit, in micrometres.
    pub dbu: f64,
    /// Each input.
    pub inputs: Vec<InputReport>,
    /// Cells written.
    pub cells: u64,
    /// Shapes written, a repetition counted once.
    pub shapes: u64,
    /// Texts written, a repetition counted once.
    pub texts: u64,
    /// Placements written, a repetition counted once.
    pub instances: u64,
    /// Cells of a later input that were the same as a cell an earlier one defined by that name,
    /// and so were not written: each placement of one places the earlier cell.
    pub merged: Vec<Settled>,
    /// Cells of a later input renamed because an earlier one defined their name with other
    /// content.
    pub renamed: Vec<Settled>,
    /// Properties the output could not carry, and those of placements flattened away.
    pub dropped_properties: u64,
    /// Cuts of a clip that met a box but left no area inside it, and were dropped.
    pub degenerate_cuts: u64,
    /// The size of the output.
    pub bytes_out: u64,
}

impl ApplyReport {
    /// The report as every surface prints it.
    pub fn to_json(&self) -> serde_json::Value {
        let settled = |list: &[Settled]| {
            list.iter()
                .map(|s| serde_json::json!({ "input": s.input, "name": s.name, "to": s.to }))
                .collect::<Vec<_>>()
        };
        serde_json::json!({
            "out": self.out.display().to_string(),
            "format": self.format.name(),
            "dbu": self.dbu,
            "inputs": self.inputs.iter().map(|i| serde_json::json!({
                "path": i.path.display().to_string(),
                "cells": i.cells,
                "scale": i.scale,
            })).collect::<Vec<_>>(),
            "cells": self.cells,
            "shapes": self.shapes,
            "texts": self.texts,
            "instances": self.instances,
            "merged": settled(&self.merged),
            "renamed": settled(&self.renamed),
            "dropped": {
                "degenerate_cuts": self.degenerate_cuts,
                "properties": self.dropped_properties,
                // Not carried over, as opposed to counted.
                "text_orientation": true,
            },
            "bytes_out": self.bytes_out,
        })
    }
}

/// Runs `recipe` over `indexes`, one per input in order, as [`open_inputs`] gives them. The
/// output may be no input and no input's index.
pub fn apply(recipe: &Recipe, indexes: &[&Index]) -> Result<ApplyReport, OpError> {
    recipe.check()?;
    if indexes.len() != recipe.inputs.len() {
        return Err(OpError::new(
            ErrorCode::Internal,
            format!(
                "{} indexes were given for {} inputs",
                indexes.len(),
                recipe.inputs.len()
            ),
        ));
    }
    let out = &recipe.output.path;
    for (input, index) in recipe.inputs.iter().zip(indexes) {
        for (read, what) in [
            (input.path.as_path(), "an input"),
            (index.path(), "the index of an input"),
        ] {
            if same_file(out, read) {
                return Err(OpError::usage(format!(
                    "{} is {what}, and the output would overwrite it; give the output another \
                     path",
                    out.display()
                )));
            }
        }
    }
    let format = recipe.format()?;
    let unit = Unit::of(recipe, indexes)?;
    let tally = Tally::default();
    let merged = Merged::new(recipe, indexes, &unit.scales)?;
    let inputs: Vec<InputReport> = recipe
        .inputs
        .iter()
        .zip(&merged.included)
        .zip(&unit.scales)
        .map(|((input, cells), scale)| InputReport {
            path: input.path.clone(),
            cells: *cells,
            scale: *scale,
        })
        .collect();
    let (merged_cells, renamed) = (merged.merged.clone(), merged.renamed.clone());
    let mut layout: Box<dyn Layout + '_> = Box::new(merged);
    for (n, op) in recipe.ops.iter().enumerate() {
        layout = stage(layout, op, &tally).map_err(|e| e.at(format!("op {}", n + 1)))?;
    }
    let file_properties = indexes[0].file_properties()?;
    let counts = write_output(out, recipe.output.overwrite, unit.meters, unit.user, |w| {
        w.file_properties(&file_properties).map_err(write_err)?;
        let counts = write_layout(layout.as_ref(), w)?;
        Ok((counts, w.dropped_properties))
    })?;
    let (counts, dropped) = counts;
    let bytes_out = std::fs::metadata(out).map_or(0, |m| m.len());
    Ok(ApplyReport {
        out: out.clone(),
        format,
        dbu: unit.micrometres,
        inputs,
        cells: counts.cells,
        shapes: counts.shapes,
        texts: counts.texts,
        instances: counts.instances,
        merged: merged_cells,
        renamed,
        dropped_properties: dropped + tally.dropped_properties.get(),
        degenerate_cuts: tally.degenerate_cuts.get(),
        bytes_out,
    })
}

/// The output's unit and each input's whole-number scale to it.
struct Unit {
    meters: f64,
    user: f64,
    /// The unit in micrometres, as the decimal it was given or read as.
    micrometres: f64,
    scales: Vec<i64>,
}

/// `v` times ten to the `shift`, done on its decimal form to twelve significant digits, so no
/// binary noise is added and none a header carries is kept: a unit read as 9.999999999999998e-10
/// metres, as an OASIS unit of 1000 per micrometre is, is 0.001 micrometres, where multiplying
/// gives 0.0009999999999999998. No unit has more than twelve digits that mean anything.
fn shifted_decimal(v: f64, shift: i32) -> f64 {
    let text = format!("{v:.11e}");
    let Some((mantissa, exponent)) = text.split_once('e') else {
        return v;
    };
    let Ok(exponent) = exponent.parse::<i32>() else {
        return v;
    };
    format!("{mantissa}e{}", exponent + shift)
        .parse()
        .unwrap_or(v)
}

impl Unit {
    fn of(recipe: &Recipe, indexes: &[&Index]) -> Result<Unit, OpError> {
        let heads: Vec<(f64, f64)> = indexes
            .iter()
            .map(|i| {
                let h = i.header();
                (h.meters_per_dbu, h.user_units_per_dbu)
            })
            .collect();
        let close = |a: f64, b: f64| (a - b).abs() <= a.abs().max(b.abs()) * 1e-9;
        // An input's own header when the unit is one of theirs, so a unit that is not changed is
        // written with the bits it was read with.
        let (meters, user) = match recipe.output.dbu {
            None => heads
                .iter()
                .copied()
                .fold(heads[0], |a, b| if b.0 < a.0 { b } else { a }),
            Some(um) => {
                let m = shifted_decimal(um, -6);
                heads
                    .iter()
                    .copied()
                    .find(|h| close(h.0, m))
                    .unwrap_or((m, um))
            }
        };
        let mut scales = Vec::with_capacity(heads.len());
        for (n, (m, _)) in heads.iter().enumerate() {
            let ratio = m / meters;
            let whole = ratio.round();
            if whole < 1.0 || !close(ratio, whole) || whole > f64::from(u32::MAX) {
                return Err(OpError::usage(format!(
                    "input {}'s unit is {} micrometres, which is not a whole number of the \
                     output's {} micrometres; give the output a unit that divides every input's",
                    n + 1,
                    shifted_decimal(*m, 6),
                    shifted_decimal(meters, 6)
                )));
            }
            scales.push(whole as i64);
        }
        Ok(Unit {
            meters,
            user,
            micrometres: shifted_decimal(meters, 6),
            scales,
        })
    }
}

/// What the stages count as they pass items up.
#[derive(Default)]
struct Tally {
    dropped_properties: std::cell::Cell<u64>,
    degenerate_cuts: std::cell::Cell<u64>,
}

impl Tally {
    fn drop_properties(&self, n: usize) {
        self.dropped_properties
            .set(self.dropped_properties.get() + n as u64);
    }

    fn degenerate_cut(&self) {
        self.degenerate_cuts.set(self.degenerate_cuts.get() + 1);
    }
}

/// A cell of the merged layout: the input it is in and its id there.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
struct Key {
    input: u32,
    cell: CellId,
}

/// A placement in the merged layout, of a cell named by its key.
#[derive(Clone, Debug, PartialEq)]
struct Placed {
    child: Key,
    placement: Placement,
    rep: Option<Rep>,
}

/// One element of a cell on its way to the writer, with its properties.
enum Item {
    Shape(Shape, Vec<Property>),
    Text(TextItem, Vec<Property>),
    Instance(Placed, Vec<Property>),
}

type Sink<'s> = dyn FnMut(Item) -> Result<(), OpError> + 's;

/// The layout at one point of the run: the merged inputs, or an operation over what came before.
trait Layout {
    /// The top cells: cells the run started from that nothing places.
    fn roots(&self) -> &[Key];
    /// The cell's name here.
    fn name(&self, k: Key) -> Result<String, OpError>;
    /// Placed and never defined: written only as the name its placements give.
    fn ghost(&self, k: Key) -> bool;
    /// The cell's own properties.
    fn cell_properties(&self, k: Key) -> Result<Vec<Property>, OpError>;
    /// A box the cell's content lies within, or `None` for a cell with none.
    fn bbox(&self, k: Key) -> Result<Option<Rect>, OpError>;
    /// The cell's elements, each handed to `f`.
    fn content(&self, k: Key, f: &mut Sink) -> Result<(), OpError>;
    /// The cell named `name` here, defined or a ghost.
    fn find(&self, name: &str) -> Option<Key>;
    /// The cells writing starts from, which go out in key order with each cell they place: the
    /// top cells, or every cell the output holds when that is known without reading a cell, so
    /// that a layout read whole is written in the order of its cells, as `filter` always wrote it.
    fn starts(&self) -> Vec<Key> {
        self.roots().to_vec()
    }
}

fn unknown(name: &str) -> OpError {
    OpError::new(
        ErrorCode::UnknownCell,
        format!("no cell is named {name:?} at this point of the recipe"),
    )
}

fn overflow(what: &str) -> OpError {
    IndexError::CoordinateOverflow {
        cell: what.to_string(),
    }
    .into()
}

// ---------------------------------------------------------------------------------------------
// The inputs, merged.

struct In<'a> {
    index: &'a Index,
    rules: LayerRules,
    prefix: String,
    scale: i64,
}

struct Merged<'a> {
    inputs: Vec<In<'a>>,
    /// A cell that is one with another: a ghost another input defines, or a cell with the content
    /// of one an earlier input defined by its name.
    alias: HashMap<Key, Key>,
    /// The name of every cell that is not an alias.
    names: HashMap<Key, String>,
    by_name: HashMap<String, Key>,
    ghosts: HashMap<String, Key>,
    roots: Vec<Key>,
    /// Each input's starting cell when it names one, else every cell it reaches, each resolved.
    starts: Vec<Key>,
    /// How many cells each input brought in.
    included: Vec<u64>,
    merged: Vec<Settled>,
    renamed: Vec<Settled>,
}

impl<'a> Merged<'a> {
    fn new(recipe: &Recipe, indexes: &[&'a Index], scales: &[i64]) -> Result<Merged<'a>, OpError> {
        let mut inputs = Vec::new();
        for ((input, index), scale) in recipe.inputs.iter().zip(indexes).zip(scales) {
            inputs.push(In {
                index,
                rules: input.layers.rules()?,
                prefix: input.cell_prefix.clone(),
                scale: *scale,
            });
        }
        let mut m = Merged {
            inputs,
            alias: HashMap::new(),
            names: HashMap::new(),
            by_name: HashMap::new(),
            ghosts: HashMap::new(),
            roots: Vec::new(),
            starts: Vec::new(),
            included: Vec::new(),
            merged: Vec::new(),
            renamed: Vec::new(),
        };
        // Each input's starting cells and everything under them.
        let mut starts: Vec<Vec<CellId>> = Vec::new();
        let mut reached: Vec<BTreeSet<CellId>> = Vec::new();
        for (n, (input, index)) in recipe.inputs.iter().zip(indexes).enumerate() {
            let from = match &input.top {
                Some(name) => {
                    let id = index.cell_by_name(name).ok_or_else(|| {
                        OpError::new(
                            ErrorCode::UnknownCell,
                            format!("input {}: no cell is named {name:?}", n + 1),
                        )
                    })?;
                    vec![id]
                }
                None => index.top_cells(),
            };
            let mut seen = BTreeSet::new();
            let mut stack = from.clone();
            while let Some(id) = stack.pop() {
                if seen.insert(id) {
                    for (child, _) in index.child_counts(id)? {
                        stack.push(child);
                    }
                }
            }
            m.included.push(seen.len() as u64);
            starts.push(from);
            reached.push(seen);
        }
        // Names, input by input and in each input a cell after the cells it places, so a cell
        // is compared with the names its children were settled under: a defined name met again
        // is the same cell or a renamed one.
        let mut prints: HashMap<Key, u128> = HashMap::new();
        let mut ghosts: Vec<(Key, String)> = Vec::new();
        for (n, cells) in reached.iter().enumerate() {
            for id in children_first(indexes[n], cells)? {
                let k = Key {
                    input: n as u32,
                    cell: id,
                };
                let info = indexes[n].cell(id)?;
                // A ghost names a cell outside the input, so the input's prefix is not put on it.
                if info.ghost {
                    ghosts.push((k, info.name.to_string()));
                    continue;
                }
                let name = format!("{}{}", m.inputs[n].prefix, info.name);
                let Some(&first) = m.by_name.get(&name) else {
                    m.by_name.insert(name.clone(), k);
                    m.names.insert(k, name);
                    continue;
                };
                if m.same_content(first, k, &mut prints)? {
                    m.alias.insert(k, first);
                    m.merged.push(Settled {
                        input: n + 1,
                        to: name.clone(),
                        name,
                    });
                } else {
                    let mut to = format!("{name}_{}", n + 1);
                    while m.by_name.contains_key(&to) {
                        to = format!("{to}_{}", n + 1);
                    }
                    m.by_name.insert(to.clone(), k);
                    m.names.insert(k, to.clone());
                    m.renamed.push(Settled {
                        input: n + 1,
                        name,
                        to,
                    });
                }
            }
        }
        for (k, name) in ghosts {
            match m.by_name.get(&name) {
                Some(&defined) => {
                    m.alias.insert(k, defined);
                }
                None => {
                    m.ghosts.entry(name.clone()).or_insert(k);
                    m.names.insert(k, name);
                }
            }
        }
        // The top cells: where each input starts, unless a cell of another input places it.
        let mut placed: HashSet<Key> = HashSet::new();
        let mut children: HashMap<Key, Vec<Key>> = HashMap::new();
        for (n, cells) in reached.iter().enumerate() {
            for &id in cells {
                let k = Key {
                    input: n as u32,
                    cell: id,
                };
                if m.alias.contains_key(&k) {
                    continue;
                }
                let mut list = Vec::new();
                for (child, _) in indexes[n].child_counts(id)? {
                    let c = m.resolve(Key {
                        input: n as u32,
                        cell: child,
                    });
                    placed.insert(c);
                    list.push(c);
                }
                children.insert(k, list);
            }
        }
        let mut roots = Vec::new();
        for (n, from) in starts.iter().enumerate() {
            for &id in from {
                let k = m.resolve(Key {
                    input: n as u32,
                    cell: id,
                });
                if !placed.contains(&k) && !roots.contains(&k) {
                    roots.push(k);
                }
            }
        }
        roots.sort_unstable();
        m.roots = roots;
        let mut all = BTreeSet::new();
        for (n, input) in recipe.inputs.iter().enumerate() {
            let cells: Vec<CellId> = if input.top.is_some() {
                starts[n].clone()
            } else {
                reached[n].iter().copied().collect()
            };
            all.extend(cells.into_iter().map(|cell| {
                m.resolve(Key {
                    input: n as u32,
                    cell,
                })
            }));
        }
        m.starts = all.into_iter().collect();
        no_cycle(&children, &m)?;
        Ok(m)
    }

    fn resolve(&self, k: Key) -> Key {
        self.alias.get(&k).copied().unwrap_or(k)
    }

    /// Whether two defined cells hold the same content as the run reads them: through each one's
    /// layer map and at its scale, every shape, text and placement with its properties, the
    /// cell's own properties, and each placement by the name the cell it places is written
    /// under. A fingerprint of that tells most cells apart; two that agree on it are compared
    /// item by item, so nothing is merged on a hash alone.
    fn same_content(
        &self,
        a: Key,
        b: Key,
        prints: &mut HashMap<Key, u128>,
    ) -> Result<bool, OpError> {
        for k in [a, b] {
            if let std::collections::hash_map::Entry::Vacant(slot) = prints.entry(k) {
                slot.insert(self.print(k)?);
            }
        }
        if prints[&a] != prints[&b] {
            return Ok(false);
        }
        Ok(self.items(a)? == self.items(b)?)
    }

    /// The name a cell is written under, as far as names are settled: a ghost's is its own.
    fn settled_name(&self, k: Key) -> Result<String, OpError> {
        let k = self.resolve(k);
        if let Some(name) = self.names.get(&k) {
            return Ok(name.clone());
        }
        Ok(self.index(k).cell(k.cell)?.name.to_string())
    }

    /// Each item of the cell as bytes, its own properties first, the rest in sorted order.
    fn items(&self, k: Key) -> Result<Vec<Vec<u8>>, OpError> {
        let mut own = Bytes::default();
        own.props(&self.index(k).properties(k.cell)?.cell);
        let mut out = vec![own.0];
        self.content(k, &mut |item| {
            out.push(self.encode(&item)?);
            Ok(())
        })?;
        out[1..].sort_unstable();
        Ok(out)
    }

    /// A fingerprint of [`Merged::items`], taken without holding them: one hash per item,
    /// sorted, then hashed together.
    fn print(&self, k: Key) -> Result<u128, OpError> {
        let mut own = Bytes::default();
        own.props(&self.index(k).properties(k.cell)?.cell);
        let mut hashes: Vec<u128> = Vec::new();
        self.content(k, &mut |item| {
            hashes.push(xxh3_128(&self.encode(&item)?));
            Ok(())
        })?;
        hashes.sort_unstable();
        let mut all = Xxh3::new();
        all.update(&own.0);
        for h in hashes {
            all.update(&h.to_le_bytes());
        }
        Ok(all.digest128())
    }

    fn encode(&self, item: &Item) -> Result<Vec<u8>, OpError> {
        let mut b = Bytes::default();
        match item {
            Item::Shape(s, p) => {
                b.u(0);
                b.key(s.key);
                match &s.geometry {
                    Geometry::Rect(r) => {
                        b.u(0);
                        b.points(&[r.min, r.max]);
                    }
                    Geometry::Polygon(points) => {
                        b.u(1);
                        b.points(points);
                    }
                }
                b.rep(s.rep.as_ref());
                b.props(p);
            }
            Item::Text(t, p) => {
                b.u(1);
                b.key(t.key);
                b.bytes(t.string.as_bytes());
                b.points(&[t.at]);
                b.rep(t.rep.as_ref());
                b.props(p);
            }
            Item::Instance(i, p) => {
                b.u(2);
                b.bytes(self.settled_name(i.child)?.as_bytes());
                let pl = &i.placement;
                b.points(&[pl.at]);
                b.u(u64::from(pl.mirror_x));
                b.f(pl.angle_deg);
                b.f(pl.magnification);
                b.rep(i.rep.as_ref());
                b.props(p);
            }
        }
        Ok(b.0)
    }

    fn index(&self, k: Key) -> &'a Index {
        self.inputs[k.input as usize].index
    }
}

/// Refuses a merged layout in which a cell places itself, through cells of two inputs.
fn no_cycle(children: &HashMap<Key, Vec<Key>>, m: &Merged) -> Result<(), OpError> {
    // 0 unseen, 1 open, 2 done.
    let mut state: HashMap<Key, u8> = HashMap::new();
    for &start in children.keys() {
        if state.get(&start).copied().unwrap_or(0) != 0 {
            continue;
        }
        let mut stack: Vec<(Key, usize)> = vec![(start, 0)];
        state.insert(start, 1);
        while let Some((k, next)) = stack.pop() {
            let list = children.get(&k).map_or(&[][..], Vec::as_slice);
            if let Some(&c) = list.get(next) {
                stack.push((k, next + 1));
                match state.get(&c).copied().unwrap_or(0) {
                    0 => {
                        state.insert(c, 1);
                        stack.push((c, 0));
                    }
                    1 => {
                        let name = m.names.get(&c).cloned().unwrap_or_default();
                        return Err(IndexError::CycleDetected(name).into());
                    }
                    _ => {}
                }
            } else {
                state.insert(k, 2);
            }
        }
    }
    Ok(())
}

/// The cells of `cells` in an order that puts every cell after the cells it places.
fn children_first(index: &Index, cells: &BTreeSet<CellId>) -> Result<Vec<CellId>, OpError> {
    let mut out = Vec::with_capacity(cells.len());
    let mut done: HashSet<CellId> = HashSet::new();
    for &start in cells {
        if done.contains(&start) {
            continue;
        }
        // Each entry is a cell and whether its children have been pushed.
        let mut stack = vec![(start, false)];
        while let Some((id, expanded)) = stack.pop() {
            if expanded {
                if done.insert(id) {
                    out.push(id);
                }
                continue;
            }
            if done.contains(&id) {
                continue;
            }
            stack.push((id, true));
            for (child, _) in index.child_counts(id)? {
                if !done.contains(&child) {
                    stack.push((child, false));
                }
            }
        }
    }
    Ok(out)
}

/// Every field of an item, written out so two items are equal exactly when their bytes are.
#[derive(Default)]
struct Bytes(Vec<u8>);

impl Bytes {
    fn u(&mut self, v: u64) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }

    fn i(&mut self, v: i64) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }

    fn f(&mut self, v: f64) {
        self.u(v.to_bits());
    }

    fn bytes(&mut self, v: &[u8]) {
        self.u(v.len() as u64);
        self.0.extend_from_slice(v);
    }

    fn points(&mut self, points: &[Point]) {
        self.u(points.len() as u64);
        for p in points {
            self.i(p.x);
            self.i(p.y);
        }
    }

    fn key(&mut self, k: crate::model::LayerKey) {
        self.u(k.layer);
        self.u(k.datatype);
    }

    fn rep(&mut self, rep: Option<&Rep>) {
        match rep {
            None => self.u(0),
            Some(Rep::Grid {
                cols,
                rows,
                col_step,
                row_step,
            }) => {
                self.u(1);
                self.u(*cols);
                self.u(*rows);
                self.points(&[*col_step, *row_step]);
            }
            Some(Rep::Explicit(offsets)) => {
                self.u(2);
                self.points(offsets);
            }
        }
    }

    fn props(&mut self, props: &[Property]) {
        self.u(props.len() as u64);
        for p in props {
            self.bytes(p.name.as_bytes());
            self.u(p.values.len() as u64);
            for v in &p.values {
                match v {
                    PropertyValue::Real(x) => {
                        self.u(0);
                        self.f(*x);
                    }
                    PropertyValue::UInt(x) => {
                        self.u(1);
                        self.u(*x);
                    }
                    PropertyValue::SInt(x) => {
                        self.u(2);
                        self.i(*x);
                    }
                    PropertyValue::String(x) => {
                        self.u(3);
                        self.bytes(x.as_bytes());
                    }
                    PropertyValue::Bytes(x) => {
                        self.u(4);
                        self.bytes(x);
                    }
                }
            }
        }
    }
}

fn scaled(p: Point, k: i64) -> Option<Point> {
    Some(Point::new(p.x.checked_mul(k)?, p.y.checked_mul(k)?))
}

fn scaled_rep(rep: &Rep, k: i64) -> Option<Rep> {
    Some(match rep {
        Rep::Grid {
            cols,
            rows,
            col_step,
            row_step,
        } => Rep::Grid {
            cols: *cols,
            rows: *rows,
            col_step: scaled(*col_step, k)?,
            row_step: scaled(*row_step, k)?,
        },
        Rep::Explicit(o) => Rep::Explicit(o.iter().map(|p| scaled(*p, k)).collect::<Option<_>>()?),
    })
}

fn scaled_geometry(g: &Geometry, k: i64) -> Option<Geometry> {
    Some(match g {
        Geometry::Rect(r) => Geometry::Rect(Rect {
            min: scaled(r.min, k)?,
            max: scaled(r.max, k)?,
        }),
        Geometry::Polygon(points) => Geometry::Polygon(
            points
                .iter()
                .map(|p| scaled(*p, k))
                .collect::<Option<_>>()?,
        ),
    })
}

impl Layout for Merged<'_> {
    fn roots(&self) -> &[Key] {
        &self.roots
    }

    fn name(&self, k: Key) -> Result<String, OpError> {
        self.names
            .get(&self.resolve(k))
            .cloned()
            .ok_or_else(|| OpError::new(ErrorCode::Internal, "a cell of the run has no name"))
    }

    fn ghost(&self, k: Key) -> bool {
        let k = self.resolve(k);
        self.index(k).cell(k.cell).is_ok_and(|c| c.ghost)
    }

    fn cell_properties(&self, k: Key) -> Result<Vec<Property>, OpError> {
        Ok(self.index(k).properties(k.cell)?.cell)
    }

    fn bbox(&self, k: Key) -> Result<Option<Rect>, OpError> {
        let input = &self.inputs[k.input as usize];
        let Some(b) = input.index.cell(k.cell)?.bbox else {
            return Ok(None);
        };
        Ok(Some(Rect {
            min: scaled(b.min, input.scale).ok_or_else(|| overflow("a box"))?,
            max: scaled(b.max, input.scale).ok_or_else(|| overflow("a box"))?,
        }))
    }

    fn content(&self, k: Key, f: &mut Sink) -> Result<(), OpError> {
        let input = &self.inputs[k.input as usize];
        let (index, scale) = (input.index, input.scale);
        let props = index.properties(k.cell)?;
        let of = |r: Option<crate::model::PropertyRef>| {
            r.map_or_else(Vec::new, |r| props.element(r).to_vec())
        };
        let name = index.cell(k.cell)?.name;
        let mut failure: Option<OpError> = None;
        let mut give = |item: Result<Item, OpError>, f: &mut Sink| match item.and_then(&mut *f) {
            Ok(()) => Control::Continue,
            Err(e) => {
                failure = Some(e);
                Control::Stop
            }
        };
        index.cell_content_stream(k.cell, &mut |item| {
            let mut control = Control::Continue;
            match item {
                CellItem::Shape(s) => input.rules.each(s.key, |key| {
                    if control == Control::Stop {
                        return;
                    }
                    let shape = (|| {
                        Some(Shape {
                            key,
                            geometry: scaled_geometry(&s.geometry, scale)?,
                            rep: s
                                .rep
                                .as_ref()
                                .map_or(Some(None), |r| scaled_rep(r, scale).map(Some))?,
                            properties: None,
                        })
                    })()
                    .ok_or_else(|| overflow(name));
                    control = give(shape.map(|s2| Item::Shape(s2, of(s.properties))), f);
                }),
                CellItem::Text(t) => input.rules.each(t.key, |key| {
                    if control == Control::Stop {
                        return;
                    }
                    let text = (|| {
                        Some(TextItem {
                            key,
                            string: t.string.clone(),
                            at: scaled(t.at, scale)?,
                            rep: t
                                .rep
                                .as_ref()
                                .map_or(Some(None), |r| scaled_rep(r, scale).map(Some))?,
                            properties: None,
                        })
                    })()
                    .ok_or_else(|| overflow(name));
                    control = give(text.map(|t2| Item::Text(t2, of(t.properties))), f);
                }),
                CellItem::Instance(i) => {
                    let placed = index
                        .cell_by_name(&i.child)
                        .ok_or_else(|| IndexError::UnknownCell(i.child.clone()).into())
                        .and_then(|child| {
                            let child = self.resolve(Key {
                                input: k.input,
                                cell: child,
                            });
                            let placement = Placement {
                                at: scaled(i.placement.at, scale).ok_or_else(|| overflow(name))?,
                                ..i.placement
                            };
                            let rep = i
                                .rep
                                .as_ref()
                                .map(|r| scaled_rep(r, scale).ok_or_else(|| overflow(name)))
                                .transpose()?;
                            Ok(Item::Instance(
                                Placed {
                                    child,
                                    placement,
                                    rep,
                                },
                                of(i.properties),
                            ))
                        });
                    control = give(placed, f);
                }
            }
            control
        })?;
        failure.map_or(Ok(()), Err)
    }

    fn find(&self, name: &str) -> Option<Key> {
        self.by_name
            .get(name)
            .or_else(|| self.ghosts.get(name))
            .copied()
    }

    fn starts(&self) -> Vec<Key> {
        self.starts.clone()
    }
}

// ---------------------------------------------------------------------------------------------
// Geometry through a transform.

/// The quadrant of a rotation that is a right angle, within the tolerance the engine uses.
fn quadrant(deg: f64) -> Option<i64> {
    let q = (deg / 90.0).round();
    ((deg - q * 90.0).abs() <= 1e-9).then(|| (q as i64).rem_euclid(4))
}

/// A transform every point of the grid goes to a point of the grid by, exactly: a right angle, a
/// whole magnification and a whole displacement. Applied in integers.
#[derive(Clone, Copy, Debug)]
struct Exact {
    mirror: bool,
    quadrant: i64,
    scale: i64,
    dx: i64,
    dy: i64,
}

impl Exact {
    fn of(t: &Transform) -> Option<Exact> {
        let whole = |v: f64| (v.fract() == 0.0 && v.abs() < 9e15).then_some(v as i64);
        let scale = whole(t.magnification).filter(|s| *s >= 1)?;
        Some(Exact {
            mirror: t.mirror_x,
            quadrant: quadrant(t.rotation_deg)?,
            scale,
            dx: whole(t.dx)?,
            dy: whole(t.dy)?,
        })
    }

    fn linear(self) -> Exact {
        Exact {
            dx: 0,
            dy: 0,
            ..self
        }
    }

    fn point(&self, p: Point) -> Option<Point> {
        let (x, y) = (i128::from(p.x), i128::from(p.y));
        let y = if self.mirror { -y } else { y };
        let s = i128::from(self.scale);
        let (x, y) = (x * s, y * s);
        let (x, y) = match self.quadrant {
            0 => (x, y),
            1 => (-y, x),
            2 => (-x, -y),
            _ => (y, -x),
        };
        Some(Point::new(
            i64::try_from(x + i128::from(self.dx)).ok()?,
            i64::try_from(y + i128::from(self.dy)).ok()?,
        ))
    }

    fn rect(&self, r: &Rect) -> Option<Rect> {
        Some(Rect::from_points(self.point(r.min)?, self.point(r.max)?))
    }

    fn rep(&self, rep: &Rep) -> Option<Rep> {
        let l = self.linear();
        Some(match rep {
            Rep::Grid {
                cols,
                rows,
                col_step,
                row_step,
            } => Rep::Grid {
                cols: *cols,
                rows: *rows,
                col_step: l.point(*col_step)?,
                row_step: l.point(*row_step)?,
            },
            Rep::Explicit(o) => {
                Rep::Explicit(o.iter().map(|p| l.point(*p)).collect::<Option<_>>()?)
            }
        })
    }
}

/// Every offset of a repetition, `(0, 0)` alone without one, one at a time.
fn copies(rep: Option<&Rep>) -> impl Iterator<Item = Point> + use<'_> {
    let zero = Rect {
        min: Point::new(0, 0),
        max: Point::new(0, 0),
    };
    offsets_in(&zero, rep, None)
}

fn corners(g: &Geometry) -> Vec<Point> {
    match g {
        Geometry::Rect(r) => vec![
            r.min,
            Point::new(r.max.x, r.min.y),
            r.max,
            Point::new(r.min.x, r.max.y),
        ],
        Geometry::Polygon(p) => p.clone(),
    }
}

fn shifted(p: Point, o: Point) -> Option<Point> {
    Some(Point::new(p.x.checked_add(o.x)?, p.y.checked_add(o.y)?))
}

fn as_geometry(points: Vec<Point>) -> Geometry {
    let poly = Polygon { points };
    match poly.as_axis_aligned_rect() {
        Some(r) => Geometry::Rect(r),
        None => Geometry::Polygon(poly.points),
    }
}

/// `s` moved by `t`, handed to `f`: one shape, its repetition kept, when `t` is exact; else one
/// polygon per copy, each vertex rounded to the grid, made one at a time.
fn shape_through(
    s: &Shape,
    t: &Transform,
    name: &str,
    f: &mut dyn FnMut(Shape) -> Result<(), OpError>,
) -> Result<(), OpError> {
    if let Some(e) = Exact::of(t) {
        let geometry = match &s.geometry {
            Geometry::Rect(r) => e.rect(r).map(Geometry::Rect),
            Geometry::Polygon(p) => p
                .iter()
                .map(|q| e.point(*q))
                .collect::<Option<_>>()
                .map(Geometry::Polygon),
        }
        .ok_or_else(|| overflow(name))?;
        let rep = s
            .rep
            .as_ref()
            .map(|r| e.rep(r).ok_or_else(|| overflow(name)))
            .transpose()?;
        return f(Shape {
            geometry,
            rep,
            ..s.clone()
        });
    }
    let points = corners(&s.geometry);
    for o in copies(s.rep.as_ref()) {
        let moved = points
            .iter()
            .map(|p| shifted(*p, o).map(|p| t.apply(p)))
            .collect::<Option<Vec<_>>>()
            .ok_or_else(|| overflow(name))?;
        f(Shape {
            geometry: as_geometry(moved),
            rep: None,
            ..s.clone()
        })?;
    }
    Ok(())
}

/// `x` moved by `t`, handed to `f` as [`shape_through`] hands a shape.
fn text_through(
    x: &TextItem,
    t: &Transform,
    name: &str,
    f: &mut dyn FnMut(TextItem) -> Result<(), OpError>,
) -> Result<(), OpError> {
    if let Some(e) = Exact::of(t) {
        let at = e.point(x.at).ok_or_else(|| overflow(name))?;
        let rep = x
            .rep
            .as_ref()
            .map(|r| e.rep(r).ok_or_else(|| overflow(name)))
            .transpose()?;
        return f(TextItem {
            at,
            rep,
            ..x.clone()
        });
    }
    for o in copies(x.rep.as_ref()) {
        let at = shifted(x.at, o).ok_or_else(|| overflow(name))?;
        f(TextItem {
            at: t.apply(at),
            rep: None,
            ..x.clone()
        })?;
    }
    Ok(())
}

fn is_identity(t: &Transform) -> bool {
    *t == Transform::IDENTITY
}

/// `p` placed inside a cell that is itself moved by `t`: the one placement that puts the child
/// where `p` then `t` put it. Exact when `t` is; otherwise the position is rounded to the grid, and
/// so is the repetition: a grid whose steps `t` sends to whole steps stays a grid, and any other
/// becomes one offset per copy, each rounded, refused past [`MAX_EXPANDED`] copies.
fn placed_through(p: &Placed, t: &Transform, name: &str) -> Result<Placed, OpError> {
    if is_identity(t) {
        return Ok(p.clone());
    }
    let whole = p.placement.transform(Point::new(0, 0)).then(t);
    let at = round_coordinate(whole.dx)
        .zip(round_coordinate(whole.dy))
        .map(|(x, y)| Point::new(x, y))
        .ok_or_else(|| overflow(name))?;
    let rep = match (&p.rep, Exact::of(t)) {
        (None, _) => None,
        (Some(r), Some(e)) => Some(e.rep(r).ok_or_else(|| overflow(name))?),
        (Some(r), None) => Some(rep_through(r, t, name)?),
    };
    Ok(Placed {
        child: p.child,
        placement: Placement {
            at,
            mirror_x: whole.mirror_x,
            angle_deg: whole.rotation_deg,
            magnification: whole.magnification,
        },
        rep,
    })
}

/// A repetition moved by the linear part of a transform that is not exact.
fn rep_through(r: &Rep, t: &Transform, name: &str) -> Result<Rep, OpError> {
    let linear = Transform {
        dx: 0.0,
        dy: 0.0,
        ..*t
    };
    let whole_step = |step: Point| {
        let (x, y) = linear.apply_f64(step.x as f64, step.y as f64);
        let near = |v: f64| (v - v.round()).abs() <= 1e-9 * v.abs().max(1.0);
        (near(x) && near(y))
            .then(|| round_coordinate(x).zip(round_coordinate(y)))
            .flatten()
            .map(|(x, y)| Point::new(x, y))
    };
    if let Rep::Grid {
        cols,
        rows,
        col_step,
        row_step,
    } = r
        && let (Some(col_step), Some(row_step)) = (whole_step(*col_step), whole_step(*row_step))
    {
        return Ok(Rep::Grid {
            cols: *cols,
            rows: *rows,
            col_step,
            row_step,
        });
    }
    if r.count() > MAX_EXPANDED {
        return Err(IndexError::TooManyInstances {
            cell: name.to_string(),
            count: r.count(),
            limit: MAX_EXPANDED,
        }
        .into());
    }
    Ok(Rep::Explicit(
        copies(Some(r)).map(|o| linear.apply(o)).collect(),
    ))
}

fn round_coordinate(v: f64) -> Option<i64> {
    let r = v.round();
    (r.is_finite() && r >= i64::MIN as f64 && r < i64::MAX as f64).then_some(r as i64)
}

/// The transform of one copy of a placement, then `outer`.
fn copy_transform(p: &Placed, offset: Point, outer: &Transform) -> Transform {
    p.placement.transform(offset).then(outer)
}

// ---------------------------------------------------------------------------------------------
// The operations.

fn stage<'a>(
    inner: Box<dyn Layout + 'a>,
    op: &Op,
    tally: &'a Tally,
) -> Result<Box<dyn Layout + 'a>, OpError> {
    let named = |inner: &dyn Layout, cells: &[String]| -> Result<HashSet<Key>, OpError> {
        cells
            .iter()
            .map(|c| inner.find(c).ok_or_else(|| unknown(c)))
            .collect()
    };
    Ok(match op {
        Op::Flatten { cells, depth } => {
            let targets = if cells.is_empty() {
                inner.roots().iter().copied().collect()
            } else {
                named(inner.as_ref(), cells)?
            };
            Box::new(Flatten {
                inner,
                targets,
                depth: *depth,
                tally,
            })
        }
        Op::RenameCells(rename) => Box::new(Renamed::new(inner, rename)?),
        Op::MapLayers(map) => Box::new(Mapped {
            inner,
            rules: map.rules()?,
        }),
        Op::Transform(t) => Box::new(Moved::new(inner, *t)),
        Op::Prune { cells } => {
            let pruned = named(inner.as_ref(), cells)?;
            let roots = inner
                .roots()
                .iter()
                .copied()
                .filter(|k| !pruned.contains(k))
                .collect::<Vec<_>>();
            if roots.is_empty() {
                return Err(OpError::usage(
                    "prune leaves out every top cell, and the output would hold nothing; keep \
                     one of them",
                ));
            }
            Box::new(Pruned {
                inner,
                pruned,
                roots,
            })
        }
        Op::Clip { boxes } => {
            let boxes = boxes
                .iter()
                .map(|b| clip_box(*b))
                .collect::<Result<Vec<_>, _>>()?;
            let roots = inner.roots().iter().copied().collect();
            Box::new(Clipped {
                inner,
                boxes,
                roots,
                tally,
            })
        }
    })
}

/// The methods an operation that does not change them passes to the layout below.
macro_rules! pass {
    (roots) => {
        fn roots(&self) -> &[Key] {
            self.inner.roots()
        }
    };
    (name) => {
        fn name(&self, k: Key) -> Result<String, OpError> {
            self.inner.name(k)
        }
    };
    (ghost) => {
        fn ghost(&self, k: Key) -> bool {
            self.inner.ghost(k)
        }
    };
    (cell_properties) => {
        fn cell_properties(&self, k: Key) -> Result<Vec<Property>, OpError> {
            self.inner.cell_properties(k)
        }
    };
    (bbox) => {
        fn bbox(&self, k: Key) -> Result<Option<Rect>, OpError> {
            self.inner.bbox(k)
        }
    };
    (find) => {
        fn find(&self, name: &str) -> Option<Key> {
            self.inner.find(name)
        }
    };
    (starts) => {
        fn starts(&self) -> Vec<Key> {
            self.inner.starts()
        }
    };
}

struct Renamed<'a> {
    inner: Box<dyn Layout + 'a>,
    rename: Rename,
    /// For a map: each new name to the old one.
    back: HashMap<String, String>,
}

impl<'a> Renamed<'a> {
    fn new(inner: Box<dyn Layout + 'a>, rename: &Rename) -> Result<Renamed<'a>, OpError> {
        let mut back = HashMap::new();
        for (from, to) in rename.map.iter().flatten() {
            if inner.find(from).is_none() {
                return Err(unknown(from));
            }
            if let Some(other) = back.insert(to.clone(), from.clone()) {
                return Err(OpError::usage(format!(
                    "rename_cells gives {other:?} and {from:?} the one name {to:?}"
                )));
            }
        }
        Ok(Renamed {
            inner,
            rename: rename.clone(),
            back,
        })
    }
}

impl Layout for Renamed<'_> {
    pass!(roots);
    pass!(starts);
    pass!(ghost);
    pass!(cell_properties);
    pass!(bbox);

    /// A map renames the cells it names, ghosts among them; a prefix or a suffix every defined
    /// cell, and no ghost, which names a cell outside the layout.
    fn name(&self, k: Key) -> Result<String, OpError> {
        let name = self.inner.name(k)?;
        let r = &self.rename;
        if let Some(map) = &r.map {
            return Ok(map.get(&name).cloned().unwrap_or(name));
        }
        if self.inner.ghost(k) {
            return Ok(name);
        }
        Ok(if let Some(p) = &r.prefix {
            format!("{p}{name}")
        } else if let Some(s) = &r.suffix {
            format!("{name}{s}")
        } else {
            name
        })
    }

    fn content(&self, k: Key, f: &mut Sink) -> Result<(), OpError> {
        self.inner.content(k, f)
    }

    fn find(&self, name: &str) -> Option<Key> {
        let r = &self.rename;
        if let Some(map) = &r.map {
            if let Some(old) = self.back.get(name) {
                return self.inner.find(old);
            }
            if map.contains_key(name) {
                return None;
            }
            return self.inner.find(name);
        }
        let old = match (&r.prefix, &r.suffix) {
            (Some(p), _) => name.strip_prefix(p.as_str()),
            (_, Some(s)) => name.strip_suffix(s.as_str()),
            _ => Some(name),
        };
        old.and_then(|old| self.inner.find(old))
            .filter(|k| !self.inner.ghost(*k))
            .or_else(|| self.inner.find(name).filter(|k| self.inner.ghost(*k)))
    }
}

struct Mapped<'a> {
    inner: Box<dyn Layout + 'a>,
    rules: LayerRules,
}

impl Layout for Mapped<'_> {
    pass!(roots);
    pass!(starts);
    pass!(name);
    pass!(ghost);
    pass!(cell_properties);
    pass!(bbox);
    pass!(find);

    fn content(&self, k: Key, f: &mut Sink) -> Result<(), OpError> {
        self.inner.content(k, &mut |item| match item {
            Item::Shape(s, p) => {
                let mut result = Ok(());
                self.rules.each(s.key, |key| {
                    if result.is_ok() {
                        result = f(Item::Shape(Shape { key, ..s.clone() }, p.clone()));
                    }
                });
                result
            }
            Item::Text(t, p) => {
                let mut result = Ok(());
                self.rules.each(t.key, |key| {
                    if result.is_ok() {
                        result = f(Item::Text(TextItem { key, ..t.clone() }, p.clone()));
                    }
                });
                result
            }
            other => f(other),
        })
    }
}

struct Pruned<'a> {
    inner: Box<dyn Layout + 'a>,
    pruned: HashSet<Key>,
    roots: Vec<Key>,
}

impl Layout for Pruned<'_> {
    pass!(name);
    pass!(ghost);
    pass!(cell_properties);
    pass!(bbox);

    fn roots(&self) -> &[Key] {
        &self.roots
    }

    fn content(&self, k: Key, f: &mut Sink) -> Result<(), OpError> {
        self.inner.content(k, &mut |item| match item {
            Item::Instance(p, _) if self.pruned.contains(&p.child) => Ok(()),
            other => f(other),
        })
    }

    fn find(&self, name: &str) -> Option<Key> {
        self.inner.find(name).filter(|k| !self.pruned.contains(k))
    }
}

/// [`Op::Transform`]: every cell's content moved by the linear part, the offset added in the top
/// cells, and each placement turned so that it still places its cell where it did relative to
/// the rest.
struct Moved<'a> {
    inner: Box<dyn Layout + 'a>,
    linear: Exact,
    offset: Point,
    roots: HashSet<Key>,
}

impl<'a> Moved<'a> {
    fn new(inner: Box<dyn Layout + 'a>, t: TransformOp) -> Moved<'a> {
        let roots = inner.roots().iter().copied().collect();
        Moved {
            inner,
            linear: Exact {
                mirror: t.mirror_x,
                quadrant: i64::from(t.rotate / 90),
                scale: i64::from(t.scale),
                dx: 0,
                dy: 0,
            },
            offset: Point::new(t.offset[0], t.offset[1]),
            roots,
        }
    }

    fn of(&self, k: Key) -> Exact {
        if self.roots.contains(&k) {
            Exact {
                dx: self.offset.x,
                dy: self.offset.y,
                ..self.linear
            }
        } else {
            self.linear
        }
    }

    /// The angle a placement turned by `angle` (mirrored or not) has once both it and what it
    /// places are turned by the linear part: the placement conjugated by it.
    fn angle(&self, angle: f64, mirrored: bool) -> f64 {
        let phi = (self.linear.quadrant * 90) as f64;
        let turned = match (self.linear.mirror, mirrored) {
            (false, false) => return angle,
            (false, true) => angle + 2.0 * phi,
            (true, false) => -angle,
            (true, true) => 2.0 * phi - angle,
        };
        let r = turned.rem_euclid(360.0);
        if r >= 360.0 { 0.0 } else { r }
    }
}

impl Layout for Moved<'_> {
    pass!(roots);
    pass!(starts);
    pass!(name);
    pass!(ghost);
    pass!(cell_properties);
    pass!(find);

    fn bbox(&self, k: Key) -> Result<Option<Rect>, OpError> {
        let Some(b) = self.inner.bbox(k)? else {
            return Ok(None);
        };
        Ok(Some(self.of(k).rect(&b).ok_or_else(|| overflow("a box"))?))
    }

    fn content(&self, k: Key, f: &mut Sink) -> Result<(), OpError> {
        let e = self.of(k);
        let name = self.inner.name(k)?;
        let off = || overflow(&name);
        self.inner.content(k, &mut |item| match item {
            Item::Shape(s, p) => {
                let geometry = match &s.geometry {
                    Geometry::Rect(r) => Geometry::Rect(e.rect(r).ok_or_else(off)?),
                    Geometry::Polygon(points) => Geometry::Polygon(
                        points
                            .iter()
                            .map(|q| e.point(*q))
                            .collect::<Option<_>>()
                            .ok_or_else(off)?,
                    ),
                };
                let rep = s
                    .rep
                    .as_ref()
                    .map(|r| e.rep(r).ok_or_else(off))
                    .transpose()?;
                f(Item::Shape(Shape { geometry, rep, ..s }, p))
            }
            Item::Text(t, p) => {
                let at = e.point(t.at).ok_or_else(off)?;
                let rep = t
                    .rep
                    .as_ref()
                    .map(|r| e.rep(r).ok_or_else(off))
                    .transpose()?;
                f(Item::Text(TextItem { at, rep, ..t }, p))
            }
            Item::Instance(i, p) => {
                let at = e.point(i.placement.at).ok_or_else(off)?;
                let rep = i
                    .rep
                    .as_ref()
                    .map(|r| e.rep(r).ok_or_else(off))
                    .transpose()?;
                let placement = Placement {
                    at,
                    angle_deg: self.angle(i.placement.angle_deg, i.placement.mirror_x),
                    ..i.placement
                };
                f(Item::Instance(
                    Placed {
                        child: i.child,
                        placement,
                        rep,
                    },
                    p,
                ))
            }
        })
    }
}

/// [`Op::Flatten`].
struct Flatten<'a> {
    inner: Box<dyn Layout + 'a>,
    targets: HashSet<Key>,
    depth: Option<u32>,
    tally: &'a Tally,
}

impl Flatten<'_> {
    /// Hands `f` the content of `k` moved by `t`, with what it places flattened `left` levels
    /// further (every level for `None`).
    fn expand(
        &self,
        k: Key,
        t: &Transform,
        left: Option<u32>,
        f: &mut Sink,
    ) -> Result<(), OpError> {
        let name = self.inner.name(k).unwrap_or_default();
        let mut placements: Vec<(Placed, Vec<Property>)> = Vec::new();
        self.inner.content(k, &mut |item| match item {
            Item::Shape(s, p) => {
                if is_identity(t) {
                    return f(Item::Shape(s, p));
                }
                shape_through(&s, t, &name, &mut |moved| f(Item::Shape(moved, p.clone())))
            }
            Item::Text(x, p) => {
                if is_identity(t) {
                    return f(Item::Text(x, p));
                }
                text_through(&x, t, &name, &mut |moved| f(Item::Text(moved, p.clone())))
            }
            Item::Instance(i, p) => {
                placements.push((i, p));
                Ok(())
            }
        })?;
        for (i, p) in placements {
            if left == Some(0) || self.inner.ghost(i.child) {
                f(Item::Instance(placed_through(&i, t, &name)?, p))?;
                continue;
            }
            self.tally.drop_properties(p.len());
            for o in copies(i.rep.as_ref()) {
                let inner_t = copy_transform(&i, o, t);
                self.expand(i.child, &inner_t, left.map(|d| d - 1), f)?;
            }
        }
        Ok(())
    }
}

impl Layout for Flatten<'_> {
    pass!(roots);
    pass!(name);
    pass!(ghost);
    pass!(cell_properties);
    pass!(bbox);
    pass!(find);

    fn content(&self, k: Key, f: &mut Sink) -> Result<(), OpError> {
        if self.targets.contains(&k) {
            self.expand(k, &Transform::IDENTITY, self.depth, f)
        } else {
            self.inner.content(k, f)
        }
    }
}

/// [`Op::Clip`].
struct Clipped<'a> {
    inner: Box<dyn Layout + 'a>,
    boxes: Vec<Rect>,
    roots: HashSet<Key>,
    tally: &'a Tally,
}

/// The offsets of `rep` at which `base`, moved by `t`, may meet `region`: those at which `base`
/// meets the region moved back, widened by what rounding can move a vertex. Every offset when `t`
/// has no inverse.
fn near<'r>(
    base: &Rect,
    rep: Option<&'r Rep>,
    t: &Transform,
    region: &Rect,
) -> impl Iterator<Item = Point> + use<'r> {
    let back = if is_identity(t) {
        Some(*region)
    } else {
        // A vertex `t` moves is rounded by half a unit at most, which is 1 / (2 magnification)
        // units before it.
        let m = (1.0 / t.magnification).ceil().min(1e9) as i64 + 1;
        t.inverse()
            .and_then(|i| i.apply_rect(region))
            .and_then(|r| {
                Some(Rect {
                    min: Point::new(r.min.x.checked_sub(m)?, r.min.y.checked_sub(m)?),
                    max: Point::new(r.max.x.checked_add(m)?, r.max.y.checked_add(m)?),
                })
            })
    };
    offsets_in(base, rep, back.as_ref())
}

/// `p` moved by `t`: exactly when `t` is exact, else rounded to the grid.
fn moved(p: Point, t: &Transform, exact: Option<Exact>) -> Option<Point> {
    match exact {
        Some(e) => e.point(p),
        None => Some(t.apply(p)),
    }
}

impl Clipped<'_> {
    /// The first box `p` is in, which is the one box a point on the edge two boxes share is
    /// written in.
    fn owner(&self, p: Point) -> Option<usize> {
        self.boxes.iter().position(|b| b.contains(p))
    }

    /// Every copy of `s`, moved by `t`, that meets box `j`, cut to it.
    fn cut_shape(
        &self,
        s: &Shape,
        t: &Transform,
        j: usize,
        p: &[Property],
        f: &mut Sink,
    ) -> Result<(), OpError> {
        let bx = &self.boxes[j];
        let exact = Exact::of(t);
        let points = corners(&s.geometry);
        for o in near(&s.geometry.bbox(), s.rep.as_ref(), t, bx) {
            let copy = points
                .iter()
                .map(|q| moved(shifted(*q, o)?, t, exact))
                .collect::<Option<Vec<_>>>()
                .ok_or_else(|| overflow("a shape"))?;
            match cut(&copy, bx) {
                Some(geometry) => f(Item::Shape(
                    Shape {
                        geometry,
                        rep: None,
                        ..s.clone()
                    },
                    p.to_vec(),
                ))?,
                None => {
                    if Rect::bounding(copy.iter().copied()).is_some_and(|b| b.intersects(bx)) {
                        self.tally.degenerate_cut();
                    }
                }
            }
        }
        Ok(())
    }

    /// Every copy of `x`, moved by `t`, whose point is in box `j` and in no box before it, so a
    /// text on an edge two boxes share is written once.
    fn keep_text(
        &self,
        x: &TextItem,
        t: &Transform,
        j: usize,
        p: &[Property],
        f: &mut Sink,
    ) -> Result<(), OpError> {
        let exact = Exact::of(t);
        let base = Rect {
            min: x.at,
            max: x.at,
        };
        for o in near(&base, x.rep.as_ref(), t, &self.boxes[j]) {
            let at = shifted(x.at, o)
                .and_then(|a| moved(a, t, exact))
                .ok_or_else(|| overflow("a text"))?;
            if self.owner(at) == Some(j) {
                f(Item::Text(
                    TextItem {
                        at,
                        rep: None,
                        ..x.clone()
                    },
                    p.to_vec(),
                ))?;
            }
        }
        Ok(())
    }

    /// The content of `k`, moved by `t`, cut to box `j`, with what it places flattened. Only the
    /// copies that reach the box are visited.
    fn flatten_cut(&self, k: Key, t: &Transform, j: usize, f: &mut Sink) -> Result<(), OpError> {
        let bx = self.boxes[j];
        let mut placements: Vec<(Placed, Vec<Property>)> = Vec::new();
        self.inner.content(k, &mut |item| match item {
            Item::Shape(s, p) => self.cut_shape(&s, t, j, &p, f),
            Item::Text(x, p) => self.keep_text(&x, t, j, &p, f),
            Item::Instance(i, p) => {
                placements.push((i, p));
                Ok(())
            }
        })?;
        for (i, p) in placements {
            let Some(cb) = self
                .inner
                .bbox(i.child)?
                .filter(|_| !self.inner.ghost(i.child))
            else {
                continue;
            };
            self.tally.drop_properties(p.len());
            let b0 = i
                .placement
                .transform(Point::new(0, 0))
                .apply_rect(&cb)
                .ok_or_else(|| overflow("a box"))?;
            for o in near(&b0, i.rep.as_ref(), t, &bx) {
                let ct = copy_transform(&i, o, t);
                let placed = ct.apply_rect(&cb).ok_or_else(|| overflow("a box"))?;
                if placed.intersects(&bx) {
                    self.flatten_cut(i.child, &ct, j, f)?;
                }
            }
        }
        Ok(())
    }

    /// One placement of a top cell: each copy inside a box kept, a grid's inside copies as one
    /// grid as `rectilis clip` keeps them, and each copy that crosses an edge flattened and cut.
    /// Only the copies that meet a box are visited.
    fn placement(&self, i: &Placed, p: &[Property], f: &mut Sink) -> Result<(), OpError> {
        // A ghost has nothing to write, and a cell with no geometry nothing to cut.
        let Some(cb) = self
            .inner
            .bbox(i.child)?
            .filter(|_| !self.inner.ghost(i.child))
        else {
            return Ok(());
        };
        let t0 = i.placement.transform(Point::new(0, 0));
        let b0 = t0.apply_rect(&cb).ok_or_else(|| overflow("a box"))?;
        let orthogonal = t0.is_orthogonal();
        // A box moved by other than a right angle is rounded, so keep one unit clear of the edge
        // before calling a copy inside.
        let m = i64::from(!orthogonal);
        let inside = |b: &Rect, c: &Rect| {
            b.min.x + m <= c.min.x
                && c.max.x <= b.max.x - m
                && b.min.y + m <= c.min.y
                && c.max.y <= b.max.y - m
        };
        let at = |o: Point| shifted(i.placement.at, o).ok_or_else(|| overflow("a placement"));
        let keep = |o: Point, rep: Option<Rep>, f: &mut Sink| {
            f(Item::Instance(
                Placed {
                    child: i.child,
                    placement: Placement {
                        at: at(o)?,
                        ..i.placement
                    },
                    rep,
                },
                p.to_vec(),
            ))
        };
        let several = self.boxes.len() > 1;
        let mut flattened = false;
        if several && (b0.width() == 0 || b0.height() == 0) {
            // A copy with no area can lie on the edge two boxes share, inside both: copy by
            // copy, each taken by the first box it meets.
            for (j, bx) in self.boxes.iter().enumerate() {
                for o in offsets_in(&b0, i.rep.as_ref(), Some(bx)) {
                    let c = b0.translate(o.x, o.y).ok_or_else(|| overflow("a box"))?;
                    if self.boxes[..j].iter().any(|b| b.intersects(&c)) {
                        continue;
                    }
                    if self.boxes.iter().any(|b| inside(b, &c)) {
                        keep(o, None, f)?;
                        continue;
                    }
                    for (n, b) in self.boxes.iter().enumerate().skip(j) {
                        if b.intersects(&c) {
                            flattened = true;
                            self.flatten_cut(i.child, &i.placement.transform(o), n, f)?;
                        }
                    }
                }
            }
        } else {
            for (j, bx) in self.boxes.iter().enumerate() {
                classify(
                    &b0,
                    i.rep.as_ref(),
                    bx,
                    orthogonal,
                    several,
                    &|| overflow("a placement"),
                    &mut |copies| match copies {
                        Copies::Inside(o, rep) => keep(o, rep, f),
                        Copies::Crossing(o) => {
                            // A copy inside another box is that box's to keep.
                            if several {
                                let c = b0.translate(o.x, o.y).ok_or_else(|| overflow("a box"))?;
                                let elsewhere = self
                                    .boxes
                                    .iter()
                                    .enumerate()
                                    .any(|(n, b)| n != j && inside(b, &c));
                                if elsewhere {
                                    return Ok(());
                                }
                            }
                            flattened = true;
                            self.flatten_cut(i.child, &i.placement.transform(o), j, f)
                        }
                    },
                )?;
            }
        }
        if flattened {
            self.tally.drop_properties(p.len());
        }
        Ok(())
    }
}

impl Layout for Clipped<'_> {
    pass!(roots);
    pass!(name);
    pass!(ghost);
    pass!(cell_properties);
    pass!(find);

    fn bbox(&self, k: Key) -> Result<Option<Rect>, OpError> {
        let Some(b) = self.inner.bbox(k)? else {
            return Ok(None);
        };
        if !self.roots.contains(&k) {
            return Ok(Some(b));
        }
        Ok(self
            .boxes
            .iter()
            .filter_map(|x| x.intersection(&b))
            .reduce(|a, c| a.union(&c)))
    }

    fn content(&self, k: Key, f: &mut Sink) -> Result<(), OpError> {
        if !self.roots.contains(&k) {
            return self.inner.content(k, f);
        }
        let mut placements: Vec<(Placed, Vec<Property>)> = Vec::new();
        self.inner.content(k, &mut |item| match item {
            Item::Shape(s, p) => {
                for j in 0..self.boxes.len() {
                    self.cut_shape(&s, &Transform::IDENTITY, j, &p, f)?;
                }
                Ok(())
            }
            Item::Text(x, p) => {
                for j in 0..self.boxes.len() {
                    self.keep_text(&x, &Transform::IDENTITY, j, &p, f)?;
                }
                Ok(())
            }
            Item::Instance(i, p) => {
                placements.push((i, p));
                Ok(())
            }
        })?;
        for (i, p) in placements {
            self.placement(&i, &p, f)?;
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------------------------------
// Writing.

#[derive(Default)]
struct Counts {
    cells: u64,
    shapes: u64,
    texts: u64,
    instances: u64,
}

/// Writes every cell the top cells of `layout` place, each once, in key order as they are met.
fn write_layout(layout: &dyn Layout, w: &mut OutputWriter) -> Result<Counts, OpError> {
    let mut pending: BTreeSet<Key> = layout.starts().into_iter().collect();
    let mut done: HashSet<Key> = HashSet::new();
    let mut written: HashMap<String, Key> = HashMap::new();
    let mut names: HashMap<Key, String> = HashMap::new();
    // The ghosts placed, by name: each must name no cell that is written.
    let mut ghosts: HashMap<String, Key> = HashMap::new();
    let mut counts = Counts::default();
    while let Some(k) = pending.pop_first() {
        if !done.insert(k) || layout.ghost(k) {
            continue;
        }
        let name = layout.name(k)?;
        if written.insert(name.clone(), k).is_some() {
            return Err(OpError::usage(format!(
                "two cells would be written as {name:?}; rename one of them"
            )));
        }
        w.begin_cell(&name, &layout.cell_properties(k)?)
            .map_err(write_err)?;
        layout.content(k, &mut |item| match item {
            Item::Shape(s, p) => {
                counts.shapes += 1;
                w.shape(&s, &p).map_err(write_err)
            }
            Item::Text(t, p) => {
                counts.texts += 1;
                w.text(&t, &p).map_err(write_err)
            }
            Item::Instance(i, p) => {
                counts.instances += 1;
                if !done.contains(&i.child) {
                    pending.insert(i.child);
                }
                let child = match names.get(&i.child) {
                    Some(n) => n.clone(),
                    None => {
                        let n = layout.name(i.child)?;
                        names.insert(i.child, n.clone());
                        if layout.ghost(i.child) {
                            ghosts.insert(n.clone(), i.child);
                        }
                        n
                    }
                };
                w.instance(
                    &InstanceRef {
                        child,
                        placement: i.placement,
                        rep: i.rep,
                        properties: None,
                    },
                    &p,
                )
                .map_err(write_err)
            }
        })?;
        w.end_cell().map_err(write_err)?;
        counts.cells += 1;
    }
    if let Some(name) = ghosts.keys().find(|n| written.contains_key(*n)) {
        return Err(OpError::usage(format!(
            "{name:?} would name both a cell written and one placed but never defined; rename one \
             of them"
        )));
    }
    Ok(counts)
}
