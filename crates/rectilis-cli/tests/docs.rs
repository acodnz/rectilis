// SPDX-License-Identifier: MIT OR Apache-2.0
//! `docs/cli.md` against the binary's own help.
//!
//! The reference is written by hand, which is right for the prose and wrong for the lists: a flag
//! added without a line in the document, or a flag renamed and left in it, is a reference that
//! lies and nothing notices. These tests read the help the binary prints - what a user is told -
//! and hold the document to it in both directions.
//!
//! What is deliberately not checked: wording, order, and whether the explanation is any good. A
//! generated reference cannot be wrong and is not read; a written one is read and drifts. The
//! split here is that the document stays written and the drift is gated.
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::Command;

/// Options every command takes, documented once under their own heading rather than per command.
const GLOBAL: [&str; 6] = [
    "--json",
    "--index",
    "--quiet",
    "--threads",
    "--memory-budget",
    "--layer-map",
];

/// Options clap provides and the document has no reason to list.
const BUILT_IN: [&str; 2] = ["--help", "--version"];

fn help(args: &[&str]) -> String {
    let out = Command::new(env!("CARGO_BIN_EXE_rectilis"))
        .args(args)
        .arg("--help")
        .output()
        .expect("run rectilis --help");
    assert!(out.status.success(), "rectilis {args:?} --help failed");
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn reference() -> (PathBuf, String) {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../docs/cli.md")
        .canonicalize()
        .expect("docs/cli.md");
    let text = std::fs::read_to_string(&path).expect("read docs/cli.md");
    (path, text)
}

/// The subcommands, from the `Commands:` block of the top-level help.
fn subcommands() -> Vec<String> {
    let out = commands_in(&help(&[]));
    assert!(out.len() > 5, "only found {out:?}");
    out
}

/// The names a help's `Commands:` block lists, `help` left out: a command's own subcommands, such
/// as `results import`, whose options are the command's as much as a flag of its own is.
fn commands_in(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut in_block = false;
    for line in text.lines() {
        if line.starts_with("Commands:") {
            in_block = true;
            continue;
        }
        if in_block {
            if line.trim().is_empty() || !line.starts_with("  ") {
                break;
            }
            if let Some(word) = line.split_whitespace().next()
                && word != "help"
            {
                out.push(word.to_string());
            }
        }
    }
    out
}

/// Every `--long` option a command's help prints, and its subcommands' helps when it has any.
fn options_of(command: &str) -> BTreeSet<String> {
    let text = help(&[command]);
    let mut all = text.clone();
    for sub in commands_in(&text) {
        all.push_str(&help(&[command, &sub]));
    }
    all.split_whitespace()
        .filter(|w| w.starts_with("--") && w.len() > 2)
        .map(|w| {
            w.trim_end_matches([',', '.', '>', ']'])
                .split('=')
                .next()
                .unwrap_or(w)
                .to_string()
        })
        .filter(|w| w.chars().all(|c| c.is_ascii_lowercase() || c == '-'))
        .collect()
}

#[test]
fn every_command_is_in_the_reference() {
    let (path, text) = reference();
    for command in subcommands() {
        assert!(
            text.contains(&format!("rectilis {command}")),
            "{} does not mention `rectilis {command}`",
            path.display()
        );
    }
}

/// Every option of every command, including the global ones.
#[test]
fn every_option_is_in_the_reference() {
    let (path, text) = reference();
    let mut missing = Vec::new();
    for command in subcommands() {
        for option in options_of(&command) {
            if BUILT_IN.contains(&option.as_str()) {
                continue;
            }
            if !text.contains(&option) {
                missing.push(format!("{command} {option}"));
            }
        }
    }
    for option in GLOBAL {
        if !text.contains(option) {
            missing.push(format!("(global) {option}"));
        }
    }
    assert!(
        missing.is_empty(),
        "{} is missing {missing:#?}",
        path.display()
    );
}

/// And the other way: an option the reference names must exist. This is the half that catches a
/// flag that was renamed or dropped, which no amount of writing can notice.
#[test]
fn the_reference_names_no_option_that_does_not_exist() {
    let (path, text) = reference();
    let mut known: BTreeSet<String> = BUILT_IN.iter().map(|s| (*s).to_string()).collect();
    known.extend(GLOBAL.iter().map(|s| (*s).to_string()));
    for command in subcommands() {
        known.extend(options_of(&command));
    }
    let mut unknown = BTreeSet::new();
    // A line about `cargo` is about cargo's flags, not this binary's.
    let words = text
        .lines()
        .filter(|line| !line.contains("cargo"))
        .flat_map(str::split_whitespace);
    for word in words {
        let candidate: String = word
            .trim_start_matches('`')
            .trim_end_matches(['`', ',', '.', ';', ':', ')', '*'])
            .to_string();
        if candidate.starts_with("--")
            && candidate.len() > 2
            && candidate
                .chars()
                .all(|c| c.is_ascii_lowercase() || c == '-')
            && !known.contains(&candidate)
        {
            unknown.insert(candidate);
        }
    }
    assert!(
        unknown.is_empty(),
        "{} names options the binary does not have: {unknown:#?}",
        path.display()
    );
}
