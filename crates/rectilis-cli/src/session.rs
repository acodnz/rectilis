// SPDX-License-Identifier: MIT OR Apache-2.0
//! A session: calls of the command line written down one JSON object a line, each with the files
//! it read, what it printed and the files it wrote, every file named by its content, so that
//! `rectilis replay` can run the calls again and say whether the same bytes came out. The schema
//! is `docs/schema/session-v1.json`, and `docs/replay.md` says what a session promises.
//!
//! A call is recorded by a parent process: with `RECTILIS_RECORD` set, `rectilis` runs itself once
//! more without it, passes the child's output through, and appends the call to the session when
//! the child is done. Recording therefore changes nothing a command prints or writes, and the
//! record is of exactly the bytes the caller got.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::fs;
use std::io::{self, Read, Seek, Write};
use std::path::{Component, Path, PathBuf};
use std::process::{Command as Process, ExitCode, Stdio};

use clap::Parser;
use rectilis_index::findings::review_path;
use rectilis_index::hash::content_hash;
use rectilis_index::layout_ops::recipe::Recipe;
use rectilis_index::map::Mapped;
use rectilis_index::outputs::{Kind, refuse_other_kind};
use rectilis_index::store::{Freshness, INDEX_DIR_VAR, check, existing_index_path};
use rectilis_index::view::{SourceFingerprint, View, ViewList, portable_path};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::args::{Cli, Command, Global, RenderArgs, ResultsAction};
use crate::cmd::{CliError, in_index_dir, index_for};
use crate::files::Files;

/// The version of the session line [`Call`] reads and writes.
pub const SESSION_VERSION: u32 = 1;

/// The variable that names the session every call is appended to.
pub const RECORD_VAR: &str = "RECTILIS_RECORD";

/// The variables a command reads, recorded with a call when they are set.
pub const ENV_READ: [&str; 2] = [INDEX_DIR_VAR, "RECTILIS_CACHE_DIR"];

/// One call: a line of the session.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Call {
    pub rectilis_session: u32,
    /// The arguments after the program's name, as they were given.
    pub args: Vec<String>,
    /// The working folder, relative to the session's folder, or its full path when it is not
    /// under it.
    pub cwd: String,
    /// The variables of [`ENV_READ`] that were set.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<String, String>,
    /// Every file the call read, as it was before the call.
    pub reads: Vec<FileState>,
    /// The exit code; `null` when the process was ended by a signal.
    pub exit: Option<i32>,
    /// What was printed on stdout, without the fields `excluded` names.
    pub stdout: Content,
    /// The fields of the report left out of `stdout`, because they change between two runs of the
    /// same call.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub excluded: Vec<Excluded>,
    /// Every file the call wrote, as it was after the call; a file it names and did not write is
    /// listed with no content.
    pub writes: Vec<FileState>,
}

/// Bytes named by their length and content hash.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Content {
    pub length: u64,
    /// [`SourceFingerprint::hash_text`]: the hash a view document names a layout by.
    pub content_hash: String,
}

/// A file and what it held, or that it was not there.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FileState {
    /// Relative to the session's folder, or the full path of a file that is not under it.
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub length: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content_hash: Option<String>,
    /// A layout whose index was there and fresh before the call, which `index` and `info` report;
    /// replay builds the index first so that it is there again.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub indexed: bool,
}

/// A field left out of a report before it is compared, and why.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Excluded {
    /// The field, as `a.b` for `b` inside `a`.
    pub field: String,
    /// `timing`, `machine` or `cache`.
    pub why: String,
}

impl FileState {
    /// The file at `path` as it is now, named `name`.
    pub fn of(path: &Path, name: String) -> FileState {
        let content = fingerprint(path);
        FileState {
            path: name,
            length: content.as_ref().map(|c| c.length),
            content_hash: content.map(|c| c.content_hash),
            indexed: false,
        }
    }

    /// What the file held, or `None` when it was not there.
    pub fn content(&self) -> Option<Content> {
        Some(Content {
            length: self.length?,
            content_hash: self.content_hash.clone()?,
        })
    }
}

/// The content of the file at `path`, or `None` when it is not a file that can be read.
pub fn fingerprint(path: &Path) -> Option<Content> {
    if !path.is_file() {
        return None;
    }
    let mapped = Mapped::open(path).ok()?;
    Some(of_bytes(mapped.bytes()))
}

/// `bytes` named by content.
pub fn of_bytes(bytes: &[u8]) -> Content {
    let length = bytes.len() as u64;
    Content {
        length,
        content_hash: SourceFingerprint {
            length,
            hash: content_hash(bytes),
        }
        .hash_text(),
    }
}

/// A field of a report that differs between two runs of the same call however the inputs are the
/// same, and why.
///
/// `timing` is a duration measured on the run, and `machine` a measure of the computer it ran on
/// rather than of the inputs: both are named anywhere in any command's report, inside a list as
/// well, since `render --views` prints one report per picture. `cache` describes where and when
/// the index was built, which is local state a session does not carry, and is named by its path
/// in one command's report. The list is short on purpose: everything else a command prints is
/// compared to the byte.
pub struct Volatile {
    /// The command whose report holds the field at `field`, from the top; `None` for a field of
    /// that name anywhere in any report.
    pub command: Option<&'static str>,
    /// The field, as `a.b` for `b` inside `a`.
    pub field: &'static str,
    pub why: &'static str,
}

const fn anywhere(field: &'static str, why: &'static str) -> Volatile {
    Volatile {
        command: None,
        field,
        why,
    }
}

const fn at(command: &'static str, field: &'static str) -> Volatile {
    Volatile {
        command: Some(command),
        field,
        why: "cache",
    }
}

/// Every field replay leaves out.
pub const VOLATILE: &[Volatile] = &[
    anywhere("elapsed_ms", "timing"),
    anywhere("phase_ms", "timing"),
    anywhere("seconds", "timing"),
    anywhere("peak_rss_bytes", "machine"),
    anywhere("rss_anon_bytes", "machine"),
    Volatile {
        command: Some("index"),
        field: "threads",
        why: "machine",
    },
    at("index", "index_path"),
    at("info", "index.built_at"),
    at("info", "index.path"),
];

/// What of `stdout` is compared, and the fields left out of it. A report printed as one JSON
/// object loses each field's bytes, with the comma that kept it apart, and every other byte is
/// kept as it was printed; a report printed as text loses the lines that print the fields, and a
/// field inside an object printed on one line loses its own `name=value`.
pub fn compared(command: &str, stdout: &[u8]) -> (Content, Vec<Excluded>) {
    let fields: Vec<&Volatile> = VOLATILE
        .iter()
        .filter(|v| v.command.is_none_or(|c| c == command))
        .collect();
    let mut excluded: Vec<Excluded> = Vec::new();
    let mut note = |field: &str, why: &str| {
        if !excluded.iter().any(|e| e.field == field) {
            excluded.push(Excluded {
                field: field.to_owned(),
                why: why.to_owned(),
            });
        }
    };
    let json = serde_json::from_slice::<serde::de::IgnoredAny>(stdout).is_ok();
    if let Some(root @ Node::Object(_)) = json.then(|| scan(stdout)).flatten() {
        let mut gone = BTreeSet::new();
        for v in &fields {
            let found = match v.command {
                None => mark_anywhere(&root, v.field, &mut gone),
                Some(_) => mark_at(&root, v.field, &mut gone),
            };
            if found {
                note(v.field, v.why);
            }
        }
        let mut cuts = Vec::new();
        cut(&root, &gone, &mut cuts);
        cuts.sort_unstable();
        let mut kept = Vec::with_capacity(stdout.len());
        let mut at = 0;
        for (start, end) in cuts {
            if start > at {
                kept.extend_from_slice(&stdout[at..start]);
            }
            at = at.max(end);
        }
        kept.extend_from_slice(&stdout[at..]);
        return (of_bytes(&kept), excluded);
    }
    let Ok(text) = std::str::from_utf8(stdout) else {
        return (of_bytes(stdout), Vec::new());
    };
    let mut kept = String::with_capacity(text.len());
    for line in text.split_inclusive('\n') {
        let Some((key, value)) = line.split_once(": ") else {
            kept.push_str(line);
            continue;
        };
        let names: Vec<&str> = key
            .split('.')
            .map(|s| s.split('[').next().unwrap_or(s))
            .collect();
        let mut value = value.to_owned();
        let mut whole = false;
        for v in &fields {
            // The line prints the field, or prints it as `inner=` in an object on one line.
            let (prints, inner) = match v.command {
                None => (names.contains(&v.field), Some(v.field)),
                Some(_) => (
                    key == v.field
                        || key
                            .strip_prefix(v.field)
                            .is_some_and(|rest| rest.starts_with(['.', '['])),
                    v.field
                        .strip_prefix(key)
                        .and_then(|rest| rest.strip_prefix('.')),
                ),
            };
            if prints {
                whole = true;
                note(v.field, v.why);
            } else if let Some(rest) =
                inner.and_then(|inner| without_pair(&value, inner, v.command.is_none()))
            {
                value = rest;
                note(v.field, v.why);
            }
        }
        if !whole {
            kept.push_str(key);
            kept.push_str(": ");
            kept.push_str(&value);
        }
    }
    (of_bytes(kept.as_bytes()), excluded)
}

/// `value`, an object printed on one line as `a=1 b=2`, without the pair `name=...`, whose value
/// runs to the next ` key=` or the end of the line, and is a number when `number` is set; `None`
/// when it has no such pair.
fn without_pair(value: &str, name: &str, number: bool) -> Option<String> {
    let pair = format!("{name}=");
    let line_end = value.trim_end_matches('\n').len();
    let next_key = |j: &usize| {
        let key = value[j + 1..line_end]
            .split('=')
            .next()
            .filter(|k| k.len() < line_end - j - 1);
        key.is_some_and(|k| {
            !k.is_empty()
                && k.bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
        })
    };
    let (start, end) = value
        .match_indices(&pair)
        .map(|(i, _)| i)
        .filter(|&i| i == 0 || value.as_bytes()[i - 1] == b' ')
        .map(|start| {
            let body = start + pair.len();
            let end = value[body..line_end]
                .match_indices(' ')
                .map(|(j, _)| body + j)
                .find(next_key)
                .unwrap_or(line_end);
            (start, end)
        })
        .find(|&(start, end)| !number || is_number(&value[start + pair.len()..end]))?;
    Some(if start == 0 {
        value[end..].trim_start_matches(' ').to_owned()
    } else {
        format!("{}{}", &value[..start - 1], &value[end..])
    })
}

/// What `compared` compares of `stdout` once the session's folder, `folder`, is written as
/// `$SESSION` wherever stdout names it by its full path: a view printed without `--out` names its
/// layout by its full path, and a replay runs in another folder. The record names `$SESSION` among
/// the fields left out when stdout held the folder.
pub fn compared_in(command: &str, folder: &Path, stdout: &[u8]) -> (Content, Vec<Excluded>) {
    let name = portable_path(folder);
    let (bytes, held) = replace_folder(stdout, name.as_bytes());
    let (content, mut excluded) = compared(command, &bytes);
    if held {
        excluded.push(Excluded {
            field: SESSION_FOLDER.to_owned(),
            why: "folder".to_owned(),
        });
    }
    (content, excluded)
}

/// How a session's folder is written in what is compared.
pub const SESSION_FOLDER: &str = "$SESSION";

/// `bytes` with every `folder` that is a whole path, or the start of one, written as
/// [`SESSION_FOLDER`]; whether there was one.
fn replace_folder(bytes: &[u8], folder: &[u8]) -> (Vec<u8>, bool) {
    let mut out = Vec::with_capacity(bytes.len());
    let mut held = false;
    let mut i = 0;
    while i < bytes.len() {
        let rest = &bytes[i..];
        let ends = |b: Option<&u8>| b.is_none_or(|b| matches!(b, b'/' | b'"' | b'\n' | b' '));
        if !folder.is_empty() && rest.starts_with(folder) && ends(rest.get(folder.len())) {
            out.extend_from_slice(SESSION_FOLDER.as_bytes());
            i += folder.len();
            held = true;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    (out, held)
}

/// Whether `text` is a number as JSON prints one, the form a duration or a size takes.
fn is_number(text: &str) -> bool {
    let digits = text.strip_prefix('-').unwrap_or(text);
    digits.starts_with(|c: char| c.is_ascii_digit())
        && digits
            .bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'.' | b'e' | b'E' | b'+' | b'-'))
}

/// A JSON text as far as cutting a field out of it needs: each object's members, with where each
/// starts (its key's opening quote) and ends (the last byte of its value, exclusive).
enum Node {
    Object(Vec<Member>),
    Array(Vec<Node>),
    Scalar,
}

struct Member {
    key: String,
    start: usize,
    end: usize,
    value: Node,
}

/// The value that is the whole of `bytes`, which is known to be JSON; `None` when it is not.
fn scan(bytes: &[u8]) -> Option<Node> {
    let (node, end) = scan_value(bytes, skip_space(bytes, 0))?;
    (skip_space(bytes, end) == bytes.len()).then_some(node)
}

fn skip_space(b: &[u8], mut i: usize) -> usize {
    while b
        .get(i)
        .is_some_and(|c| matches!(c, b' ' | b'\t' | b'\n' | b'\r'))
    {
        i += 1;
    }
    i
}

/// The value starting at `i` and the index after it.
fn scan_value(b: &[u8], i: usize) -> Option<(Node, usize)> {
    match *b.get(i)? {
        b'{' => {
            let mut members = Vec::new();
            let mut i = skip_space(b, i + 1);
            if b.get(i) == Some(&b'}') {
                return Some((Node::Object(members), i + 1));
            }
            loop {
                let start = i;
                let key_end = string_end(b, i)?;
                let key: String = serde_json::from_slice(&b[start..key_end]).ok()?;
                i = skip_space(b, key_end);
                (b.get(i) == Some(&b':')).then_some(())?;
                let (value, end) = scan_value(b, skip_space(b, i + 1))?;
                members.push(Member {
                    key,
                    start,
                    end,
                    value,
                });
                i = skip_space(b, end);
                match b.get(i)? {
                    b',' => i = skip_space(b, i + 1),
                    b'}' => return Some((Node::Object(members), i + 1)),
                    _ => return None,
                }
            }
        }
        b'[' => {
            let mut items = Vec::new();
            let mut i = skip_space(b, i + 1);
            if b.get(i) == Some(&b']') {
                return Some((Node::Array(items), i + 1));
            }
            loop {
                let (item, end) = scan_value(b, i)?;
                items.push(item);
                i = skip_space(b, end);
                match b.get(i)? {
                    b',' => i = skip_space(b, i + 1),
                    b']' => return Some((Node::Array(items), i + 1)),
                    _ => return None,
                }
            }
        }
        b'"' => Some((Node::Scalar, string_end(b, i)?)),
        _ => {
            let mut j = i;
            while b
                .get(j)
                .is_some_and(|c| !matches!(c, b',' | b']' | b'}' | b' ' | b'\t' | b'\n' | b'\r'))
            {
                j += 1;
            }
            (j > i).then_some((Node::Scalar, j))
        }
    }
}

/// The index after the string whose opening quote is at `i`.
fn string_end(b: &[u8], i: usize) -> Option<usize> {
    (b.get(i) == Some(&b'"')).then_some(())?;
    let mut j = i + 1;
    loop {
        match *b.get(j)? {
            b'\\' => j += 2,
            b'"' => return Some(j + 1),
            _ => j += 1,
        }
    }
}

/// Marks every member `name` in `node`, at any depth, by where it starts; whether there was one.
fn mark_anywhere(node: &Node, name: &str, gone: &mut BTreeSet<usize>) -> bool {
    match node {
        Node::Object(members) => members.iter().fold(false, |found, m| {
            if m.key == name {
                gone.insert(m.start);
                true
            } else {
                mark_anywhere(&m.value, name, gone) | found
            }
        }),
        Node::Array(items) => items
            .iter()
            .fold(false, |found, v| mark_anywhere(v, name, gone) | found),
        Node::Scalar => false,
    }
}

/// Marks the member `a.b` of `node`; whether it was there.
fn mark_at(node: &Node, field: &str, gone: &mut BTreeSet<usize>) -> bool {
    let Node::Object(members) = node else {
        return false;
    };
    let (key, rest) = match field.split_once('.') {
        Some((key, rest)) => (key, Some(rest)),
        None => (field, None),
    };
    let Some(m) = members.iter().find(|m| m.key == key) else {
        return false;
    };
    match rest {
        None => gone.insert(m.start),
        Some(rest) => mark_at(&m.value, rest, gone),
    }
}

/// The ranges of bytes that take the marked members out of `node`. A run of marked members goes
/// with the comma after it, or before it when it ends the object, so what is left is still JSON
/// and every byte of it is a byte that was printed.
fn cut(node: &Node, gone: &BTreeSet<usize>, out: &mut Vec<(usize, usize)>) {
    match node {
        Node::Object(members) => {
            let mut i = 0;
            while i < members.len() {
                if !gone.contains(&members[i].start) {
                    cut(&members[i].value, gone, out);
                    i += 1;
                    continue;
                }
                let first = i;
                while i < members.len() && gone.contains(&members[i].start) {
                    i += 1;
                }
                let last = &members[i - 1];
                out.push(match (members.get(i), first.checked_sub(1)) {
                    (Some(next), _) => (members[first].start, next.start),
                    (None, Some(before)) => (members[before].end, last.end),
                    (None, None) => (members[first].start, last.end),
                });
            }
        }
        Node::Array(items) => items.iter().for_each(|v| cut(v, gone, out)),
        Node::Scalar => {}
    }
}

/// The subcommand's name, as it is typed.
pub fn command_name(c: &Command) -> &'static str {
    match c {
        Command::Index(_) => "index",
        Command::Info(_) => "info",
        Command::Stats(_) => "stats",
        Command::Clip(_) => "clip",
        Command::Filter(_) => "filter",
        Command::Rewrite(_) => "rewrite",
        Command::Apply(_) => "apply",
        Command::Render(_) => "render",
        Command::View(_) => "view",
        Command::Measure(_) => "measure",
        Command::Diff(_) => "diff",
        Command::Check(_) => "check",
        Command::Compare(_) => "compare",
        Command::Replay(_) => "replay",
        Command::Results(_) => "results",
    }
}

/// A file a call reads, as the command line names it.
pub struct FileRead {
    pub path: PathBuf,
    /// A layout, whose index the call may build or report on.
    pub layout: bool,
}

/// The files a call reads, its paths taken against `cwd`. A view document names layouts the
/// command line does not, and they are read as well.
pub fn reads(cli: &Cli, cwd: &Path) -> Vec<FileRead> {
    let layout = |p: &Path| FileRead {
        path: cwd.join(p),
        layout: true,
    };
    let other = |p: &Path| FileRead {
        path: cwd.join(p),
        layout: false,
    };
    let mut out: Vec<FileRead> = cli
        .global
        .layer_map
        .as_deref()
        .map(other)
        .into_iter()
        .collect();
    match &cli.command {
        Command::Index(a) => out.push(layout(&a.file)),
        Command::Info(a) => out.push(layout(&a.file)),
        Command::Stats(a) => out.push(layout(&a.file)),
        Command::Clip(a) => out.push(layout(&a.file)),
        Command::Filter(a) => out.push(layout(&a.file)),
        Command::Rewrite(a) => out.push(layout(&a.file)),
        Command::Apply(a) => {
            let recipe = cwd.join(&a.recipe);
            if let Ok(r) = Recipe::read(&recipe) {
                out.extend(r.inputs.iter().map(|i| layout(&i.path)));
            }
            out.push(other(&a.recipe));
        }
        Command::Measure(a) => out.push(layout(&a.file)),
        Command::Render(a) => render_reads(a, cwd, &mut out),
        Command::View(a) => {
            out.push(layout(&a.file));
            out.extend(a.against.as_deref().map(layout));
            out.extend(a.add.as_deref().map(other));
            out.extend(a.lyp.as_deref().map(other));
        }
        Command::Diff(a) => {
            if let Some(map) = a
                .first_map
                .as_deref()
                .filter(|m| !m.trim_start().starts_with('{'))
            {
                out.push(other(Path::new(map)));
            }
            out.push(layout(&a.first));
            out.push(layout(&a.second));
        }
        Command::Check(a) => {
            out.push(layout(&a.file));
            out.extend(a.waivers.as_deref().map(other));
        }
        Command::Compare(a) => {
            out.push(other(&a.before));
            out.push(other(&a.after));
        }
        Command::Replay(_) => {}
        Command::Results(a) => match &a.action {
            ResultsAction::Import(i) => out.push(other(&i.file)),
            ResultsAction::Export(e) => {
                out.push(other(&e.findings));
                let review = review_path(&cwd.join(&e.findings));
                if review.exists() {
                    out.push(FileRead {
                        path: review,
                        layout: false,
                    });
                }
            }
        },
    }
    out
}

/// The first layout a call reads, the one `--index` names the index of.
pub fn first_layout(cli: &Cli, cwd: &Path) -> Option<PathBuf> {
    reads(cli, cwd)
        .into_iter()
        .find(|r| r.layout)
        .map(|r| r.path)
}

fn render_reads(a: &RenderArgs, cwd: &Path, out: &mut Vec<FileRead>) {
    let mut named = |view: &View| {
        for p in std::iter::once(&view.path).chain(view.against.as_ref().map(|a| &a.path)) {
            out.push(FileRead {
                path: cwd.join(p),
                layout: true,
            });
        }
    };
    if let Some(Ok(view)) = a.view.as_ref().map(|v| View::read(&cwd.join(v))) {
        named(&view);
    }
    if let Some(Ok(list)) = a.views.as_ref().map(|l| ViewList::read(&cwd.join(l))) {
        for e in &list.entries {
            named(&e.view);
        }
    }
    for (p, is_layout) in [
        (&a.file, true),
        (&a.view, false),
        (&a.views, false),
        (&a.annotate, false),
        (&a.lyp, false),
    ] {
        if let Some(p) = p {
            out.push(FileRead {
                path: cwd.join(p),
                layout: is_layout,
            });
        }
    }
}

/// The paths a call writes, as the command line names them: a file, or the folder `render
/// --views` writes its pictures into. `None` for a command that also writes where its arguments
/// do not say: `replay` makes temporary folders of its own.
pub fn writes(cli: &Cli) -> Option<Vec<PathBuf>> {
    let mut out = Vec::new();
    match &cli.command {
        Command::Clip(a) => out.push(a.out.clone()),
        Command::Filter(a) => out.push(a.out.clone()),
        Command::Rewrite(a) => out.push(a.out.clone()),
        // Taken from the folder the call was made in, as the recipe's own paths are from its.
        Command::Apply(a) => {
            if let Ok(r) = Recipe::read(&a.recipe) {
                out.push(r.output.path);
            }
        }
        Command::Render(a) => out.extend(a.png.iter().chain(&a.out).cloned()),
        Command::View(a) => out.extend(a.out.iter().chain(&a.add).cloned()),
        Command::Diff(a) => {
            out.extend(a.out.iter().chain(&a.out_inner).chain(&a.findings).cloned())
        }
        Command::Check(a) => out.extend(a.findings.clone()),
        Command::Compare(a) => out.extend(a.groups.clone()),
        Command::Index(_) | Command::Info(_) | Command::Stats(_) | Command::Measure(_) => {}
        Command::Replay(_) => return None,
        Command::Results(a) => match &a.action {
            ResultsAction::Import(i) => {
                out.push(i.out.clone());
                out.push(review_path(&i.out));
            }
            ResultsAction::Export(e) => out.push(e.out.clone()),
        },
    }
    Some(out)
}

/// Every file at `path` after a call: the file, each file under the folder, or nothing, sorted.
pub fn written_files(path: &Path) -> Vec<PathBuf> {
    if path.is_dir() {
        let mut found = Vec::new();
        let mut stack = vec![path.to_path_buf()];
        while let Some(dir) = stack.pop() {
            let Ok(entries) = fs::read_dir(&dir) else {
                continue;
            };
            for e in entries.flatten() {
                let p = e.path();
                if p.is_dir() {
                    stack.push(p);
                } else {
                    found.push(p);
                }
            }
        }
        found.sort();
        found
    } else {
        vec![path.to_path_buf()]
    }
}

/// `path` with `.` dropped and each `..` taking the part before it, without asking the file
/// system, since a file a call writes is not there yet.
pub fn lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in path.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() {
                    out.push("..");
                }
            }
            other => out.push(other),
        }
    }
    out
}

/// `path` as a session names it: relative to `dir` when it is under it, its full path otherwise.
pub fn named(dir: &Path, path: &Path) -> String {
    let path = lexical(path);
    match path.strip_prefix(dir) {
        Ok(rel) if rel.as_os_str().is_empty() => ".".to_owned(),
        Ok(rel) => portable_path(rel),
        Err(_) => portable_path(&path),
    }
}

/// The variables of [`ENV_READ`] that are set.
fn env_read() -> BTreeMap<String, String> {
    ENV_READ
        .iter()
        .filter_map(|&k| {
            let v = std::env::var_os(k)?;
            Some((k.to_owned(), v.into_string().ok()?))
        })
        .collect()
}

/// Whether a fresh index of `layout` is where the call will look for one: `--index` names the
/// index of the call's first layout only.
fn indexed(g: &Global, layout: &Path, first: bool) -> bool {
    let named = if first {
        index_for(g, layout)
    } else {
        in_index_dir(g, layout)
    };
    let Ok(named) = named else { return false };
    match existing_index_path(layout, named.as_deref()) {
        Ok(Some(path)) => check(&path, layout) == Freshness::Fresh,
        _ => false,
    }
}

/// Runs this call as a child and appends it to the session `RECTILIS_RECORD` names, when it names
/// one; `None` when it does not, or when the call is a replay, which is not recorded. The session
/// is a file the call writes, so a session that names a file the call reads or writes is refused
/// as the call's own outputs are, before the call runs, and one that is a file of another kind
/// is refused whether or not the call parses: a call that does not parse is recorded too.
pub fn record_if_asked() -> Option<ExitCode> {
    let session = PathBuf::from(std::env::var_os(RECORD_VAR).filter(|v| !v.is_empty())?);
    let args: Vec<OsString> = std::env::args_os().skip(1).collect();
    let mut argv = vec![OsString::from("rectilis")];
    argv.extend(args.iter().cloned());
    let cli = Cli::try_parse_from(&argv).ok();
    let checked = match &cli {
        Some(c) if matches!(c.command, Command::Replay(_)) => return None,
        Some(c) => {
            let mut files = Files::of(&c.command, &c.global);
            files.write(&session, RECORD_VAR, Kind::Session);
            files.check()
        }
        None => refuse_other_kind(&session, Kind::Session)
            .map_err(|why| CliError::usage(format!("{RECORD_VAR}: {why}"))),
    };
    if let Err(e) = checked {
        return Some(crate::report_error(
            &e,
            cli.as_ref().is_some_and(|c| c.global.json),
        ));
    }
    Some(record(session, &args, cli.as_ref()))
}

fn record(session: PathBuf, args: &[OsString], cli: Option<&Cli>) -> ExitCode {
    let warn = |what: &str| eprintln!("warning: {RECORD_VAR}: {what}; the call is not recorded");
    let plan = Plan::of(session, args, cli);
    if let Err(why) = &plan {
        warn(why);
    }
    let run = match run_child(args, &[], None, Stdio::inherit(), true) {
        Ok(run) => run,
        Err(e) => {
            eprintln!("error: {RECORD_VAR}: the command could not be run again to record it: {e}");
            return ExitCode::from(rectilis_index::ExitClass::Io.exit_code());
        }
    };
    if run.cut {
        warn("stdout was closed before the call ended");
    } else if let Ok(p) = plan {
        let command = cli.map_or("", |c| command_name(&c.command));
        let (stdout, excluded) = compared_in(command, &p.dir, &run.stdout);
        let call = Call {
            rectilis_session: SESSION_VERSION,
            args: p.args,
            cwd: named(&p.dir, &p.cwd),
            env: env_read(),
            reads: p.reads,
            exit: run.exit,
            stdout,
            excluded,
            writes: cli
                .and_then(writes)
                .map(|w| written(&w, &p.cwd, &p.dir))
                .unwrap_or_default(),
        };
        if let Err(e) = append(&p.session, &call) {
            warn(&format!("{}: {e}", p.session.display()));
        }
    }
    ExitCode::from(run.code)
}

/// What a call is recorded with that is known before it runs.
struct Plan {
    session: PathBuf,
    /// The session's folder, which paths are named against.
    dir: PathBuf,
    cwd: PathBuf,
    args: Vec<String>,
    /// The files it reads, as they are before it runs.
    reads: Vec<FileState>,
}

impl Plan {
    /// The plan, or why the call cannot be recorded.
    fn of(session: PathBuf, args: &[OsString], cli: Option<&Cli>) -> Result<Plan, String> {
        let cwd = std::env::current_dir()
            .and_then(fs::canonicalize)
            .map_err(|e| format!("the working folder cannot be read ({e})"))?;
        let session = cwd.join(session);
        let dir = session
            .parent()
            .and_then(|d| fs::canonicalize(d).ok())
            .ok_or_else(|| format!("the folder of {} cannot be found", session.display()))?;
        let args = args
            .iter()
            .map(|a| a.to_str().map(str::to_owned))
            .collect::<Option<Vec<_>>>()
            .ok_or("an argument is not UTF-8")?;
        let reads = cli.map_or_else(Vec::new, |c| {
            let first = first_layout(c, &cwd);
            reads(c, &cwd)
                .into_iter()
                .map(|r| {
                    let mut state = FileState::of(&r.path, named(&dir, &r.path));
                    state.indexed = r.layout
                        && state.content_hash.is_some()
                        && indexed(&c.global, &r.path, first.as_ref() == Some(&r.path));
                    state
                })
                .collect()
        });
        Ok(Plan {
            session,
            dir,
            cwd,
            args,
            reads: dedup(reads),
        })
    }
}

/// Each file once, the first time it is named.
fn dedup(states: Vec<FileState>) -> Vec<FileState> {
    let mut seen = BTreeSet::new();
    states
        .into_iter()
        .filter(|s| seen.insert(s.path.clone()))
        .collect()
}

/// The files at `paths`, taken against `cwd`, as they are now and named against `dir`.
pub fn written(paths: &[PathBuf], cwd: &Path, dir: &Path) -> Vec<FileState> {
    dedup(
        paths
            .iter()
            .flat_map(|p| written_files(&cwd.join(p)))
            .map(|p| FileState::of(&p, named(dir, &p)))
            .collect(),
    )
}

/// What a child printed and how it ended.
pub struct Run {
    pub stdout: Vec<u8>,
    pub exit: Option<i32>,
    /// The exit code to end with as the child did: a signal as a shell reports it, 128 and its
    /// number.
    pub code: u8,
    /// Whether the output passed through was cut off, because whatever read it stopped.
    pub cut: bool,
}

/// Runs this program again with `args`, without `RECTILIS_RECORD`, with `env` set (a `None` value
/// removes the variable), in `cwd` when one is given, collecting its stdout and passing it through
/// when `echo` is set. When what reads the output stops, the child's stdout is closed as well,
/// so that it meets a closed pipe as it would have run on its own.
pub fn run_child(
    args: &[OsString],
    env: &[(&str, Option<OsString>)],
    cwd: Option<&Path>,
    stderr: Stdio,
    echo: bool,
) -> io::Result<Run> {
    let mut p = Process::new(std::env::current_exe()?);
    p.args(args)
        .env_remove(RECORD_VAR)
        .stdout(Stdio::piped())
        .stderr(stderr);
    if !echo {
        p.stdin(Stdio::null());
    }
    for (k, v) in env {
        match v {
            Some(v) => p.env(k, v),
            None => p.env_remove(k),
        };
    }
    if let Some(cwd) = cwd {
        p.current_dir(cwd);
    }
    let mut child = p.spawn()?;
    let mut pipe = child.stdout.take().expect("stdout is piped");
    let mut stdout = Vec::new();
    let mut chunk = [0u8; 64 << 10];
    let out = io::stdout();
    let mut cut = false;
    loop {
        let n = match pipe.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        };
        stdout.extend_from_slice(&chunk[..n]);
        if echo {
            let mut lock = out.lock();
            if lock
                .write_all(&chunk[..n])
                .and_then(|()| lock.flush())
                .is_err()
            {
                cut = true;
                break;
            }
        }
    }
    drop(pipe);
    let status = child.wait()?;
    #[cfg(unix)]
    let signal = std::os::unix::process::ExitStatusExt::signal(&status);
    #[cfg(not(unix))]
    let signal: Option<i32> = None;
    let code = match (status.code(), signal) {
        (Some(c), _) => u8::try_from(c).unwrap_or(101),
        (None, Some(s)) => u8::try_from(128 + s).unwrap_or(101),
        (None, None) => 101,
    };
    Ok(Run {
        stdout,
        exit: status.code(),
        code,
        cut,
    })
}

/// Appends `call` to the session at `path` as one line. Calls recorded at once each wait for the
/// one before on a lock, `.<session name>.lock` beside the session, as `ViewList::append` does, so
/// no two lines are ever interleaved and none is lost. A session that does not end its last line,
/// because the call before was cut off as it was written, gets the line ended first, so the cut-off
/// line is the only one lost. A file there that is not empty and not a session is refused before
/// the lock is made ([`refuse_other_kind`]), so no caller can add a call to a layout.
pub fn append(path: &Path, call: &Call) -> io::Result<()> {
    refuse_other_kind(path, Kind::Session)
        .map_err(|why| io::Error::new(io::ErrorKind::InvalidInput, why))?;
    let name = path
        .file_name()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "not a file path"))?;
    let mut lock_name = OsString::from(".");
    lock_name.push(name);
    lock_name.push(".lock");
    let lock = fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(path.with_file_name(lock_name))?;
    lock.lock()?;
    let mut session = fs::OpenOptions::new()
        .create(true)
        .read(true)
        .append(true)
        .open(path)?;
    let mut line = String::new();
    if session.metadata()?.len() > 0 {
        let mut last = [0u8; 1];
        session.seek(io::SeekFrom::End(-1))?;
        session.read_exact(&mut last)?;
        if last != *b"\n" {
            line.push('\n');
        }
    }
    line.push_str(&serde_json::to_string(call).map_err(io::Error::other)?);
    line.push('\n');
    session.write_all(line.as_bytes())
}

/// Reads every call of the session text `text`, refusing a line that is not one with its number.
pub fn parse(text: &str) -> Result<Vec<Call>, String> {
    let mut calls = Vec::new();
    for (i, line) in text.lines().enumerate() {
        if line.trim().is_empty() {
            continue;
        }
        let value: Value =
            serde_json::from_str(line).map_err(|e| format!("line {}: {e}", i + 1))?;
        match value.get("rectilis_session").and_then(Value::as_u64) {
            Some(v) if v == u64::from(SESSION_VERSION) => {}
            Some(v) => {
                return Err(format!(
                    "line {}: a session of version {v}, and this is version {SESSION_VERSION}",
                    i + 1
                ));
            }
            None => return Err(format!("line {}: not a call of a session", i + 1)),
        }
        let call: Call =
            serde_json::from_value(value).map_err(|e| format!("line {}: {e}", i + 1))?;
        if call
            .reads
            .iter()
            .chain(&call.writes)
            .any(|f| f.length.is_some() != f.content_hash.is_some())
        {
            return Err(format!(
                "line {}: a file has a length without a content hash, or one without the other",
                i + 1
            ));
        }
        if let Some(p) = std::iter::once(&call.cwd)
            .chain(call.reads.iter().chain(&call.writes).map(|f| &f.path))
            .find(|p| Path::new(p).components().any(|c| c == Component::ParentDir))
        {
            return Err(format!(
                "line {}: {p} leaves the session's folder by `..`, which a recorded call never does",
                i + 1
            ));
        }
        calls.push(call);
    }
    Ok(calls)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_timing_leaves_a_json_report_and_is_named() {
        let (with, ex) = compared("index", b"{\"cells\":3,\"elapsed_ms\":9}\n");
        let (without, _) = compared("index", b"{\"cells\":3,\"elapsed_ms\":12}\n");
        assert_eq!(with, without);
        assert_eq!(
            ex,
            vec![Excluded {
                field: "elapsed_ms".into(),
                why: "timing".into()
            }]
        );
        assert_eq!(with, of_bytes(b"{\"cells\":3}\n"));
    }

    #[test]
    fn a_timing_leaves_a_text_report_by_its_line() {
        let (a, ex) = compared("clip", b"cells: 3\nelapsed_ms: 9\nout: a.oas\n");
        assert_eq!(a, of_bytes(b"cells: 3\nout: a.oas\n"));
        assert_eq!(ex.len(), 1);
    }

    /// A field inside an object printed on one line leaves only its own pair, so the rest of the
    /// object is still compared.
    #[test]
    fn a_field_on_a_line_of_pairs_leaves_only_its_pair() {
        let (a, ex) = compared(
            "info",
            b"bytes: 1\nindex: built_at=5 cells=1 path=/a b/x.rctidx reason=fresh\nformat: gdsii\n",
        );
        assert_eq!(
            a,
            of_bytes(b"bytes: 1\nindex: cells=1 reason=fresh\nformat: gdsii\n")
        );
        let fields: Vec<&str> = ex.iter().map(|e| e.field.as_str()).collect();
        assert_eq!(fields, ["index.built_at", "index.path"]);
        let (b, _) = compared("info", b"index: built_at=6 cells=2 path=/y\n");
        assert_eq!(b, of_bytes(b"index: cells=2\n"));
        let (c, _) = compared("render", b"picture: elapsed_ms=3 n=1\n");
        assert_eq!(c, of_bytes(b"picture: n=1\n"));
    }

    /// What is left of a JSON report is the bytes that were printed: the order of its keys, its
    /// spacing and an integer too large for 64 bits are compared as they are.
    #[test]
    fn a_field_leaves_a_json_report_byte_for_byte() {
        let big = "123456789012345678901234567890";
        let text =
            format!("{{\"b\": 1, \"a\": {big},\"elapsed_ms\":9, \"c\":[{{\"seconds\":1}}]}}\n");
        let (a, _) = compared("index", text.as_bytes());
        let left = format!("{{\"b\": 1, \"a\": {big},\"c\":[{{}}]}}\n");
        assert_eq!(a, of_bytes(left.as_bytes()));
        let (ab, _) = compared("index", b"{\"a\":1,\"b\":2,\"elapsed_ms\":1}\n");
        let (ba, _) = compared("index", b"{\"b\":2,\"a\":1,\"elapsed_ms\":1}\n");
        assert_ne!(ab, ba, "keys in another order were not compared");
        let (only, _) = compared("index", b"{\"elapsed_ms\":1,\"seconds\":2}\n");
        assert_eq!(only, of_bytes(b"{}\n"));
        let (first, _) = compared("index", b"{\"elapsed_ms\":1,\"n\":2,\"seconds\":3}\n");
        assert_eq!(first, of_bytes(b"{\"n\":2}\n"));
    }

    /// In a text report a measure is cut from a line of pairs only where it is a number, so a
    /// name that happens to hold `elapsed_ms=` is still compared.
    #[test]
    fn a_measure_leaves_a_line_of_pairs_only_as_a_number() {
        let line = b"cell: name=a elapsed_ms=fast n=1\n";
        assert_eq!(compared("info", line), (of_bytes(line), Vec::new()));
        let (a, _) = compared("render", b"picture: elapsed_ms=0.25 n=1\n");
        assert_eq!(a, of_bytes(b"picture: n=1\n"));
    }

    #[test]
    fn a_nested_field_leaves_only_itself() {
        let (a, ex) = compared(
            "info",
            b"{\"index\":{\"built_at\":5,\"cells\":1,\"path\":\"/x\"}}\n",
        );
        assert_eq!(a, of_bytes(b"{\"index\":{\"cells\":1}}\n"));
        assert_eq!(ex.len(), 2);
        let (b, ex) = compared("info", b"{\"index\":null}\n");
        assert_eq!(b, of_bytes(b"{\"index\":null}\n"));
        assert!(ex.is_empty());
    }

    #[test]
    fn a_field_named_anywhere_leaves_every_report_in_a_list() {
        let (a, ex) = compared(
            "render",
            b"{\"pictures\":[{\"elapsed_ms\":1,\"n\":1},{\"elapsed_ms\":2,\"n\":2}]}\n",
        );
        assert_eq!(a, of_bytes(b"{\"pictures\":[{\"n\":1},{\"n\":2}]}\n"));
        assert_eq!(ex.len(), 1);
        let (b, _) = compared("render", b"pictures[0].elapsed_ms: 1\npictures[0].n: 1\n");
        assert_eq!(b, of_bytes(b"pictures[0].n: 1\n"));
    }

    #[test]
    fn a_field_of_another_command_is_compared() {
        let bytes = b"{\"index_path\":\"/x\",\"threads\":4}\n";
        assert_eq!(compared("stats", bytes), (of_bytes(bytes), Vec::new()));
    }

    #[test]
    fn the_session_folder_is_compared_by_name_and_said_to_be() {
        let (a, ex) = compared_in("view", Path::new("/s/d"), b"{\"path\":\"/s/d/a.gds\"}\n");
        let (b, _) = compared_in("view", Path::new("/t/e"), b"{\"path\":\"/t/e/a.gds\"}\n");
        assert_eq!(a, b);
        assert_eq!(ex[0].field, SESSION_FOLDER);
        let (c, ex) = compared_in("view", Path::new("/s/d"), b"{\"path\":\"/s/dx/a.gds\"}\n");
        assert_eq!(c, of_bytes(b"{\"path\":\"/s/dx/a.gds\"}\n"));
        assert!(ex.is_empty());
    }

    #[test]
    fn paths_are_named_against_the_session() {
        let d = Path::new("/s/d");
        assert_eq!(named(d, Path::new("/s/d/a/../b.gds")), "b.gds");
        assert_eq!(named(d, Path::new("/s/d")), ".");
        assert_eq!(
            named(d, Path::new("/s/d/../e.gds")),
            portable_path(Path::new("/s/e.gds"))
        );
    }

    #[test]
    fn a_line_of_another_version_is_refused_with_its_number() {
        let e = parse("\n{\"rectilis_session\":2}\n").unwrap_err();
        assert!(e.contains("line 2") && e.contains("version 2"), "{e}");
        let e = parse("{\"views\":[]}").unwrap_err();
        assert!(e.contains("not a call"), "{e}");
        let up = r#"{"rectilis_session":1,"args":[],"cwd":".","reads":[{"path":"a/../../x"}],"exit":0,"stdout":{"length":0,"content_hash":"h"},"writes":[]}"#;
        let e = parse(up).unwrap_err();
        assert!(e.contains("a/../../x") && e.contains("line 1"), "{e}");
    }

    fn schema() -> Value {
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../docs/schema/session-v1.json"
        );
        serde_json::from_str(&fs::read_to_string(path).expect("the published schema")).unwrap()
    }

    fn keys(v: &Value) -> BTreeSet<String> {
        v.as_object().unwrap().keys().cloned().collect()
    }

    /// The schema names every field a call is written with and no other, and every reason a
    /// field is left out for.
    #[test]
    fn the_published_schema_names_the_fields_written() {
        let s = schema();
        assert_eq!(
            s["properties"]["rectilis_session"]["const"],
            SESSION_VERSION
        );
        let file = FileState {
            path: "a".into(),
            length: Some(1),
            content_hash: Some("h".into()),
            indexed: true,
        };
        let call = Call {
            rectilis_session: SESSION_VERSION,
            args: vec!["info".into()],
            cwd: ".".into(),
            env: ENV_READ
                .iter()
                .map(|k| ((*k).to_owned(), "/x".to_owned()))
                .collect(),
            reads: vec![file.clone()],
            exit: Some(0),
            stdout: of_bytes(b""),
            excluded: vec![Excluded {
                field: "elapsed_ms".into(),
                why: "timing".into(),
            }],
            writes: vec![file],
        };
        let v = serde_json::to_value(&call).unwrap();
        assert_eq!(keys(&v), keys(&s["properties"]));
        assert_eq!(keys(&v["env"]), keys(&s["properties"]["env"]["properties"]));
        assert_eq!(
            keys(&v["reads"][0]),
            keys(&s["$defs"]["file"]["properties"])
        );
        assert_eq!(
            keys(&v["stdout"]),
            keys(&s["properties"]["stdout"]["properties"])
        );
        let whys = &s["properties"]["excluded"]["items"]["properties"]["why"]["enum"];
        for v in VOLATILE {
            assert!(
                whys.as_array().unwrap().contains(&v.why.into()),
                "{}",
                v.why
            );
        }
        assert!(whys.as_array().unwrap().contains(&"folder".into()));
    }

    /// Every field replay leaves out is in the table `docs/replay.md` gives a reader.
    #[test]
    fn every_field_left_out_is_documented() {
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../docs/replay.md");
        let page = fs::read_to_string(path).unwrap();
        for v in VOLATILE {
            assert!(
                page.contains(&format!("`{}`", v.field)),
                "{} is not in {path}",
                v.field
            );
        }
        assert!(page.contains(&format!("`{SESSION_FOLDER}`")));
    }
}
