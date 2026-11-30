// SPDX-License-Identifier: MIT OR Apache-2.0
//! `rectilis results`: another tool's check results, read in as findings and written back out.
//!
//! Both directions are [`rectilis_index::results`]; this adds the files and the report. An import
//! writes the findings and, beside them, the review the database carried, so a waived item stays
//! waived for `check --waivers` and the viewer alike. A review already beside them is kept, never
//! written over: its keys are taken from what each finding is, so what a reader decided of an
//! earlier import of the same checks still names the findings of this one. An export reads the
//! same two files back.
use std::io::Write;
use std::path::Path;

use std::collections::HashSet;

use rectilis_index::findings::{
    Review, append_reviews, read_findings, read_review_file, read_reviews, review_key,
    review_lines, review_path,
};
use rectilis_index::outputs::Kind;
use rectilis_index::results::{
    ReadLimits, ReadOptions, Results, ResultsError, WriteOptions, counts, read, write,
};
use serde_json::{Value, json};

use crate::args::{Global, ResultsAction, ResultsArgs, ResultsExportArgs, ResultsImportArgs};
use crate::cmd::CliError;
use crate::cmd::check::write_line;
use crate::output::{Staged, write_atomically};

/// Runs the action asked for and gives its report.
pub fn run(args: &ResultsArgs, g: &Global) -> Result<Value, CliError> {
    match &args.action {
        ResultsAction::Import(a) => import(a, g),
        ResultsAction::Export(a) => export(a, g),
    }
}

impl From<ResultsError> for CliError {
    fn from(e: ResultsError) -> CliError {
        let limit = e.limit();
        let mut out = CliError::new(e.code(), e.to_string());
        out.limit = limit;
        out
    }
}

fn import(a: &ResultsImportArgs, g: &Global) -> Result<Value, CliError> {
    let run = read(
        &a.file,
        &ReadOptions {
            um_per_dbu: a.dbu,
            limits: ReadLimits::default(),
        },
    )
    .map_err(|e| match e {
        ResultsError::Io { .. } => CliError::from(e),
        e => CliError::from(e).at(a.file.display()),
    })?;

    // The review beside the findings is read before anything is written, so one that does not
    // read stops the import with nothing changed.
    let review = review_path(&a.out);
    let existing = if review.exists() {
        Some(read_review_file(&review)?)
    } else {
        None
    };

    let mut out = Staged::create(&a.out, Kind::Findings)?;
    for f in &run.findings {
        write_line(&mut out, f)?;
    }
    out.flush()
        .map_err(|e| CliError::io(format!("writing the findings: {e}")))?;
    out.commit()?;
    // A review there is kept, and what the database carried is added for the findings it does
    // not already review: a reader's own later decision is not undone by the database's.
    let added: Vec<Review> = match &existing {
        None => {
            write_atomically(&review, Kind::Review, review_lines(&run.reviews).as_bytes())?;
            run.reviews.clone()
        }
        Some(kept) => {
            let held: HashSet<String> = kept.reviews.iter().map(Review::key).collect();
            let added: Vec<Review> = run
                .reviews
                .iter()
                .filter(|r| !held.contains(&r.key()))
                .cloned()
                .collect();
            if !added.is_empty() {
                append_reviews(&review, &added)
                    .map_err(|e| CliError::io(format!("{}: {e}", review.display())))?;
            }
            added
        }
    };
    let keys: HashSet<String> = run.findings.iter().map(review_key).collect();
    let (kept, matching, cut_off) = existing.as_ref().map_or((0, 0, 0), |old| {
        (
            old.reviews.len(),
            old.reviews
                .iter()
                .filter(|r| keys.contains(&r.key()))
                .count(),
            old.cut_off,
        )
    });

    let tree = tree(&run);
    if !g.json {
        print_tree(&tree);
        let skipped: u64 = run.without_geometry.iter().map(|(_, n)| n).sum();
        println!(
            "{} findings, {} reviewed, {} items with no geometry left out",
            run.findings.len(),
            run.reviews.len(),
            skipped
        );
        if existing.is_some() {
            println!(
                "kept the review beside them: {kept} reviewed, {matching} of them findings of \
                 this run; {} added from the database",
                added.len()
            );
        }
        if cut_off > 0 {
            println!("the review's last line was cut off as it was written, and is passed over");
        }
        if run.boxed > 0 {
            println!(
                "{} findings not rectilinear, each held as the box it spans",
                run.boxed
            );
        }
    }
    Ok(json!({
        "results": a.file.display().to_string(),
        "out": a.out.display().to_string(),
        "review": review.display().to_string(),
        "top": run.top,
        "generator": run.generator,
        "findings": run.findings.len(),
        "reviews": run.reviews.len(),
        "review_kept": kept,
        "review_matching": matching,
        "reviews_added": added.len(),
        "review_cut_off": cut_off,
        "without_geometry": run.without_geometry.iter().map(|(_, n)| n).sum::<u64>(),
        "boxed": run.boxed,
        "categories": tree,
    }))
}

/// Every category the database declares or a finding names, parents before children, each with
/// the findings filed under exactly it and the items there that held no geometry.
fn tree(run: &Results) -> Value {
    use std::collections::{HashMap, HashSet};
    let leaves = counts(&run.findings);
    let mut paths: Vec<Vec<String>> = run.categories.iter().map(|c| c.path.clone()).collect();
    let mut seen: HashSet<Vec<String>> = paths.iter().cloned().collect();
    for (path, _) in leaves.iter().chain(&run.without_geometry) {
        if seen.insert(path.clone()) {
            paths.push(path.clone());
        }
    }
    let found: HashMap<&[String], u64> = leaves.iter().map(|(p, n)| (p.as_slice(), *n)).collect();
    let missing: HashMap<&[String], u64> = run
        .without_geometry
        .iter()
        .map(|(p, n)| (p.as_slice(), *n))
        .collect();
    let count_of = |list: &HashMap<&[String], u64>, path: &Vec<String>| {
        list.get(path.as_slice()).copied().unwrap_or(0)
    };
    Value::Array(
        paths
            .iter()
            .map(|path| {
                json!({
                    "path": path,
                    "findings": count_of(&found, path),
                    "without_geometry": count_of(&missing, path),
                })
            })
            .collect(),
    )
}

fn print_tree(tree: &Value) {
    for row in tree.as_array().into_iter().flatten() {
        let path = row["path"].as_array().map_or(0, Vec::len);
        let name = row["path"]
            .as_array()
            .and_then(|p| p.last())
            .and_then(Value::as_str)
            .unwrap_or("");
        println!(
            "{}{name}: {}",
            "  ".repeat(path.saturating_sub(1)),
            row["findings"]
        );
    }
}

fn export(a: &ResultsExportArgs, g: &Global) -> Result<Value, CliError> {
    let findings = read_findings(&a.findings)?;
    let review = review_path(&a.findings);
    let reviews = if review.exists() {
        read_reviews(&review)?
    } else {
        Vec::new()
    };
    let generator = shared_source(&findings);
    let run = Results {
        description: a
            .description
            .clone()
            .unwrap_or_else(|| file_name(&a.findings)),
        generator,
        top: Some(a.top.clone()),
        findings,
        reviews,
        ..Results::default()
    };
    let text = write(&run, &WriteOptions { um_per_dbu: a.dbu })?;
    write_atomically(&a.out, Kind::Results, text.as_bytes())?;
    if !g.json {
        println!(
            "{} findings and {} reviews written to {}",
            run.findings.len(),
            run.reviews.len(),
            a.out.display()
        );
    }
    Ok(json!({
        "findings": run.findings.len(),
        "reviews": run.reviews.len(),
        "out": a.out.display().to_string(),
        "categories": counts(&run.findings)
            .into_iter()
            .map(|(path, n)| json!({ "path": path, "findings": n }))
            .collect::<Vec<Value>>(),
    }))
}

/// The source every finding names, when they all name the same one: the run's generator.
fn shared_source(findings: &[rectilis_index::findings::Finding]) -> Option<String> {
    let first = findings.first()?.source.clone();
    findings
        .iter()
        .all(|f| f.source == first)
        .then_some(first)
        .flatten()
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .map_or_else(String::new, |n| n.to_string_lossy().into_owned())
}
