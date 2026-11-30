// SPDX-License-Identifier: MIT OR Apache-2.0
//! `rectilis filter`: a layout restricted to some layers, cell by cell, with the hierarchy intact.
//!
//! A recipe of one input read through a layer map that keeps the layers asked for and drops the
//! rest, run by [`rectilis_index::layout_ops::apply`]: shapes and texts on other layers are dropped
//! and every instance is kept, so a cell left without geometry stays defined and no reference
//! dangles. With `--top`, only that cell and the cells below it are written. Instances come out
//! in index order, not file order. Properties carry over, but for those GDSII has no place for (a
//! cell's, the file's, and any that is not a numbered attribute) and the file's standard ones
//! (`S_`), which describe the whole input; each is counted in `dropped.properties`. Not carried
//! over: text orientation and presentation, GDSII NODE elements and the original form of paths.
//! References to cells the file never defines are kept as written.
use std::collections::BTreeMap;
use std::time::Instant;

use rectilis_index::layer_map::layer_key_text;
use rectilis_index::layout_ops::apply::apply;
use rectilis_index::layout_ops::recipe::{self, Input, RECIPE_VERSION, Recipe, Targets, Unlisted};
use rectilis_index::open_or_build;
use serde_json::{Value, json};

use crate::args::{FilterArgs, Global, LayerMap, resolve_layers};
use crate::cmd::{CliError, emit_warnings, index_err, index_for, index_options, progress_printer};
use crate::output::check_output;
use crate::rss;

pub fn run(args: &FilterArgs, g: &Global) -> Result<Value, CliError> {
    let Some(specs) = &args.layers else {
        return Err(CliError::usage(
            "filter needs --layers, for example --layers 1/0,2/0".to_string(),
        ));
    };
    check_output(&args.out)?;
    let start = Instant::now();
    let opts = index_options(g)?;
    let mut progress = progress_printer(g.quiet);
    let (index, report) = open_or_build(
        &args.file,
        index_for(g, &args.file)?.as_deref(),
        &opts,
        &mut progress,
    )
    .map_err(index_err(&args.file))?;
    emit_warnings(g, &report.warnings);

    let keep = resolve_layers(specs, &index, &LayerMap::of(g).map_err(CliError::usage)?)
        .map_err(CliError::usage)?;
    if let Some(name) = &args.top {
        crate::cmd::pick_top(&index, Some(name))?;
    }
    let map: BTreeMap<String, Targets> = keep
        .iter()
        .map(|k| (layer_key_text(*k), Targets::One(layer_key_text(*k))))
        .collect();
    let recipe = Recipe {
        rectilis_recipe: RECIPE_VERSION,
        inputs: vec![Input {
            path: args.file.clone(),
            top: args.top.clone(),
            layers: recipe::LayerMap {
                map,
                unlisted: Unlisted::Drop,
            },
            cell_prefix: String::new(),
        }],
        ops: Vec::new(),
        output: recipe::Output {
            path: args.out.clone(),
            format: None,
            dbu: None,
            overwrite: g.overwrite,
        },
    };
    let done = apply(&recipe, &[&index])?;
    Ok(json!({
        "out": args.out.display().to_string(),
        "cells": done.cells,
        "shapes": done.shapes,
        "texts": done.texts,
        "instances": done.instances,
        "dropped": {
            "properties": done.dropped_properties,
            // Not carried over, as opposed to counted.
            "text_orientation": true,
        },
        "bytes_out": done.bytes_out,
        "elapsed_ms": u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX),
        "peak_rss_bytes": rss::peak_rss_bytes(),
        "warnings": report.warnings,
    }))
}
