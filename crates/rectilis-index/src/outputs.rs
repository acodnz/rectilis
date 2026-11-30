// SPDX-License-Identifier: MIT OR Apache-2.0
//! The two rules every surface holds a write to, so that a wrong path, which a script or an agent
//! builds as often as a person types one, never costs a layout, an index, a view document or a
//! list.
//!
//! - No write names a file the call reads, nor a file another of its writes names. Which file a
//!   path names is asked of the file system, as a [`FileId`]: the device and inode of the file a
//!   handle opened on the path has, or for a name with no file yet, the folder it would be made in
//!   and the name, which two such names share when the folder takes them for one file. A handle
//!   is what tells: `/dev/fd/3`, `/dev/stdout`, a link, a hard link, `..` past a link and a name
//!   in the other letter case or Unicode form all open the file they name, whatever a look at the
//!   path's own spelling says.
//! - No output replaces or adds to a file that holds something else ([`Kind`]): a file already at
//!   the path is written over only when it is empty or holds what the output writes, as an
//!   earlier run of the same output left it. That is what keeps a file the call does not read,
//!   since nothing about another file's path says that it matters.
//!
//! A pipe, a device or a socket, by what the handle on it is, is written to as it is, and only
//! the first rule holds it, since the shell that opened it chose it and nothing is kept in it. A
//! regular file reached through a descriptor is written to as it is too, since no file can be
//! made beside it, but it holds both rules: what is lost when it is written over is the file,
//! whoever opened it.
use std::ffi::{OsStr, OsString};
use std::fs::{self, File};
use std::io::{self, BufRead, Read};
use std::path::{Path, PathBuf};

/// The file a path names, asked of the file system once: two paths name one file when
/// [`FileId::is`] says so. See the [module](self) for why it is taken from an open handle.
#[derive(Clone, Debug)]
pub struct FileId(Id);

#[derive(Clone, Debug)]
enum Id {
    /// A file that is there, by the key of a handle on it.
    There(Key),
    /// A name with no file yet: the key of the folder it would be made in, the folder as the path
    /// names it, and the name.
    New(Key, PathBuf, OsString),
    /// Neither the file nor its folder opens; the path as given.
    Unknown(PathBuf),
}

/// What one file is known by: its device and inode.
#[cfg(unix)]
type Key = (u64, u64);
/// What one file is known by: its full path as the system gives it.
#[cfg(not(unix))]
type Key = PathBuf;

impl FileId {
    /// The file `path` names. A link at the end of the path that leads nowhere yet is followed to
    /// the name the file would be made at.
    pub fn of(path: &Path) -> FileId {
        match key(path) {
            Ok(k) => FileId(Id::There(k)),
            Err(e) if e.kind() == io::ErrorKind::NotFound => FileId::new(path),
            Err(_) => FileId(Id::Unknown(path.to_path_buf())),
        }
    }

    fn new(path: &Path) -> FileId {
        let end = link_end(path);
        let dir = parent(&end);
        let (Some(name), Ok(folder)) = (end.file_name(), key(dir)) else {
            return FileId(Id::Unknown(path.to_path_buf()));
        };
        FileId(Id::New(folder, dir.to_path_buf(), name.to_owned()))
    }

    /// Whether `self` and `other` are one file. Two names with no file yet are one when they are
    /// in one folder and the folder takes them for one file, as one that ignores letter case or
    /// Unicode form does, which the folder itself is asked.
    pub fn is(&self, other: &FileId) -> bool {
        match (&self.0, &other.0) {
            (Id::There(a), Id::There(b)) => a == b,
            (Id::New(fa, dir, a), Id::New(fb, _, b)) => fa == fb && (a == b || one_name(dir, a, b)),
            (Id::Unknown(a), Id::Unknown(b)) => a == b,
            _ => false,
        }
    }
}

/// Whether `a` and `b` name one file, by their [`FileId`]s.
pub fn same_file(a: &Path, b: &Path) -> bool {
    FileId::of(a).is(&FileId::of(b))
}

/// Whether the folder `dir` takes the names `a` and `b` for one file, asked of the folder itself
/// rather than by folding the names, since which names a file system takes for one is its own:
/// an empty file is made under a name built from `a` and looked for under the same name built
/// from `b`, then removed. A folder where no file can be made can take no output either, so the
/// two names are then two.
fn one_name(dir: &Path, a: &OsStr, b: &OsStr) -> bool {
    let tag = format!(
        ".rectilis-probe.{}.{}.",
        std::process::id(),
        crate::store::random_u32()
    );
    let named = |n: &OsStr| {
        let mut name = OsString::from(&tag);
        name.push(n);
        dir.join(name)
    };
    let made = named(a);
    if fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&made)
        .is_err()
    {
        return false;
    }
    let one = fs::symlink_metadata(named(b)).is_ok();
    let _ = fs::remove_file(&made);
    one
}

/// What the file `path` opens is, asked of a handle on it. A handle is opened for reading, and
/// for writing when the file cannot be read, as a file descriptor open only for writing cannot,
/// without waiting on a pipe; neither makes, truncates nor moves anything. A path that opens
/// neither way is looked at as it is, which a file nobody may open still can be.
#[cfg(unix)]
fn opened(path: &Path) -> io::Result<fs::Metadata> {
    use std::os::unix::fs::OpenOptionsExt;
    let open = |read: bool| {
        fs::OpenOptions::new()
            .read(read)
            .write(!read)
            .custom_flags(libc::O_NONBLOCK)
            .open(path)
    };
    match open(true) {
        Ok(f) => f.metadata(),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Err(e),
        Err(_) => open(false).and_then(|f| f.metadata()),
    }
    .or_else(|_| fs::metadata(path))
}

/// What the file `path` opens is.
#[cfg(not(unix))]
fn opened(path: &Path) -> io::Result<fs::Metadata> {
    fs::metadata(path)
}

/// The key of the file `path` opens ([`opened`]).
#[cfg(unix)]
fn key(path: &Path) -> io::Result<Key> {
    use std::os::unix::fs::MetadataExt;
    let meta = opened(path)?;
    Ok((meta.dev(), meta.ino()))
}

/// The key of the file `path` opens: its full path, in lower case, since Windows ignores case.
#[cfg(not(unix))]
fn key(path: &Path) -> io::Result<Key> {
    let full = fs::canonicalize(path)?;
    Ok(PathBuf::from(full.to_string_lossy().to_lowercase()))
}

/// `path` with every link at its end that leads nowhere yet followed, to the name a file made
/// through it would get.
pub(crate) fn link_end(path: &Path) -> PathBuf {
    let mut end = path.to_path_buf();
    for _ in 0..MAX_LINKS {
        let Ok(target) = fs::read_link(&end) else {
            break;
        };
        end = parent(&end).join(target);
    }
    end
}

/// The most links followed to a file that is not there, as the system's own limit on a path is.
const MAX_LINKS: usize = 40;

/// The folder `path` is in, as given: `.` for a bare name.
pub(crate) fn parent(path: &Path) -> &Path {
    match path.parent() {
        Some(d) if !d.as_os_str().is_empty() => d,
        _ => Path::new("."),
    }
}

/// Whether a write to `path` goes to it as it is rather than through a file renamed into its
/// place, by what a handle on it is: a pipe, a device or a socket, which a rename would replace
/// with a file, or a regular file reached through a descriptor, such as
/// `/dev/stdout` sent to a file, beside which no file can be made. How the path is spelt is never
/// looked at, so `/dev/../x` is the file `x`.
pub fn written_in_place(path: &Path) -> bool {
    match opened(path) {
        Ok(handle) if handle.is_file() => through_descriptor(path, &handle),
        Ok(_) => true,
        Err(_) => false,
    }
}

/// Opens `path`, which [`written_in_place`] writes as it is, to write it from the start. When it
/// is the file this process's standard output or error already writes, that descriptor is shared
/// rather than the file opened again: on Linux `/dev/stdout` sent to a file opens a second handle
/// at the file's start, and what the call prints after the output would then be written over it.
pub fn open_in_place(path: &Path) -> io::Result<File> {
    #[cfg(unix)]
    if let Ok(target) = fs::metadata(path) {
        use std::os::fd::AsFd;
        use std::os::unix::fs::MetadataExt;
        let (out, err) = (io::stdout(), io::stderr());
        for fd in [out.as_fd(), err.as_fd()] {
            let Ok(file) = fd.try_clone_to_owned().map(File::from) else {
                continue;
            };
            if file
                .metadata()
                .is_ok_and(|m| m.dev() == target.dev() && m.ino() == target.ino())
            {
                return Ok(file);
            }
        }
    }
    File::create(path)
}

/// Whether `path` reaches the regular file `handle` is through a descriptor rather than through a
/// name in a folder: a look at the path that does not open it sees a file on another device than
/// the handle's, or not a regular file, as `/dev/fd/N` on a Mac does, which is the descriptor file
/// system's, or a link on the way is one the process file system keeps, as `/dev/stdout` and
/// `/proc/self/fd/N` on Linux are, whose folder's full path is in `/proc`. Another inode on the
/// same device is a rename between the two looks, as a writer beside this one makes, and is not
/// a descriptor.
#[cfg(unix)]
fn through_descriptor(path: &Path, handle: &fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    if fs::metadata(path).is_ok_and(|m| !m.is_file() || m.dev() != handle.dev()) {
        return true;
    }
    let mut at = path.to_path_buf();
    for _ in 0..MAX_LINKS {
        let Ok(target) = fs::read_link(&at) else {
            break;
        };
        if fs::canonicalize(parent(&at)).is_ok_and(|d| d.starts_with("/proc")) {
            return true;
        }
        at = parent(&at).join(target);
    }
    false
}

/// Windows has no descriptor a path reaches a file through.
#[cfg(not(unix))]
fn through_descriptor(_: &Path, _: &fs::Metadata) -> bool {
    false
}

/// What an output writes, which a file already at its path must hold for the output to write over
/// it or add to it. Each is told by what its writer puts first: a signature, or a field of the
/// JSON document or of the first line.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// A GDSII or OASIS layout, gzipped or not: `clip`, `filter`, `rewrite` and `diff --out`.
    Layout,
    /// A PNG picture.
    Picture,
    /// An index, which starts `RCTIDX` in every version of its format.
    Index,
    /// The record of an index's last check, `<index>.verified`.
    Verified,
    /// A view document.
    View,
    /// A list of views.
    ViewList,
    /// A session, one call per line.
    Session,
    /// Findings, one per line, each with its `piece`, and no `flag` or `key`: a line with either
    /// is a review's.
    Findings,
    /// Groups of findings, one per line, each with its `change`.
    Groups,
    /// The record of the pictures `render --views` drew.
    PictureRecord,
    /// A benchmark report of the viewer.
    Report,
    /// A review of findings, one line per finding with its `flag`, and its `key` when a reader
    /// wrote it: a review written by hand may leave the key out, as a review is read.
    Review,
    /// A report database: another tool's check results, as XML.
    Results,
}

impl Kind {
    const ALL: [Kind; 13] = [
        Kind::Layout,
        Kind::Picture,
        Kind::Index,
        Kind::View,
        Kind::ViewList,
        Kind::Session,
        Kind::Findings,
        Kind::Groups,
        Kind::PictureRecord,
        Kind::Report,
        Kind::Verified,
        Kind::Review,
        Kind::Results,
    ];

    fn name(self) -> &'static str {
        match self {
            Kind::Layout => "a layout",
            Kind::Picture => "a PNG picture",
            Kind::Index => "an index",
            Kind::Verified => "the record of an index's last check",
            Kind::View => "a view document",
            Kind::ViewList => "a list of views",
            Kind::Session => "a session",
            Kind::Findings => "findings",
            Kind::Groups => "groups of findings",
            Kind::PictureRecord => "a record of pictures",
            Kind::Report => "a benchmark report",
            Kind::Review => "a review of findings",
            Kind::Results => "a report database",
        }
    }

    /// Whether the output follows a link at its path to the file it names, as a document a
    /// person keeps and adds to does, rather than replacing the link.
    fn follows_links(self) -> bool {
        matches!(
            self,
            Kind::Index | Kind::View | Kind::ViewList | Kind::Session
        )
    }

    /// Whether the regular file at `path`, `len` bytes long, holds this kind.
    fn holds(self, path: &Path, len: u64) -> bool {
        let starts = |sigs: &[&[u8]]| {
            let mut head = Vec::new();
            fs::File::open(path)
                .and_then(|f| f.take(32).read_to_end(&mut head))
                .is_ok()
                && sigs.iter().any(|s| head.starts_with(s))
        };
        match self {
            Kind::Layout => starts(&[b"%SEMI-OASIS\r\n", &[0, 6, 0, 2], &[0x1f, 0x8b]]),
            Kind::Picture => starts(&[b"\x89PNG\r\n\x1a\n"]),
            Kind::Index => starts(&[crate::build::INDEX_SIGNATURE]),
            Kind::Verified => len == crate::reader::VERIFIED_LEN,
            Kind::View => document_has(path, len, &["rectilis_view"]),
            Kind::ViewList => document_has(path, len, &["rectilis_views"]),
            Kind::PictureRecord => document_has(path, len, &["rectilis_pictures"]),
            Kind::Report => document_has(path, len, &["ok", "mode", "adapter"]),
            Kind::Session => {
                starts(&[SESSION_START]) || first_line_has(path, &["rectilis_session"])
            }
            // A review line holds a finding whole, so it has a rule and a piece as well: what it
            // has besides tells the two apart, and a findings file is never read as a review, or
            // a review written over as findings.
            Kind::Findings => first_line(path).is_some_and(|v| {
                has(&v, &["rule", "piece"]) && v.get("flag").is_none() && v.get("key").is_none()
            }),
            Kind::Groups => first_line_has(path, &["rule", "change"]),
            Kind::Review => first_line_has(path, &["flag", "rule", "piece"]),
            Kind::Results => xml_root_is(path, "report-database"),
        }
    }
}

/// What every call of a session starts with, as it is written: a session whose only line was cut
/// off as it was written still starts with it.
const SESSION_START: &[u8] = b"{\"rectilis_session\"";

/// The largest document read whole to learn whether it is one, far above any view, list or
/// report; a file longer than that is not one.
const MAX_DOCUMENT: u64 = 64 << 20;

/// Whether the file at `path` is one JSON object with every one of `keys`. A file that does not
/// start with `{` is not read further, so a layout costs one read of its first bytes.
fn document_has(path: &Path, len: u64, keys: &[&str]) -> bool {
    if len > MAX_DOCUMENT || !first_byte_is_brace(path) {
        return false;
    }
    fs::read(path)
        .ok()
        .and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok())
        .is_some_and(|v| keys.iter().all(|k| v.get(k).is_some()))
}

/// Whether the first complete line of the file at `path` that is JSON is an object with every
/// one of `keys`, as [`first_line`] finds that line.
fn first_line_has(path: &Path, keys: &[&str]) -> bool {
    first_line(path).is_some_and(|v| has(&v, keys))
}

/// Whether `v` has every one of `keys`.
fn has(v: &serde_json::Value, keys: &[&str]) -> bool {
    keys.iter().all(|k| v.get(k).is_some())
}

/// The first complete line of the file at `path` that is JSON. A byte-order mark, a blank line
/// and a line that is not JSON, such as one cut off as it was written, are passed over, so a
/// session whose first call was cut short is still a session. A file that does not start with
/// `{` is not read further.
fn first_line(path: &Path) -> Option<serde_json::Value> {
    if !first_byte_is_brace(path) {
        return None;
    }
    let file = fs::File::open(path).ok()?;
    let mut lines = io::BufReader::new(file.take(MAX_DOCUMENT));
    let mut line = Vec::new();
    loop {
        line.clear();
        match lines.read_until(b'\n', &mut line) {
            Ok(0) | Err(_) => return None,
            Ok(_) => {}
        }
        if let Ok(v) = serde_json::from_slice::<serde_json::Value>(without_mark(&line)) {
            return Some(v);
        }
    }
}

/// Whether the file at `path` is XML whose root element is `root`, read from its first 4 KiB: the
/// declaration, comments and processing instructions before the root are passed over.
fn xml_root_is(path: &Path, root: &str) -> bool {
    let mut head = Vec::new();
    if fs::File::open(path)
        .and_then(|f| f.take(4096).read_to_end(&mut head))
        .is_err()
    {
        return false;
    }
    let mut rest = String::from_utf8_lossy(without_mark(&head)).into_owned();
    loop {
        let trimmed = rest.trim_start();
        let skip = if trimmed.starts_with("<?") {
            trimmed.find("?>").map(|e| e + 2)
        } else if trimmed.starts_with("<!--") {
            trimmed.find("-->").map(|e| e + 3)
        } else {
            let Some(tag) = trimmed.strip_prefix('<') else {
                return false;
            };
            return tag.strip_prefix(root).is_some_and(|after| {
                after.starts_with(|c: char| c == '>' || c == '/' || c.is_whitespace())
            });
        };
        match skip {
            Some(at) => rest = trimmed[at..].to_string(),
            None => return false,
        }
    }
}

/// `bytes` without the UTF-8 byte-order mark an editor may put first.
fn without_mark(bytes: &[u8]) -> &[u8] {
    bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes)
}

fn first_byte_is_brace(path: &Path) -> bool {
    let mut head = Vec::new();
    fs::File::open(path)
        .and_then(|f| f.take(4096).read_to_end(&mut head))
        .is_ok()
        && without_mark(&head)
            .iter()
            .find(|b| !b.is_ascii_whitespace())
            == Some(&b'{')
}

/// The regular file an output of `kind` at `path` would write over, with its length, when one is
/// there: the file a link names when `kind` follows links ([`Kind`]) or the path is written in
/// place ([`written_in_place`]), and otherwise the file at the path itself, a link being what
/// the output replaces. A pipe, a device or a socket is not one.
fn written_over(path: &Path, kind: Kind) -> Option<u64> {
    let meta = if kind.follows_links() || written_in_place(path) {
        opened(path)
    } else {
        fs::symlink_metadata(path)
    };
    meta.ok().filter(fs::Metadata::is_file).map(|m| m.len())
}

/// Whether an output of `kind` at `path` would write over a file that holds `kind` and is not
/// empty: what a caller asks before it lets an output replace a file that matters as much as a
/// layout does.
pub fn writes_over_its_kind(path: &Path, kind: Kind) -> bool {
    written_over(path, kind).is_some_and(|len| len > 0 && kind.holds(path, len))
}

/// Refuses to write `kind` at `path` over a file that holds something else, with the reason;
/// `Ok` when there is no file, or an empty one, or one of `kind`. A link is followed when `kind`
/// follows one, and otherwise is what the output replaces, so the file it names is not looked
/// at. A pipe, a device or a socket is written to as it is ([`written_in_place`]) and is not
/// refused; a regular file reached through a descriptor is held to the rule as any file is. A
/// path that cannot name a file, one ending in a separator or one in a folder that is a file, is
/// refused as well, before anything is made beside it.
pub fn refuse_other_kind(path: &Path, kind: Kind) -> Result<(), String> {
    refuse_folder(path)?;
    let Some(len) = written_over(path, kind) else {
        return Ok(());
    };
    if len == 0 || kind.holds(path, len) {
        return Ok(());
    }
    let what = kind.name();
    let held = Kind::ALL
        .into_iter()
        .find(|k| k.holds(path, len))
        .map_or_else(
            || format!("is there and is not {what}"),
            |k| format!("is {}, not {what}", k.name()),
        );
    Err(format!(
        "{} {held}, and only an empty file or {what} is written over; remove it or name \
         another path",
        path.display()
    ))
}

/// Refuses a path no file can be written at: one that ends in a separator or names no file, one
/// that is a folder, and one in a folder that is a file.
fn refuse_folder(path: &Path) -> Result<(), String> {
    let text = path.as_os_str().to_string_lossy();
    if text.ends_with(std::path::is_separator) || path.file_name().is_none() {
        return Err(format!(
            "{} names a folder, not a file; give a file name",
            path.display()
        ));
    }
    if fs::metadata(path).is_ok_and(|m| m.is_dir()) {
        return Err(format!(
            "{} is a folder, not a file; give a file name",
            path.display()
        ));
    }
    let dir = parent(path);
    if fs::metadata(dir).is_ok_and(|m| !m.is_dir()) {
        return Err(format!(
            "{} is in {}, which is a file, not a folder",
            path.display(),
            dir.display()
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_through_a_link_and_up_is_the_file_the_system_opens() {
        let root = tempfile::tempdir().unwrap();
        let r = root.path();
        fs::create_dir_all(r.join("d/e")).unwrap();
        fs::write(r.join("s.gds"), b"x").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(r.join("d/e"), r.join("link")).unwrap();
        #[cfg(unix)]
        {
            assert!(!same_file(&r.join("link/../s.gds"), &r.join("s.gds")));
            assert!(same_file(&r.join("link/../s.gds"), &r.join("d/s.gds")));
        }
        assert!(same_file(&r.join("d/../s.gds"), &r.join("s.gds")));
        assert!(same_file(&r.join("new.gds"), &r.join("d/../new.gds")));
        assert!(!same_file(&r.join("new.gds"), &r.join("d/new.gds")));
    }

    #[test]
    fn a_file_of_another_kind_is_refused_and_an_empty_one_is_not() {
        let root = tempfile::tempdir().unwrap();
        let at = |n: &str, b: &[u8]| {
            let p = root.path().join(n);
            fs::write(&p, b).unwrap();
            p
        };
        let layout = at("a.gds", &[0, 6, 0, 2, 2, 88]);
        let empty = at("e", b"");
        let view = at("v.json", br#"{"rectilis_view": 1}"#);
        let findings = at("f.jsonl", b"{\"rule\":\"r\",\"piece\":[]}\n{\"rule\"");
        assert!(refuse_other_kind(&layout, Kind::View).is_err());
        assert!(refuse_other_kind(&layout, Kind::Picture).is_err());
        assert!(refuse_other_kind(&layout, Kind::Layout).is_ok());
        assert!(refuse_other_kind(&empty, Kind::Session).is_ok());
        assert!(refuse_other_kind(&root.path().join("none"), Kind::View).is_ok());
        assert!(refuse_other_kind(&view, Kind::View).is_ok());
        assert!(refuse_other_kind(&view, Kind::ViewList).is_err());
        assert!(refuse_other_kind(&findings, Kind::Findings).is_ok());
        assert!(refuse_other_kind(&findings, Kind::Groups).is_err());
        let cut = at("s.jsonl", b"{\"rectilis_sess\n{\"rectilis_session\":1}\n");
        assert!(refuse_other_kind(&cut, Kind::Session).is_ok());
        let marked = at("m.jsonl", b"\xef\xbb\xbf\n{\"rule\":\"r\",\"piece\":[]}\n");
        assert!(refuse_other_kind(&marked, Kind::Findings).is_ok());
        let slashed = PathBuf::from(format!("{}/", view.display()));
        assert!(refuse_other_kind(&slashed, Kind::View).is_err());
        assert!(refuse_other_kind(&layout.join("x.png"), Kind::Picture).is_err());
        assert!(refuse_other_kind(root.path(), Kind::Picture).is_err());
    }

    /// A review line holds a finding whole, rule and piece, so the two kinds are told apart by
    /// what a review line adds: a file is one or the other, never both.
    #[test]
    fn a_review_is_never_findings_and_findings_are_never_a_review() {
        let root = tempfile::tempdir().unwrap();
        let at = |n: &str, b: &str| {
            let p = root.path().join(n);
            fs::write(&p, b).unwrap();
            p
        };
        let piece = r#""piece":[[[0,0],[1,0],[1,1],[0,1]]]"#;
        let findings = at("f.jsonl", &format!("{{\"rule\":\"r\",{piece}}}\n"));
        let waiver = at(
            "w.jsonl",
            &format!("{{\"rule\":\"r\",{piece},\"reason\":\"ok\"}}\n"),
        );
        let written = at(
            "a.review.jsonl",
            &format!("{{\"key\":\"00\",\"flag\":\"waived\",\"rule\":\"r\",{piece}}}\n"),
        );
        for f in [&findings, &waiver] {
            assert!(
                refuse_other_kind(f, Kind::Findings).is_ok(),
                "{}",
                f.display()
            );
        }
        let by_hand = at(
            "b.review.jsonl",
            &format!("{{\"flag\":\"waived\",\"rule\":\"r\",{piece}}}\n"),
        );
        for r in [&written, &by_hand] {
            assert!(
                refuse_other_kind(r, Kind::Findings).is_err(),
                "{}",
                r.display()
            );
            assert!(
                refuse_other_kind(r, Kind::Review).is_ok(),
                "{}",
                r.display()
            );
        }
        assert!(refuse_other_kind(&waiver, Kind::Review).is_err());
        assert!(refuse_other_kind(&findings, Kind::Review).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn a_device_is_written_in_place_and_a_file_spelt_through_dev_is_not() {
        let root = tempfile::tempdir().unwrap();
        let file = fs::canonicalize(root.path()).unwrap().join("a.gds");
        fs::write(&file, [0, 6, 0, 2]).unwrap();
        assert!(written_in_place(Path::new("/dev/null")));
        let up = PathBuf::from(format!("/dev/..{}", file.display()));
        assert!(!written_in_place(&up));
        assert!(refuse_other_kind(&up, Kind::Picture).is_err());
    }
}
