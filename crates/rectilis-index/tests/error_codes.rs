// SPDX-License-Identifier: MIT OR Apache-2.0
//! The table of error codes: what a caller on any surface may rely on.
use std::collections::HashSet;
use std::path::PathBuf;

use rectilis_index::{ErrorCode, ExitClass, IndexError};

#[test]
fn every_code_is_spelt_once_and_in_snake_case() {
    let mut seen = HashSet::new();
    for code in ErrorCode::ALL {
        let text = code.as_str();
        assert!(seen.insert(text), "{text} is in the table twice");
        assert!(
            !text.is_empty() && text.bytes().all(|b| b.is_ascii_lowercase() || b == b'_'),
            "{text:?} is not snake case"
        );
    }
}

/// The numbers are a promise to every script that branches on them, so they are written out
/// here once more rather than read from the table they check.
#[test]
fn the_exit_classes_are_the_documented_exit_codes() {
    let numbers: Vec<(&str, u8)> = ExitClass::ALL
        .iter()
        .map(|c| (c.name(), c.exit_code()))
        .collect();
    assert_eq!(
        numbers,
        [
            ("success", 0),
            ("usage", 1),
            ("input", 2),
            ("io", 3),
            ("verdict", 4),
            ("internal", 101)
        ]
    );
}

/// A run that worked exits 0 or 4, so a failure in either class would be one a script took for
/// an answer.
#[test]
fn no_failure_is_in_a_class_a_run_that_worked_exits_with() {
    for code in ErrorCode::ALL {
        assert!(
            !matches!(code.class(), ExitClass::Success | ExitClass::Verdict),
            "{code} is in the {} class",
            code.class().name()
        );
    }
}

#[test]
fn an_engine_failure_answers_with_its_code_and_its_limit() {
    let e = IndexError::UnknownCell("TOP".to_string());
    assert_eq!(e.code().as_str(), "unknown_cell");
    assert_eq!(e.code().class(), ExitClass::Usage);
    assert_eq!(e.limit(), None);

    let e = IndexError::TooManyInstances {
        cell: "A".to_string(),
        count: 12,
        limit: 10,
    };
    assert_eq!(e.code().as_str(), "too_many_instances");
    let limit = e.limit().expect("a limit");
    assert_eq!(
        (limit.name, limit.limit, limit.need),
        ("instances_per_cell", 10, Some(12))
    );

    let e = IndexError::TablesOverBudget {
        what: "cell tables",
        more_than: true,
        need: 300,
        limit: 200,
        budget: 400,
        suggested: 800,
    };
    assert_eq!(e.code().as_str(), "tables_over_budget");
    let limit = e.limit().expect("a limit");
    assert_eq!(limit.name, "table_bytes");
    assert_eq!(
        (limit.limit, limit.need, limit.suggested),
        (200, Some(300), Some(800))
    );
    assert!(limit.need_at_least);

    let e = IndexError::Oasis(rectilis_oasis::OasisError::TooManyElements { limit: 7 });
    assert_eq!(e.code().as_str(), "input_over_limit");
    assert_eq!(e.limit().map(|l| (l.name, l.limit)), Some(("elements", 7)));
    let e = IndexError::Oasis(rectilis_oasis::OasisError::BadMagic);
    assert_eq!(e.code().as_str(), "invalid_oasis");
}

/// What `docs/errors.md` holds between the markers `<!-- {name}:begin -->` and `<!-- {name}:end -->`.
fn documented(name: &str) -> String {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../docs/errors.md");
    let page = std::fs::read_to_string(&path).expect("docs/errors.md");
    let begin = format!("<!-- {name}:begin -->\n");
    let start = page.find(&begin).expect("the opening marker") + begin.len();
    let end = page
        .find(&format!("<!-- {name}:end -->"))
        .expect("the closing marker");
    page[start..end].to_string()
}

/// `docs/errors.md` carries the table for a reader, between two markers. It is this table and
/// nothing else: a code added, renamed or moved to another class fails here until the page says
/// the same.
#[test]
fn the_documented_table_is_the_table() {
    let mut want = String::from("| Code | Exit | Class | Meaning |\n|---|---|---|---|\n");
    for code in ErrorCode::ALL {
        want.push_str(&format!(
            "| `{}` | {} | {} | {} |\n",
            code.as_str(),
            code.class().exit_code(),
            code.class().name(),
            code.meaning()
        ));
    }
    assert!(
        documented("codes") == want,
        "docs/errors.md is not the table in error.rs; it should hold:\n{want}"
    );
}

/// The same for the exit codes: a class added, renumbered or redescribed fails here until the
/// page says the same.
#[test]
fn the_documented_exit_codes_are_the_exit_classes() {
    let mut want = String::from("| Exit | Class | What it says |\n|---|---|---|\n");
    for class in ExitClass::ALL {
        want.push_str(&format!(
            "| {} | {} | {} |\n",
            class.exit_code(),
            class.name(),
            class.meaning()
        ));
    }
    assert!(
        documented("exits") == want,
        "docs/errors.md's exit codes are not the classes in error.rs; it should hold:\n{want}"
    );
}
