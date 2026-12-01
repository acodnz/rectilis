// SPDX-License-Identifier: MIT OR Apache-2.0
//! A document closes quickly whatever it is doing, reloads without holding the old index, and
//! notices when its source is replaced. Every wait polls for a condition; nothing sleeps and
//! hopes. A lock the test holds is dropped after the document that waits for it.
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use rectilis_fixtures::{LargeMode, LargeOptions, cases, generate_large, library_bytes};
use rectilis_index::Index;
use rectilis_index::build::Phase;
use rectilis_index::store::IndexLock;
use rectilis_viewer::budget::ViewerBudget;
use rectilis_viewer::document::{CHECK_EVERY, DocEvent, DocState, Document};
use rectilis_viewer::source::DataSource;

const WAIT: Duration = Duration::from_secs(120);
const QUICK: Duration = Duration::from_secs(2);

fn scratch() -> tempfile::TempDir {
    tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap()
}

fn budget() -> ViewerBudget {
    ViewerBudget::split_unchecked(512 << 20)
}

fn index_path_of(dir: &Path) -> PathBuf {
    dir.join("held.rctidx")
}

fn gds_case(dir: &Path, name: &str) -> PathBuf {
    let case = cases()
        .into_iter()
        .find(|c| c.name == name)
        .expect("a fixture case");
    let path = dir.join(format!("{name}.gds"));
    fs::write(&path, library_bytes(&case.library).unwrap()).unwrap();
    path
}

/// A strict OASIS file of one flat cell, `bytes` long or a little more.
fn strict_flat(dir: &Path, bytes: u64) -> PathBuf {
    let seed = gds_case(dir, "deep_hierarchy");
    let out = dir.join("flat.oas");
    generate_large(
        &seed,
        &out,
        &LargeOptions {
            target_bytes: bytes,
            mode: LargeMode::Flat,
            seed: 5,
            fill: false,
        },
    )
    .unwrap();
    out
}

/// Polls `doc` (the real clock) until `done` holds of its events or state.
fn until(
    doc: &mut Document,
    what: &str,
    mut done: impl FnMut(&Document, &[DocEvent]) -> bool,
) -> Vec<DocEvent> {
    let started = Instant::now();
    let mut all = Vec::new();
    loop {
        let events = doc.poll();
        let hit = done(doc, &events);
        all.extend(events);
        if hit {
            return all;
        }
        assert!(
            started.elapsed() < WAIT,
            "gave up waiting for {what}; state {:?}",
            doc.state()
        );
        std::thread::sleep(Duration::from_millis(1));
    }
}

fn temp_files(dir: &Path) -> Vec<String> {
    fs::read_dir(dir)
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.contains(".tmp."))
        .collect()
}

/// Waits for the temporary files of a build to be gone. A close that joined leaves none at once;
/// one that had to detach a thread is waited for here.
fn no_temp_files(dir: &Path, joined: bool) {
    let started = Instant::now();
    loop {
        let left = temp_files(dir);
        if left.is_empty() {
            return;
        }
        assert!(!joined, "a joined close left {left:?}");
        assert!(started.elapsed() < WAIT, "left behind: {left:?}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn close_in_phase(phase: Phase) {
    let dir = scratch();
    let path = strict_flat(dir.path(), 64 << 20);
    let mut doc = Document::open(&path, Some(&index_path_of(dir.path())), &budget(), 2);
    until(&mut doc, "the phase", |d, _| match d.state() {
        DocState::Preview(s) if s.phase == Some(phase) => true,
        DocState::Ready | DocState::Failed { .. } => {
            panic!("the build ended before {phase:?}: {:?}", d.state())
        }
        _ => false,
    });
    let started = Instant::now();
    let joined = doc.close();
    assert!(
        started.elapsed() < QUICK,
        "close took {:?}",
        started.elapsed()
    );
    no_temp_files(dir.path(), joined);
}

#[test]
fn close_during_build_is_quick() {
    close_in_phase(Phase::Scan);
}

#[test]
fn close_during_tiles_is_quick() {
    close_in_phase(Phase::Tiles);
}

#[test]
fn close_while_locked_is_quick() {
    let dir = scratch();
    let path = gds_case(dir.path(), "texts");
    let idx = index_path_of(dir.path());
    let lock = IndexLock::acquire(&idx, || {}).unwrap();
    let mut doc = Document::open(&path, Some(&idx), &budget(), 2);
    until(
        &mut doc,
        "the wait",
        |d, _| matches!(d.state(), DocState::Preview(s) if s.waiting_for_lock),
    );
    let started = Instant::now();
    assert!(doc.close(), "the wait for a lock ends at once");
    assert!(
        started.elapsed() < QUICK,
        "close took {:?}",
        started.elapsed()
    );
    // The lock is the test's still, and nothing was built.
    assert!(!idx.exists());
    no_temp_files(dir.path(), true);
    drop(lock);
}

#[test]
fn changed_source_offers_reload() {
    let dir = scratch();
    let path = gds_case(dir.path(), "texts");
    let mut doc = Document::open(&path, Some(&index_path_of(dir.path())), &budget(), 2);
    until(&mut doc, "the index", |d, _| d.state() == &DocState::Ready);
    // Replace by rename, as an editor or a rewrite does, with a file of another length.
    let other = gds_case(dir.path(), "boxes_layers");
    let staged = dir.path().join("staged.gds");
    fs::copy(&other, &staged).unwrap();
    assert_ne!(
        fs::metadata(&staged).unwrap().len(),
        fs::metadata(&path).unwrap().len()
    );
    fs::rename(&staged, &path).unwrap();
    let replaced = Instant::now();
    let events = until(&mut doc, "the change", |_, e| {
        e.iter().any(|e| matches!(e, DocEvent::ChangedOnDisk))
    });
    assert!(
        replaced.elapsed() < Duration::from_secs(3),
        "took {:?}",
        replaced.elapsed()
    );
    assert_eq!(
        events
            .iter()
            .filter(|e| matches!(e, DocEvent::ChangedOnDisk))
            .count(),
        1
    );
    // Once only. The clock is the test's from here, and ahead of the real one.
    let mut clock = Instant::now();
    for _ in 0..3 {
        clock += 2 * CHECK_EVERY;
        assert!(
            !doc.poll_at(clock)
                .iter()
                .any(|e| matches!(e, DocEvent::ChangedOnDisk))
        );
    }

    // A reload takes the new file and watches for the next change.
    doc.reload();
    until(&mut doc, "the reloaded index", |d, _| {
        d.state() == &DocState::Ready
    });
    let mut clock = Instant::now();
    for _ in 0..3 {
        clock += CHECK_EVERY + Duration::from_millis(100);
        assert!(
            !doc.poll_at(clock)
                .iter()
                .any(|e| matches!(e, DocEvent::ChangedOnDisk))
        );
    }
}

fn indexed(events: &[DocEvent]) -> Option<(Arc<Index>, u64)> {
    events.iter().find_map(|e| match e {
        DocEvent::Source(DataSource::Indexed {
            index, generation, ..
        }) => Some((index.clone(), *generation)),
        _ => None,
    })
}

#[test]
fn reload_bumps_generation_and_drops_index() {
    let dir = scratch();
    let path = gds_case(dir.path(), "texts");
    let idx = index_path_of(dir.path());
    let mut doc = Document::open(&path, Some(&idx), &budget(), 2);
    let events = until(&mut doc, "the index", |d, _| d.state() == &DocState::Ready);
    // The test keeps only a weak handle: a strong one would keep the index, and with it the maps
    // of the source and the index file, which Windows will not let anyone truncate or replace (the
    // reload's own build publishes by renaming over the index). Once the events are let go of,
    // nothing holds the index, the document included.
    let (index, old_generation) = indexed(&events).expect("an index source");
    let old = Arc::downgrade(&index);
    drop((index, events));
    assert_eq!(old.strong_count(), 0);

    // Another source, so the reload has a build to do, and a lock that holds that build back. The
    // old file is renamed aside and the new one written in its place, as an editor that keeps a
    // backup does: a thread of the first opening can still have the old file mapped for a moment
    // after the index lands, and a mapped file can be renamed on Windows but not overwritten.
    let other = gds_case(dir.path(), "boxes_layers");
    fs::rename(&path, path.with_extension("gds.bak")).unwrap();
    fs::copy(&other, &path).unwrap();
    let lock = IndexLock::acquire(&idx, || {}).unwrap();
    assert!(doc.reload(), "the first build had ended");
    until(
        &mut doc,
        "the wait",
        |d, _| matches!(d.state(), DocState::Preview(s) if s.waiting_for_lock),
    );
    // The new build has not published, and the old index is held by nobody.
    assert_eq!(old.strong_count(), 0);

    drop(lock);
    let events = until(&mut doc, "the new index", |d, _| {
        d.state() == &DocState::Ready
    });
    let (new, generation) = indexed(&events).expect("an index source");
    assert!(
        generation > old_generation,
        "{generation} after {old_generation}"
    );
    assert!(events.iter().all(|e| match e {
        DocEvent::Source(s) => s.generation() > old_generation,
        _ => true,
    }));
    // The weak handle keeps the old allocation, so the new index cannot be at its address.
    assert!(!std::ptr::eq(old.as_ptr(), Arc::as_ptr(&new)));
    drop((old, new, events));
    drop(doc);
}
