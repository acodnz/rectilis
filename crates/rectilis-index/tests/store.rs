// SPDX-License-Identifier: MIT OR Apache-2.0
//! Index location, freshness and locking against real files.
use std::ffi::OsString;
use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::{Duration, SystemTime};

use rectilis_index::format::{HeaderFields, SourceKind};
use rectilis_index::hash::{content_hash, source_stat};
use rectilis_index::reader::hash_count;
use rectilis_index::store::{
    Freshness, IndexLock, check, index_in, index_path_for, index_path_with_env,
};
use rectilis_index::writer::IndexWriter;

fn sidecar(source: &Path) -> PathBuf {
    let mut p: OsString = source.as_os_str().to_owned();
    p.push(".rctidx");
    p.into()
}

/// Writes an index with no cells for `source` to `index`.
fn build_index(source: &Path, index: &Path) {
    let bytes = fs::read(source).unwrap();
    let (len, mtime) = source_stat(source).unwrap();
    let scratch = tempfile::tempdir().unwrap();
    let mut w = IndexWriter::create(scratch.path()).unwrap();
    w.set_cells_by_name(&[]);
    let fields = HeaderFields {
        source_kind: SourceKind::Gds,
        strict: false,
        cblock: false,
        gzip: false,
        tile_all: false,
        source_len: len,
        source_mtime_ns: mtime,
        source_hash: content_hash(&bytes),
        meters_per_dbu: 1e-9,
        user_units_per_dbu: 1e-3,
        tool_version: "test".to_owned(),
        build_unix_secs: 1_700_000_000,
        untiled_record_decoded: 0,
        untiled_cell_decoded: 0,
    };
    let temp = scratch.path().join("out");
    w.publish(&fields, &temp).unwrap();
    fs::copy(&temp, index).unwrap();
}

fn source_in(dir: &Path, bytes: &[u8]) -> PathBuf {
    let p = dir.join("chip.gds");
    fs::write(&p, bytes).unwrap();
    p
}

fn touch(path: &Path, secs_ahead: u64) {
    let f = File::options().write(true).open(path).unwrap();
    f.set_modified(SystemTime::now() + Duration::from_secs(secs_ahead))
        .unwrap();
}

fn no_env(_: &str) -> Option<OsString> {
    None
}

/// Makes the source's directory read-only so no file can be created beside it. Returns `false`
/// (and restores the directory) when it stays writable, as it does for root.
#[cfg(unix)]
fn make_read_only(dir: &Path) -> bool {
    set_mode(dir, 0o555);
    let writable = File::create(dir.join("probe")).is_ok();
    if writable {
        set_mode(dir, 0o755);
        eprintln!("skipped: the directory stays writable (running as root)");
    }
    !writable
}

#[test]
fn sidecar_beside_writable_source() {
    let dir = tempfile::tempdir().unwrap();
    let src = source_in(dir.path(), b"layout");
    assert_eq!(index_path_for(&src, None).unwrap(), sidecar(&src));
    let over = dir.path().join("elsewhere.rctidx");
    assert_eq!(index_path_for(&src, Some(&over)).unwrap(), over);
}

#[cfg(unix)]
fn set_mode(path: &Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
}

#[cfg(unix)]
#[test]
fn fresh_sidecar_is_used_from_a_read_only_directory() {
    let dir = tempfile::tempdir().unwrap();
    let src = source_in(dir.path(), b"layout bytes");
    build_index(&src, &sidecar(&src));
    set_mode(dir.path(), 0o555);
    let got = index_path_for(&src, None);
    set_mode(dir.path(), 0o755);
    assert_eq!(got.unwrap(), sidecar(&src));
}

/// With the source touched and no `.verified` file to be written, every open hashes the source;
/// a command opens the index once, so it hashes once.
#[cfg(unix)]
#[test]
fn a_touched_source_beside_a_read_only_sidecar_is_hashed_once() {
    let dir = tempfile::tempdir().unwrap();
    let src = source_in(dir.path(), b"layout bytes");
    build_index(&src, &sidecar(&src));
    touch(&src, 100);
    set_mode(dir.path(), 0o555);
    let before = hash_count();
    let opened = rectilis_index::open_or_build(
        &src,
        None,
        &rectilis_index::build::IndexOptions::default(),
        &mut |_| {},
    );
    let hashed = hash_count() - before;
    set_mode(dir.path(), 0o755);
    let (idx, report) = opened.unwrap();
    assert!(!report.built);
    assert_eq!(idx.cell_count(), 0);
    assert_eq!(hashed, 1);
}

#[cfg(unix)]
#[test]
fn stale_sidecar_in_read_only_directory_falls_back_to_cache() {
    let dir = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    let src = source_in(dir.path(), b"layout bytes");
    build_index(&src, &sidecar(&src));
    // A build leaves its lock file behind; it must not make the directory look writable.
    drop(IndexLock::acquire(&sidecar(&src), || {}).unwrap());
    fs::write(&src, b"layout bytes, edited").unwrap();
    set_mode(dir.path(), 0o555);
    let writable = File::create(dir.path().join("probe")).is_ok();
    let env = |k: &str| (k == "RECTILIS_CACHE_DIR").then(|| cache.path().as_os_str().to_owned());
    let got = index_path_with_env(&src, None, &env);
    set_mode(dir.path(), 0o755);
    if writable {
        eprintln!("skipped: the directory stays writable (running as root)");
        return;
    }
    let got = got.unwrap();
    let canonical = fs::canonicalize(&src).unwrap();
    let hash = xxhash_rust::xxh3::xxh3_64(canonical.as_os_str().as_encoded_bytes());
    assert_eq!(
        got,
        cache
            .path()
            .join("rectilis")
            .join("index")
            .join(format!("{hash:016x}-chip.gds.rctidx"))
    );
}

#[cfg(unix)]
#[test]
fn cache_directory_resolution() {
    let dir = tempfile::tempdir().unwrap();
    let src = source_in(dir.path(), b"x");
    if !make_read_only(dir.path()) {
        return;
    }
    let abs = |s: &str| Some(dir.path().join(s).into_os_string());

    let relative = |k: &str| (k == "RECTILIS_CACHE_DIR").then(|| OsString::from("relative/dir"));
    let err = index_path_with_env(&src, None, &relative).unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::InvalidInput);

    let tail = |p: PathBuf| p.strip_prefix(dir.path()).unwrap().to_owned();
    let rectilis = |p: &Path| p.parent().unwrap().parent().unwrap().to_owned();
    let all = |k: &str| match k {
        "RECTILIS_CACHE_DIR" => abs("own"),
        "XDG_CACHE_HOME" => abs("xdg"),
        "HOME" => abs("home"),
        _ => None,
    };
    assert_eq!(
        tail(rectilis(&index_path_with_env(&src, None, &all).unwrap())),
        PathBuf::from("own/rectilis")
    );
    let xdg = |k: &str| match k {
        "XDG_CACHE_HOME" => abs("xdg"),
        "HOME" => abs("home"),
        _ => None,
    };
    assert_eq!(
        tail(rectilis(&index_path_with_env(&src, None, &xdg).unwrap())),
        PathBuf::from("xdg/rectilis")
    );
    let home = |k: &str| (k == "HOME").then(|| abs("home")).flatten();
    assert_eq!(
        tail(rectilis(&index_path_with_env(&src, None, &home).unwrap())),
        PathBuf::from("home/.cache/rectilis")
    );
    let local = |k: &str| (k == "LOCALAPPDATA").then(|| abs("local")).flatten();
    assert_eq!(
        tail(rectilis(&index_path_with_env(&src, None, &local).unwrap())),
        PathBuf::from("local/rectilis")
    );
    // A relative XDG_CACHE_HOME is ignored, as the XDG specification says.
    let rel_xdg = |k: &str| match k {
        "XDG_CACHE_HOME" => Some(OsString::from("rel")),
        "HOME" => abs("home"),
        _ => None,
    };
    assert_eq!(
        tail(rectilis(
            &index_path_with_env(&src, None, &rel_xdg).unwrap()
        )),
        PathBuf::from("home/.cache/rectilis")
    );
    let err = index_path_with_env(&src, None, &no_env).unwrap_err();
    set_mode(dir.path(), 0o755);
    assert_eq!(err.kind(), io::ErrorKind::NotFound);
}

#[cfg(unix)]
#[test]
fn rectilis_cache_dir_must_be_absolute() {
    let dir = tempfile::tempdir().unwrap();
    let src = source_in(dir.path(), b"x");
    if !make_read_only(dir.path()) {
        return;
    }
    let env = |k: &str| (k == "RECTILIS_CACHE_DIR").then(|| OsString::from("cache"));
    let err = index_path_with_env(&src, None, &env).unwrap_err();
    set_mode(dir.path(), 0o755);
    assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
    assert!(err.to_string().contains("absolute"));
}

#[test]
fn check_reports_missing_wrong_version_and_corrupt() {
    let dir = tempfile::tempdir().unwrap();
    let src = source_in(dir.path(), b"layout bytes");
    let idx = sidecar(&src);
    assert_eq!(check(&idx, &src), Freshness::Missing);
    build_index(&src, &idx);
    assert_eq!(check(&idx, &src), Freshness::Fresh);
    let good = fs::read(&idx).unwrap();
    // A version 1 index (before the compact layer counts) is rebuilt, not read.
    let mut v1 = good.clone();
    v1[8..12].copy_from_slice(&1u32.to_le_bytes());
    fs::write(&idx, &v1).unwrap();
    assert_eq!(check(&idx, &src), Freshness::WrongVersion(1));
    fs::write(&idx, &good[..good.len() - 3]).unwrap();
    assert!(matches!(check(&idx, &src), Freshness::Corrupt(_)));
    fs::write(&idx, &good).unwrap();
    fs::remove_file(&src).unwrap();
    assert_eq!(check(&idx, &src), Freshness::Stale("source unreadable"));
}

#[test]
fn touched_source_is_fresh() {
    let dir = tempfile::tempdir().unwrap();
    let src = source_in(dir.path(), b"layout bytes");
    let idx = sidecar(&src);
    build_index(&src, &idx);
    let before = hash_count();
    assert_eq!(check(&idx, &src), Freshness::Fresh);
    assert_eq!(hash_count(), before, "an unchanged mtime is not hashed");
    touch(&src, 100);
    assert_eq!(check(&idx, &src), Freshness::Fresh);
    assert_eq!(
        hash_count(),
        before + 1,
        "a new mtime is checked by hashing"
    );
}

#[test]
fn touched_source_hashes_once() {
    let dir = tempfile::tempdir().unwrap();
    let src = source_in(dir.path(), b"layout bytes");
    let idx = sidecar(&src);
    build_index(&src, &idx);
    touch(&src, 100);
    let before = hash_count();
    assert_eq!(check(&idx, &src), Freshness::Fresh);
    assert_eq!(check(&idx, &src), Freshness::Fresh);
    assert_eq!(hash_count(), before + 1);
    let mut verified = idx.as_os_str().to_owned();
    verified.push(".verified");
    assert_eq!(fs::metadata(verified).unwrap().len(), 24);
    touch(&src, 200);
    assert_eq!(check(&idx, &src), Freshness::Fresh);
    assert_eq!(hash_count(), before + 2);
}

#[test]
fn verified_file_from_an_older_index_is_ignored() {
    let dir = tempfile::tempdir().unwrap();
    let src = source_in(dir.path(), b"layout bytes");
    let idx = sidecar(&src);
    build_index(&src, &idx);
    touch(&src, 100);
    assert_eq!(check(&idx, &src), Freshness::Fresh);
    let mut verified = idx.as_os_str().to_owned();
    verified.push(".verified");
    let mut b = fs::read(&verified).unwrap();
    b[0] ^= 1; // a build time that is not the index's
    fs::write(&verified, b).unwrap();
    let before = hash_count();
    assert_eq!(check(&idx, &src), Freshness::Fresh);
    assert_eq!(hash_count(), before + 1);
}

#[test]
fn same_length_middle_edit_is_stale() {
    let dir = tempfile::tempdir().unwrap();
    let mut bytes: Vec<u8> = (0..3 << 20)
        .map(|i: u32| (i.wrapping_mul(2_654_435_761) >> 24) as u8)
        .collect();
    let src = source_in(dir.path(), &bytes);
    let idx = sidecar(&src);
    build_index(&src, &idx);
    bytes[(3 << 20) / 2] ^= 0x10;
    fs::write(&src, &bytes).unwrap();
    touch(&src, 100);
    assert_eq!(check(&idx, &src), Freshness::Stale("content"));
}

#[test]
fn length_change_is_stale() {
    let dir = tempfile::tempdir().unwrap();
    let src = source_in(dir.path(), b"layout bytes");
    let idx = sidecar(&src);
    build_index(&src, &idx);
    fs::write(&src, b"layout bytes!").unwrap();
    assert_eq!(check(&idx, &src), Freshness::Stale("length"));
}

#[test]
fn second_locker_waits_then_sees_published_index() {
    let dir = tempfile::tempdir().unwrap();
    let src = source_in(dir.path(), b"layout bytes");
    let idx = sidecar(&src);
    let (held_tx, held_rx) = mpsc::channel();
    std::thread::scope(|s| {
        s.spawn(|| {
            let lock =
                IndexLock::acquire(&idx, || panic!("the first locker must not wait")).unwrap();
            held_tx.send(()).unwrap();
            std::thread::sleep(Duration::from_millis(200));
            let temp = lock.temp_path();
            build_index(&src, &temp);
            lock.publish(&temp).unwrap();
        });
        held_rx.recv().unwrap();
        let waited = AtomicBool::new(false);
        let started = std::time::Instant::now();
        let lock = IndexLock::acquire(&idx, || waited.store(true, Ordering::SeqCst)).unwrap();
        assert!(waited.load(Ordering::SeqCst), "the wait callback fires");
        assert!(started.elapsed() >= Duration::from_millis(100));
        assert_eq!(check(&idx, &src), Freshness::Fresh);
        drop(lock);
    });
}

#[test]
fn lock_file_survives_release() {
    let dir = tempfile::tempdir().unwrap();
    let idx = dir.path().join("deep").join("x.rctidx");
    let lock = IndexLock::acquire(&idx, || {}).unwrap();
    let lock_path = dir.path().join("deep").join("x.rctidx.lock");
    assert!(lock_path.exists());
    drop(lock);
    assert!(lock_path.exists());
    drop(IndexLock::acquire(&idx, || panic!("released locks are free")).unwrap());
}

#[test]
fn temp_paths_are_beside_the_index_and_distinct() {
    let dir = tempfile::tempdir().unwrap();
    let idx = dir.path().join("x.rctidx");
    let lock = IndexLock::acquire(&idx, || {}).unwrap();
    let (a, b) = (lock.temp_path(), lock.temp_path());
    assert_ne!(a, b);
    assert_eq!(a.parent(), idx.parent());
    let name = a.file_name().unwrap().to_str().unwrap();
    assert!(name.starts_with("x.rctidx.tmp."), "{name}");
    assert!(
        name.contains(&format!(".{}.", std::process::id())),
        "{name}"
    );
}

#[test]
fn stale_temp_is_swept() {
    let dir = tempfile::tempdir().unwrap();
    let idx = dir.path().join("x.rctidx");
    let lock = IndexLock::acquire(&idx, || {}).unwrap();
    let old = dir.path().join("x.rctidx.tmp.h.1.2");
    let recent = dir.path().join("x.rctidx.tmp.h.3.4");
    let other = dir.path().join("y.rctidx.tmp.h.1.2");
    for p in [&old, &recent, &other] {
        fs::write(p, b"partial").unwrap();
    }
    let day_and_more = SystemTime::now() - Duration::from_secs(25 * 60 * 60);
    for p in [&old, &other] {
        File::options()
            .write(true)
            .open(p)
            .unwrap()
            .set_modified(day_and_more)
            .unwrap();
    }
    lock.sweep_stale_temps();
    assert!(!old.exists());
    assert!(recent.exists(), "a build in progress keeps its file");
    assert!(
        other.exists(),
        "another index's temporary is not ours to remove"
    );
    assert!(dir.path().join("x.rctidx.lock").exists());
}

#[cfg(unix)]
#[test]
fn verified_file_is_read_with_a_bound() {
    let dir = tempfile::tempdir().unwrap();
    let src = source_in(dir.path(), b"layout bytes");
    let idx = sidecar(&src);
    build_index(&src, &idx);
    touch(&src, 100);
    let mut verified = idx.as_os_str().to_owned();
    verified.push(".verified");
    std::os::unix::fs::symlink("/dev/zero", &verified).unwrap();
    assert_eq!(check(&idx, &src), Freshness::Fresh);
}

#[test]
fn oversized_verified_file_is_ignored() {
    let dir = tempfile::tempdir().unwrap();
    let src = source_in(dir.path(), b"layout bytes");
    let idx = sidecar(&src);
    build_index(&src, &idx);
    touch(&src, 100);
    assert_eq!(check(&idx, &src), Freshness::Fresh);
    let mut verified = idx.as_os_str().to_owned();
    verified.push(".verified");
    let mut b = fs::read(&verified).unwrap();
    b.extend_from_slice(&[0; 100_000]);
    fs::write(&verified, b).unwrap();
    let before = hash_count();
    assert_eq!(check(&idx, &src), Freshness::Fresh);
    assert_eq!(
        hash_count(),
        before + 1,
        "a file of the wrong size is not trusted"
    );
}

#[test]
fn index_dir_wins_over_a_fresh_sidecar_and_writes_nothing_beside() {
    let dir = tempfile::tempdir().unwrap();
    let indexes = tempfile::tempdir().unwrap();
    let src = source_in(dir.path(), b"layout bytes");
    build_index(&src, &sidecar(&src));
    let before = fs::read_dir(dir.path()).unwrap().count();
    let env = |k: &str| (k == "RECTILIS_INDEX_DIR").then(|| indexes.path().as_os_str().to_owned());
    let got = index_path_with_env(&src, None, &env).unwrap();
    let canonical = fs::canonicalize(&src).unwrap();
    let hash = xxhash_rust::xxh3::xxh3_64(canonical.as_os_str().as_encoded_bytes());
    assert_eq!(
        got,
        indexes.path().join(format!("{hash:016x}-chip.gds.rctidx"))
    );
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), before);
    let over = dir.path().join("named.rctidx");
    assert_eq!(index_path_with_env(&src, Some(&over), &env).unwrap(), over);
}

#[test]
fn index_dir_gives_two_files_of_one_name_two_indexes() {
    let root = tempfile::tempdir().unwrap();
    let indexes = tempfile::tempdir().unwrap();
    let (a, b) = (root.path().join("a"), root.path().join("b"));
    fs::create_dir(&a).unwrap();
    fs::create_dir(&b).unwrap();
    let (a, b) = (source_in(&a, b"one"), source_in(&b, b"one"));
    let in_dir = |src: &Path| index_in(indexes.path(), src).unwrap();
    assert_ne!(in_dir(&a), in_dir(&b));
    assert_eq!(in_dir(&a), in_dir(&root.path().join("b/../a/chip.gds")));
}

#[test]
fn index_dir_must_be_absolute() {
    let dir = tempfile::tempdir().unwrap();
    let src = source_in(dir.path(), b"x");
    let env = |k: &str| (k == "RECTILIS_INDEX_DIR").then(|| OsString::from("indexes"));
    let err = index_path_with_env(&src, None, &env).unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
    assert!(
        err.to_string()
            .contains("RECTILIS_INDEX_DIR must be an absolute path")
    );
    assert_eq!(
        rectilis_index::IndexError::from(err).code(),
        rectilis_index::ErrorCode::InvalidArgument,
        "a wrong setting is the request's fault, not the file system's"
    );
}

/// An index keeps the full path of its source as it was when opened, links followed, so it names
/// the same file whatever folder the process is in afterwards: what a view made from it records.
#[test]
fn an_index_names_its_source_by_its_full_path() {
    let dir = tempfile::tempdir().unwrap();
    let source = source_in(dir.path(), b"any bytes at all");
    let index = dir.path().join("i.rctidx");
    build_index(&source, &index);
    let roundabout = dir.path().join(".").join("chip.gds");
    let opened = rectilis_index::Index::open(&index, &roundabout).unwrap();
    assert_eq!(opened.source_path(), fs::canonicalize(&source).unwrap());
}
