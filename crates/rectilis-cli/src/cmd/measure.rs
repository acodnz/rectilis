// SPDX-License-Identifier: MIT OR Apache-2.0
//! `rectilis measure`: the width or the gap at a point, on each layer asked for, with the two
//! edges that face each other across it. The answer is the engine's `measure_at`
//! ([`rectilis_index::pick`]), the one the viewer, Python and C call, in the metric the width
//! and spacing rules of `check` use.
use rectilis_index::locate::{Found, go_to};
use std::num::NonZeroU64;

use rectilis_index::pick::{MEASURE_REACH, MeasureAt, PairKind, Unmeasured, measure_bytes};
use rectilis_index::query::{LayerFilter, QueryOptions};
use rectilis_index::units::um_text;
use rectilis_index::view::Depth;
use rectilis_index::{ErrorCode, open_or_build};
use serde_json::{Value, json};

use crate::args::{Global, LayerMap, MeasureArgs, resolve_layers};
use crate::cmd::{
    CliError, emit_warnings, index_err, index_for, index_options, memory_budget, pick_top,
    progress_printer,
};

pub fn run(args: &MeasureArgs, g: &Global) -> Result<Value, CliError> {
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
    let budget = memory_budget(g);
    // The point as a go-to reads one, so `1.5um,2um` means here what it means there.
    let located = go_to(&index, top, &args.at, budget)?;
    let at = match located.found.as_slice() {
        [Found::Point(p)] => *p,
        _ => {
            return Err(CliError::usage(format!(
                "--at takes a point, x,y in database units or with nm or um, and {:?} is not one",
                args.at
            )));
        }
    };
    let layers = match &args.layers {
        Some(specs) => LayerFilter::Only(
            resolve_layers(specs, &index, &LayerMap::of(g).map_err(CliError::usage)?)
                .map_err(CliError::usage)?,
        ),
        None => LayerFilter::All,
    };
    if matches!(&layers, LayerFilter::Only(keys) if keys.is_empty()) {
        return Err(CliError::new(
            ErrorCode::InvalidArgument,
            "none of the layers named is in the layout, so nothing would be measured".to_string(),
        ));
    }
    let metres = index.header().meters_per_dbu;
    // One rule on every surface: a reach of nothing looks for nothing, and is refused.
    let reach = match args.reach {
        Some(r) => {
            NonZeroU64::new(r.in_dbu(metres).map_err(CliError::usage)?).ok_or_else(|| {
                CliError::new(
                    ErrorCode::InvalidArgument,
                    "--reach must be at least one database unit".to_string(),
                )
            })?
        }
        None => MEASURE_REACH,
    };
    let m = MeasureAt {
        top,
        at,
        layers,
        depth: match args.depth {
            Depth::All => u32::MAX,
            Depth::Levels(n) => n,
        },
        reach,
        max_bytes: measure_bytes(budget),
    };
    let measured = index.measure_at(
        &m,
        &QueryOptions::within_for(&index, top, budget)?,
        Default::default(),
    )?;
    let edge = |[a, b]: [rectilis_geom::Point; 2]| json!([[a.x, a.y], [b.x, b.y]]);
    let pairs: Vec<Value> = measured
        .pairs
        .iter()
        .map(|p| {
            json!({
                "kind": match p.kind {
                    PairKind::Width => "width",
                    PairKind::Gap => "gap",
                },
                "layer": format!("{}/{}", p.layer.layer, p.layer.datatype),
                "distance": p.distance,
                "distance_um": um_text(p.distance as f64, metres),
                "first": edge(p.first),
                "second": edge(p.second),
            })
        })
        .collect();
    let unmeasured: Vec<Value> = measured
        .unmeasured
        .iter()
        .map(|(key, why)| {
            json!({
                "layer": format!("{}/{}", key.layer, key.datatype),
                "why": match why {
                    Unmeasured::OffAxis => "off_axis",
                    Unmeasured::BeyondReach => "beyond_reach",
                },
            })
        })
        .collect();
    Ok(json!({
        "at": [at.x, at.y],
        "top": index.cell(top)?.name,
        "pairs": pairs,
        "unmeasured": unmeasured,
    }))
}
