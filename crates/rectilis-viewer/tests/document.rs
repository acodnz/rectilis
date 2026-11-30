// SPDX-License-Identifier: MIT OR Apache-2.0
//! A document opens to a preview at once and swaps in the index when it is built. Tests that need
//! the preview to stay for a while hold the lock on the index, so the build waits and nothing
//! depends on how fast it is.
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

#[cfg(feature = "count-heap")]
use rectilis_fixtures::generate_leafy;
use rectilis_fixtures::{
    LargeMode, LargeOptions, cases, generate_large, library_bytes, oasis_bytes, oasis_cases,
};
use rectilis_index::model::{CancelFlag, Control, LayerKey};
use rectilis_index::query::{Query, QueryEvent};
use rectilis_index::skeleton::SkeletonKind;
use rectilis_index::store::IndexLock;
use rectilis_index::{IndexOptions, open_or_build};
use rectilis_viewer::budget::ViewerBudget;
use rectilis_viewer::document::{DocEvent, DocState, Document, NOT_STRICT_NOTICE, PREVIEW_EVERY};
use rectilis_viewer::source::DataSource;

const WAIT: Duration = Duration::from_secs(120);

/// The wait for the one test that builds a 133 MiB file. Its loop does real work at every step
/// rather than idling, it runs as a child process while the parent holds a test thread, and the
/// workspace runs the other test binaries beside it, so the wall clock it needs is not the one the
/// rest of the file measures: it takes about 105 s on its own and over 137 s under that load.
#[cfg(feature = "count-heap")]
const WAIT_LARGE: Duration = Duration::from_secs(300);

fn scratch() -> tempfile::TempDir {
    tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap()
}

fn budget() -> ViewerBudget {
    ViewerBudget::split_unchecked(512 << 20)
}

// ---------------------------------------------------------------------------------------
// Files.
// ---------------------------------------------------------------------------------------

fn gds_case(dir: &Path, name: &str) -> PathBuf {
    let case = cases()
        .into_iter()
        .find(|c| c.name == name)
        .expect("a fixture case");
    let path = dir.join(format!("{name}.gds"));
    fs::write(&path, library_bytes(&case.library).unwrap()).unwrap();
    path
}

/// A strict OASIS file of hierarchical copies of a small design, `bytes` long or a little more.
fn strict_hierarchical(dir: &Path, bytes: u64) -> PathBuf {
    let seed = gds_case(dir, "deep_hierarchy");
    let out = dir.join("hier.oas");
    generate_large(
        &seed,
        &out,
        &LargeOptions {
            target_bytes: bytes,
            mode: LargeMode::Hierarchical,
            seed: 5,
            fill: false,
        },
    )
    .unwrap();
    out
}

/// A small OASIS file that is not strict: names in place.
fn non_strict(dir: &Path) -> PathBuf {
    let case = oasis_cases()
        .into_iter()
        .find(|c| c.name == "texts")
        .expect("an OASIS case");
    assert!(!case.options.strict);
    let path = dir.join("texts.oas");
    fs::write(&path, oasis_bytes(&case).unwrap()).unwrap();
    path
}

// ---------------------------------------------------------------------------------------
// Driving a document.
// ---------------------------------------------------------------------------------------

/// A document and the events it has handed out. The clock it is polled by jumps past the rate
/// limit at every step, so that only a test that wants the limit sees it.
struct Run {
    doc: Document,
    clock: Instant,
    events: Vec<DocEvent>,
    /// How long [`Run::until`] waits before it gives up.
    wait: Duration,
}

impl Run {
    fn open(path: &Path, index: Option<&Path>, budget: &ViewerBudget) -> Run {
        Run {
            doc: Document::open(path, index, budget, 2),
            clock: Instant::now(),
            events: Vec::new(),
            wait: WAIT,
        }
    }

    fn step(&mut self) -> Vec<DocEvent> {
        self.clock += PREVIEW_EVERY + Duration::from_millis(500);
        let events = self.doc.poll_at(self.clock);
        self.events.extend(events.iter().cloned());
        events
    }

    /// Polls until `done` holds of the events of a step, or the wait runs out.
    fn until(&mut self, what: &str, mut done: impl FnMut(&Run, &[DocEvent]) -> bool) {
        let started = Instant::now();
        loop {
            let events = self.step();
            if done(self, &events) {
                return;
            }
            assert!(
                started.elapsed() < self.wait,
                "gave up waiting for {what}; state {:?}",
                self.doc.state()
            );
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    fn until_ready(&mut self) {
        self.until("the index", |r, _| {
            matches!(r.doc.state(), DocState::Ready | DocState::Failed { .. })
        });
    }

    fn sources(&self) -> Vec<DataSource> {
        self.events
            .iter()
            .filter_map(|e| match e {
                DocEvent::Source(s) => Some(s.clone()),
                _ => None,
            })
            .collect()
    }

    fn last_source(&self) -> DataSource {
        self.sources().pop().expect("a source")
    }
}

/// What a flat query of the biggest top cell delivered.
#[derive(Default, Debug)]
struct Gathered {
    polygons: u64,
    boxes: u64,
    densities: u64,
    grids: u64,
    /// The cells and versions a preview answer was built from.
    deps: Option<Vec<(rectilis_index::model::CellId, u32)>>,
}

impl Gathered {
    fn any(&self) -> bool {
        self.polygons + self.boxes + self.densities + self.grids > 0
    }
}

fn gather(src: &DataSource, top: rectilis_index::model::CellId) -> Gathered {
    let sizing = src.sizing(top, 64 << 20).expect("sizing");
    let mut g = Gathered::default();
    let stats = src
        .query(
            &Query::flat(top),
            &sizing.options,
            &CancelFlag::new(),
            &mut |e: QueryEvent| {
                match e {
                    QueryEvent::Shapes(b) => g.polygons += b.starts.len().saturating_sub(1) as u64,
                    QueryEvent::CellBoxes(b) => g.boxes += b.len() as u64,
                    QueryEvent::Densities(d) => g.densities += d.len() as u64,
                    QueryEvent::Coverage(c) => g.grids += c.len() as u64,
                    _ => {}
                }
                Control::Continue
            },
        )
        .expect("query");
    g.deps = stats.deps;
    g
}

fn index_path_of(dir: &Path) -> PathBuf {
    dir.join("held.rctidx")
}

// ---------------------------------------------------------------------------------------
// Tests.
// ---------------------------------------------------------------------------------------

#[test]
fn warm_open_goes_straight_to_ready() {
    let dir = scratch();
    let path = gds_case(dir.path(), "texts");
    let idx = index_path_of(dir.path());
    open_or_build(&path, Some(&idx), &IndexOptions::default(), &mut |_| {}).unwrap();

    let mut run = Run::open(&path, Some(&idx), &budget());
    run.until_ready();
    assert_eq!(run.doc.state(), &DocState::Ready);
    let sources = run.sources();
    assert_eq!(sources.len(), 1, "no preview for an index that is there");
    assert!(sources[0].is_indexed());
    assert_eq!(sources[0].generation(), 1);
    assert_eq!(run.doc.kind(), None);
    assert!(run.doc.notice().is_none());
    assert!(!sources[0].top_cells().is_empty());
}

#[test]
fn strict_cold_open_previews_then_swaps() {
    let dir = scratch();
    let path = strict_hierarchical(dir.path(), 1 << 20);
    let idx = index_path_of(dir.path());
    let lock = IndexLock::acquire(&idx, || {}).unwrap();

    let mut run = Run::open(&path, Some(&idx), &budget());
    // The cells' shapes arrive while the build waits: tables, then the prepass.
    let mut seen = Gathered::default();
    run.until("shapes in the preview", |r, _| {
        let Some(DataSource::Preview { .. }) = r.sources().last() else {
            return false;
        };
        let src = r.last_source();
        let Some(&top) = src.top_cells().first() else {
            return false;
        };
        seen = gather(&src, top);
        seen.polygons > 0
    });
    assert_eq!(run.doc.kind(), Some(SkeletonKind::Strict));
    // The opener hands out the skeleton before the build thread reaches the lock, so the wait
    // shows up a poll or more after the first preview.
    run.until(
        "the build to wait for the lock",
        |r, _| matches!(r.doc.state(), DocState::Preview(s) if s.waiting_for_lock),
    );
    assert!(run.doc.notice().is_none(), "a strict file needs no apology");
    let preview = run.last_source();
    let preview_top = preview.cell_name(preview.top_cells()[0]).unwrap();

    drop(lock);
    run.until_ready();
    assert_eq!(run.doc.state(), &DocState::Ready);
    let last = run.last_source();
    assert!(last.is_indexed());
    assert_eq!(
        last.cell_name(last.top_cells()[0]).as_deref(),
        Some(preview_top.as_str()),
        "the same top before and after"
    );
    assert!(run.doc.notice().is_none());
    let g = gather(&last, last.top_cells()[0]);
    assert!(g.any(), "{g:?} {seen:?}");
}

#[test]
fn gds_cold_open_previews_then_swaps() {
    let dir = scratch();
    let path = gds_case(dir.path(), "deep_hierarchy");
    let idx = index_path_of(dir.path());
    let lock = IndexLock::acquire(&idx, || {}).unwrap();

    let mut run = Run::open(&path, Some(&idx), &budget());
    // The span walk finds the structures after the skeleton is open.
    run.until("the structures", |r, _| {
        r.sources()
            .last()
            .is_some_and(|s| !s.is_indexed() && s.cell_count() > 0)
    });
    assert_eq!(run.doc.kind(), Some(SkeletonKind::Gds));
    let preview = run.last_source();
    assert!(!preview.top_cells().is_empty());

    drop(lock);
    run.until_ready();
    assert_eq!(run.doc.state(), &DocState::Ready);
    let last = run.last_source();
    assert!(last.is_indexed());
    assert_eq!(last.cell_count(), preview.cell_count());
}

#[test]
fn non_strict_cold_open_fills_from_build() {
    let dir = scratch();
    let path = non_strict(dir.path());
    let idx = index_path_of(dir.path());
    let lock = IndexLock::acquire(&idx, || {}).unwrap();

    let mut run = Run::open(&path, Some(&idx), &budget());
    run.until("the preview", |r, _| !r.sources().is_empty());
    let preview = run.last_source();
    let DataSource::Preview { skeleton, .. } = &preview else {
        panic!("a preview first");
    };
    let skeleton = skeleton.clone();
    // Nothing is read in pieces, and nothing at all before the build holds the lock.
    assert_eq!(run.doc.kind(), Some(SkeletonKind::Sequential));
    assert_eq!(run.doc.notice(), Some(NOT_STRICT_NOTICE));
    assert_eq!(preview.cell_count(), 0);
    // The opener hands out the skeleton before the build thread reaches the lock, so the wait
    // shows up a poll or more after the first preview.
    run.until(
        "the build to wait for the lock",
        |r, _| matches!(r.doc.state(), DocState::Preview(s) if s.waiting_for_lock),
    );
    let counts = skeleton.read_counts();
    assert_eq!((counts.cells_read, counts.sequential_scans), (0, 0));

    drop(lock);
    run.until_ready();
    assert_eq!(run.doc.state(), &DocState::Ready);
    let last = run.last_source();
    assert!(last.is_indexed());
    // The cells came from the build's one scan, as it went.
    assert_eq!(skeleton.snapshot().cell_count(), last.cell_count());
    assert!(last.cell_count() > 0);
    assert_eq!(skeleton.read_counts().non_strict_cell_reads, 0);
}

#[test]
fn generations_strictly_increase() {
    let dir = scratch();
    let path = strict_hierarchical(dir.path(), 1 << 20);
    let idx = index_path_of(dir.path());
    // The lock holds the build back until a preview is out, so the sequence covers both kinds.
    let lock = IndexLock::acquire(&idx, || {}).unwrap();
    let mut run = Run::open(&path, Some(&idx), &budget());
    run.until("a preview", |r, _| !r.sources().is_empty());
    drop(lock);
    run.until_ready();
    assert_eq!(run.doc.state(), &DocState::Ready);
    let generations: Vec<u64> = run.sources().iter().map(DataSource::generation).collect();
    assert!(
        generations.len() >= 2,
        "a preview, then the index: {generations:?}"
    );
    assert!(!run.sources()[0].is_indexed());
    let expected: Vec<u64> = (1..=generations.len() as u64).collect();
    assert_eq!(generations, expected, "each source takes the next number");
    assert!(run.last_source().is_indexed());
}

#[test]
fn preview_sources_are_rate_limited() {
    let dir = scratch();
    let path = strict_hierarchical(dir.path(), 1 << 20);
    let idx = index_path_of(dir.path());
    let lock = IndexLock::acquire(&idx, || {}).unwrap();

    let mut doc = Document::open(&path, Some(&idx), &budget(), 2);
    let base = Instant::now();
    let started = Instant::now();
    let mut first = None;
    // Polled at one instant throughout, so that nothing is ever late enough for a second source
    // until the test says so. The prepass runs on, and is over when its status says so.
    let mut prepass_over = false;
    while first.is_none() || !prepass_over {
        for e in doc.poll_at(base) {
            match e {
                DocEvent::Source(s) => {
                    assert!(first.is_none(), "one source in the first second");
                    first = Some(s);
                }
                DocEvent::Status(s) => {
                    prepass_over |= s.prepass.is_some_and(|p| p.decoded + p.skipped >= p.total);
                }
                _ => {}
            }
        }
        assert!(started.elapsed() < WAIT);
        std::thread::sleep(Duration::from_millis(2));
    }
    let DataSource::Preview { skeleton, .. } = first.unwrap() else {
        panic!("a preview first");
    };
    let sources = |events: Vec<DocEvent>| {
        events
            .into_iter()
            .filter(|e| matches!(e, DocEvent::Source(_)))
            .count()
    };
    let layer = |n| LayerKey {
        layer: n,
        datatype: 0,
    };
    let ms = Duration::from_millis;

    // The skeleton moves after the first source, but not a second ago. The prepass may already
    // have landed before the first source was taken, so the test moves it itself.
    skeleton.edit(|e| e.add_layers(&[layer(3_999)]));
    assert_eq!(sources(doc.poll_at(base + ms(500))), 0);
    assert_eq!(sources(doc.poll_at(base + ms(999))), 0);
    assert_eq!(sources(doc.poll_at(base + PREVIEW_EVERY)), 1);
    // Nothing has moved since: no source, however late.
    assert_eq!(sources(doc.poll_at(base + PREVIEW_EVERY * 20)), 0);
    // A change after a long quiet spell is shown at once, and starts a new second.
    let t = base + PREVIEW_EVERY * 20;
    skeleton.edit(|e| e.add_layers(&[layer(4_000)]));
    assert_eq!(sources(doc.poll_at(t)), 1);
    skeleton.edit(|e| e.add_layers(&[layer(4_001)]));
    assert_eq!(sources(doc.poll_at(t + ms(10))), 0);
    assert_eq!(sources(doc.poll_at(t + ms(999))), 0);
    assert_eq!(sources(doc.poll_at(t + PREVIEW_EVERY)), 1);
    // The document goes first, so no build writes into the scratch directory as it is removed.
    drop(doc);
    drop(lock);
}

#[test]
fn a_preview_source_answers_for_its_own_snapshot() {
    let dir = scratch();
    let path = strict_hierarchical(dir.path(), 1 << 20);
    let idx = index_path_of(dir.path());
    let lock = IndexLock::acquire(&idx, || {}).unwrap();

    let mut run = Run::open(&path, Some(&idx), &budget());
    run.until("a preview", |r, _| !r.sources().is_empty());
    let first = run.last_source();
    let top = first.top_cells()[0];
    let gathered = gather(&first, top);
    let before = format!("{gathered:?}");
    let deps = gathered.deps.expect("a preview answer lists its cells");
    assert!(!deps.is_empty());
    // The skeleton moves on: the prepass decodes cells, and a later source shows their shapes.
    run.until("shapes in a later preview", |r, _| {
        let src = r.last_source();
        src.generation() > first.generation()
            && src
                .top_cells()
                .first()
                .is_some_and(|&t| gather(&src, t).polygons > 0)
    });
    // The first source is the same as it was.
    assert_eq!(format!("{:?}", gather(&first, top)), before);
    assert!(first.unchanged(&deps));
    assert!(
        !run.last_source().unchanged(&deps),
        "the later source moved those cells"
    );
    drop(run);
    drop(lock);
}

#[test]
fn build_failure_keeps_preview() {
    let dir = scratch();
    let path = strict_hierarchical(dir.path(), 1 << 20);
    // A build share too small for the file's tables, and a skeleton share that is not.
    let mut b = budget();
    b.build = 64 << 10;
    let mut run = Run::open(&path, Some(&index_path_of(dir.path())), &b);
    run.until_ready();
    let DocState::Failed { message, preview } = run.doc.state().clone() else {
        panic!("the build fails: {:?}", run.doc.state());
    };
    assert!(preview, "{message}");
    assert!(!message.is_empty());
    assert!(
        run.events
            .iter()
            .any(|e| matches!(e, DocEvent::Failed(m) if *m == message))
    );
    // The preview is still there to draw.
    let src = run.last_source();
    assert!(!src.is_indexed());
    assert!(!src.top_cells().is_empty());
    // The failure is told once, and the preview goes on filling in.
    for _ in 0..3 {
        assert!(
            !run.step()
                .iter()
                .any(|e| matches!(e, DocEvent::Failed(_) | DocEvent::ChangedOnDisk))
        );
    }
    assert!(matches!(run.doc.state(), DocState::Failed { .. }));
}

#[test]
fn budget_error_names_the_budget() {
    let dir = scratch();
    let path = strict_hierarchical(dir.path(), 1 << 20);
    let mut b = budget();
    b.build = 64 << 10;
    let mut run = Run::open(&path, Some(&index_path_of(dir.path())), &b);
    run.until_ready();
    let DocState::Failed { message, .. } = run.doc.state().clone() else {
        panic!("the build fails: {:?}", run.doc.state());
    };
    assert!(
        message.contains("--memory-budget"),
        "the message names the flag: {message}"
    );
    assert!(message.contains("at least"), "{message}");
    // The figure it asks for is for the whole budget, not for the build's half.
    let wanted: u64 = message
        .rsplit("at least ")
        .next()
        .and_then(|t| t.split(' ').next())
        .and_then(|n| n.parse().ok())
        .unwrap_or_else(|| panic!("a figure in {message}"));
    assert!(wanted >= 2 * (64 << 10), "{wanted}: {message}");
}

#[test]
fn empty_and_multi_top_layouts_open() {
    let dir = scratch();

    // No cell at all.
    let mut case = cases()
        .into_iter()
        .find(|c| c.name == "boxes_layers")
        .unwrap();
    case.library.structures.clear();
    let empty = dir.path().join("empty.gds");
    fs::write(&empty, library_bytes(&case.library).unwrap()).unwrap();
    let mut run = Run::open(&empty, Some(&dir.path().join("empty.rctidx")), &budget());
    run.until_ready();
    // An index with no cells is valid, so an empty file opens.
    assert_eq!(run.doc.state(), &DocState::Ready);
    let src = run.last_source();
    assert!(src.is_indexed());
    assert!(src.top_cells().is_empty());
    assert_eq!(src.cell_count(), 0);

    // Several tops: the biggest first, by box and then by name.
    let multi = gds_case(dir.path(), "multi_top_unused");
    let mut run = Run::open(&multi, Some(&dir.path().join("multi.rctidx")), &budget());
    run.until_ready();
    assert_eq!(run.doc.state(), &DocState::Ready);
    let src = run.last_source();
    let tops = src.top_cells();
    assert!(tops.len() > 1, "{tops:?}");
    let area = |id| src.cell_bbox(id).map_or(0, |b| b.area());
    let names: Vec<String> = tops.iter().map(|&t| src.cell_name(t).unwrap()).collect();
    for w in tops.windows(2) {
        assert!(area(w[0]) >= area(w[1]), "{names:?}");
    }
    for &t in &tops {
        // A top with no geometry or no box still answers a query.
        let _ = gather(&src, t);
    }
}

#[test]
fn locked_index_shows_waiting() {
    let dir = scratch();
    let path = strict_hierarchical(dir.path(), 1 << 20);
    let idx = index_path_of(dir.path());
    let lock = IndexLock::acquire(&idx, || {}).unwrap();

    let mut run = Run::open(&path, Some(&idx), &budget());
    run.until("the wait", |r, events| {
        events
            .iter()
            .any(|e| matches!(e, DocEvent::Status(s) if s.waiting_for_lock))
            && matches!(r.doc.state(), DocState::Preview(s) if s.waiting_for_lock)
    });
    // It waits; it does not fail.
    for _ in 0..20 {
        run.step();
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(matches!(run.doc.state(), DocState::Preview(s) if s.waiting_for_lock));

    drop(lock);
    run.until_ready();
    assert_eq!(run.doc.state(), &DocState::Ready);
    // The status said the wait was over before the index came.
    let waits: Vec<bool> = run
        .events
        .iter()
        .filter_map(|e| match e {
            DocEvent::Status(s) => Some(s.waiting_for_lock),
            _ => None,
        })
        .collect();
    assert!(waits.contains(&true) && waits.contains(&false), "{waits:?}");
}

// ---------------------------------------------------------------------------------------
// Memory.
// ---------------------------------------------------------------------------------------

#[cfg(feature = "count-heap")]
#[global_allocator]
static HEAP: rectilis_heap::Heap = rectilis_heap::Heap;

/// A cold open under the smallest budget, of a strict hierarchical file whose leaf cells are 64
/// MiB, with the view on one leaf while the build runs. The counting is switched on through the
/// environment, so the test runs itself again as a child.
#[test]
fn cold_open_at_256_mib_stays_within_budget() {
    #[cfg(not(feature = "count-heap"))]
    eprintln!("skipped: needs --features count-heap");
    #[cfg(feature = "count-heap")]
    {
        if std::env::var_os("RECTILIS_COUNT_HEAP").is_some_and(|v| v == "1") {
            cold_open_at_256_mib_body();
        } else {
            let exe = std::env::current_exe().expect("test executable path");
            let out = std::process::Command::new(exe)
                .args([
                    "cold_open_at_256_mib_stays_within_budget",
                    "--exact",
                    "--nocapture",
                ])
                .env("RECTILIS_COUNT_HEAP", "1")
                .output()
                .expect("run the child test");
            let text = format!(
                "{}{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            );
            assert!(out.status.success(), "child failed: {text}");
            assert!(text.contains("1 passed"), "the child ran no test: {text}");
            print!("{text}");
        }
    }
}

#[cfg(feature = "count-heap")]
fn cold_open_at_256_mib_body() {
    let dir = scratch();
    let path = dir.path().join("leafy.oas");
    let report = generate_leafy(&path, 2, 64 << 20).unwrap();
    eprintln!("file: {report:?}");
    rectilis_heap::start_from_env();
    assert!(rectilis_heap::peak_bytes().is_some(), "counting is on");
    let budget = ViewerBudget::split_unchecked(256 << 20);
    let mut run = Run::open(&path, Some(&index_path_of(dir.path())), &budget);
    run.wait = WAIT_LARGE;

    // Zoomed onto one leaf: a flat query of it, as a view of it would make, at every step.
    let mut best = Gathered::default();
    let mut asked = 0u32;
    run.until("the build's outcome", |r, _| {
        if let Some(src) = r.sources().last().cloned()
            && !src.is_indexed()
            && let Some(leaf) = src.cell_by_name("LEAF_0")
        {
            let g = gather(&src, leaf);
            asked += 1;
            if g.polygons + g.boxes + g.densities + g.grids
                > best.polygons + best.boxes + best.densities + best.grids
            {
                best = g;
            }
        }
        matches!(r.doc.state(), DocState::Ready | DocState::Failed { .. })
    });
    let peak = rectilis_heap::peak_bytes().expect("counting");
    eprintln!(
        "outcome: {:?}; peak {peak} B of {} B; {asked} queries of the leaf; best view {best:?}",
        run.doc.state(),
        budget.total
    );
    assert!(peak <= budget.total, "peak {peak} over the budget");
    assert!(
        best.any(),
        "the preview showed nothing of the leaf: {best:?}"
    );
}
