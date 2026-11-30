// SPDX-License-Identifier: MIT OR Apache-2.0
//! `rectilis clip`: the part of a layout inside a box, written as GDSII or OASIS.
//!
//! The work is [`rectilis_index::layout_ops::clip`], which says what is kept, flattened and
//! dropped; this reads the arguments and prints the report.
use std::time::Instant;

use rectilis_index::layout_ops::clip::clip_into;
use rectilis_index::open_or_build;
use rectilis_index::query::LayerFilter;
use rectilis_index::sizing::{check_held, held_ceiling};
use serde_json::{Value, json};

use crate::args::{ClipArgs, Global, LayerMap, resolve_layers};
use crate::cmd::{
    CliError, emit_warnings, index_err, index_for, index_options, memory_budget, pick_top,
    progress_printer,
};
use crate::output::{check_output, write_output};
use crate::rss;

pub fn run(args: &ClipArgs, g: &Global) -> Result<Value, CliError> {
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

    let top = pick_top(&index, args.top.as_deref())?;
    // A clip is refused by the ceiling a render has, a 16th of the budget, before anything is
    // written: the command line holds both to one rule for what a walk may hold.
    check_held(&index, top, held_ceiling(memory_budget(g)))?;
    let layers = match &args.layers {
        Some(specs) => LayerFilter::Only(
            resolve_layers(specs, &index, &LayerMap::of(g).map_err(CliError::usage)?)
                .map_err(CliError::usage)?,
        ),
        None => LayerFilter::All,
    };
    let header = index.header();
    let (meters, user) = (header.meters_per_dbu, header.user_units_per_dbu);

    let stats = write_output(&args.out, g.overwrite, meters, user, |w| {
        clip_into(&index, w, top, args.clip_box, &layers, memory_budget(g)).map_err(CliError::from)
    })?;
    let bytes = std::fs::metadata(&args.out).map_or(0, |m| m.len());
    let b = args.clip_box;
    Ok(json!({
        "top": index.cell(top)?.name,
        "out": args.out.display().to_string(),
        "box": [b.min.x, b.min.y, b.max.x, b.max.y],
        "cells": stats.cells,
        "shapes": stats.shapes,
        "texts": stats.texts,
        "instances_kept": stats.instances,
        "instances_flattened": stats.flattened,
        "dropped": {
            "degenerate_cuts": stats.degenerate_cuts,
            "properties": stats.dropped_properties,
            // Not carried over, as opposed to counted.
            "text_orientation": true,
        },
        "bytes_out": bytes,
        "elapsed_ms": u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX),
        "peak_rss_bytes": rss::peak_rss_bytes(),
        "warnings": report.warnings,
    }))
}
