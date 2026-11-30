// SPDX-License-Identifier: MIT OR Apache-2.0
//! Where an index lives, whether it is still good, and how builders take turns writing it.
use std::collections::hash_map::RandomState;
use std::ffi::{OsStr, OsString};
use std::fs::{self, File, OpenOptions, TryLockError};
use std::hash::{BuildHasher, Hasher};
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use xxhash_rust::xxh3::xxh3_64;

use crate::error::{IndexError, setting_io};
use crate::format;
use crate::model::CancelFlag;
use crate::reader::Index;

/// How often a build that waits for the lock tries it again, and so the longest it takes to
/// notice a cancel.
const LOCK_POLL: Duration = Duration::from_millis(100);

/// Temporary files older than this are taken to belong to a dead build.
const STALE_TEMP_AGE: Duration = Duration::from_secs(24 * 60 * 60);

#[derive(Clone, Debug, PartialEq, Eq)]
/// Whether an index beside a source can be read, and when it cannot, why not.
pub enum Freshness {
    /// The index is there and describes this source.
    Fresh,
    /// There is no index.
    Missing,
    /// The source has changed since the index was built; the string says which fact
    /// no longer matches.
    Stale(&'static str),
    /// The index is there and does not say what an index says.
    Corrupt(String),
    /// The index was written to another version of the format; the number is the
    /// version it carries.
    WrongVersion(u32),
}

/// Opens the index against its source; `Fresh` when it can be used as it is.
pub fn check(index_path: &Path, source: &Path) -> Freshness {
    check_open(index_path, source).0
}

/// [`check`], keeping the index it opened when it is `Fresh`. Opening an index whose source has
/// a new modification time hashes the source, and does it again at every open when no
/// `.verified` file can be written beside a read-only index, so a caller that is going to use the
/// index keeps this one instead of opening it again.
pub fn check_open(index_path: &Path, source: &Path) -> (Freshness, Option<Index>) {
    if let Err(e) = fs::metadata(index_path) {
        return (
            if e.kind() == io::ErrorKind::NotFound {
                Freshness::Missing
            } else {
                Freshness::Corrupt(e.to_string())
            },
            None,
        );
    }
    if fs::metadata(source).is_err() {
        return (Freshness::Stale("source unreadable"), None);
    }
    match Index::open(index_path, source) {
        Ok(index) => (Freshness::Fresh, Some(index)),
        Err(IndexError::Stale { reason }) => (Freshness::Stale(reason), None),
        Err(IndexError::FormatVersion { found }) => (Freshness::WrongVersion(found), None),
        Err(e) => (Freshness::Corrupt(e.to_string()), None),
    }
}

fn append(path: &Path, suffix: &str) -> PathBuf {
    let mut p: OsString = path.as_os_str().to_owned();
    p.push(suffix);
    p.into()
}

/// The index that sits beside `source`: its whole name with [`format::EXTENSION`] appended, so
/// `chip.oas` gives `chip.oas.rctidx`. The extension is never written out anywhere else.
pub fn sidecar_path(source: &Path) -> PathBuf {
    append(source, &format!(".{}", format::EXTENSION))
}

/// The index file to use for `source`: `override_path`; else its file in `$RECTILIS_INDEX_DIR`
/// (see [`named_index_path`]); else `<source>.rctidx` when it is fresh (nothing needs writing) or a
/// lock file can be created beside the source; else a file in the cache directory.
pub fn index_path_for(source: &Path, override_path: Option<&Path>) -> io::Result<PathBuf> {
    index_path_with_env(source, override_path, &|k| std::env::var_os(k))
}

/// [`index_path_for`], and the fresh index it opened to decide, if it did.
pub fn locate(source: &Path, override_path: Option<&Path>) -> io::Result<(PathBuf, Option<Index>)> {
    locate_with_env(source, override_path, &|k| std::env::var_os(k))
}

/// `index_path_for` with the environment passed in. Only for tests.
#[doc(hidden)]
pub fn index_path_with_env(
    source: &Path,
    override_path: Option<&Path>,
    env: &dyn Fn(&str) -> Option<OsString>,
) -> io::Result<PathBuf> {
    locate_with_env(source, override_path, env).map(|(path, _)| path)
}

fn locate_with_env(
    source: &Path,
    override_path: Option<&Path>,
    env: &dyn Fn(&str) -> Option<OsString>,
) -> io::Result<(PathBuf, Option<Index>)> {
    if let Some(p) = named_with_env(source, override_path, env)? {
        return Ok((p, None));
    }
    let sidecar = sidecar_path(source);
    if let (Freshness::Fresh, index) = check_open(&sidecar, source) {
        return Ok((sidecar, index));
    }
    if can_create_beside(&sidecar) {
        return Ok((sidecar, None));
    }
    Ok((cache_index_path(source, env)?, None))
}

/// The index file `open_or_build` would use for `source`, found without writing anything:
/// the [`named_index_path`]; else a fresh `<source>.rctidx`; else a fresh cache-directory index;
/// else whichever of the two exists (the sidecar first). `None` when there is no index to look
/// at, including when no cache directory can be determined. A `$RECTILIS_INDEX_DIR` that cannot
/// be used is the error `open_or_build` would give for it.
pub fn existing_index_path(
    source: &Path,
    override_path: Option<&Path>,
) -> io::Result<Option<PathBuf>> {
    if let Some(p) = named_index_path(source, override_path)? {
        return Ok(Some(p));
    }
    let sidecar = sidecar_path(source);
    let cached = cache_index_path(source, &|k| std::env::var_os(k)).ok();
    if check(&sidecar, source) == Freshness::Fresh {
        return Ok(Some(sidecar));
    }
    if let Some(c) = cached
        .as_ref()
        .filter(|c| check(c, source) == Freshness::Fresh)
    {
        return Ok(Some(c.clone()));
    }
    if sidecar.exists() {
        return Ok(Some(sidecar));
    }
    Ok(cached.filter(|c| c.exists()))
}

/// Every file the index of `source` may be at when none is named: beside it, and in the cache
/// directory when one can be determined. Found without opening or checking either, so it costs
/// nothing to ask, for a caller that must not write over an index it is about to read.
pub fn default_index_paths(source: &Path) -> Vec<PathBuf> {
    let mut paths = vec![sidecar_path(source)];
    paths.extend(cache_index_path(source, &|k| std::env::var_os(k)).ok());
    paths
}

/// Every file the index of a layout is kept in or beside, as [`index_files`] gives them: the one
/// list each surface holds its writes to, so none of them lists the files by hand.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct IndexFiles {
    /// The index named for the layout ([`named_index_path`]), which a call that builds writes;
    /// `None` when none is named.
    pub named: Option<PathBuf>,
    /// Where the index is looked for when none is named ([`default_index_paths`]).
    pub defaults: Vec<PathBuf>,
    /// Beside each of those, its lock (`<index>.lock`), which building the index makes.
    pub locks: Vec<PathBuf>,
    /// Beside each of those, the record of its last check (`<index>.verified`), which opening or
    /// building the index writes.
    pub records: Vec<PathBuf>,
}

impl IndexFiles {
    /// Every path, the index's own first.
    pub fn all(&self) -> impl Iterator<Item = &PathBuf> {
        self.named
            .iter()
            .chain(&self.defaults)
            .chain(&self.locks)
            .chain(&self.records)
    }
}

/// Every file the index of `source` is kept in or beside, with `override_path` as
/// [`named_index_path`] takes it. A name that cannot be made is left out, as no index is opened
/// there either.
pub fn index_files(source: &Path, override_path: Option<&Path>) -> IndexFiles {
    let named = named_index_path(source, override_path).ok().flatten();
    let defaults = if named.is_some() {
        Vec::new()
    } else {
        default_index_paths(source)
    };
    let beside = |suffix: &str| -> Vec<PathBuf> {
        named
            .iter()
            .chain(&defaults)
            .map(|p| append(p, suffix))
            .collect()
    };
    IndexFiles {
        locks: beside(".lock"),
        records: beside(".verified"),
        named,
        defaults,
    }
}

/// The index named for `source` before any default is looked at: `override_path`, else
/// [`index_in`] the directory `$RECTILIS_INDEX_DIR` names (an absolute path). `None` when neither
/// is set, and the index goes beside the layout or in the cache directory.
pub fn named_index_path(
    source: &Path,
    override_path: Option<&Path>,
) -> io::Result<Option<PathBuf>> {
    named_with_env(source, override_path, &|k| std::env::var_os(k))
}

fn named_with_env(
    source: &Path,
    override_path: Option<&Path>,
    env: &dyn Fn(&str) -> Option<OsString>,
) -> io::Result<Option<PathBuf>> {
    if let Some(p) = override_path {
        return Ok(Some(p.to_owned()));
    }
    let Some(dir) = env(INDEX_DIR_VAR).filter(|v| !v.is_empty()) else {
        return Ok(None);
    };
    let dir = PathBuf::from(dir);
    if !dir.is_absolute() {
        return Err(setting_io(format!(
            "{INDEX_DIR_VAR} must be an absolute path"
        )));
    }
    index_in(&dir, source).map(Some)
}

/// The variable that names a directory to keep every index in, in place of beside the layout.
pub const INDEX_DIR_VAR: &str = "RECTILIS_INDEX_DIR";

/// The index of `source` in `dir`: `<hash>-<name>.rctidx`, with `name` the source's file name
/// and `hash` the xxh3-64 of its canonical path, so two paths to one file share an index and two
/// files have two. The source must exist.
pub fn index_in(dir: &Path, source: &Path) -> io::Result<PathBuf> {
    let canonical = fs::canonicalize(source)?;
    let name = canonical
        .file_name()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "source has no file name"))?;
    let hash = xxh3_64(canonical.as_os_str().as_encoded_bytes());
    let mut file = OsString::from(format!("{hash:016x}-"));
    file.push(name);
    file.push(".");
    file.push(format::EXTENSION);
    Ok(dir.join(file))
}

fn cache_index_path(source: &Path, env: &dyn Fn(&str) -> Option<OsString>) -> io::Result<PathBuf> {
    index_in(&cache_dir(env)?.join("rectilis").join("index"), source)
}

/// Whether a new file can be created in the directory of `path`. An existing `<sidecar>.lock`
/// proves nothing: it can be opened for writing in a directory that is read-only.
fn can_create_beside(path: &Path) -> bool {
    let dir = match path.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => Path::new("."),
    };
    let probe = dir.join(format!(
        ".rectilis-probe.{}.{}",
        std::process::id(),
        random_u32()
    ));
    let made = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&probe)
        .is_ok();
    if made {
        let _ = fs::remove_file(&probe);
    }
    made
}

fn cache_dir(env: &dyn Fn(&str) -> Option<OsString>) -> io::Result<PathBuf> {
    let get = |k: &str| env(k).filter(|v| !v.is_empty());
    if let Some(dir) = get("RECTILIS_CACHE_DIR") {
        let dir = PathBuf::from(dir);
        if !dir.is_absolute() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "RECTILIS_CACHE_DIR must be an absolute path",
            ));
        }
        return Ok(dir);
    }
    if let Some(dir) = get("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .filter(|d| d.is_absolute())
    {
        return Ok(dir);
    }
    if let Some(home) = get("HOME") {
        return Ok(PathBuf::from(home).join(".cache"));
    }
    if let Some(dir) = get("LOCALAPPDATA") {
        return Ok(PathBuf::from(dir));
    }
    Err(io::Error::new(
        io::ErrorKind::NotFound,
        "no cache directory: set RECTILIS_CACHE_DIR",
    ))
}

/// A number that differs between processes and between calls, with no dependency: the standard
/// library seeds `RandomState` randomly.
pub(crate) fn random_u32() -> u32 {
    let mut h = RandomState::new().build_hasher();
    let now = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    h.write_u128(now);
    h.write_u32(std::process::id());
    h.finish() as u32
}

/// An exclusive lock on `<index>.lock`. The file is never deleted: removing it would let two
/// builders lock different files of the same name.
pub struct IndexLock {
    index_path: PathBuf,
    file: File,
}

impl IndexLock {
    /// Takes the lock, calling `wait` once first if someone else holds it and then blocking.
    pub fn acquire(index_path: &Path, mut wait: impl FnMut()) -> io::Result<IndexLock> {
        if let Some(parent) = index_path.parent().filter(|p| !p.as_os_str().is_empty()) {
            fs::create_dir_all(parent)?;
        }
        let file = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(false)
            .open(append(index_path, ".lock"))?;
        match file.try_lock() {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => {
                wait();
                file.lock()?;
            }
            Err(TryLockError::Error(e)) => return Err(e),
        }
        Ok(IndexLock {
            index_path: index_path.to_owned(),
            file,
        })
    }

    /// As [`acquire`](Self::acquire), but the wait can be ended: the lock is tried every 100 ms
    /// and `cancel` is looked at between tries (and before the first), which gives
    /// `IndexError::Cancelled` with no lock held. `waiting(true)` is called once, when the lock
    /// is found taken, and `waiting(false)` when that wait ends, by getting the lock or by the cancel.
    pub fn acquire_cancellable(
        index_path: &Path,
        cancel: Option<&CancelFlag>,
        waiting: &mut dyn FnMut(bool),
    ) -> Result<IndexLock, IndexError> {
        if let Some(parent) = index_path.parent().filter(|p| !p.as_os_str().is_empty()) {
            fs::create_dir_all(parent)?;
        }
        let file = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(false)
            .open(append(index_path, ".lock"))?;
        let mut told = false;
        loop {
            if cancel.is_some_and(CancelFlag::is_cancelled) {
                // A wait that was reported as begun is reported as over.
                if told {
                    waiting(false);
                }
                return Err(IndexError::Cancelled);
            }
            match file.try_lock() {
                Ok(()) => break,
                Err(TryLockError::WouldBlock) => {
                    if !told {
                        told = true;
                        waiting(true);
                    }
                    std::thread::sleep(LOCK_POLL);
                }
                Err(TryLockError::Error(e)) => return Err(e.into()),
            }
        }
        if told {
            waiting(false);
        }
        Ok(IndexLock {
            index_path: index_path.to_owned(),
            file,
        })
    }

    /// A path beside the index for this process to build into.
    pub fn temp_path(&self) -> PathBuf {
        let host = std::env::var("HOSTNAME")
            .or_else(|_| std::env::var("COMPUTERNAME"))
            .ok()
            .filter(|h| !h.is_empty())
            .unwrap_or_else(|| "host".to_owned());
        let host: String = host
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '-' {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        append(
            &self.index_path,
            &format!(".tmp.{host}.{}.{}", std::process::id(), random_u32()),
        )
    }

    /// Moves a finished temporary file over the index. On Windows this fails while another
    /// process has the old index mapped.
    pub fn publish(&self, temp: &Path) -> io::Result<()> {
        fs::rename(temp, &self.index_path)
    }

    /// Removes `<index>.tmp.*` files and directories left by builds that died more than a day ago.
    pub fn sweep_stale_temps(&self) {
        let Some(name) = self.index_path.file_name() else {
            return;
        };
        let dir = match self.index_path.parent() {
            Some(p) if !p.as_os_str().is_empty() => p,
            _ => Path::new("."),
        };
        let mut prefix: OsString = name.to_owned();
        prefix.push(".tmp.");
        let Ok(entries) = fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            if !starts_with(&entry.file_name(), &prefix) {
                continue;
            }
            let old = entry
                .metadata()
                .and_then(|m| m.modified())
                .ok()
                .and_then(|t| t.elapsed().ok())
                .is_some_and(|age| age > STALE_TEMP_AGE);
            if old {
                // A build's spill directory is named after its temporary file.
                let path = entry.path();
                let _ = if path.is_dir() {
                    fs::remove_dir_all(&path)
                } else {
                    fs::remove_file(&path)
                };
            }
        }
    }
}

fn starts_with(name: &OsStr, prefix: &OsStr) -> bool {
    name.as_encoded_bytes()
        .starts_with(prefix.as_encoded_bytes())
}

impl Drop for IndexLock {
    fn drop(&mut self) {
        let _ = self.file.unlock();
    }
}
