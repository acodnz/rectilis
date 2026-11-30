// SPDX-License-Identifier: MIT OR Apache-2.0
//! `docs/viewer.md` against the window's own command table.
//!
//! The menus, the help window and the keys all come from one table, so they cannot drift from
//! each other. The document can: a command added with a key is a key nobody is told about, and a
//! key written in the document after it was changed is a reader pressing nothing. The keys
//! themselves are the part worth holding, not the wording, so these tests ask only that every key
//! the window binds is written somewhere in the document and that the menus it names are the
//! menus there are - the same split `rectilis-cli`'s `docs.rs` makes for the command line.
use std::path::{Path, PathBuf};

use rectilis_viewer::ui::commands::{Command, Keys, Menu};

fn reference() -> (PathBuf, String) {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../docs/viewer.md")
        .canonicalize()
        .expect("docs/viewer.md");
    let text = std::fs::read_to_string(&path).expect("read docs/viewer.md");
    (path, text)
}

/// The key a reader presses, for a key egui writes typographically. It writes the minus of a
/// `Cmd -` shortcut as U+2212, the mathematical minus sign, which is right on screen and is not
/// on any keyboard: the document tells a reader which key to press, so it writes the hyphen.
/// This is the whole of the difference between the two, and the test fails if it ever is not.
fn typed(key: &str) -> &str {
    match key {
        "\u{2212}" => "-",
        other => other,
    }
}

/// How a key is written in the document: as a code span, which is how every one of them is
/// written there now, so the test cannot pass on the key appearing in a sentence by chance.
fn written(text: &str, key: &str) -> bool {
    text.contains(&format!("`{key}`"))
}

#[test]
fn every_key_the_window_binds_is_in_the_reference() {
    let (path, text) = reference();
    let mut missing = Vec::new();
    for command in Command::ALL {
        let key = match command.keys() {
            // A command the menus alone offer binds no key to write down.
            None => continue,
            Some(Keys::Plain(key)) => key.to_string(),
            Some(Keys::Shortcut(s)) => s.logical_key.symbol_or_name().to_string(),
        };
        if !written(&text, typed(&key)) {
            missing.push(format!("{} ({key})", command.label()));
        }
    }
    assert!(
        missing.is_empty(),
        "{} tells no reader about {missing:#?}",
        path.display()
    );
}

#[test]
fn every_menu_the_window_has_is_in_the_reference() {
    let (path, text) = reference();
    let missing: Vec<&str> = Menu::ALL
        .into_iter()
        .map(Menu::title)
        .filter(|title| !text.contains(title))
        .collect();
    assert!(
        missing.is_empty(),
        "{} does not name the {missing:?} menu",
        path.display()
    );
}

/// The findings panel as the document describes it: the tree's first row and the flag buttons by
/// the words the panel shows, and no control the panel no longer has.
#[test]
fn the_findings_panel_is_described_as_it_is() {
    use rectilis_viewer::ui::findings::{EVERY_FINDING, FLAG_BUTTONS};
    let (path, text) = reference();
    let mut missing: Vec<&str> = vec![EVERY_FINDING];
    missing.extend(FLAG_BUTTONS.iter().map(|(_, label)| *label));
    missing.retain(|label| !text.contains(label));
    assert!(
        missing.is_empty(),
        "{} does not name the findings panel's {missing:?}",
        path.display()
    );
    assert!(
        !text.contains("Rule list"),
        "{} still describes the Rule list, which the tree replaced",
        path.display()
    );
}
