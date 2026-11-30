// SPDX-License-Identifier: MIT OR Apache-2.0
//! `rectilis replay`: run every call of a session again and say whether the same bytes came out.
//!
//! The calls run in a fresh folder laid out as the session's folder is: a file a call reads is
//! copied there from the session's folder unless an earlier call of the session wrote it, and a
//! file a call writes lands there, so nothing recorded is written over and a later call reads what
//! the earlier one wrote in this run. Before a call runs, each file it read is checked against the
//! content the session names it by, and a file that changed is reported as that rather than as a
//! difference in what the call printed.
//!
//! Exit 0 when every call reproduced and 4, the verdict, when one did not.
use std::collections::BTreeSet;
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Stdio;

use clap::Parser;
use rectilis_index::ExitClass;
use rectilis_index::store::INDEX_DIR_VAR;
use serde_json::{Value, json};

use crate::args::{Cli, Global, ReplayArgs};
use crate::cmd::{CliError, io_err};
use crate::session::{
    self, Call, Content, ENV_READ, FileState, command_name, fingerprint, lexical, run_child,
    written,
};

/// Replays the session and gives the report with the exit code it earned.
pub fn run(args: &ReplayArgs, _g: &Global) -> Result<(Value, ExitClass), CliError> {
    let text = fs::read_to_string(&args.session).map_err(|e| io_err(&args.session, &e))?;
    let calls = session::parse(&text)
        .map_err(|e| CliError::input(format!("{}: {e}", args.session.display())))?;
    let parent = match args.session.parent() {
        Some(d) if !d.as_os_str().is_empty() => d,
        _ => Path::new("."),
    };
    let dir = fs::canonicalize(parent).map_err(|e| io_err(parent, &e))?;
    let out = match &args.out {
        Some(out) => fresh(out)?,
        None => fresh(&temporary("files"))?,
    };
    let index_dir = fresh(&temporary("index"))?;
    let mut produced = BTreeSet::new();
    let mut results = Vec::with_capacity(calls.len());
    for (i, call) in calls.iter().enumerate() {
        let mut result = json!({ "call": i + 1, "args": call.args });
        let (status, differences) = replay(call, &dir, &out, &index_dir, &produced);
        result["status"] = status.into();
        if !differences.is_empty() {
            result["differences"] = differences.into();
        }
        results.push(result);
        produced.extend(call.writes.iter().map(|w| w.path.clone()));
    }
    let _ = fs::remove_dir_all(&index_dir);
    if args.out.is_none() {
        let _ = fs::remove_dir_all(&out);
    }
    let reproduced = results
        .iter()
        .filter(|r| r["status"] == "reproduced")
        .count();
    let first = results
        .iter()
        .find(|r| r["status"] != "reproduced")
        .cloned()
        .unwrap_or(Value::Null);
    let class = if first.is_null() {
        ExitClass::Success
    } else {
        ExitClass::Verdict
    };
    let report = json!({
        "session": args.session.display().to_string(),
        "out": args.out.as_ref().map(|p| p.display().to_string()),
        "calls": calls.len(),
        "reproduced": reproduced,
        "first_difference": first,
        "results": results,
    });
    Ok((report, class))
}

/// A folder of this process's own under the system's temporary folder.
fn temporary(what: &str) -> PathBuf {
    use std::hash::{BuildHasher, RandomState};
    let n = RandomState::new().hash_one(std::process::id());
    std::env::temp_dir().join(format!(
        "rectilis-replay-{}-{n:016x}-{what}",
        std::process::id()
    ))
}

/// `path` made, and refused when it is there and not empty, since a folder with files in it
/// would be read from as if a call had written them.
fn fresh(path: &Path) -> Result<PathBuf, CliError> {
    if fs::read_dir(path).is_ok_and(|mut d| d.next().is_some()) {
        return Err(CliError::usage(format!(
            "{} is not empty; replay writes into a fresh folder",
            path.display()
        )));
    }
    fs::create_dir_all(path).map_err(|e| io_err(path, &e))?;
    fs::canonicalize(path).map_err(|e| io_err(path, &e))
}

fn content_json(c: Option<Content>) -> Value {
    c.map_or(
        Value::Null,
        |c| json!({ "length": c.length, "content_hash": c.content_hash }),
    )
}

fn not_replayable(reason: String) -> (&'static str, Vec<Value>) {
    (
        "not_replayable",
        vec![json!({ "what": "call", "reason": reason })],
    )
}

/// Runs one call in `out` and compares it with the session: its status and what differed.
fn replay(
    call: &Call,
    dir: &Path,
    out: &Path,
    index_dir: &Path,
    produced: &BTreeSet<String>,
) -> (&'static str, Vec<Value>) {
    if Path::new(&call.cwd).is_absolute() {
        return not_replayable(format!(
            "it ran in {}, which is not under the session's folder",
            call.cwd
        ));
    }
    let cwd = lexical(&out.join(&call.cwd));
    let mut argv = vec![OsString::from("rectilis")];
    argv.extend(call.args.iter().map(OsString::from));
    let cli = Cli::try_parse_from(&argv).ok();
    let declared = match &cli {
        Some(c) => match session::writes(c) {
            Some(paths) => paths,
            None => {
                return not_replayable(format!(
                    "{} writes where its arguments do not say",
                    command_name(&c.command)
                ));
            }
        },
        None => Vec::new(),
    };
    let indexes = cli
        .iter()
        .flat_map(|c| [&c.global.index, &c.global.index_dir])
        .flatten();
    for p in declared.iter().chain(indexes) {
        if p.is_absolute() || !lexical(&cwd.join(p)).starts_with(out) {
            return not_replayable(format!(
                "it writes {}, which is not under the session's folder by a relative path, and \
                 replay would write over it",
                p.display()
            ));
        }
    }

    let mut changed = Vec::new();
    for r in &call.reads {
        let path = Path::new(&r.path);
        let here = if path.is_absolute() {
            path.to_path_buf()
        } else {
            out.join(path)
        };
        let source = dir.join(path);
        let fetch = !path.is_absolute()
            && r.content().is_some()
            && !produced.contains(&r.path)
            && !here.exists()
            && source.is_file();
        if fetch && let Err(e) = copy_into(&source, &here) {
            return not_replayable(format!("{} cannot be put in the folder: {e}", r.path));
        }
        let found = fingerprint(&here);
        if found != r.content() {
            changed.push(json!({
                "what": "read",
                "path": r.path,
                "recorded": content_json(r.content()),
                "found": content_json(found),
            }));
        }
    }
    if !changed.is_empty() {
        return ("input_changed", changed);
    }
    // The folders the call wrote into were there when it was recorded.
    let folders = call
        .writes
        .iter()
        .filter(|w| w.content_hash.is_some() && !Path::new(&w.path).is_absolute())
        .filter_map(|w| out.join(&w.path).parent().map(Path::to_path_buf));
    for folder in std::iter::once(cwd.clone()).chain(folders) {
        if let Err(e) = fs::create_dir_all(&folder) {
            return not_replayable(format!("{} cannot be made: {e}", folder.display()));
        }
    }

    let env: Vec<(&str, Option<OsString>)> = ENV_READ
        .iter()
        .map(|&k| {
            // An empty value is as good as unset, which puts an index beside its layout, and a
            // layout named by its full path is outside the folder; a relative one is refused by
            // the call before it writes anything.
            let kept = call
                .env
                .get(k)
                .filter(|v| !v.is_empty() && !Path::new(v).is_absolute());
            let v = match kept {
                Some(v) => Some(OsString::from(v)),
                None if k == INDEX_DIR_VAR => Some(index_dir.as_os_str().to_owned()),
                None => None,
            };
            (k, v)
        })
        .collect();
    if let Some(cli) = &cli {
        let first = session::first_layout(cli, &cwd).map(|p| session::named(out, &p));
        for r in call.reads.iter().filter(|r| r.indexed) {
            let path = if Path::new(&r.path).is_absolute() {
                PathBuf::from(&r.path)
            } else {
                out.join(&r.path)
            };
            let _ = run_child(
                &index_args(&cli.global, &path, first.as_ref() == Some(&r.path)),
                &env,
                Some(&cwd),
                Stdio::null(),
                false,
            );
        }
    }
    let run = match run_child(&argv[1..], &env, Some(&cwd), Stdio::null(), false) {
        Ok(run) => run,
        Err(e) => return not_replayable(format!("it cannot be run: {e}")),
    };

    let mut differences = Vec::new();
    if run.exit != call.exit {
        differences.push(json!({ "what": "exit", "recorded": call.exit, "replayed": run.exit }));
    }
    let command = cli.as_ref().map_or("", |c| command_name(&c.command));
    let (stdout, _) = session::compared_in(command, out, &run.stdout);
    if stdout != call.stdout {
        differences.push(json!({
            "what": "stdout",
            "recorded": content_json(Some(call.stdout.clone())),
            "replayed": content_json(Some(stdout)),
        }));
    }
    let now = written(&declared, &cwd, out);
    let paths: BTreeSet<&String> = call.writes.iter().chain(&now).map(|w| &w.path).collect();
    let find = |list: &[FileState], p: &str| {
        list.iter()
            .find(|w| w.path == p)
            .and_then(FileState::content)
    };
    for p in paths {
        let (was, is) = (find(&call.writes, p), find(&now, p));
        if was != is {
            differences.push(json!({
                "what": "written",
                "path": p,
                "recorded": content_json(was),
                "replayed": content_json(is),
            }));
        }
    }
    if differences.is_empty() {
        ("reproduced", differences)
    } else {
        ("differs", differences)
    }
}

/// The arguments that build the index of `layout` where the call looks for it: the call's own
/// `--index` for its first layout, and its `--index-dir` and `--layer-map`.
fn index_args(g: &Global, layout: &Path, first: bool) -> Vec<OsString> {
    let mut a: Vec<OsString> = vec!["index".into(), layout.into(), "--quiet".into()];
    if let Some(p) = g.index.as_ref().filter(|_| first) {
        a.extend(["--index".into(), p.into()]);
    }
    if let Some(p) = &g.index_dir {
        a.extend(["--index-dir".into(), p.into()]);
    }
    if let Some(p) = &g.layer_map {
        a.extend(["--layer-map".into(), p.into()]);
    }
    a
}

/// Puts a copy of the file `from` at `to`: a regular file of its own, so that nothing a call
/// writes there reaches the session's folder, by a link, a name spelled another way on a file
/// system that ignores case, or a symbolic link, which is read through.
fn copy_into(from: &Path, to: &Path) -> std::io::Result<()> {
    if let Some(parent) = to.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::copy(from, to).map(|_| ())
}
