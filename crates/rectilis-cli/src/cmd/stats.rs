// SPDX-License-Identifier: MIT OR Apache-2.0
//! `rectilis stats`: cell, instance and per-layer counts, file-wide and per top cell.
//!
//! The report is written as it is computed, one top cell at a time, so memory does not grow with
//! the number of top cells (a cell library has one per cell). The bytes are those of the
//! `serde_json::Value` it used to build: keys sorted, no spaces.
use std::collections::BTreeMap;
use std::io::{self, BufWriter, Write};

use rectilis_index::totals::{Key, expanded_totals};
use rectilis_index::{IndexError, open_or_build};
use serde_json::{Value, json};

use crate::args::{Global, StatsArgs};
use crate::cmd::{
    CliError, emit_warnings, index_err, index_for, index_options, progress_printer, text_lines,
};
use crate::output::write_err;

/// How many top cells have their expanded totals computed together.
const TOPS_PER_CHUNK: usize = 4096;

pub fn run(args: &StatsArgs, g: &Global) -> Result<(), CliError> {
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
    let all_tops = index.top_cells();
    let tops = match &args.top {
        Some(name) => vec![
            index
                .cell_by_name(name)
                .ok_or_else(|| IndexError::UnknownCell(name.clone()))?,
        ],
        None => all_tops.clone(),
    };

    let (mut ghosts, mut instances) = (0u64, 0u64);
    let mut records: BTreeMap<Key, (u64, u64)> = BTreeMap::new();
    for id in index.cells() {
        let c = index.cell(id)?;
        ghosts += u64::from(c.ghost);
        instances = instances.saturating_add(c.instance_count);
        for lc in index.layer_counts(id)? {
            let e = records
                .entry((lc.key.layer, lc.key.datatype, lc.text))
                .or_default();
            e.0 = e.0.saturating_add(lc.records);
            e.1 = e.1.saturating_add(lc.expanded);
        }
    }
    let layers: Vec<Value> = records
        .iter()
        .map(|(&(layer, datatype, text), &(records, expanded))| {
            json!({ "layer": layer, "datatype": datatype, "text": text,
                    "records": records, "expanded": expanded })
        })
        .collect();
    let layer_names: Vec<Value> = index
        .layer_names()?
        .iter()
        .map(|n| {
            json!({ "name": n.name, "text": n.text,
                    "layers": [n.layers.start(), n.layers.end()],
                    "datatypes": [n.datatypes.start(), n.datatypes.end()] })
        })
        .collect();
    let file = json!({
        "cells": index.cell_count(),
        "ghost_count": ghosts,
        "instances": instances,
        "layer_names": layer_names,
        "layers": layers,
        "properties": index.property_count(),
    });

    // Nothing is written before the first chunk of totals has been computed, so the common
    // failures leave stdout empty.
    let mut chunks = tops.chunks(TOPS_PER_CHUNK);
    let first = chunks.next();
    let mut totals = match first {
        Some(chunk) => expanded_totals(&index, chunk)?,
        None => Default::default(),
    };
    let mut out = BufWriter::new(io::stdout().lock());
    let mut sink = Sink {
        out: &mut out,
        json: g.json,
    };
    sink.file_head(&file).map_err(write_err)?;
    for (n, id) in all_tops.iter().enumerate() {
        let name = index.cell(*id)?.name.to_string();
        sink.file_top(n, &name).map_err(write_err)?;
    }
    sink.file_end().map_err(write_err)?;

    let mut count = 0usize;
    for (k, chunk) in tops.chunks(TOPS_PER_CHUNK).enumerate() {
        if k > 0 {
            totals = expanded_totals(&index, chunk)?;
        }
        for id in chunk {
            let c = index.cell(*id)?;
            let top_layers: Vec<Value> = totals
                .get(id)
                .into_iter()
                .flatten()
                .map(|(&(layer, datatype, text), &expanded)| {
                    json!({ "layer": layer, "datatype": datatype, "text": text,
                            "expanded": expanded })
                })
                .collect();
            let top = json!({
                "name": c.name,
                "bbox": c.bbox.map(|b| [b.min.x, b.min.y, b.max.x, b.max.y]),
                "hierarchy_depth": c.depth_below,
                "layers": top_layers,
            });
            sink.top(count, &top).map_err(write_err)?;
            count += 1;
        }
    }
    sink.end(count).map_err(write_err)?;
    out.flush().map_err(write_err)
}

/// Writes the report in the JSON or the text form of `print_value`, piece by piece.
struct Sink<'a, W: Write> {
    out: &'a mut W,
    json: bool,
}

impl<W: Write> Sink<'_, W> {
    /// The file-wide part up to the list of top cell names (`file.tops`, which sorts last).
    fn file_head(&mut self, file: &Value) -> io::Result<()> {
        if self.json {
            // The object loses its closing brace, which `file_end` brings back after the names.
            let text = file.to_string();
            return write!(
                self.out,
                "{{\"file\":{},\"tops\":[",
                text.trim_end_matches('}')
            );
        }
        let mut lines = Vec::new();
        text_lines("file", file, &mut lines);
        for line in lines {
            writeln!(self.out, "{line}")?;
        }
        write!(self.out, "file.tops: ")
    }

    fn file_top(&mut self, n: usize, name: &str) -> io::Result<()> {
        if self.json {
            let sep = if n > 0 { "," } else { "" };
            write!(self.out, "{sep}{}", serde_json::to_string(name)?)
        } else {
            let sep = if n > 0 { ", " } else { "" };
            write!(self.out, "{sep}{name}")
        }
    }

    /// Ends `file.tops`, and with it the file part; the per-top list follows.
    fn file_end(&mut self) -> io::Result<()> {
        if self.json {
            write!(self.out, "]}},\"tops\":[")
        } else {
            writeln!(self.out)
        }
    }

    fn top(&mut self, n: usize, top: &Value) -> io::Result<()> {
        if self.json {
            let sep = if n > 0 { "," } else { "" };
            return write!(self.out, "{sep}{top}");
        }
        let mut lines = Vec::new();
        text_lines(&format!("tops[{n}]"), top, &mut lines);
        for line in lines {
            writeln!(self.out, "{line}")?;
        }
        Ok(())
    }

    fn end(&mut self, tops: usize) -> io::Result<()> {
        if self.json {
            writeln!(self.out, "]}}")
        } else if tops == 0 {
            writeln!(self.out, "tops: ")
        } else {
            Ok(())
        }
    }
}
