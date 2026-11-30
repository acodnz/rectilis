// SPDX-License-Identifier: MIT OR Apache-2.0
//! `rectilis compare`: two runs of the checks, and what the edit between them did.
//!
//! The question a reviewer asks of a second run is not how many violations there are; it is what
//! the edit fixed and what it broke. Answering it needs the two runs matched up, and this field
//! has nothing to match them by: a checker numbers its findings per run, and the numbers move
//! when anything moves. So the matching is geometric, by the same exact engine that found the
//! violations, which needs no identity at all - see [`rectilis_index::findings::compare`].
//!
//! Two files and no layout: the comparison reads what the runs reported, so it is as fast as the
//! files are long and can be run over stored artefacts long after the layouts are gone.
//!
//! Exit 0 when the later run introduced nothing and 4, the verdict, when it did.
//! A place that was already broken and is still broken does not fail the gate - the edit did not
//! introduce it - and the report says how it changed so that a reader can see one that grew.
use std::io::Write;
use std::path::Path;
use std::time::Instant;

use rectilis_index::ExitClass;
use rectilis_index::diff::Which;
use rectilis_index::findings::{Change, Finding, Group, compare, read_sided_findings};
use rectilis_index::outputs::Kind;
use serde_json::{Value, json};

use crate::args::{CompareArgs, Global};
use crate::cmd::CliError;
use crate::output::Staged;

/// Compares the two runs and gives the report with the exit code it earned.
pub fn run(args: &CompareArgs, g: &Global) -> Result<(Value, ExitClass), CliError> {
    let start = Instant::now();
    let (before, after) = sided(
        read_sided_findings(&args.before)?,
        read_sided_findings(&args.after)?,
    );
    let groups = compare(&before, &after, args.tolerance).map_err(|e| {
        CliError::input(format!("a finding's own geometry is not rectilinear: {e}"))
    })?;

    let mut lines = args.groups.as_deref().map(open_groups).transpose()?;
    let mut counts = [0u64; 4];
    for group in &groups {
        counts[slot(group.change)] += 1;
        let row = row(group, &before, &after);
        if let Some(out) = &mut lines {
            writeln!(out, "{row}").map_err(|e| CliError::io(format!("writing a place: {e}")))?;
        }
        if !g.json && (args.all || group.change == Change::New) {
            println!("{}", said(group, &before, &after));
        }
    }
    if let Some(out) = lines {
        out.commit()?;
    }

    let introduced = counts[slot(Change::New)];
    if !g.json {
        println!(
            "{} new, {} changed, {} fixed, {} unchanged",
            introduced,
            counts[slot(Change::Changed)],
            counts[slot(Change::Fixed)],
            counts[slot(Change::Unchanged)]
        );
    }
    let report = json!({
        "before": args.before.display().to_string(),
        "after": args.after.display().to_string(),
        "tolerance": args.tolerance,
        "findings": { "before": before.len(), "after": after.len() },
        "places": {
            "new": introduced,
            "changed": counts[slot(Change::Changed)],
            "fixed": counts[slot(Change::Fixed)],
            "unchanged": counts[slot(Change::Unchanged)],
        },
        "by_rule": by_rule(&groups),
        "clean": introduced == 0,
        "seconds": start.elapsed().as_secs_f64(),
    });
    let class = if introduced == 0 {
        ExitClass::Success
    } else {
        ExitClass::Verdict
    };
    Ok((report, class))
}

/// Where a change sits in the counts. An array rather than a map so that the report's order is
/// the order a reader wants to read it in, which is worst first.
fn slot(change: Change) -> usize {
    match change {
        Change::New => 0,
        Change::Changed => 1,
        Change::Fixed => 2,
        Change::Unchanged => 3,
    }
}

/// One place as the groups file carries it: its category, rule and cell, what each run said
/// there, and how much of it. The category and the cell are what tell two places of one rule name
/// apart when their boxes coincide.
fn row(group: &Group, before: &[Finding], after: &[Finding]) -> String {
    json!({
        "category": group.category,
        "rule": group.rule,
        "cell": group.cell,
        "change": group.change.name(),
        "before": side(&group.before, before),
        "after": side(&group.after, after),
    })
    .to_string()
}

/// The findings of two runs, each of a difference's pieces under its rule and its side when both
/// runs say which side: a place only the first layout covered in one run and only the second in
/// the other was removed in one and added in the other, which is a change of what the place is,
/// not the same place again. A run written before pieces had a side says nothing of it, so the
/// two are then compared by rule and geometry alone, as they were before.
fn sided(
    before: Vec<(Finding, Option<Which>)>,
    after: Vec<(Finding, Option<Which>)>,
) -> (Vec<Finding>, Vec<Finding>) {
    let carries = |run: &[(Finding, Option<Which>)]| run.iter().any(|(_, side)| side.is_some());
    let both = carries(&before) && carries(&after);
    let named = |run: Vec<(Finding, Option<Which>)>| -> Vec<Finding> {
        run.into_iter()
            .map(|(f, side)| match side {
                Some(side) if both => Finding {
                    rule: format!("{}, only in the {}", f.rule, side.name()),
                    ..f
                },
                _ => f,
            })
            .collect()
    };
    (named(before), named(after))
}

/// One run's side of a place: how many findings, their area together, and the box around them.
fn side(at: &[usize], findings: &[Finding]) -> Value {
    let area: u128 = at.iter().map(|&i| area_of(&findings[i])).sum();
    let box_ = at
        .iter()
        .filter_map(|&i| findings[i].bbox())
        .reduce(|a, b| {
            rectilis_geom::Rect::from_points(
                rectilis_geom::Point::new(a.min.x.min(b.min.x), a.min.y.min(b.min.y)),
                rectilis_geom::Point::new(a.max.x.max(b.max.x), a.max.y.max(b.max.y)),
            )
        });
    json!({
        "count": at.len(),
        "area": area.to_string(),
        "box": match box_ {
            Some(b) => json!([b.min.x, b.min.y, b.max.x, b.max.y]),
            None => Value::Null,
        },
    })
}

/// A finding's area. Every finding was read as a region by the comparison before a place is
/// reported, so its rings are rectilinear.
fn area_of(finding: &Finding) -> u128 {
    finding
        .area()
        .expect("the comparison read every finding as a region")
}

/// One place in words, for a reader rather than for a machine.
fn said(group: &Group, before: &[Finding], after: &[Finding]) -> String {
    let where_ = group
        .after
        .first()
        .map(|&i| &after[i])
        .or_else(|| group.before.first().map(|&i| &before[i]))
        .and_then(Finding::bbox);
    let at = match where_ {
        Some(b) => format!("{},{} {},{}", b.min.x, b.min.y, b.max.x, b.max.y),
        None => "a piece with no box".to_string(),
    };
    let was: u128 = group.before.iter().map(|&i| area_of(&before[i])).sum();
    let is: u128 = group.after.iter().map(|&i| area_of(&after[i])).sum();
    format!(
        "{}: {} at {at}, area {was} -> {is}",
        group.change.name(),
        rule_name(group)
    )
}

/// A place's rule as a reader names it: the category and the rule, and the cell when it is not
/// the top (`metal1 > m1.2 in INV`).
fn rule_name(group: &Group) -> String {
    let mut name: Vec<&str> = group.category.iter().map(String::as_str).collect();
    name.push(&group.rule);
    let name = name.join(" > ");
    match &group.cell {
        Some(cell) => format!("{name} in {cell}"),
        None => name,
    }
}

/// The counts per rule, so a reader can see which rule the edit moved: one row per category, rule
/// and cell, the three a place shares, in the order the comparison first gives each. The same rule
/// name under two categories, or in two cells, is two rows, each counting its own places.
fn by_rule(groups: &[Group]) -> Value {
    type Key<'a> = (&'a [String], &'a str, Option<&'a str>);
    let mut rows: Vec<(Key<'_>, [u64; 4])> = Vec::new();
    let mut at: std::collections::HashMap<Key<'_>, usize> = std::collections::HashMap::new();
    for group in groups {
        let key = (
            group.category.as_slice(),
            group.rule.as_str(),
            group.cell.as_deref(),
        );
        let i = *at.entry(key).or_insert_with(|| {
            rows.push((key, [0; 4]));
            rows.len() - 1
        });
        rows[i].1[slot(group.change)] += 1;
    }
    Value::Array(
        rows.into_iter()
            .map(|((category, rule, cell), counts)| {
                json!({
                    "category": category,
                    "rule": rule,
                    "cell": cell,
                    "new": counts[0],
                    "changed": counts[1],
                    "fixed": counts[2],
                    "unchanged": counts[3],
                })
            })
            .collect(),
    )
}

/// The groups file, opened before the comparison is printed so that a path that cannot be written
/// fails before a reader has been told the answer.
fn open_groups(path: &Path) -> Result<Staged, CliError> {
    Staged::create(path, Kind::Groups)
}
