// SPDX-License-Identifier: MIT OR Apache-2.0
//! The documentation site against the repository it describes: its table of contents, and the page
//! that leads a reader into the API reference.
//!
//! The documentation site's table of contents is written by hand, because the order a reader
//! should meet these pages in is editorial and no tool knows it. What a tool does know is which
//! pages exist: a document added and never listed is a document nobody is led to, and a listed
//! document that was renamed is a link into nothing. Both directions are gated here, which is the
//! same split `docs.rs` holds the CLI reference to - the document stays written, the drift is
//! gated.
//!
//! What is not a product document: a crate's own `README` belongs to the API reference rather than
//! to this site, so the walk below skips the directories that hold code, fixtures and fuzz targets,
//! and it never enters a dot-directory. Every other markdown file in the repository is a page. The
//! table of contents is also how `scripts/build-docs.sh` chooses what to stage, so what these tests
//! hold it to is exactly the set of pages the site is built from.
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

/// Directories under the root that hold no page of the site.
const NOT_DOCUMENTATION: [&str; 5] = ["crates", "fixtures", "fuzz", "scripts", "target"];

/// The table of contents, which is markdown and is not a page of the site.
const TABLE_OF_CONTENTS: &str = "docs/SUMMARY.md";

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("repository root")
}

/// Every markdown page in the repository, as a path relative to the root with `/` separators.
fn pages() -> BTreeSet<String> {
    let root = root();
    let mut out = BTreeSet::new();
    let mut todo = vec![root.clone()];
    while let Some(dir) = todo.pop() {
        for entry in std::fs::read_dir(&dir).expect("read a directory of the repository") {
            let path = entry.expect("a directory entry").path();
            let name = path
                .file_name()
                .expect("a named entry")
                .to_string_lossy()
                .into_owned();
            if path.is_dir() {
                if !name.starts_with('.') && !NOT_DOCUMENTATION.contains(&name.as_str()) {
                    todo.push(path);
                }
            } else if name.ends_with(".md") {
                let rel = path
                    .strip_prefix(&root)
                    .expect("under the root")
                    .to_string_lossy()
                    .replace('\\', "/");
                if rel != TABLE_OF_CONTENTS {
                    out.insert(rel);
                }
            }
        }
    }
    assert!(out.len() > 10, "only found {out:#?}");
    out
}

fn summary() -> (PathBuf, String) {
    let path = root().join(TABLE_OF_CONTENTS);
    let text = std::fs::read_to_string(&path).expect("read the table of contents");
    (path, text)
}

/// The paths the table of contents links to. They are relative to the root, since that is where
/// the site is assembled from.
fn listed() -> BTreeSet<String> {
    let (_, text) = summary();
    let mut out = BTreeSet::new();
    let mut rest = text.as_str();
    while let Some(open) = rest.find("](") {
        rest = &rest[open + 2..];
        let Some(close) = rest.find(')') else { break };
        let target = &rest[..close];
        rest = &rest[close + 1..];
        // An external link belongs to no file here.
        if !target.contains("://") {
            out.insert(target.split('#').next().unwrap_or(target).to_string());
        }
    }
    out
}

#[test]
fn every_page_is_in_the_table_of_contents() {
    let (path, _) = summary();
    let listed = listed();
    let missing: Vec<String> = pages()
        .into_iter()
        .filter(|page| !listed.contains(page))
        .collect();
    assert!(
        missing.is_empty(),
        "{} leads no reader to {missing:#?}",
        path.display()
    );
}

/// And the other way: a page the table of contents names must be there. This is the half that
/// catches a document that was renamed or removed, which no amount of writing can notice.
#[test]
fn the_table_of_contents_names_no_page_that_is_not_there() {
    let (path, _) = summary();
    let root = root();
    let gone: Vec<String> = listed()
        .into_iter()
        .filter(|target| !root.join(target).is_file())
        .collect();
    assert!(
        gone.is_empty(),
        "{} links to {gone:#?}, which the repository does not have",
        path.display()
    );
}

/// A crate with a library that `cargo doc` never documents, so the page has no reason to name it.
/// `rectilis-py` is outside the workspace - a pyo3 extension needs a Python interpreter to build -
/// and its reference is `docs/python.md` with the docstrings the extension itself carries.
const NOT_IN_THE_REFERENCE: [&str; 1] = ["rectilis-py"];

/// Every crate of the workspace with a library to document.
fn documented_crates() -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    for entry in std::fs::read_dir(root().join("crates")).expect("read crates/") {
        let path = entry.expect("a crate directory").path();
        let name = path
            .file_name()
            .expect("a named crate")
            .to_string_lossy()
            .into_owned();
        if path.join("src/lib.rs").is_file() && !NOT_IN_THE_REFERENCE.contains(&name.as_str()) {
            out.insert(name);
        }
    }
    assert!(out.len() > 5, "only found {out:#?}");
    out
}

fn api_page() -> (PathBuf, String) {
    let path = root().join("docs/api.md");
    let text = std::fs::read_to_string(&path).expect("read docs/api.md");
    (path, text)
}

/// The page that stands between the prose and the generated reference is the only place a reader
/// is told which crate to open, so a crate missing from it is a crate nobody opens.
#[test]
fn every_documented_crate_is_named_in_the_api_page() {
    let (path, text) = api_page();
    let missing: Vec<String> = documented_crates()
        .into_iter()
        .filter(|crate_name| !text.contains(crate_name))
        .collect();
    assert!(
        missing.is_empty(),
        "{} does not name {missing:#?}",
        path.display()
    );
}

/// And the other way, which is what catches a crate that was renamed.
#[test]
fn the_api_page_names_no_crate_that_is_not_there() {
    let (path, text) = api_page();
    let root = root();
    let mut unknown = BTreeSet::new();
    for word in text.split(|c: char| !(c.is_ascii_alphanumeric() || c == '-' || c == '_')) {
        let name = word.trim_end_matches('-');
        if let Some(rest) = name.strip_prefix("rectilis-")
            && !rest.is_empty()
            && !root.join("crates").join(name).is_dir()
        {
            unknown.insert(name.to_string());
        }
    }
    assert!(
        unknown.is_empty(),
        "{} names crates the workspace does not have: {unknown:#?}",
        path.display()
    );
}
