// SPDX-License-Identifier: MIT OR Apache-2.0
//! `rectilis apply`: run a recipe, [`rectilis_index::layout_ops::apply`], and print its report.
//!
//! The recipe says everything; the command line adds where indexes are kept (`--index`, for a
//! recipe of one input, and `--index-dir`), `--overwrite`, which a recipe's own `overwrite` does
//! too, and the run's time and memory to the report.
use std::time::Instant;

use rectilis_index::Index;
use rectilis_index::layout_ops::apply::{apply, open_inputs};
use rectilis_index::layout_ops::recipe::Recipe;
use serde_json::Value;

use crate::args::{ApplyArgs, Global};
use crate::cmd::{
    CliError, emit_warnings, in_index_dir, index_for, index_options, progress_printer,
};
use crate::rss;

pub fn run(args: &ApplyArgs, g: &Global) -> Result<Value, CliError> {
    let start = Instant::now();
    let mut recipe = Recipe::read(&args.recipe)?;
    if g.index.is_some() && recipe.inputs.len() > 1 {
        return Err(CliError::usage(
            "--index names one index file and this recipe reads several layouts; give \
             --index-dir for a directory to keep them all in, or leave it out and each layout's \
             own index beside it is used"
                .to_string(),
        ));
    }
    recipe.output.overwrite |= g.overwrite;
    let opts = index_options(g)?;
    let mut progress = progress_printer(g.quiet);
    let opened = open_inputs(
        &recipe,
        &opts,
        &|path| {
            Ok(if g.index.is_some() {
                index_for(g, path)?
            } else {
                in_index_dir(g, path)?
            })
        },
        &mut progress,
    )?;
    for (_, report) in &opened {
        emit_warnings(g, &report.warnings);
    }
    let indexes: Vec<&Index> = opened.iter().map(|(index, _)| index).collect();
    let report = apply(&recipe, &indexes)?;
    let mut value = report.to_json();
    value["elapsed_ms"] = u64::try_from(start.elapsed().as_millis())
        .unwrap_or(u64::MAX)
        .into();
    value["peak_rss_bytes"] = rss::peak_rss_bytes().into();
    Ok(value)
}
