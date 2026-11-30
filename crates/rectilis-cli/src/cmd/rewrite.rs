// SPDX-License-Identifier: MIT OR Apache-2.0
//! `rectilis rewrite --strict`: a GDSII or OASIS file streamed into a strict-mode OASIS file.
//!
//! The work is [`rectilis_index::layout_ops::rewrite`], which says what is carried and what is
//! dropped; this reads the arguments, builds the index `--bounding-boxes` needs and prints the
//! report.
use std::time::Instant;

use rectilis_index::layout_ops::rewrite::{RewriteOptions, rewrite_strict};
use rectilis_index::open_or_build;
use serde_json::{Value, json};

use crate::args::{Global, RewriteArgs};
use crate::cmd::{CliError, emit_warnings, index_err, index_for, index_options, progress_printer};
use crate::output::OutputKind;
use crate::rss;

pub fn run(args: &RewriteArgs, g: &Global) -> Result<Value, CliError> {
    if !args.strict {
        return Err(CliError::usage(
            "rewrite writes strict-mode OASIS only; pass --strict".to_string(),
        ));
    }
    if OutputKind::of(&args.out) == Some(OutputKind::Gds) {
        return Err(CliError::usage(format!(
            "{}: rewrite writes OASIS, not GDSII; name the output .oas",
            args.out.display()
        )));
    }
    let start = Instant::now();
    let opts = index_options(g)?;
    let options = RewriteOptions {
        cblocks: !args.no_cblock,
        overwrite: g.overwrite,
    };
    let mut warnings = Vec::new();
    let report = rewrite_strict(&args.file, &args.out, &opts, options, || {
        if !args.bounding_boxes {
            return Ok(None);
        }
        let mut progress = progress_printer(g.quiet);
        let named = index_for(g, &args.file)?;
        let (index, report) = open_or_build(&args.file, named.as_deref(), &opts, &mut progress)
            .map_err(index_err(&args.file))?;
        warnings = report.warnings;
        Ok(Some(index))
    })?;
    emit_warnings(g, &warnings);
    let d = report.dropped;
    Ok(json!({
        "cells": report.cells,
        "bytes_in": report.bytes_in,
        "bytes_out": report.bytes_out,
        "elapsed_ms": u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX),
        "was_strict": report.was_strict,
        "was_gzip": report.was_gzip,
        "peak_rss_bytes": rss::peak_rss_bytes(),
        "rss_anon_bytes": rss::rss_anon_bytes(),
        "dropped": {
            "extensions": d.extensions,
            "name_table_properties": d.name_table_properties,
            "nodes": d.nodes,
            "gds_properties": d.gds_properties,
        },
    }))
}
