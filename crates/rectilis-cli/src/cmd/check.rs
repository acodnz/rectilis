// SPDX-License-Identifier: MIT OR Apache-2.0
//! `rectilis check`: a layout against geometric rules, with one finding per violation.
//!
//! The area is walked in regions, so the memory a check takes is set by `--region-side` and not by
//! the size of the layout, and each region is read with a halo of the rule it is checking: a
//! violation is neither invented at a cut nor missed across one, and a violation longer than a
//! region comes back whole rather than in pieces. How the area is cut does not change the answer.
//!
//! Exit 0 when every rule is kept over the area checked and 4, the verdict, when one is broken, so a gate in continuous integration reads the exit code and need not parse
//! anything.
use std::io::Write;
use std::time::Instant;

use rectilis_geom::{Polygon, Rect, Region};
use rectilis_index::findings::{
    CheckError, Finding, Operand, Rule, Waiver, Waivers, Walk, WalkError, area, check, read_waivers,
};
use rectilis_index::model::Control;
use rectilis_index::outputs::Kind;
use rectilis_index::{ExitClass, open_or_build};
use serde_json::{Value, json};

use crate::args::{CheckArgs, Global};
use crate::cmd::{
    CliError, emit_warnings, index_err, index_for, index_options, pick_top, progress_printer,
};
use crate::output::Staged;

/// Runs every rule and gives the report with the exit class it earned: success when the layout
/// keeps them all over the area checked, and [`ExitClass::Verdict`](rectilis_index::ExitClass::Verdict) when it does not. Neither is a
/// failure of the run, so neither is a [`CliError`].
pub fn run(args: &CheckArgs, g: &Global) -> Result<(Value, ExitClass), CliError> {
    let start = Instant::now();
    // Read before anything is indexed, so a file that cannot be read fails at once.
    let mut waivers = match &args.waivers {
        Some(path) => read_waivers(path)?,
        None => Waivers::new(Vec::new()).expect("no waivers is rectilinear"),
    };
    let options = index_options(g)?;
    let mut progress = progress_printer(g.quiet);
    let (index, report) = open_or_build(
        &args.file,
        index_for(g, &args.file)?.as_deref(),
        &options,
        &mut progress,
    )
    .map_err(index_err(&args.file))?;
    emit_warnings(g, &report.warnings);
    let top = pick_top(&index, args.top.as_deref())?;
    let (walks, written): (Vec<Walk>, Vec<String>) = planned(args, g, &index)?.into_iter().unzip();
    // Resolved before the findings file is opened, so a run that has nothing to check leaves the
    // last run's findings as they were.
    let over = area(&index, top, &walks, args.check_box).map_err(|e| check_err(&walks, e))?;
    // Opened before the first rule runs, so a path that cannot be written fails before the walk
    // rather than after it.
    let mut lines = args
        .findings
        .as_ref()
        .map(|path| Staged::create(path, Kind::Findings))
        .transpose()?;
    // Per rule: the findings the gate counts, and those a waiver took.
    let mut found = vec![0u64; walks.len()];
    let mut covered = vec![0u64; walks.len()];
    let mut failed: Option<CliError> = None;
    let checked = check(&index, top, &walks, Some(over), &mut |rule, f| {
        match waivers.covering(f) {
            Err(e) => {
                failed = Some(CliError::input(format!("{}: {e}", walks[rule].rule)));
                return Control::Stop;
            }
            // A waived violation is not a finding for the gate, and the report says how many
            // there were and which waiver took each.
            Ok(Some(_)) => {
                covered[rule] += 1;
                return Control::Continue;
            }
            Ok(None) => {}
        }
        found[rule] += 1;
        if !g.quiet && !g.json {
            println!("{}", line(f));
        }
        if let Some(out) = lines.as_mut()
            && let Err(e) = write_line(out, f)
        {
            failed = Some(e);
            return Control::Stop;
        }
        Control::Continue
    })
    .map_err(|e| check_err(&walks, e))?;
    if let Some(e) = failed {
        return Err(e);
    }
    let over = checked.over;
    let total: u64 = found.iter().sum();
    let waived: u64 = covered.iter().sum();
    let mut rules = Vec::new();
    for (i, summary) in checked.rules.iter().enumerate() {
        let one = &walks[i];
        let mut row = rule_row(&one.measure);
        row["rule"] = Value::String(one.rule.clone());
        // Beside the resolved rule and not instead of it: `rule` is the rule that was
        // checked, in this file's database units, and `written` is the text that produced
        // it. A reader auditing a run needs both to tell a converted rule from a mistyped
        // one, and a rule written in nanometres resolves differently on another grid.
        row["written"] = Value::String(written[i].clone());
        row["findings"] = json!(found[i]);
        row["waived"] = json!(covered[i]);
        // Beside the side, because the two together are what says whether the cutting was worth
        // it: a region under the reach is nearly all halo, and a caller who set `--region-side`
        // by hand can be told so by the numbers rather than by surprise.
        row["reach"] = json!(one.measure.reach());
        row["region_side"] = json!(summary.region_side);
        row["regions"] = json!(summary.regions);
        row["fused"] = json!(summary.fused);
        rules.push(row);
    }
    if let Some(out) = lines {
        out.commit()?;
    }
    // A waiver that covered nothing suppresses nothing, for ever, unless something says so.
    let stale: Vec<Value> = waivers.stale().map(|w| waiver_row(w, 0)).collect();
    if !g.quiet && !g.json {
        for w in waivers.stale() {
            println!(
                "stale waiver: covered nothing{}{}{}{}{}",
                scope_text(w),
                w.reason
                    .as_deref()
                    .map(|r| format!(" ({r})"))
                    .unwrap_or_default(),
                w.date
                    .as_deref()
                    .map(|d| format!(" of {d}"))
                    .unwrap_or_default(),
                Rect::bounding(w.piece.iter().flat_map(|ring| ring.points.iter().copied()))
                    .map(|b| format!(" at {},{} {},{}", b.min.x, b.min.y, b.max.x, b.max.y))
                    .unwrap_or_default(),
                match holes(w) {
                    0 => String::new(),
                    1 => "; it has a hole, since a ring inside another is one".to_string(),
                    n => format!("; it has {n} holes, since a ring inside another is one"),
                },
            );
        }
    }
    let report = json!({
        "file": args.file.display().to_string(),
        "top": index.cell(top).map_err(index_err(&args.file))?.name,
        "box": [over.min.x, over.min.y, over.max.x, over.max.y],
        "rules": rules,
        "findings": total,
        "waived": waived,
        "waivers": waivers
            .used()
            .map(|(w, n)| waiver_row(w, n))
            .collect::<Vec<Value>>(),
        "stale_waivers": stale,
        "clean": total == 0,
        "seconds": start.elapsed().as_secs_f64(),
    });
    let class = if total == 0 {
        ExitClass::Success
    } else {
        ExitClass::Verdict
    };
    Ok((report, class))
}

/// The area to check: what was asked for, or the top cell's own box.
/// Every rule the arguments ask for, named, in the order they were written: the spacing rules,
/// then the width rules, then the enclosure rules.
///
/// A rule naming a layer without its datatype is one rule per datatype of that layer, each
/// checked and reported on its own, because a layer's datatypes are different drawings and a
/// single answer over them would say less than it seems to.
fn planned(
    args: &CheckArgs,
    g: &Global,
    index: &rectilis_index::Index,
) -> Result<Vec<(Walk, String)>, CliError> {
    let side = args.region_side.unwrap_or(0);
    // The file's own grid, which is what turns a length in nanometres into a number of database
    // units. Read once: every rule in one run is resolved against the same file.
    let unit = index.header().meters_per_dbu;
    let mut out = Vec::new();
    // The names a layer may be called by in this run: the map the caller gave, if any. Read once
    // and lent to every rule, since a name means the same thing throughout one check.
    let map = crate::args::LayerMap::of(g).map_err(CliError::usage)?;
    let resolve = |spec: &crate::args::LayerSpec| {
        crate::args::resolve_layers(std::slice::from_ref(spec), index, &map)
            .map_err(CliError::usage)
    };
    for spec in &args.space {
        let space = in_dbu(spec.measure.in_dbu(unit), 2, DISTANCE_FLOOR, &spec.written)?;
        for key in resolve(&spec.layers)? {
            out.push((
                named(
                    Rule::Space {
                        key: Operand::Drawn(key),
                        space,
                    },
                    side,
                ),
                spec.written.clone(),
            ));
        }
    }
    for spec in &args.width {
        let width = in_dbu(spec.measure.in_dbu(unit), 2, DISTANCE_FLOOR, &spec.written)?;
        for key in resolve(&spec.layers)? {
            out.push((
                named(
                    Rule::Width {
                        key: Operand::Drawn(key),
                        width,
                    },
                    side,
                ),
                spec.written.clone(),
            ));
        }
    }
    for spec in &args.enclosure {
        let enclosure = in_dbu(spec.measure.in_dbu(unit), 2, DISTANCE_FLOOR, &spec.written)?;
        // Both layers named exactly, which the parser holds them to, so there is one rule here
        // and not a cross product of two expansions.
        let [key] = resolve(&spec.inner)?[..] else {
            return Err(CliError::usage(
                "an enclosure rule names one inner layer".to_string(),
            ));
        };
        let [by] = resolve(&spec.outer)?[..] else {
            return Err(CliError::usage(
                "an enclosure rule names one outer layer".to_string(),
            ));
        };
        out.push((
            named(
                Rule::Enclosure {
                    key: Operand::Drawn(key),
                    by: Operand::Drawn(by),
                    enclosure,
                },
                side,
            ),
            spec.written.clone(),
        ));
    }
    for spec in &args.area {
        let area = in_dbu(spec.measure.in_dbu(unit), 2, AREA_FLOOR, &spec.written)?;
        for key in resolve(&spec.layers)? {
            out.push((
                named(
                    Rule::Area {
                        key: Operand::Drawn(key),
                        area,
                    },
                    side,
                ),
                spec.written.clone(),
            ));
        }
    }
    for spec in &args.enclosed_area {
        let area = in_dbu(spec.measure.in_dbu(unit), 2, AREA_FLOOR, &spec.written)?;
        for key in resolve(&spec.layers)? {
            out.push((
                named(
                    Rule::EnclosedArea {
                        key: Operand::Drawn(key),
                        area,
                    },
                    side,
                ),
                spec.written.clone(),
            ));
        }
    }
    for spec in &args.perimeter {
        let perimeter = in_dbu(spec.measure.in_dbu(unit), 5, PERIMETER_FLOOR, &spec.written)?;
        for key in resolve(&spec.layers)? {
            out.push((
                named(
                    Rule::Perimeter {
                        key: Operand::Drawn(key),
                        perimeter,
                    },
                    side,
                ),
                spec.written.clone(),
            ));
        }
    }
    Ok(out)
}

/// A rule to walk, under the name the rule gives itself. A deck's own name for a rule would go
/// here instead, and the engine takes one; the command line has no deck to read it from.
fn named(measure: Rule, region_side: u64) -> Walk {
    Walk {
        rule: measure.name(),
        measure,
        region_side,
    }
}

/// What a rule is, for the report: its kind, its layers and its distance, each named so that a
/// reader need not take the rule's name apart to get at them.
fn rule_row(measure: &Rule) -> Value {
    let (kind, key, units) = match measure {
        Rule::Space { key, space } => ("space", key, *space),
        Rule::Width { key, width } => ("width", key, *width),
        Rule::EnclosedArea { key, area } => ("enclosed-area", key, *area),
        Rule::Area { key, area } => ("area", key, *area),
        Rule::Perimeter { key, perimeter } => ("perimeter", key, *perimeter),
        Rule::Enclosure { key, enclosure, .. } => ("enclosure", key, *enclosure),
    };
    let mut row = json!({ "kind": kind });
    operand_fields(&mut row, "", key);
    if let Rule::Enclosure { by, .. } = measure {
        operand_fields(&mut row, "by_", by);
    }
    row["units"] = json!(units);
    row
}

/// An operand in a rule's row: a drawn layer by its layer and datatype, as it always was, and a
/// derived one by its name, which is everything it is made of.
fn operand_fields(row: &mut Value, prefix: &str, operand: &Operand) {
    match operand.drawn() {
        Some(key) => {
            row[format!("{prefix}layer")] = json!(key.layer);
            row[format!("{prefix}datatype")] = json!(key.datatype);
        }
        None => row[format!("{prefix}operand")] = json!(operand.name()),
    }
}

/// One finding as a line for a reader: the rule, where it is, and how much it covers.
fn line(f: &Finding) -> String {
    match f.bbox() {
        Some(b) => format!(
            "{}: {},{} {},{} area {}",
            f.rule,
            b.min.x,
            b.min.y,
            b.max.x,
            b.max.y,
            f.area().expect("a finding the check made is rectilinear")
        ),
        None => format!("{}: a piece with no box", f.rule),
    }
}

/// One finding as a line of JSON Lines.
pub(crate) fn write_line(out: &mut impl Write, f: &Finding) -> Result<(), CliError> {
    let row =
        serde_json::to_string(f).map_err(|e| CliError::io(format!("writing a finding: {e}")))?;
    writeln!(out, "{row}").map_err(|e| CliError::io(format!("writing a finding: {e}")))
}

/// A walk that could not answer. Which code it earns is the question: geometry this engine cannot
/// take is the input's, and a halo that cannot be read is the area the caller asked for.
fn check_err(walks: &[Walk], e: CheckError) -> CliError {
    let (rule, e) = match e {
        CheckError::Query(e) => return e.into(),
        CheckError::NoRules | CheckError::NoBox => return CliError::new(e.code(), e.to_string()),
        CheckError::Walk { rule, error } => (walks[rule].rule.as_str(), error),
    };
    let code = e.code();
    let message = match e {
        WalkError::Query(e) => return e.into(),
        WalkError::Boolean(e) => format!("{rule}: {e}"),
        WalkError::Summarised => format!(
            "{rule}: the query answered with a summary instead of shapes, so the layer was not \
             read in full"
        ),
        WalkError::HaloOutOfRange => format!(
            "{rule}: the area reaches the end of the coordinate range, so the rule cannot be read \
             around it; check a smaller box"
        ),
        // The parser refuses this before a walk is built, so reaching it means a rule came from
        // somewhere else; it is still the caller's number, so it is still a usage error.
        WalkError::RuleTooSmall(reach) => format!(
            "{rule}: a rule of {reach} units is kept by anything that is not touching, so it \
             would report nothing"
        ),
        // Also refused by the parser first, and also still the caller's number.
        WalkError::AreaRuleTooSmall(area) => format!(
            "{rule}: an area rule of {area} square units is kept by every shape there is, so it \
             would report nothing"
        ),
        WalkError::PerimeterRuleTooSmall(perimeter) => format!(
            "{rule}: a perimeter rule of {perimeter} units is kept by every shape there is, whose \
             smallest has a boundary of four, so it would report nothing"
        ),
    };
    CliError::new(code, message)
}

/// How many holes a waiver's piece has, read as [`Waivers`] reads it.
fn holes(w: &Waiver) -> usize {
    Region::from_rings(&w.piece).map_or(0, |piece| {
        piece.rings().iter().filter(|ring| ring.area2() < 0).count()
    })
}

/// Where a waiver holds, as the stale line says it: nothing for a waiver of its rule wherever it
/// is filed, and for one read from a review, the category and the cell its finding was in.
fn scope_text(w: &Waiver) -> String {
    let Some(scope) = &w.scope else {
        return String::new();
    };
    let category = match scope.category.as_slice() {
        [] => "no category".to_string(),
        names => names.join(" > "),
    };
    let cell = scope.cell.as_deref().unwrap_or("the top cell");
    format!(" under {category} in {cell}")
}

/// One waiver as the report carries it: what it waives, where, who decided, and how much it
/// covered. `scope` is null for a waiver of its rule wherever it is filed, and for one held to its
/// finding's category and cell - a review's waived line - those two, the cell null for the top.
fn waiver_row(w: &Waiver, covered: u64) -> Value {
    let bbox = as_region_bbox(&w.piece);
    json!({
        "rule": w.rule,
        "scope": w.scope.as_ref().map(|s| json!({"category": s.category, "cell": s.cell})),
        "box": bbox,
        "tolerance": w.tolerance,
        "decider": w.decider,
        "reason": w.reason,
        "date": w.date,
        "covered": covered,
    })
}

/// The box a waiver's rings fit in, as four numbers, or null for a waiver with no points.
fn as_region_bbox(piece: &[Polygon]) -> Value {
    match rectilis_geom::Rect::bounding(piece.iter().flat_map(|ring| ring.points.iter().copied())) {
        Some(b) => json!([b.min.x, b.min.y, b.max.x, b.max.y]),
        None => Value::Null,
    }
}

/// A rule's number in this file's database units, held to the floor its own kind imposes.
///
/// The floor is checked here and not at parse time, because a physical length is not a number of
/// database units until the file says how large one is: `0.001um` is a thousand units on one grid
/// and one unit on another, and only one of those is a rule that can report anything.
fn in_dbu(
    measure: Result<u64, String>,
    floor: u64,
    why: &str,
    written: &str,
) -> Result<u64, CliError> {
    let n = measure.map_err(|e| CliError::usage(format!("rule {written:?}: {e}")))?;
    if n < floor {
        return Err(CliError::usage(format!("rule {written:?}: {why}")));
    }
    Ok(n)
}

const DISTANCE_FLOOR: &str = "a distance under two units is kept by anything that is not \
                              touching, so the rule would report nothing";
const AREA_FLOOR: &str = "an area under two square units is kept by every shape there is, so the \
                          rule would report nothing";
const PERIMETER_FLOOR: &str = "the smallest shape this grid can hold has a boundary of four, so a \
                               perimeter rule under five units would report nothing";
