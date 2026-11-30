// SPDX-License-Identifier: MIT OR Apache-2.0
//! The subcommands, and what they share: errors with their exit codes, index options, progress
//! lines and the text form of a result.
pub mod apply;
pub mod check;
pub mod clip;
pub mod compare;
pub mod diff;
pub mod filter;
pub mod index;
pub mod info;
pub mod measure;
pub mod render;
pub mod replay;
pub mod results;
pub mod rewrite;
pub mod stats;
pub mod view;

use std::fmt;
use std::path::{Path, PathBuf};

use rectilis_index::build::{IndexOptions, Phase, Progress};
use rectilis_index::error::{gds_code, gds_limit, oasis_code, oasis_limit};
use rectilis_index::model::CellId;
use rectilis_index::{ErrorCode, Index, IndexError, Limit};
use serde_json::Value;

use crate::args::Global;

/// Why a command failed: a code from the one table every surface answers from, the message a
/// person reads and, where the failure is a limit, the limit as numbers. The code decides the
/// exit code, so nothing here can give one failure two.
#[derive(Debug)]
pub struct CliError {
    pub code: ErrorCode,
    pub message: String,
    pub limit: Option<Limit>,
    /// Fields `--json` adds to the error object, so a caller can act without reading the message:
    /// the places a go-to named when it named several and none was picked.
    pub detail: Option<Box<serde_json::Map<String, Value>>>,
}

impl CliError {
    pub fn new(code: ErrorCode, message: String) -> CliError {
        CliError {
            code,
            message,
            limit: None,
            detail: None,
        }
    }

    /// Exit 1: the command line, or something it names, is wrong.
    pub fn usage(message: String) -> CliError {
        CliError::new(ErrorCode::InvalidArgument, message)
    }

    /// Exit 2: the input could not be read (parse or format error).
    pub fn input(message: String) -> CliError {
        CliError::new(ErrorCode::InvalidInput, message)
    }

    /// Exit 3: an I/O or lock error.
    pub fn io(message: String) -> CliError {
        CliError::new(ErrorCode::Io, message)
    }

    /// The same failure with the limit it hit.
    pub fn limited(mut self, limit: Limit) -> CliError {
        self.limit = Some(limit);
        self
    }

    /// The same failure with `prefix` in front of its message.
    pub fn at(mut self, prefix: impl fmt::Display) -> CliError {
        self.message = format!("{prefix}: {}", self.message);
        self
    }

    pub fn exit_code(&self) -> u8 {
        self.code.class().exit_code()
    }

    /// What `--json` prints for the failure. `error` is the message, as it has always been;
    /// `limit` is there only when the failure is one.
    pub fn json(&self) -> Value {
        let mut out = serde_json::json!({
            "error": self.message,
            "code": self.code.as_str(),
            "exit_code": self.exit_code(),
        });
        if let Some(limit) = &self.limit {
            let mut l = serde_json::json!({ "name": limit.name, "limit": limit.limit });
            if let Some(need) = limit.need {
                l["need"] = need.into();
                l["need_at_least"] = limit.need_at_least.into();
            }
            if let Some(suggested) = limit.suggested {
                l["suggested"] = suggested.into();
            }
            out["limit"] = l;
        }
        if let (Some(detail), Value::Object(obj)) = (&self.detail, &mut out) {
            obj.extend(detail.as_ref().clone());
        }
        out
    }
}

impl fmt::Display for CliError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl From<IndexError> for CliError {
    fn from(e: IndexError) -> CliError {
        CliError {
            code: e.code(),
            message: e.to_string(),
            limit: e.limit(),
            detail: None,
        }
    }
}

impl From<rectilis_index::layout_ops::OpError> for CliError {
    fn from(e: rectilis_index::layout_ops::OpError) -> CliError {
        CliError {
            code: e.code,
            message: e.message,
            limit: e.limit,
            detail: None,
        }
    }
}

/// For a command line step run inside a library call that fails with an [`OpError`]: the code,
/// message and limit carry over, and only `detail`, which no library error has, is lost.
///
/// [`OpError`]: rectilis_index::layout_ops::OpError
impl From<CliError> for rectilis_index::layout_ops::OpError {
    fn from(e: CliError) -> rectilis_index::layout_ops::OpError {
        rectilis_index::layout_ops::OpError {
            code: e.code,
            message: e.message,
            limit: e.limit,
        }
    }
}

impl From<rectilis_index::view::ViewError> for CliError {
    fn from(e: rectilis_index::view::ViewError) -> CliError {
        CliError::new(e.code(), e.to_string())
    }
}

impl From<std::io::Error> for CliError {
    fn from(e: std::io::Error) -> CliError {
        CliError::io(e.to_string())
    }
}

impl From<rectilis_gds::GdsError> for CliError {
    fn from(e: rectilis_gds::GdsError) -> CliError {
        CliError {
            code: gds_code(&e),
            message: e.to_string(),
            limit: gds_limit(&e),
            detail: None,
        }
    }
}

impl From<rectilis_oasis::OasisError> for CliError {
    fn from(e: rectilis_oasis::OasisError) -> CliError {
        CliError {
            code: oasis_code(&e),
            message: e.to_string(),
            limit: oasis_limit(&e),
            detail: None,
        }
    }
}

impl From<rectilis_index::findings::FileError> for CliError {
    fn from(e: rectilis_index::findings::FileError) -> CliError {
        CliError::new(e.code(), e.to_string())
    }
}

impl From<rectilis_index::locate::LocateError> for CliError {
    fn from(e: rectilis_index::locate::LocateError) -> CliError {
        CliError {
            limit: e.limit(),
            ..CliError::new(e.code(), e.to_string())
        }
    }
}

impl From<serde_json::Error> for CliError {
    fn from(e: serde_json::Error) -> CliError {
        CliError::io(e.to_string())
    }
}

/// The memory budget the global flags give: `--memory-budget`, or the engine's default.
pub fn memory_budget(g: &Global) -> u64 {
    g.memory_budget
        .unwrap_or(IndexOptions::default().memory_budget)
}

/// Index options from the global flags.
pub fn index_options(g: &Global) -> Result<IndexOptions, CliError> {
    let mut opts = IndexOptions::default();
    if let Some(budget) = g.memory_budget {
        opts = opts.with_memory_budget(budget)?;
    }
    if let Some(threads) = g.threads {
        opts.threads = threads;
    }
    Ok(opts)
}

/// An I/O error that names the file it was about.
pub fn io_err(path: &Path, e: &std::io::Error) -> CliError {
    CliError::io(format!("{}: {e}", path.display()))
}

/// Converts an index error, naming `path` when it is an I/O error.
pub fn index_err(path: &Path) -> impl Fn(IndexError) -> CliError + '_ {
    move |e| match e {
        IndexError::Io(io) => io_err(path, &io),
        other => other.into(),
    }
}

/// The index named for the layout a command is about: `--index`, else its file in `--index-dir`.
/// `None` leaves the choice to the library.
pub fn index_for(g: &Global, file: &Path) -> Result<Option<PathBuf>, CliError> {
    match &g.index {
        Some(p) => Ok(Some(p.clone())),
        None => in_index_dir(g, file),
    }
}

/// The index of a layout `--index` does not name, such as the second of two: its file in
/// `--index-dir`, if that is given.
pub fn in_index_dir(g: &Global, file: &Path) -> Result<Option<PathBuf>, CliError> {
    g.index_dir
        .as_deref()
        .map(|dir| rectilis_index::store::index_in(dir, file))
        .transpose()
        .map_err(|e| io_err(file, &e))
}

/// A progress callback that prints one stderr line when a phase starts, unless `quiet`.
pub fn progress_printer(quiet: bool) -> impl FnMut(Progress) {
    let mut last: Option<Phase> = None;
    move |p: Progress| {
        if quiet || last == Some(p.phase) {
            return;
        }
        last = Some(p.phase);
        eprintln!("{:?}: {} items", p.phase, p.total);
    }
}

/// Prints each warning on stderr unless `quiet`.
pub fn emit_warnings(g: &Global, warnings: &[String]) {
    if !g.quiet {
        for w in warnings {
            eprintln!("warning: {w}");
        }
    }
}

/// The result on stdout: one JSON object, or one `name: value` line per field. Nested objects
/// get dotted names and a list of objects one line per element; `warnings` is left out of the
/// text form because it has gone to stderr.
pub fn print_value(value: &Value, json: bool) {
    if json {
        println!("{value}");
        return;
    }
    let mut lines = Vec::new();
    if let Value::Object(map) = value {
        for (k, v) in map.iter().filter(|(k, _)| *k != "warnings") {
            text_lines(k, v, &mut lines);
        }
    } else {
        text_lines("result", value, &mut lines);
    }
    for line in lines {
        println!("{line}");
    }
}

fn scalar(v: &Value) -> String {
    match v {
        Value::Null => "-".to_string(),
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

fn is_scalar(v: &Value) -> bool {
    !matches!(v, Value::Object(_) | Value::Array(_))
}

pub(crate) fn text_lines(name: &str, v: &Value, out: &mut Vec<String>) {
    match v {
        Value::Object(map) if map.values().all(is_scalar) => {
            let fields: Vec<String> = map
                .iter()
                .map(|(k, v)| format!("{k}={}", scalar(v)))
                .collect();
            out.push(format!("{name}: {}", fields.join(" ")));
        }
        Value::Object(map) => {
            for (k, v) in map {
                text_lines(&format!("{name}.{k}"), v, out);
            }
        }
        Value::Array(items) if items.iter().all(is_scalar) => {
            let items: Vec<String> = items.iter().map(scalar).collect();
            out.push(format!("{name}: {}", items.join(", ")));
        }
        Value::Array(items) => {
            for (i, item) in items.iter().enumerate() {
                text_lines(&format!("{name}[{i}]"), item, out);
            }
        }
        _ => out.push(format!("{name}: {}", scalar(v))),
    }
}

/// `--top`, or the file's single top cell.
pub fn pick_top(index: &Index, name: Option<&str>) -> Result<CellId, CliError> {
    if let Some(name) = name {
        return index
            .cell_by_name(name)
            .ok_or_else(|| IndexError::UnknownCell(name.to_string()).into());
    }
    let tops = index.top_cells();
    match tops.as_slice() {
        [only] => Ok(*only),
        [] => Err(CliError::new(
            ErrorCode::NoTopCell,
            "the layout has no top cell; name one with --top".to_string(),
        )),
        many => Err(CliError::new(
            ErrorCode::SeveralTopCells,
            format!(
                "the layout has several top cells ({}); choose one with --top",
                top_names(index, many)?
            ),
        )),
    }
}

/// How many top cell names an error lists.
const TOP_NAMES_SHOWN: usize = 10;

/// The top cells for an error message: all of them up to ten, else the first ten and the total.
pub(crate) fn top_names(index: &Index, tops: &[CellId]) -> Result<String, IndexError> {
    let mut names = Vec::new();
    for id in tops.iter().take(TOP_NAMES_SHOWN) {
        names.push(index.cell(*id)?.name.to_string());
    }
    let names = names.join(", ");
    Ok(if tops.len() > TOP_NAMES_SHOWN {
        format!(
            "{} in all; the first {TOP_NAMES_SHOWN}: {names}",
            tops.len()
        )
    } else {
        names
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A held chain over the budget's ceiling is the command line's fault.
    #[test]
    fn held_over_budget_is_a_usage_error() {
        let e = CliError::from(IndexError::HeldOverBudget {
            need: 200 << 20,
            ceiling: 64 << 20,
        });
        assert_eq!(e.code, ErrorCode::HeldOverBudget);
        assert_eq!(e.exit_code(), 1);
        assert!(
            e.to_string().starts_with(
                "walking this layout holds up to 209715200 bytes of instance blocks at once"
            ),
            "{e}"
        );
        assert_eq!(e.json()["limit"]["limit"], 64 << 20);
    }

    /// A go-to whose placement search ran over its budget prints the search's limit: the command
    /// line's smallest budget leaves the search more than any small layout needs, so this holds
    /// the step from the search's error to the printed object, which no run of the binary reaches.
    #[test]
    fn a_placement_search_over_its_budget_prints_its_limit() {
        use rectilis_index::locate::LocateError;
        use rectilis_index::placements::FindError;
        let e = CliError::from(LocateError::Find(FindError::OverBudget {
            message: "over".to_string(),
            limit: Limit {
                need: Some(100),
                need_at_least: true,
                ..Limit::of("search_bytes", 64)
            },
        }));
        assert_eq!(e.code, ErrorCode::BudgetExceeded);
        assert_eq!(e.exit_code(), 2);
        let limit = &e.json()["limit"];
        assert_eq!(limit["name"], "search_bytes", "{limit}");
        assert_eq!((&limit["limit"], &limit["need"]), (&64.into(), &100.into()));
        assert_eq!(limit["need_at_least"], true, "{limit}");
    }

    /// A cancelled build is an interrupted one: exit code 3, as for I/O and a held lock.
    #[test]
    fn a_cancelled_build_is_an_io_error() {
        let e = CliError::from(IndexError::Cancelled);
        assert_eq!(e.code, ErrorCode::Cancelled);
        assert_eq!(e.exit_code(), 3);
    }

    /// What every engine failure exited with before it carried a code. The code's class has to
    /// give the same number, or a script that reads the exit code breaks.
    #[test]
    fn engine_failures_keep_their_exit_codes() {
        let cases: Vec<(IndexError, u8)> = vec![
            (IndexError::UnknownCell("A".into()), 1),
            (
                IndexError::TablesOverBudget {
                    what: "tables",
                    more_than: false,
                    need: 2,
                    limit: 1,
                    budget: 1,
                    suggested: 2,
                },
                1,
            ),
            (IndexError::Io(std::io::Error::other("x")), 3),
            (IndexError::Locked { path: "x".into() }, 3),
            (
                IndexError::Gds(rectilis_gds::GdsError::Truncated { offset: 0 }),
                2,
            ),
            (
                IndexError::Gds(rectilis_gds::GdsError::TooManyShapes { limit: 1 }),
                2,
            ),
            (IndexError::Oasis(rectilis_oasis::OasisError::BadMagic), 2),
            (
                IndexError::Oasis(rectilis_oasis::OasisError::UnknownCell("A".into())),
                2,
            ),
            (
                IndexError::Corrupt {
                    what: "x",
                    offset: 0,
                },
                2,
            ),
            (IndexError::Stale { reason: "x" }, 2),
            (IndexError::FormatVersion { found: 0 }, 2),
            (IndexError::DuplicateCell("A".into()), 2),
            (IndexError::CycleDetected("A".into()), 2),
            (IndexError::CoordinateOverflow { cell: "A".into() }, 2),
            (
                IndexError::TooManyInstances {
                    cell: "A".into(),
                    count: 2,
                    limit: 1,
                },
                2,
            ),
            (IndexError::Unsupported("x".into()), 2),
            (IndexError::BudgetExceeded { what: "x" }, 2),
            (IndexError::DepthExceeded { limit: 1 }, 2),
        ];
        for (e, exit) in cases {
            let text = e.to_string();
            assert_eq!(CliError::from(e).exit_code(), exit, "{text}");
        }
    }
}
