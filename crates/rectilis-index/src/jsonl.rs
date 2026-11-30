// SPDX-License-Identifier: MIT OR Apache-2.0
//! The JSON Lines files the checks write and read: one object per line, each named by the line it
//! came from.
//!
//! Findings and waivers are the same file with one field added, which is the point of the format -
//! a reader can take what a check reported, write a reason beside a line of it, and hand it back
//! as a waiver. So they are read here once, for the command line and the viewer alike, and an
//! error names the file and the line rather than the file alone: a waiver file is edited by hand,
//! and a message that says only "not a JSON object" leaves a reader to find which of four hundred
//! lines it was.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use rectilis_geom::{Point, Polygon};
use serde_json::Value;

use crate::diff::Which;
use crate::error::ErrorCode;
use crate::findings::{Finding, Flag, Review, Scope, Waiver, WaiverError, Waivers};

/// Why a findings or waivers file could not be read.
#[derive(Debug, thiserror::Error)]
pub enum FileError {
    /// The file itself could not be read.
    #[error("{}: {source}", path.display())]
    Io {
        /// The file.
        path: PathBuf,
        /// What the file system said.
        source: std::io::Error,
    },
    /// A line does not hold what the file is for. The caller's to fix, since these files are
    /// edited by hand.
    #[error("{}:{line}: {what}", path.display())]
    Line {
        /// The file.
        path: PathBuf,
        /// The line, counting from one.
        line: usize,
        /// What is wrong with it.
        what: String,
    },
}

impl FileError {
    /// The machine code of this failure. A bad line is the caller's request, as any file it
    /// names is, so it exits as usage rather than as unreadable input.
    pub fn code(&self) -> ErrorCode {
        match self {
            FileError::Io { .. } => ErrorCode::Io,
            FileError::Line { .. } => ErrorCode::InvalidFindingsLine,
        }
    }
}

/// The findings of one run, as `rectilis check --findings` wrote them: each line a `rule` and a
/// `piece`, with the `category`, `cell` and `source` of a run read from another tool's results
/// when it has them.
pub fn read_findings(path: &Path) -> Result<Vec<Finding>, FileError> {
    Ok(read_sided_findings(path)?
        .into_iter()
        .map(|(finding, _)| finding)
        .collect())
}

/// As [`read_findings`], with the `side` of each line that has one: `rectilis diff --findings`
/// writes which of the two layouts alone covers each piece, `first` or `second`, and a check's
/// findings have none.
pub fn read_sided_findings(path: &Path) -> Result<Vec<(Finding, Option<Which>)>, FileError> {
    read(path)?
        .iter()
        .map(|row| {
            let side = match row.value.get("side") {
                None => None,
                Some(v) => Some(match v.as_str() {
                    Some("first") => Which::First,
                    Some("second") => Which::Second,
                    _ => return Err(row.error("a `side` is `first` or `second`")),
                }),
            };
            Ok((row.finding()?, side))
        })
        .collect()
}

/// The waivers in a file, in the order they are written: each line a `piece`, with an optional
/// `rule`, `tolerance`, `decider`, `reason` and `date`, so that a findings file with a reason
/// written beside a line is a waiver file.
///
/// A review file is a waiver file too. Its lines are read as [`read_reviews`] reads them first -
/// each key checked, and the later line of a finding the one that stands - and the findings that
/// review leaves waived are waivers, with the `note` as the reason when no `reason` is written. A
/// finding waived and then marked again is not waived: the later line is the reader changing their
/// mind. A line with no `flag` is a waiver as it is written.
///
/// Prepared as [`Waivers::new`] prepares them, so a waiver whose geometry it refuses fails here,
/// naming the line it is on.
pub fn read_waivers(path: &Path) -> Result<Waivers, FileError> {
    let text = read_text(path)?;
    // A cut-off last line of a review is passed over as the review reader passes it; a waiver
    // file written by hand is held to every line, the last one too.
    let (mut all, cut) = rows(path, &text, true)?;
    if cut > 0 && all.iter().all(|row| row.value.get("flag").is_none()) {
        all = rows(path, &text, false)?.0;
    }
    let reviewed = resolve(
        all.iter()
            .enumerate()
            .filter(|(_, row)| row.value.get("flag").is_some()),
    )?;
    let waived: std::collections::HashSet<usize> = reviewed
        .into_iter()
        .filter(|(review, _)| review.flag == Flag::Waived)
        .map(|(_, at)| at)
        .collect();
    let rows: Vec<&Row<'_>> = all
        .iter()
        .enumerate()
        .filter(|(i, row)| row.value.get("flag").is_none() || waived.contains(i))
        .map(|(_, row)| row)
        .collect();
    let waivers = rows
        .iter()
        .map(|row| {
            // A review line names its finding whole, and so does a findings line that names a
            // category or a cell: the waiver is held to them. A line naming neither is a
            // waiver as one was always written, of the rule wherever it is filed.
            let scoped = ["flag", "category", "cell"]
                .iter()
                .any(|k| row.value.get(k).is_some());
            let scope = if scoped {
                let f = row.finding_scope()?;
                Some(Scope {
                    category: f.0,
                    cell: f.1,
                })
            } else {
                None
            };
            Ok(Waiver {
                rule: row.text("rule"),
                scope,
                piece: row.rings("piece")?,
                tolerance: row
                    .value
                    .get("tolerance")
                    .and_then(Value::as_u64)
                    .unwrap_or(0),
                decider: row.text("decider"),
                reason: row.text("reason").or_else(|| row.text("note")),
                date: row.text("date"),
            })
        })
        .collect::<Result<Vec<Waiver>, FileError>>()?;
    Waivers::new(waivers).map_err(|e| match e {
        WaiverError::NotRectilinear { at, error } => rows[at].error(&format!(
            "the waiver's own geometry is not rectilinear: {error}"
        )),
        WaiverError::Overlapping {
            at,
            rings: [one, other],
        } => rows[at].error(&format!(
            "rings {} and {} of the `piece` overlap without one holding the other, and the \
             overlap would not be waived; draw the area as one ring, or as rings that share no \
             area (a ring inside another is a hole, in either order)",
            one + 1,
            other + 1
        )),
    })
}

/// The review file of the findings file at `findings`: beside it, with `.review` before the
/// extension (`run.jsonl` is reviewed in `run.review.jsonl`).
pub fn review_path(findings: &Path) -> PathBuf {
    let stem = findings
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let name = match findings.extension() {
        Some(ext) => format!("{stem}.review.{}", ext.to_string_lossy()),
        None => format!("{stem}.review"),
    };
    findings.with_file_name(name)
}

/// The review lines in a file, in the order they are written: each a finding as a findings line
/// holds it, with a `flag`, and an optional `key`, `note`, `decider` and `date`.
///
/// A `key` is what [`review_key`](crate::findings::review_key) makes of the line's finding and is
/// refused when it is anything else, since a line whose key and geometry disagree has been edited
/// on one side only and either could be the one meant. A finding reviewed twice keeps the later line, which is how a reader
/// changing their mind is written: one more line at the end.
///
/// Each line is matched to the one before it of the same finding by its key in a hash map, so a
/// file is read in time in proportion to its length however many lines it holds.
///
/// A last line cut off as it was written - no newline after it, and its JSON ending part way
/// through - is passed over, as [`read_review_file`] says; a line that does not parse anywhere
/// else is refused.
pub fn read_reviews(path: &Path) -> Result<Vec<Review>, FileError> {
    Ok(read_review_file(path)?.reviews)
}

/// A review file as read: the reviews, as [`read_reviews`] gives them, and how many lines were
/// passed over as cut off.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ReviewFile {
    /// One per finding reviewed, the later line winning.
    pub reviews: Vec<Review>,
    /// The lines passed over because a write stopped part way through them: 0, or 1 for an
    /// unfinished last line. A reader is told, since that line's decision is lost.
    pub cut_off: usize,
}

/// The review file at `path`, with the count of lines passed over as cut off.
pub fn read_review_file(path: &Path) -> Result<ReviewFile, FileError> {
    let text = read_text(path)?;
    review_text(path, &text)
}

fn review_text(path: &Path, text: &str) -> Result<ReviewFile, FileError> {
    let (rows, cut_off) = rows(path, text, true)?;
    Ok(ReviewFile {
        reviews: resolve(rows.iter().enumerate())?
            .into_iter()
            .map(|(review, _)| review)
            .collect(),
        cut_off,
    })
}

/// The reviews `rows` hold, each finding once in the order first met, with the place in `rows`
/// of the line that stands for it: the later line of a finding reviewed twice.
fn resolve<'r, 'p: 'r>(
    rows: impl Iterator<Item = (usize, &'r Row<'p>)>,
) -> Result<Vec<(Review, usize)>, FileError> {
    let mut out: Vec<(Review, usize)> = Vec::new();
    let mut at: HashMap<String, usize> = HashMap::new();
    for (place, row) in rows {
        let flag = row
            .text("flag")
            .as_deref()
            .and_then(Flag::from_name)
            .ok_or_else(|| {
                row.error("a review line needs a `flag`: `visited`, `important` or `waived`")
            })?;
        let review = Review {
            finding: row.finding()?,
            flag,
            note: row.text("note"),
            decider: row.text("decider"),
            date: row.text("date"),
        };
        let key = review.key();
        if let Some(given) = row.text("key")
            && given != key
        {
            return Err(row.error(&format!(
                "the `key` is {given} but the line's finding hashes to {key}: the key or the \
                 geometry was edited without the other"
            )));
        }
        match at.get(&key) {
            Some(&i) => out[i] = (review, place),
            None => {
                at.insert(key, out.len());
                out.push((review, place));
            }
        }
    }
    Ok(out)
}

/// `reviews` as a review file's lines, one per review with a newline after each: what
/// [`read_reviews`] reads back, and what [`read_waivers`] reads the waived lines of.
pub fn review_lines(reviews: &[Review]) -> String {
    let mut out = String::new();
    for review in reviews {
        let line = serde_json::to_string(&ReviewLine(review)).unwrap_or_default();
        out.push_str(&line);
        out.push('\n');
    }
    out
}

/// Adds `review` to the end of the review file at `path`, making the file when it is not there:
/// a reader's decision is one more line, and the later line is the one [`read_reviews`] keeps.
/// See [`append_reviews`].
pub fn append_review(path: &Path, review: &Review) -> std::io::Result<()> {
    append_reviews(path, std::slice::from_ref(review))
}

/// Adds `reviews` to the end of the review file at `path`, one line each, making the file when it
/// is not there.
///
/// The file is read as a review first, and nothing is added to one that does not read: a line
/// added after a bad one would be lost with it. A last line cut off as it was written is
/// dropped before the new lines are added - it is passed over when the file is read, and left
/// in place it would be a bad line in the middle, which makes the whole file unreadable.
///
/// A file at `path` that holds something other than a review is refused before it is read, as
/// any output of the engine refuses to write over another kind of file.
pub fn append_reviews(path: &Path, reviews: &[Review]) -> std::io::Result<()> {
    ReviewLog::new(path).append(reviews)
}

/// Marks each of `reviews` - a visited mark, as a reader browsing makes - in the review file at
/// `path`, unless the file already reviews its finding, and gives the review that stands for each:
/// the one there, or the one added. A mark a reader did not choose never takes the place of a
/// decision anyone did, however it was written: a finding waived or marked important by another
/// reader since the file was last read stays so. The file is read and refused as
/// [`append_reviews`] reads and refuses it.
pub fn append_unreviewed(path: &Path, reviews: &[Review]) -> std::io::Result<Vec<Review>> {
    ReviewLog::new(path).mark_unreviewed(reviews)
}

/// A review file as one reader keeps it while adding to it: what it reviews, by key, read once
/// and read again only when the file is no longer the one last read or written here - another
/// length, another time of change, or on a Unix system another file at the path. A reader marking
/// finding after finding has the file read once, not once a mark, and still never writes over a
/// decision another reader added since: that changes the file, and the file is read again before
/// anything is added.
///
/// Every addition is refused, and the file left as it is, when the file holds something other than
/// a review or does not read, as [`append_reviews`] says.
#[derive(Debug)]
pub struct ReviewLog {
    path: PathBuf,
    reviews: HashMap<String, Review>,
    cut_off: usize,
    /// The file as last read or written here: `None` until it is read, and `Some(None)` when there
    /// was no file.
    seen: Option<Option<Stamp>>,
    /// Whether the file as seen is empty or ends with a newline, so a line can be added as it is.
    ends_whole: bool,
    reads: u64,
}

/// What tells one state of a file from another without reading it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Stamp {
    len: u64,
    modified: Option<std::time::SystemTime>,
    file: u64,
}

fn stamp(path: &Path) -> std::io::Result<Option<Stamp>> {
    match std::fs::metadata(path) {
        Ok(m) => Ok(Some(Stamp {
            len: m.len(),
            modified: m.modified().ok(),
            file: file_number(&m),
        })),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

#[cfg(unix)]
fn file_number(m: &std::fs::Metadata) -> u64 {
    std::os::unix::fs::MetadataExt::ino(m)
}

#[cfg(not(unix))]
fn file_number(_: &std::fs::Metadata) -> u64 {
    0
}

impl ReviewLog {
    /// The log of the review file at `path`, not read yet.
    pub fn new(path: &Path) -> ReviewLog {
        ReviewLog {
            path: path.to_path_buf(),
            reviews: HashMap::new(),
            cut_off: 0,
            seen: None,
            ends_whole: true,
            reads: 0,
        }
    }

    /// The review file.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The review that stands for the finding of `key`, as the file was when last read or written
    /// here.
    pub fn get(&self, key: &str) -> Option<&Review> {
        self.reviews.get(key)
    }

    /// The lines passed over as cut off, as [`ReviewFile::cut_off`] counts them.
    pub fn cut_off(&self) -> usize {
        self.cut_off
    }

    /// How many times the file has been read whole.
    pub fn reads(&self) -> u64 {
        self.reads
    }

    /// Reads the file again when it is not the one last read or written here, and says whether
    /// it did. No file is an empty review. A file that does not read leaves the log empty, and is
    /// read again on the next call.
    pub fn refresh(&mut self) -> Result<bool, FileError> {
        let io = |source| FileError::Io {
            path: self.path.clone(),
            source,
        };
        // The stamp is taken before the file is read, so a change made while it is read is a
        // change the next call sees.
        let now = stamp(&self.path).map_err(io)?;
        if self.seen == Some(now) {
            return Ok(false);
        }
        self.seen = None;
        self.reviews.clear();
        self.cut_off = 0;
        self.ends_whole = true;
        if now.is_some() {
            let text = match std::fs::read_to_string(&self.path) {
                Ok(text) => text,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
                Err(e) => return Err(io(e)),
            };
            self.reads += 1;
            let read = review_text(&self.path, &text)?;
            self.reviews = read.reviews.into_iter().map(|r| (r.key(), r)).collect();
            self.cut_off = read.cut_off;
            self.ends_whole = text.is_empty() || text.ends_with('\n');
        }
        self.seen = Some(now);
        Ok(true)
    }

    /// Adds `reviews` at the end of the file, one line each, as [`append_reviews`] adds them.
    pub fn append(&mut self, reviews: &[Review]) -> std::io::Result<()> {
        self.ready()?;
        self.add(reviews)
    }

    /// Marks each of `reviews` the file does not already review, as [`append_unreviewed`] marks
    /// them, and gives the review that stands for each.
    pub fn mark_unreviewed(&mut self, reviews: &[Review]) -> std::io::Result<Vec<Review>> {
        self.ready()?;
        let mut added: Vec<Review> = Vec::new();
        let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
        let standing = reviews
            .iter()
            .map(|r| {
                let key = r.key();
                match self.reviews.get(&key) {
                    Some(there) => there.clone(),
                    None => {
                        if seen.insert(key) {
                            added.push(r.clone());
                        }
                        r.clone()
                    }
                }
            })
            .collect();
        self.add(&added)?;
        Ok(standing)
    }

    /// Refuses a file of another kind, and brings the log up to the file, refusing one that does
    /// not read.
    fn ready(&mut self) -> std::io::Result<()> {
        use std::io::{Error, ErrorKind};
        crate::outputs::refuse_other_kind(&self.path, crate::outputs::Kind::Review)
            .map_err(|why| Error::new(ErrorKind::InvalidInput, why))?;
        self.refresh().map(|_| ()).map_err(|e| match e {
            FileError::Io { source, .. } => source,
            e => Error::new(
                ErrorKind::InvalidData,
                format!("{e}; nothing is added to a review that does not read"),
            ),
        })
    }

    /// Adds `reviews` after the file as last read: as they are when it ends with a whole line, and
    /// otherwise after dropping a cut-off last line or ending a last line written without a
    /// newline, which reads the file again.
    fn add(&mut self, reviews: &[Review]) -> std::io::Result<()> {
        use std::io::Write;
        if reviews.is_empty() {
            return Ok(());
        }
        if self.cut_off > 0 || !self.ends_whole {
            let text = std::fs::read_to_string(&self.path)?;
            add_lines(&self.path, &text, self.cut_off > 0, reviews)?;
            // Read again next time: the file is not one this log has a stamp of.
            self.seen = None;
        } else {
            let before = self.seen.flatten().map_or(0, |s| s.len);
            let lines = review_lines(reviews);
            let mut file = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&self.path)?;
            file.write_all(lines.as_bytes())?;
            file.sync_data()?;
            // The file as written here, unless another writer added to it meanwhile.
            self.seen = match stamp(&self.path)? {
                Some(s) if s.len == before + lines.len() as u64 => Some(Some(s)),
                _ => None,
            };
        }
        for r in reviews {
            self.reviews.insert(r.key(), r.clone());
        }
        self.cut_off = 0;
        self.ends_whole = true;
        Ok(())
    }
}

/// Adds `reviews` after the lines of `text`, the file at `path`: a cut-off last line dropped first
/// when there is one, and a newline put after a last line written without one.
fn add_lines(path: &Path, text: &str, cut_off: bool, reviews: &[Review]) -> std::io::Result<()> {
    use std::io::Write;
    let keep = if cut_off {
        text.rfind('\n').map_or(0, |i| i + 1)
    } else {
        text.len()
    };
    if keep < text.len() {
        std::fs::OpenOptions::new()
            .write(true)
            .open(path)?
            .set_len(keep as u64)?;
    }
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)?;
    // A file whose last line was written by hand without a newline gets one first, so the new
    // line is not joined to it.
    let mut lines = String::new();
    if keep > 0 && !text[..keep].ends_with('\n') {
        lines.push('\n');
    }
    lines.push_str(&review_lines(reviews));
    file.write_all(lines.as_bytes())?;
    file.sync_data()
}

/// One review as the line a file holds: the key, the flag, the finding, then what was written.
struct ReviewLine<'a>(&'a Review);

impl serde::Serialize for ReviewLine<'_> {
    fn serialize<S: serde::Serializer>(&self, into: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeMap;
        let r = self.0;
        let f = &r.finding;
        let mut row = into.serialize_map(None)?;
        row.serialize_entry("key", &r.key())?;
        row.serialize_entry("flag", r.flag.name())?;
        if !f.category.is_empty() {
            row.serialize_entry("category", &f.category)?;
        }
        row.serialize_entry("rule", &f.rule)?;
        if let Some(cell) = crate::findings::cell_of(&f.cell) {
            row.serialize_entry("cell", cell)?;
        }
        // The piece as a findings line writes it, which is the shape a waiver's piece is read in.
        let piece = serde_json::to_value(f).map_err(serde::ser::Error::custom)?;
        row.serialize_entry("piece", &piece["piece"])?;
        for (key, value) in [
            ("note", &r.note),
            ("decider", &r.decider),
            ("date", &r.date),
        ] {
            if let Some(value) = value {
                row.serialize_entry(key, value)?;
            }
        }
        row.end()
    }
}

/// One line, with where it came from.
struct Row<'a> {
    value: Value,
    path: &'a Path,
    line: usize,
}

impl Row<'_> {
    fn error(&self, what: &str) -> FileError {
        FileError::Line {
            path: self.path.to_path_buf(),
            line: self.line,
            what: what.to_string(),
        }
    }

    /// The rings under `key`: a list of rings, each a list of `[x, y]` pairs. Refuses an empty
    /// list, because geometry is what these rows are for.
    fn rings(&self, key: &str) -> Result<Vec<Polygon>, FileError> {
        let list = self
            .value
            .get(key)
            .and_then(Value::as_array)
            .ok_or_else(|| self.error(&format!("needs a `{key}`, as a list of rings")))?;
        let mut rings = Vec::with_capacity(list.len());
        for ring in list {
            let points = ring
                .as_array()
                .ok_or_else(|| self.error("a ring is a list of [x, y] pairs"))?;
            let mut out = Vec::with_capacity(points.len());
            for point in points {
                let pair = point
                    .as_array()
                    .filter(|pair| pair.len() == 2)
                    .ok_or_else(|| self.error("a point is a pair of two whole numbers"))?;
                let coord = |v: &Value| {
                    v.as_i64()
                        .ok_or_else(|| self.error("a coordinate is a whole number"))
                };
                out.push(Point::new(coord(&pair[0])?, coord(&pair[1])?));
            }
            rings.push(Polygon { points: out });
        }
        if rings.is_empty() {
            return Err(self.error(&format!("`{key}` holds no ring")));
        }
        Ok(rings)
    }

    /// The category and the cell a line names: no category and the top cell when it names
    /// neither, and the top for an empty cell name, as for no name.
    fn finding_scope(&self) -> Result<(Vec<String>, Option<String>), FileError> {
        let category = match self.value.get("category") {
            None => Vec::new(),
            Some(v) => v
                .as_array()
                .and_then(|groups| {
                    groups
                        .iter()
                        .map(|g| g.as_str().map(str::to_string))
                        .collect::<Option<Vec<String>>>()
                })
                .ok_or_else(|| self.error("a `category` is a list of names, outermost first"))?,
        };
        Ok((category, self.text("cell").filter(|c| !c.is_empty())))
    }

    /// The finding a line holds: a `rule` and a `piece`, with a `category`, `cell` and `source`
    /// when it has them.
    fn finding(&self) -> Result<Finding, FileError> {
        let (category, cell) = self.finding_scope()?;
        Ok(Finding {
            rule: self
                .text("rule")
                .ok_or_else(|| self.error("a finding needs a `rule`"))?,
            piece: self.rings("piece")?,
            category,
            cell,
            source: self.text("source"),
        })
    }

    fn text(&self, key: &str) -> Option<String> {
        self.value
            .get(key)
            .and_then(Value::as_str)
            .map(str::to_string)
    }
}

/// Every non-blank line of a JSON Lines file, parsed.
fn read(path: &Path) -> Result<Vec<Row<'_>>, FileError> {
    Ok(rows(path, &read_text(path)?, false)?.0)
}

fn read_text(path: &Path) -> Result<String, FileError> {
    std::fs::read_to_string(path).map_err(|source| FileError::Io {
        path: path.to_path_buf(),
        source,
    })
}

/// Every non-blank line of `text`, the file at `path`, parsed, and how many were passed over
/// as cut off: with `pass_cut`, a last line that is not finished - no newline after it, and its
/// JSON ending part way through - is passed over rather than refused, since it is what a write
/// stopped part way leaves. Any other line that does not parse is refused, the last one too.
fn rows<'p>(
    path: &'p Path,
    text: &str,
    pass_cut: bool,
) -> Result<(Vec<Row<'p>>, usize), FileError> {
    let mut rows = Vec::new();
    let last = text
        .lines()
        .enumerate()
        .filter(|(_, line)| !line.trim().is_empty())
        .map(|(n, _)| n)
        .last();
    let unfinished = !text.ends_with('\n');
    for (n, line) in text.lines().enumerate() {
        if line.trim().is_empty() {
            continue;
        }
        let value = match serde_json::from_str(line) {
            Ok(value) => value,
            Err(e) if pass_cut && unfinished && Some(n) == last && e.is_eof() => {
                return Ok((rows, 1));
            }
            Err(e) => {
                return Err(FileError::Line {
                    path: path.to_path_buf(),
                    line: n + 1,
                    what: format!("not a JSON object ({e})"),
                });
            }
        };
        rows.push(Row {
            value,
            path,
            line: n + 1,
        });
    }
    Ok((rows, 0))
}
