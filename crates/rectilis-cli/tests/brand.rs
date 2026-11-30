// SPDX-License-Identifier: MIT OR Apache-2.0
//! `brand.toml` against the tree it names.
//!
//! The product name cannot be held in one constant: Cargo resolves a crate by the name written in
//! `Cargo.toml`, `use rectilis_index::` is the language and not a string, and an exported C
//! symbol's name is the ABI. `docs/adr/0005-the-product-name-is-one-command.md` says why, and
//! `scripts/rename-brand.py` is how the name is changed. What is gated here is the other half of
//! that bargain: `brand.toml` must agree with what is actually on disk, so the record cannot
//! quietly go stale and a half-finished rename cannot pass the gate.
use std::path::{Path, PathBuf};

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("repository root")
}

/// The two values of `brand.toml`: the name, and the three letters that name the index file.
fn brand() -> (String, String) {
    let path = root().join("brand.toml");
    let text = std::fs::read_to_string(&path).expect("brand.toml is readable");
    let value = |key: &str| -> String {
        let line = text
            .lines()
            .find(|l| l.starts_with(&format!("{key} = ")))
            .unwrap_or_else(|| panic!("brand.toml has no `{key} = ` line"));
        line.split('"')
            .nth(1)
            .unwrap_or_else(|| panic!("brand.toml's `{key}` is not a quoted string"))
            .to_string()
    };
    let (name, tag) = (value("name"), value("index-tag"));
    assert!(
        !name.is_empty() && name.chars().all(|c| c.is_ascii_lowercase()),
        "brand.toml name {name:?} must be lowercase ASCII letters"
    );
    assert!(
        tag.len() == 3 && tag.chars().all(|c| c.is_ascii_lowercase()),
        "brand.toml index-tag {tag:?} must be three lowercase ASCII letters"
    );
    (name, tag)
}

/// Every `.rs` file under a crate's `src`, so a literal can be looked for in all of them.
fn sources(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for e in entries.flatten() {
        let p = e.path();
        if p.is_dir() {
            sources(&p, out);
        } else if p.extension().is_some_and(|x| x == "rs") {
            out.push(p);
        }
    }
}

#[test]
fn the_index_file_is_named_after_the_brand() {
    let (_, tag) = brand();
    assert_eq!(
        rectilis_index::format::EXTENSION,
        format!("{tag}idx"),
        "brand.toml's index-tag and format::EXTENSION disagree"
    );
    let magic = rectilis_index::format::MAGIC;
    let expected = format!("{}IDX", tag.to_uppercase());
    assert_eq!(
        &magic[..expected.len()],
        expected.as_bytes(),
        "brand.toml's index-tag and format::MAGIC disagree: magic is {:?}",
        String::from_utf8_lossy(&magic)
    );
}

#[test]
fn every_crate_is_named_after_the_brand() {
    let (name, _) = brand();
    let prefix = format!("{name}-");
    let mut crates: Vec<String> = std::fs::read_dir(root().join("crates"))
        .expect("crates/ is readable")
        .flatten()
        .filter(|e| e.path().is_dir())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    crates.sort();
    assert!(!crates.is_empty(), "crates/ holds no crate");
    let wrong: Vec<&String> = crates.iter().filter(|c| !c.starts_with(&prefix)).collect();
    assert!(
        wrong.is_empty(),
        "these crate directories are not named {prefix}*: {wrong:#?}"
    );
}

#[test]
fn every_command_and_header_is_named_after_the_brand() {
    let (name, _) = brand();
    let root = root();

    // The commands, as Cargo will install them.
    let mut bins = Vec::new();
    for dir in std::fs::read_dir(root.join("crates"))
        .expect("crates/ is readable")
        .flatten()
    {
        let manifest = dir.path().join("Cargo.toml");
        let Ok(text) = std::fs::read_to_string(&manifest) else {
            continue;
        };
        let mut lines = text.lines();
        while let Some(l) = lines.next() {
            if l.trim() == "[[bin]]" {
                for l in lines.by_ref() {
                    if let Some(rest) = l.strip_prefix("name = ") {
                        bins.push(rest.trim_matches('"').to_string());
                        break;
                    }
                    if l.starts_with('[') {
                        break;
                    }
                }
            }
        }
    }
    assert!(!bins.is_empty(), "the workspace declares no [[bin]]");
    let wrong: Vec<&String> = bins.iter().filter(|b| !b.starts_with(&name)).collect();
    assert!(
        wrong.is_empty(),
        "these commands are not named after {name}: {wrong:#?}"
    );

    // The C API's header, its C++ header, and the include guard inside it.
    let header = root.join(format!("crates/{name}-capi/include/{name}.h"));
    assert!(header.is_file(), "{} is missing", header.display());
    assert!(
        root.join(format!("crates/{name}-capi/include/{name}.hpp"))
            .is_file(),
        "the C++ header is not named after {name}"
    );
    let guard = format!("#ifndef {}_H", name.to_uppercase());
    let text = std::fs::read_to_string(&header).expect("the header is readable");
    assert!(
        text.contains(&guard),
        "{} has no `{guard}` include guard",
        header.display()
    );
}

#[test]
fn every_environment_variable_is_named_after_the_brand() {
    let (name, _) = brand();
    let prefix = format!("{}_", name.to_uppercase());
    let mut files = Vec::new();
    for dir in std::fs::read_dir(root().join("crates"))
        .expect("crates/ is readable")
        .flatten()
    {
        sources(&dir.path().join("src"), &mut files);
    }

    // Variables the operating system owns rather than this project. The list is short on
    // purpose: a new entry has to be argued for here, which is the point of the test.
    // `USER` (Unix) and `USERNAME` (Windows) name the person signed in, as `HOSTNAME` and
    // `COMPUTERNAME` name the machine; the viewer reads them to suggest who decided a finding.
    const FOREIGN: [&str; 5] = ["HOME", "HOSTNAME", "COMPUTERNAME", "USER", "USERNAME"];

    // Every other `env::var("X")` and `env::var_os("X")` whose name is shouted is one of ours, so
    // it carries the brand's prefix and moves with a rename.
    let mut found = Vec::new();
    let mut wrong = Vec::new();
    for f in &files {
        let text = std::fs::read_to_string(f).expect("a source file is readable");
        for (call, _) in text.match_indices("env::var") {
            let rest = &text[call..];
            let Some(open) = rest.find('"') else { continue };
            let Some(close) = rest[open + 1..].find('"') else {
                continue;
            };
            let var = &rest[open + 1..open + 1 + close];
            if var.is_empty()
                || !var
                    .chars()
                    .all(|c| c.is_ascii_uppercase() || c == '_' || c.is_ascii_digit())
            {
                continue; // not a shouted name: a variable passed in, or a lowercase key
            }
            if FOREIGN.contains(&var) {
                continue;
            }
            found.push(var.to_string());
            if !var.starts_with(&prefix) {
                wrong.push(format!("{}: {var}", f.display()));
            }
        }
    }
    assert!(
        !found.is_empty(),
        "no environment variable was found to check; this test has stopped testing anything"
    );
    assert!(
        wrong.is_empty(),
        "these environment variables are not named {prefix}*: {wrong:#?}"
    );
}
