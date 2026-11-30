// SPDX-License-Identifier: MIT OR Apache-2.0
use std::time::Instant;

use rectilis_index::open_or_build;
use serde_json::{Value, json};

use crate::args::{Global, IndexArgs};
use crate::cmd::{CliError, emit_warnings, index_err, index_for, index_options, progress_printer};
use crate::rss;

pub fn run(args: &IndexArgs, g: &Global) -> Result<Value, CliError> {
    let mut opts = index_options(g)?;
    opts.force = args.force;
    opts.tile_all = args.tile_all;
    let start = Instant::now();
    let mut progress = progress_printer(g.quiet);
    let (index, report) = open_or_build(
        &args.file,
        index_for(g, &args.file)?.as_deref(),
        &opts,
        &mut progress,
    )
    .map_err(index_err(&args.file))?;
    drop(index);
    emit_warnings(g, &report.warnings);
    let mut value = serde_json::to_value(&report)?;
    let Value::Object(map) = &mut value else {
        return Err(CliError::io("index report is not an object".to_string()));
    };
    map.insert(
        "elapsed_ms".to_string(),
        json!(u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX)),
    );
    map.insert("peak_rss_bytes".to_string(), json!(rss::peak_rss_bytes()));
    if let Some(anon) = rss::rss_anon_bytes() {
        map.insert("rss_anon_bytes".to_string(), json!(anon));
    }
    Ok(value)
}
