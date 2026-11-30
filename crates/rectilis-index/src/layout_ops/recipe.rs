// SPDX-License-Identifier: MIT OR Apache-2.0
//! A recipe: the inputs, the operations and the output of one file-to-file run, as JSON.
//!
//! One document says the same thing on every surface: `rectilis apply` reads it from a file,
//! Python and C take it as text, and a recorded session that ran it replays it. [`Recipe::parse`]
//! reads and checks it; [`super::apply::apply`] runs it.
//!
//! ```json
//! {
//!   "rectilis_recipe": 1,
//!   "inputs": [
//!     { "path": "chip.gds", "top": "chip", "cell_prefix": "",
//!       "layers": { "map": { "68/20": "168/20", "81/4": [] }, "unlisted": "keep" } }
//!   ],
//!   "ops": [
//!     { "op": "flatten", "cells": ["chip"], "depth": 2 },
//!     { "op": "rename_cells", "prefix": "A_" },
//!     { "op": "map_layers", "map": { "66/20": ["66/20", "1066/20"] } },
//!     { "op": "transform", "rotate": 90, "mirror_x": false, "scale": 2, "offset": [0, 0] },
//!     { "op": "prune", "cells": ["fill"] },
//!     { "op": "clip", "boxes": [[0, 0, 1000, 1000]] }
//!   ],
//!   "output": { "path": "out.oas", "format": "oasis", "dbu": 0.001, "overwrite": false }
//! }
//! ```
//!
//! Every field but `inputs`, an input's `path` and `output.path` may be left out. The meaning of
//! each, and what is decided when two inputs name one cell, is on [`Input`], [`Op`] and
//! [`Output`].
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use rectilis_geom::{Point, Rect};
use serde::{Deserialize, Serialize};

use super::OpError;
use super::writer::OutputKind;
use crate::layer_map::{LayerRules, parse_layer_key};

/// The version of the recipe document this reads and writes.
pub const RECIPE_VERSION: u32 = 1;

fn version() -> u32 {
    RECIPE_VERSION
}

/// One run: read the inputs, apply the operations in order, write the output.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Recipe {
    /// The version of the document, [`RECIPE_VERSION`] when left out.
    #[serde(default = "version")]
    pub rectilis_recipe: u32,
    /// The layouts read, merged into one in this order.
    pub inputs: Vec<Input>,
    /// What is done to the merged layout, in order.
    #[serde(default)]
    pub ops: Vec<Op>,
    /// Where the result goes.
    pub output: Output,
}

/// A layout read into the run.
///
/// Its cells are named `cell_prefix` and then their own name. A name another input defined first
/// is settled by content as the run reads it, through each input's layer map and at its scale:
/// every element with its properties, the cell's properties and the names of the cells it places,
/// compared item by item. The same content is one cell, and the later input's is dropped and placed by the earlier one's;
/// different content keeps both, the later one renamed `NAME_N` with `N` its input's place counted
/// from 1 (and a further `_N` while that is taken too), and the report lists each. A cell an input
/// places but does not define takes the definition another input gives it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Input {
    /// The layout, GDSII or OASIS. Relative to the folder of the recipe file when the recipe was
    /// read from one, else to the working folder.
    pub path: PathBuf,
    /// The one cell to read, with everything it places. Left out, every top cell of the layout.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub top: Option<String>,
    /// The layer map the input is read through. Left out, every layer as it is.
    #[serde(default, skip_serializing_if = "LayerMap::is_default")]
    pub layers: LayerMap,
    /// Put in front of the name of every cell of this input, before names are settled.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub cell_prefix: String,
}

/// A layer map as a recipe writes it: each layer `LAYER/DATATYPE` to one layer, a list of
/// layers (none drops it, several copy it), and what happens to the layers it does not list.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LayerMap {
    /// The layers listed, each to where it goes.
    #[serde(default)]
    pub map: BTreeMap<String, Targets>,
    /// The layers not listed: `keep` (the default) or `drop`.
    #[serde(default)]
    pub unlisted: Unlisted,
}

impl LayerMap {
    fn is_default(&self) -> bool {
        *self == LayerMap::default()
    }

    /// The map as numbers, or the first entry that is not a layer.
    pub fn rules(&self) -> Result<LayerRules, OpError> {
        let mut map = BTreeMap::new();
        for (from, to) in &self.map {
            let key = parse_layer_key(from).map_err(|e| OpError::usage(e.to_string()))?;
            let targets: Vec<&String> = match to {
                Targets::One(one) => vec![one],
                Targets::Many(many) => many.iter().collect(),
            };
            let mut keys = Vec::with_capacity(targets.len());
            for t in targets {
                let k = parse_layer_key(t).map_err(|e| OpError::usage(e.to_string()))?;
                if !keys.contains(&k) {
                    keys.push(k);
                }
            }
            if map.insert(key, keys).is_some() {
                return Err(OpError::usage(format!(
                    "the layer map lists {from:?} twice, as two spellings of one layer"
                )));
            }
        }
        Ok(LayerRules {
            map,
            drop_unlisted: self.unlisted == Unlisted::Drop,
        })
    }
}

/// Where one layer of a [`LayerMap`] goes: one layer, or a list of them.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Targets {
    /// One layer: the layer is renumbered.
    One(String),
    /// None (the layer is dropped) or several (it is copied).
    Many(Vec<String>),
}

/// What a [`LayerMap`] does with a layer it does not list.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Unlisted {
    /// Keep it as it is.
    #[default]
    Keep,
    /// Leave it out.
    Drop,
}

/// One operation on the layout, applied to what the operations before it left.
///
/// Cells are named as they are at that point: after the prefixes of the inputs, the names
/// settled between them and every rename before. Coordinates are in database units of the output.
/// The output holds the cells its top cells place; a cell that no longer is placed, because it was
/// flattened into its parents or a parent was pruned, is not written.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum Op {
    /// Put what the cells place into the cells themselves, `depth` levels down (every level when
    /// left out). `cells` left out or empty is the top cells. An element keeps its properties;
    /// a placement flattened away loses its own, which are counted as dropped.
    Flatten {
        /// The cells to flatten.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        cells: Vec<String>,
        /// How many levels to flatten.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        depth: Option<u32>,
    },
    /// Rename cells, the placements of them following.
    RenameCells(Rename),
    /// Send each layer through a layer map.
    MapLayers(LayerMap),
    /// Rotate, mirror, scale and move the whole layout.
    Transform(TransformOp),
    /// Leave cells out, with every placement of them.
    Prune {
        /// The cells to leave out.
        cells: Vec<String>,
    },
    /// Keep what lies inside any of the boxes, `[x1, y1, x2, y2]`, which may touch and may not
    /// overlap. A top cell's own shapes are cut at the boxes; a placement of a cell inside one box
    /// is kept whole, and one that crosses an edge is flattened and cut. A text is kept when its
    /// point is inside a box. Cut and flattened elements keep their properties.
    Clip {
        /// The boxes.
        boxes: Vec<[i64; 4]>,
    },
}

/// How [`Op::RenameCells`] renames: exactly one of a map, a prefix or a suffix.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Rename {
    /// Each name to its new one; a cell not listed keeps its name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub map: Option<BTreeMap<String, String>>,
    /// Put in front of every name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prefix: Option<String>,
    /// Put after every name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub suffix: Option<String>,
}

fn one() -> u32 {
    1
}

fn is_one(v: &u32) -> bool {
    *v == 1
}

fn is_zero(v: &u32) -> bool {
    *v == 0
}

fn is_false(v: &bool) -> bool {
    !*v
}

fn is_origin(v: &[i64; 2]) -> bool {
    *v == [0, 0]
}

/// [`Op::Transform`]: mirror about the x axis, then scale, then rotate counter-clockwise about
/// the origin, then move, as a placement does. Every placement keeps its place relative to what
/// it places, so the layout turns as one piece and every cell stays one cell.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TransformOp {
    /// Degrees counter-clockwise: 0, 90, 180 or 270.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub rotate: u32,
    /// Mirror about the x axis first.
    #[serde(default, skip_serializing_if = "is_false")]
    pub mirror_x: bool,
    /// A whole number, at least 1.
    #[serde(default = "one", skip_serializing_if = "is_one")]
    pub scale: u32,
    /// Added last, to the top cells only.
    #[serde(default, skip_serializing_if = "is_origin")]
    pub offset: [i64; 2],
}

/// Where the result is written.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Output {
    /// The file, `.oas`, `.oasis`, `.gds`, `.gds2` or `.gdsii`. Relative as [`Input::path`] is.
    /// It may not be a file the run reads.
    pub path: PathBuf,
    /// `oasis` or `gds`, which must agree with the extension. Left out, the extension decides.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub format: Option<Format>,
    /// The database unit, in micrometres. Left out, the finest of the inputs'. Each input's unit
    /// must be a whole number of it, and its coordinates are multiplied by that number.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dbu: Option<f64>,
    /// Let the output replace a layout already at its path, which is otherwise refused.
    #[serde(default, skip_serializing_if = "is_false")]
    pub overwrite: bool,
}

/// The format of the output.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Format {
    /// Strict-mode OASIS.
    Oasis,
    /// GDSII.
    Gds,
}

impl Format {
    /// The writer's format.
    pub fn kind(self) -> OutputKind {
        match self {
            Format::Oasis => OutputKind::Oasis,
            Format::Gds => OutputKind::Gds,
        }
    }

    /// As a recipe and a report spell it.
    pub fn name(self) -> &'static str {
        match self {
            Format::Oasis => "oasis",
            Format::Gds => "gds",
        }
    }

    fn of(kind: OutputKind) -> Format {
        match kind {
            OutputKind::Oasis => Format::Oasis,
            OutputKind::Gds => Format::Gds,
        }
    }
}

impl Recipe {
    /// Reads a recipe from JSON text and checks it ([`Recipe::check`]); relative paths stay as
    /// they are written.
    pub fn parse(text: &str) -> Result<Recipe, OpError> {
        let recipe: Recipe = serde_json::from_str(text)
            .map_err(|e| OpError::usage(format!("the recipe is not one: {e}")))?;
        recipe.check()?;
        Ok(recipe)
    }

    /// Reads the recipe file at `path`, its relative paths taken from the file's folder.
    pub fn read(path: &Path) -> Result<Recipe, OpError> {
        let text = std::fs::read_to_string(path)
            .map_err(|e| OpError::io(format!("{}: {e}", path.display())))?;
        let recipe = Recipe::parse(&text).map_err(|e| e.at(path.display()))?;
        let dir = path.parent().unwrap_or(Path::new(""));
        Ok(recipe.relative_to(dir))
    }

    /// The same recipe with every relative path taken from `dir`.
    pub fn relative_to(mut self, dir: &Path) -> Recipe {
        let join = |p: &mut PathBuf| {
            if p.is_relative() && !dir.as_os_str().is_empty() {
                *p = dir.join(&*p);
            }
        };
        for input in &mut self.inputs {
            join(&mut input.path);
        }
        join(&mut self.output.path);
        self
    }

    /// The recipe as JSON, which [`Recipe::parse`] reads back to the same recipe.
    pub fn to_json(&self) -> String {
        serde_json::to_string_pretty(self).expect("a recipe always serialises")
    }

    /// The format the output is written in: `output.format`, else the extension's.
    pub fn format(&self) -> Result<Format, OpError> {
        let by_name = OutputKind::of(&self.output.path).map(Format::of);
        match (self.output.format, by_name) {
            (Some(f), Some(e)) if f != e => Err(OpError::usage(format!(
                "{}: the output's format is {} and its extension says {}; make them agree",
                self.output.path.display(),
                f.name(),
                e.name()
            ))),
            (_, Some(e)) => Ok(e),
            (_, None) => Err(OpError::usage(format!(
                "{}: the output extension must be .oas, .oasis, .gds, .gds2 or .gdsii",
                self.output.path.display()
            ))),
        }
    }

    /// Refuses, as `invalid_argument`, what no run of the recipe could do: another version, no
    /// input, a layer or a box that is not one, a rename that is not exactly one of its forms, a
    /// rotation that is not a right angle, a scale under 1, overlapping clip boxes or an output
    /// whose format the extension does not agree with. Names are checked when the run meets them.
    pub fn check(&self) -> Result<(), OpError> {
        if self.rectilis_recipe != RECIPE_VERSION {
            return Err(OpError::usage(format!(
                "this is recipe version {}, and only version {RECIPE_VERSION} is read",
                self.rectilis_recipe
            )));
        }
        if self.inputs.is_empty() {
            return Err(OpError::usage("the recipe names no input"));
        }
        for (n, input) in self.inputs.iter().enumerate() {
            input
                .layers
                .rules()
                .map_err(|e| e.at(format!("input {}", n + 1)))?;
        }
        for (n, op) in self.ops.iter().enumerate() {
            check_op(op).map_err(|e| e.at(format!("op {}", n + 1)))?;
        }
        if let Some(dbu) = self.output.dbu
            && !(dbu.is_finite() && dbu > 0.0)
        {
            return Err(OpError::usage(format!(
                "the output's dbu is {dbu} micrometres, and it must be a positive number"
            )));
        }
        self.format()?;
        Ok(())
    }
}

fn check_op(op: &Op) -> Result<(), OpError> {
    match op {
        Op::Flatten { .. } => Ok(()),
        Op::RenameCells(r) => {
            let forms = usize::from(r.map.is_some())
                + usize::from(r.prefix.is_some())
                + usize::from(r.suffix.is_some());
            if forms != 1 {
                return Err(OpError::usage(
                    "rename_cells takes exactly one of map, prefix and suffix",
                ));
            }
            if let Some(map) = &r.map
                && let Some((from, _)) = map.iter().find(|(_, to)| to.is_empty())
            {
                return Err(OpError::usage(format!(
                    "rename_cells would give {from:?} an empty name"
                )));
            }
            Ok(())
        }
        Op::MapLayers(map) => map.rules().map(drop),
        Op::Transform(t) => {
            if !matches!(t.rotate, 0 | 90 | 180 | 270) {
                return Err(OpError::usage(format!(
                    "transform rotates by {} degrees, and only 0, 90, 180 or 270 keep the \
                     geometry on the grid",
                    t.rotate
                )));
            }
            if t.scale == 0 {
                return Err(OpError::usage(
                    "transform scales by 0, which leaves nothing; the scale is a whole number of \
                     at least 1",
                ));
            }
            Ok(())
        }
        Op::Prune { .. } => Ok(()),
        Op::Clip { boxes } => {
            if boxes.is_empty() {
                return Err(OpError::usage(
                    "clip names no box, which would keep nothing; give at least one",
                ));
            }
            let rects = boxes
                .iter()
                .map(|b| clip_box(*b))
                .collect::<Result<Vec<_>, _>>()?;
            for (i, a) in rects.iter().enumerate() {
                for b in &rects[..i] {
                    let x = a.min.x.max(b.min.x) < a.max.x.min(b.max.x);
                    let y = a.min.y.max(b.min.y) < a.max.y.min(b.max.y);
                    if x && y {
                        return Err(OpError::usage(
                            "two clip boxes overlap, and what is in both would be kept twice; \
                             boxes may touch but not overlap",
                        ));
                    }
                }
            }
            Ok(())
        }
    }
}

/// A clip box, `[x1, y1, x2, y2]` with `x1 < x2` and `y1 < y2`.
pub fn clip_box(b: [i64; 4]) -> Result<Rect, OpError> {
    let [x1, y1, x2, y2] = b;
    if x1 >= x2 || y1 >= y2 {
        return Err(OpError::usage(format!(
            "clip box {b:?} has no area; write it [x1, y1, x2, y2] with x1 < x2 and y1 < y2"
        )));
    }
    Ok(Rect {
        min: Point::new(x1, y1),
        max: Point::new(x2, y2),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::ErrorCode;

    const FULL: &str = r#"{
      "rectilis_recipe": 1,
      "inputs": [
        { "path": "chip.gds", "top": "chip", "cell_prefix": "A_",
          "layers": { "map": { "68/20": "168/20", "81/4": [] }, "unlisted": "keep" } },
        { "path": "lib.gds" }
      ],
      "ops": [
        { "op": "flatten", "cells": ["chip"], "depth": 2 },
        { "op": "rename_cells", "prefix": "P_" },
        { "op": "map_layers", "map": { "66/20": ["66/20", "1066/20"] }, "unlisted": "drop" },
        { "op": "transform", "rotate": 90, "mirror_x": true, "scale": 2, "offset": [5, -5] },
        { "op": "prune", "cells": ["fill"] },
        { "op": "clip", "boxes": [[0, 0, 10, 10], [10, 0, 20, 10]] }
      ],
      "output": { "path": "out.oas", "format": "oasis", "dbu": 0.001, "overwrite": true }
    }"#;

    #[test]
    fn every_field_reads_and_writes_back_the_same() {
        let r = Recipe::parse(FULL).unwrap();
        assert_eq!(r.inputs.len(), 2);
        assert_eq!(r.ops.len(), 6);
        assert_eq!(
            r.ops[3],
            Op::Transform(TransformOp {
                rotate: 90,
                mirror_x: true,
                scale: 2,
                offset: [5, -5]
            })
        );
        let rules = r.inputs[0].layers.rules().unwrap();
        assert_eq!(rules.map.len(), 2);
        let again = Recipe::parse(&r.to_json()).unwrap();
        assert_eq!(again, r);
        assert_eq!(r.format().unwrap(), Format::Oasis);
    }

    #[test]
    fn the_least_recipe_is_an_input_and_an_output() {
        let r =
            Recipe::parse(r#"{"inputs":[{"path":"a.gds"}],"output":{"path":"b.gds"}}"#).unwrap();
        assert_eq!(r.rectilis_recipe, RECIPE_VERSION);
        assert!(r.ops.is_empty());
        assert_eq!(r.format().unwrap(), Format::Gds);
        // What is left out is not written back either.
        assert!(!r.to_json().contains("cell_prefix"));
    }

    #[test]
    fn relative_paths_follow_the_recipe_file() {
        let r = Recipe::parse(r#"{"inputs":[{"path":"a.gds"}],"output":{"path":"/abs/b.gds"}}"#)
            .unwrap()
            .relative_to(Path::new("/work"));
        assert_eq!(r.inputs[0].path, Path::new("/work/a.gds"));
        assert_eq!(r.output.path, Path::new("/abs/b.gds"));
    }

    #[test]
    fn what_no_run_could_do_is_refused_as_usage() {
        let base = |ops: &str, output: &str| {
            format!(r#"{{"inputs":[{{"path":"a.gds"}}],"ops":[{ops}],"output":{output}}}"#)
        };
        let out = r#"{"path":"b.oas"}"#;
        for (ops, output) in [
            (r#"{"op":"rename_cells"}"#, out),
            (r#"{"op":"rename_cells","prefix":"a","suffix":"b"}"#, out),
            (r#"{"op":"rename_cells","map":{"a":""}}"#, out),
            (r#"{"op":"transform","rotate":45}"#, out),
            (r#"{"op":"transform","scale":0}"#, out),
            (r#"{"op":"clip","boxes":[]}"#, out),
            (r#"{"op":"clip","boxes":[[0,0,0,10]]}"#, out),
            (r#"{"op":"clip","boxes":[[0,0,10,10],[5,5,15,15]]}"#, out),
            (r#"{"op":"map_layers","map":{"68":"1/0"}}"#, out),
            (
                r#"{"op":"map_layers","map":{"68/20":"1/0","68/020":"2/0"}}"#,
                out,
            ),
            (r#"{"op":"explode"}"#, out),
            (r#"{"op":"prune","cells":[],"extra":1}"#, out),
            ("", r#"{"path":"b.txt"}"#),
            ("", r#"{"path":"b.oas","format":"gds"}"#),
            ("", r#"{"path":"b.oas","dbu":0}"#),
        ] {
            let text = base(ops, output);
            let e = Recipe::parse(&text).expect_err(&text);
            assert_eq!(e.code, ErrorCode::InvalidArgument, "{text}: {e}");
        }
        let e = Recipe::parse(
            r#"{"rectilis_recipe":2,"inputs":[{"path":"a"}],"output":{"path":"b.oas"}}"#,
        )
        .unwrap_err();
        assert!(e.message.contains("version 2"), "{e}");
        assert!(Recipe::parse(r#"{"inputs":[],"output":{"path":"b.oas"}}"#).is_err());
    }
}
