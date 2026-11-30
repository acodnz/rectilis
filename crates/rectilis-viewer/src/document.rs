// SPDX-License-Identifier: MIT OR Apache-2.0
//! A layout being opened: a preview at once, and the index swapped in when it is built.
//!
//! [`Document::open`] returns immediately and starts two threads.
//!
//! - The *opener* looks for an index that is already fresh (a warm open goes straight to ready).
//!   Otherwise it opens a [`Skeleton`] of the file and runs its prepass on `threads` workers of
//!   its own. For strict OASIS that is the name tables, then the cells decoded smallest first,
//!   then whatever the view asks for; for GDSII the walk that finds the structures comes first.
//!   Non-strict and gzip-wrapped OASIS is never read in pieces: the opener does nothing more for
//!   it, and its preview comes only from the build's one sequential scan (below).
//! - The *builder* runs [`open_or_build_observed`] with the skeleton as the observer, so the
//!   cells, their coverage and then their tiles reach the preview as the build finds them, and
//!   the index it makes is the one it would make unobserved. A build that fails leaves the preview
//!   as it was.
//!
//! The owner of a document calls [`Document::poll`] once a frame and gets [`DocEvent`]s: a
//! [`DataSource`] when there is a newer preview (at most one a second, and only if the skeleton
//! has moved), when the index lands, status when the build moves on, and failures.
//!
//! Dropping a document cancels its threads and does not wait for them. [`Document::close`] cancels
//! them and waits [`CLOSE_DEADLINE`] for them to finish; a thread that has not finished by then
//! (gzip-wrapped files are inflated whole by the build without a look at the cancel flag, bounded
//! by an eighth of the build's share, and opening a skeleton cannot be cancelled either) is
//! detached rather than waited for, so a close is never slower than the deadline.
//!
//! A detached build ends as soon as it next looks at the cancel flag, and on the way out deletes
//! its temporary files and lets go of the lock on the index; it cannot be told apart from a
//! build in another process. The only thing it can still do is publish: a build that had passed
//! its last look at the flag renames its finished index over the index path. That index is a
//! valid one for the source it scanned, and every open checks an index against the source's
//! length, mtime and hash, so a reloaded document either finds it fresh or rebuilds (it waits
//! for the lock first, so the two never write at once). On Windows the rename fails while the new
//! document has the index mapped; the detached build then deletes its temporary file and ends.
//!
//! [`Document::reload`] closes, then opens the same path again under the next generation. It
//! cannot reach the [`DataSource`]s the owner holds: the owner drops every `Indexed` source (and
//! every preview, which keeps the skeleton open) before it calls `reload`, as Windows refuses to
//! rename an index over a file that is still mapped.
//!
//! Every [`CHECK_EVERY`] a poll compares the source's length and mtime with their values at open
//! and says [`DocEvent::ChangedOnDisk`] once. A source that cannot be looked at (deleted for a
//! moment, say) is not a change.
use std::cell::Cell;
use std::fmt::Write as _;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime};

use rectilis_index::build::{Phase, Progress};
use rectilis_index::model::CancelFlag;
use rectilis_index::observe::{BuildObserver, CellName, ScannedCell, WrittenTiles};
use rectilis_index::qcache::QueryCache;
use rectilis_index::skeleton::{PrepassProgress, Skeleton, SkeletonKind, SkeletonOptions};
use rectilis_index::store::{check_open, locate};
use rectilis_index::{Index, IndexError, IndexOptions, open_or_build_observed};

use rectilis_geom::Rect;
use rectilis_index::model::LayerKey;

use crate::budget::ViewerBudget;
use crate::source::DataSource;

/// New previews are handed out no more often than this.
pub const PREVIEW_EVERY: Duration = Duration::from_secs(1);

/// How often a poll looks at the source on disk.
pub const CHECK_EVERY: Duration = Duration::from_secs(2);

/// How long a close waits for its threads before it lets them go.
pub const CLOSE_DEADLINE: Duration = Duration::from_millis(1500);

/// What the status line says about a file whose cells only the build can find.
pub const NOT_STRICT_NOTICE: &str =
    "this file is not strict; \"rectilis rewrite --strict\" makes the next open fast";

/// Where the build is.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BuildStatus {
    /// The phase of the build, once it has started one.
    pub phase: Option<Phase>,
    /// How much of the phase is done, in whatever it counts.
    pub done: u64,
    /// How much there is, or 0 where the phase cannot say yet.
    pub total: u64,
    /// Another process holds the lock on the index: this build starts when it lets go.
    pub waiting_for_lock: bool,
    /// How far the prepass of the skeleton has got (strict OASIS and GDSII).
    pub prepass: Option<PrepassProgress>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
/// What an open document is doing.
pub enum DocState {
    /// Nothing to show yet.
    Opening,
    /// A preview, or at least a build in progress.
    Preview(BuildStatus),
    /// The index is built and in use.
    Ready,
    /// The build failed. `preview` says whether there is still a preview to draw.
    Failed {
        /// What went wrong.
        message: String,
        /// Whether there is still a preview to draw.
        preview: bool,
    },
}

#[derive(Clone, Debug)]
/// What a document tells the window, as it opens and builds.
pub enum DocEvent {
    /// A source to draw from, newer than every one before it.
    Source(DataSource),
    /// How far the build has got.
    Status(BuildStatus),
    /// The build failed with this message.
    Failed(String),
    /// The file on disk is not the one that was opened: its length or mtime has changed. Said
    /// once for a document; a reload starts over.
    ChangedOnDisk,
}

/// What the threads tell the document.
enum Msg {
    Skeleton(Arc<Skeleton>),
    /// The skeleton could not be opened (see `Document::preview_error`); the build goes on.
    SkeletonFailed,
    Indexed(Arc<Index>),
    Failed(String),
}

/// What the opener tells the builder.
enum Decision {
    /// A fresh index was found: there is nothing to build.
    Warm,
    /// Build, telling the skeleton (when it opened) what the scan finds.
    Cold(Option<Arc<Skeleton>>),
}

#[derive(Default)]
struct Shared {
    status: Mutex<BuildStatus>,
    /// Why the preview is not there, when the skeleton could not be opened.
    preview_error: Mutex<Option<String>>,
}

impl Shared {
    fn set_preview_error(&self, message: String) {
        *self
            .preview_error
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(message);
    }

    fn update(&self, f: impl FnOnce(&mut BuildStatus)) {
        f(&mut self.status.lock().unwrap_or_else(PoisonError::into_inner));
    }
}

/// A layout, opened for viewing.
pub struct Document {
    rx: Receiver<Msg>,
    shared: Arc<Shared>,
    budget: ViewerBudget,
    build_cancel: CancelFlag,
    prepass_cancel: CancelFlag,
    /// The opener and the builder. Kept so that a close can wait for them.
    threads: Vec<JoinHandle<()>>,
    /// What a reload opens again.
    path: PathBuf,
    over: Option<PathBuf>,
    workers: usize,
    /// The source's length and mtime at open, and when they were last looked at.
    stamp: Option<Stamp>,
    last_check: Instant,
    changed_told: bool,
    state: DocState,
    skeleton: Option<Arc<Skeleton>>,
    kind: Option<SkeletonKind>,
    next_generation: u64,
    /// The skeleton's generation and the time of the last preview handed out.
    last_preview: Option<(u64, Instant)>,
    last_status: BuildStatus,
}

/// The length and mtime of the source.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Stamp {
    len: u64,
    modified: Option<SystemTime>,
}

fn stamp_of(path: &Path) -> Option<Stamp> {
    let m = std::fs::metadata(path).ok()?;
    Some(Stamp {
        len: m.len(),
        modified: m.modified().ok(),
    })
}

/// Waits for `handles` to finish for up to `deadline`, joining those that do. The rest are
/// dropped, which detaches them. True if none was left.
fn join_within(handles: Vec<JoinHandle<()>>, deadline: Duration) -> bool {
    let end = Instant::now() + deadline;
    let mut pending = handles;
    loop {
        let (done, rest): (Vec<_>, Vec<_>) = pending.into_iter().partition(JoinHandle::is_finished);
        for h in done {
            let _ = h.join();
        }
        if rest.is_empty() {
            return true;
        }
        if Instant::now() >= end {
            return false;
        }
        pending = rest;
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// The opener's way to tell the builder, which also remembers that it has.
struct Decider<'a> {
    tx: &'a Sender<Decision>,
    sent: Cell<bool>,
}

impl Decider<'_> {
    fn send(&self, d: Decision) {
        self.sent.set(true);
        let _ = self.tx.send(d);
    }
}

/// A thread's stack, for the walks of the skeleton and the build's own recursion.
const STACK: usize = 8 << 20;

impl Document {
    /// Starts opening `path`. `index_override` names the index file to use instead of the
    /// default place for one. `threads` is the number of workers of the prepass and of the build.
    pub fn open(
        path: &Path,
        index_override: Option<&Path>,
        budget: &ViewerBudget,
        threads: usize,
    ) -> Document {
        Self::start(path, index_override, budget, threads, 1)
    }

    fn start(
        path: &Path,
        index_override: Option<&Path>,
        budget: &ViewerBudget,
        threads: usize,
        next_generation: u64,
    ) -> Document {
        let (tx, rx) = mpsc::channel();
        let (decide_tx, decide_rx) = mpsc::channel::<Decision>();
        let shared = Arc::new(Shared::default());
        let build_cancel = CancelFlag::new();
        let prepass_cancel = CancelFlag::new();
        let workers = threads.max(1);
        let threads = workers;
        let source = path.to_path_buf();
        let over = index_override.map(Path::to_path_buf);
        let stamp = stamp_of(path);
        let failure_tx = tx.clone();

        let opener = {
            let (tx, shared, cancel) = (tx.clone(), shared.clone(), prepass_cancel.clone());
            let (source, over, budget) = (source.clone(), over.clone(), *budget);
            std::thread::Builder::new()
                .name("rectilis-open".into())
                .stack_size(STACK)
                .spawn(move || {
                    let decider = Decider {
                        tx: &decide_tx,
                        sent: Cell::new(false),
                    };
                    let run = catch_unwind(AssertUnwindSafe(|| {
                        open_thread(
                            &source, over, &budget, threads, &tx, &decider, &shared, &cancel,
                        );
                    }));
                    if run.is_err() {
                        // The preview is what is lost; the build is not.
                        shared.set_preview_error("the preview stopped unexpectedly".to_string());
                        if !decider.sent.get() {
                            let _ = tx.send(Msg::SkeletonFailed);
                            decider.send(Decision::Cold(None));
                        }
                    }
                })
        };
        let builder = {
            let (tx, shared, cancel) = (tx, shared.clone(), build_cancel.clone());
            let budget = *budget;
            std::thread::Builder::new()
                .name("rectilis-build".into())
                .stack_size(STACK)
                .spawn(move || {
                    // A closed channel means the opener stopped without deciding.
                    let Ok(Decision::Cold(skeleton)) = decide_rx.recv() else {
                        return;
                    };
                    // The opener can be slow to decide, and the document closed meanwhile.
                    if cancel.is_cancelled() {
                        return;
                    }
                    let run = catch_unwind(AssertUnwindSafe(|| {
                        build_thread(
                            &source, over, &budget, threads, skeleton, &tx, &shared, cancel,
                        );
                    }));
                    if run.is_err() {
                        let _ = tx.send(Msg::Failed(
                            "building the index stopped unexpectedly".to_string(),
                        ));
                    }
                })
        };
        if opener.is_err() || builder.is_err() {
            // The one that did start has nothing to do; the first poll tells the owner.
            build_cancel.cancel();
            prepass_cancel.cancel();
            let _ = failure_tx.send(Msg::Failed(
                "could not start the threads that open the layout".to_string(),
            ));
        }
        Document {
            rx,
            shared,
            budget: *budget,
            build_cancel,
            prepass_cancel,
            threads: [opener, builder].into_iter().flatten().collect(),
            path: path.to_path_buf(),
            over: index_override.map(Path::to_path_buf),
            workers,
            stamp,
            last_check: Instant::now(),
            changed_told: false,
            state: DocState::Opening,
            skeleton: None,
            kind: None,
            next_generation,
            last_preview: None,
            last_status: BuildStatus::default(),
        }
    }

    /// Cancels the build, the prepass and the wait for the lock, and waits up to
    /// [`CLOSE_DEADLINE`] for them to end. A thread that has not ended by then is detached (see
    /// the module notes). True if every thread had ended.
    pub fn close(mut self) -> bool {
        self.shutdown()
    }

    /// Closes, then opens the same file again. Sources made before are not the document's to
    /// take back: the owner drops them first (see the module notes). The next source takes the
    /// generation after the last one handed out, so a cache keyed by generation cannot confuse
    /// the two openings. Returns whether the old threads had all ended.
    pub fn reload(&mut self) -> bool {
        let joined = self.shutdown();
        let fresh = Self::start(
            &self.path,
            self.over.as_deref(),
            &self.budget,
            self.workers,
            self.next_generation,
        );
        // The old document is dropped here: its flags are cancelled already.
        *self = fresh;
        joined
    }

    fn shutdown(&mut self) -> bool {
        self.build_cancel.cancel();
        self.prepass_cancel.cancel();
        // Anything the threads have sent (an index among it) is let go of now.
        self.rx = mpsc::channel().1;
        self.skeleton = None;
        self.last_preview = None;
        join_within(std::mem::take(&mut self.threads), CLOSE_DEADLINE)
    }

    /// What the document is doing.
    pub fn state(&self) -> &DocState {
        &self.state
    }

    /// What the file allows a preview to know of it. `None` before the skeleton is open, and for
    /// a layout whose index was already built.
    pub fn kind(&self) -> Option<SkeletonKind> {
        self.kind
    }

    /// A line for the status bar about the file, if there is one to say: only the build can find
    /// the cells of a file that is not strict, which is slower to open every time.
    pub fn notice(&self) -> Option<&'static str> {
        (self.kind == Some(SkeletonKind::Sequential) && self.state != DocState::Ready)
            .then_some(NOT_STRICT_NOTICE)
    }

    /// Why there is no preview, when the skeleton could not be opened (the build goes on).
    pub fn preview_error(&self) -> Option<String> {
        self.shared
            .preview_error
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// [`poll_at`](Self::poll_at) with the time now.
    pub fn poll(&mut self) -> Vec<DocEvent> {
        self.poll_at(Instant::now())
    }

    /// What has happened since the last poll, with `now` as the time (a test passes its own, to
    /// see the rate limit without waiting).
    ///
    /// Each source takes the next generation, starting at 1. The first preview comes as soon as
    /// the skeleton is open; after that a new one comes only when the skeleton has changed and
    /// at least [`PREVIEW_EVERY`] has passed since the last. When the index lands the source is
    /// the index and no preview follows.
    pub fn poll_at(&mut self, now: Instant) -> Vec<DocEvent> {
        let mut events = Vec::new();
        let mut opened = false;
        let mut indexed = None;
        let mut failed = None;
        while let Ok(msg) = self.rx.try_recv() {
            match msg {
                Msg::Skeleton(sk) => {
                    self.kind = Some(sk.kind());
                    self.skeleton = Some(sk);
                    opened = true;
                }
                Msg::SkeletonFailed => opened = true,
                Msg::Indexed(index) => indexed = Some(index),
                Msg::Failed(message) => failed = Some(message),
            }
        }
        if opened && self.state == DocState::Opening {
            self.state = DocState::Preview(self.last_status.clone());
        }

        let status = self
            .shared
            .status
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        if status != self.last_status {
            self.last_status = status.clone();
            if let DocState::Preview(s) = &mut self.state {
                *s = status.clone();
            }
            events.push(DocEvent::Status(status));
        }

        if !self.changed_told && now.saturating_duration_since(self.last_check) >= CHECK_EVERY {
            self.last_check = now;
            if let (Some(was), Some(is)) = (self.stamp, stamp_of(&self.path))
                && was != is
            {
                self.changed_told = true;
                events.push(DocEvent::ChangedOnDisk);
            }
        }

        if let Some(index) = indexed {
            // The preview has done its job: let the prepass go and the skeleton with it.
            self.prepass_cancel.cancel();
            self.skeleton = None;
            let generation = self.take_generation();
            events.push(DocEvent::Source(DataSource::Indexed {
                index,
                cache: Arc::new(QueryCache::new(self.budget.query_cache)),
                generation,
            }));
            self.state = DocState::Ready;
            return events;
        }

        if let Some(source) = self.next_preview(now) {
            events.push(DocEvent::Source(source));
        }
        if let Some(message) = failed
            && self.state != DocState::Ready
        {
            self.state = DocState::Failed {
                message: message.clone(),
                preview: self.skeleton.is_some(),
            };
            events.push(DocEvent::Failed(message));
        }
        events
    }

    fn take_generation(&mut self) -> u64 {
        let g = self.next_generation;
        self.next_generation += 1;
        g
    }

    /// A preview of the skeleton as it is now, if it is time for one.
    fn next_preview(&mut self, now: Instant) -> Option<DataSource> {
        let skeleton = self.skeleton.clone()?;
        if matches!(self.state, DocState::Ready) {
            return None;
        }
        let moved = skeleton.generation();
        let due = match self.last_preview {
            None => true,
            Some((seen, at)) => moved != seen && now.saturating_duration_since(at) >= PREVIEW_EVERY,
        };
        if !due {
            return None;
        }
        self.last_preview = Some((moved, now));
        // The snapshot is taken after the generation is read: if the skeleton moves in between,
        // the next preview is the one that catches up.
        let snapshot = skeleton.snapshot();
        let generation = self.take_generation();
        Some(DataSource::Preview {
            snapshot,
            skeleton,
            generation,
        })
    }
}

impl Drop for Document {
    fn drop(&mut self) {
        self.build_cancel.cancel();
        self.prepass_cancel.cancel();
    }
}

// ---------------------------------------------------------------------------------------
// The threads.
// ---------------------------------------------------------------------------------------

/// "a 32nd", "an 8th": the fraction `1 / n` in words.
fn fraction(n: u64) -> String {
    let suffix = match (n % 10, n % 100) {
        (_, 11..=13) => "th",
        (1, _) => "st",
        (2, _) => "nd",
        (3, _) => "rd",
        _ => "th",
    };
    let article = if n.to_string().starts_with('8') || n == 11 || n == 18 {
        "an"
    } else {
        "a"
    };
    format!("{article} {n}{suffix}")
}

/// What `e` means in terms of `--memory-budget` when it came from a part of the viewer given
/// `share` bytes of the `total` budget: the index build has half, the skeleton a 16th, and the
/// tile queries are sized from the whole. The flag's value to use is worked out from the share.
pub fn explain_error(e: &IndexError, share: u64, total: u64) -> String {
    let scaled = |bytes: u64| {
        let wanted = u128::from(bytes) * u128::from(total) / u128::from(share.max(1));
        u64::try_from(wanted).unwrap_or(u64::MAX)
    };
    match e {
        IndexError::TablesOverBudget {
            what,
            more_than,
            need,
            limit,
            suggested,
            ..
        } => {
            let mut s = format!(
                "the {what} need {}{need} bytes, over the {limit} bytes that --memory-budget \
                 {total} allows for them",
                if *more_than { "more than " } else { "" }
            );
            let _ = write!(
                s,
                "; use --memory-budget of at least {} bytes",
                scaled(*suggested)
            );
            s
        }
        IndexError::HeldOverBudget { need, ceiling } => {
            // A 16th of the share is allowed, between 64 MiB and 512 MiB.
            let part = fraction(16u64.saturating_mul(total) / share.max(1));
            let head = format!(
                "walking this layout holds up to {need} bytes of instance blocks at once, over \
                 the {ceiling} bytes that --memory-budget {total} allows ({part} of it, between \
                 64 MiB and 512 MiB)"
            );
            if *need > 512 << 20 {
                format!("{head}; no --memory-budget allows more than 512 MiB of them")
            } else {
                format!(
                    "{head}; use --memory-budget of at least {} bytes",
                    scaled(need.saturating_mul(16))
                )
            }
        }
        IndexError::BudgetExceeded { what } => format!(
            "the {what} need more memory than --memory-budget {total} allows them; raise \
             --memory-budget"
        ),
        _ => e.to_string(),
    }
}

fn skeleton_options(budget: &ViewerBudget, threads: usize) -> SkeletonOptions {
    let defaults = SkeletonOptions::default();
    SkeletonOptions {
        memory_budget: budget.skeleton,
        threads,
        // A quarter of the share for queries is what the one decode on demand may take at its
        // peak, and the cell it decodes is no bigger than the whole share.
        on_demand_bytes: defaults.on_demand_bytes.min(budget.queries),
        on_demand_peak: budget.queries / 4,
        ..defaults
    }
}

#[allow(clippy::too_many_arguments)]
fn open_thread(
    source: &Path,
    over: Option<PathBuf>,
    budget: &ViewerBudget,
    threads: usize,
    tx: &Sender<Msg>,
    decide: &Decider<'_>,
    shared: &Shared,
    cancel: &CancelFlag,
) {
    // An index that is fresh already: nothing to build and nothing to preview.
    let warm = locate(source, over.as_deref())
        .map(|(path, found)| found.or_else(|| check_open(&path, source).1));
    match warm {
        Ok(Some(index)) => {
            decide.send(Decision::Warm);
            let _ = tx.send(Msg::Indexed(Arc::new(index)));
            return;
        }
        Ok(None) => {}
        Err(e) => {
            let _ = tx.send(Msg::Failed(format!(
                "cannot look for an index of {}: {e}",
                source.display()
            )));
            return;
        }
    }
    let opened = Skeleton::open(source, &skeleton_options(budget, threads));
    let skeleton = match opened {
        Ok(sk) => Some(Arc::new(sk)),
        Err(e) => {
            let message = explain_error(&e, budget.skeleton, budget.total);
            shared.set_preview_error(message);
            let _ = tx.send(Msg::SkeletonFailed);
            None
        }
    };
    // The skeleton is announced before the builder starts, so that a build that fails at once is
    // reported after the preview it leaves behind, not before.
    if let Some(sk) = &skeleton {
        let _ = tx.send(Msg::Skeleton(sk.clone()));
    }
    // The builder starts as soon as the skeleton is there to watch it.
    decide.send(Decision::Cold(skeleton.clone()));
    let Some(skeleton) = skeleton else { return };
    let prepass = skeleton.prepass(cancel, &mut |p| {
        shared.update(|s| s.prepass = Some(p));
    });
    if let Err(e) = prepass {
        // The preview is what the build and the views make of it: say why it is short.
        shared.set_preview_error(explain_error(&e, budget.skeleton, budget.total));
    }
}

/// Forwards what the build finds to the skeleton, and says when it waits for a lock.
struct Watch<'a> {
    skeleton: Option<&'a Skeleton>,
    shared: &'a Shared,
}

impl BuildObserver for Watch<'_> {
    fn waiting_for_lock(&self, waiting: bool) {
        self.shared.update(|s| s.waiting_for_lock = waiting);
        if let Some(sk) = self.skeleton {
            sk.waiting_for_lock(waiting);
        }
    }

    fn cell(&self, cell: &ScannedCell<'_>) {
        if let Some(sk) = self.skeleton {
            sk.cell(cell);
        }
    }

    fn names(&self, cells: &[(String, u64)]) {
        if let Some(sk) = self.skeleton {
            sk.names(cells);
        }
    }

    fn wants_progressive(&self) -> bool {
        self.skeleton.is_some_and(BuildObserver::wants_progressive)
    }

    fn shape_boxes(&self, cell: &CellName, reached: u64, boxes: &[(LayerKey, Rect)]) {
        if let Some(sk) = self.skeleton {
            sk.shape_boxes(cell, reached, boxes);
        }
    }

    fn tiles_written(&self, cell: &str, tiles: &WrittenTiles<'_>) {
        if let Some(sk) = self.skeleton {
            sk.tiles_written(cell, tiles);
        }
    }

    fn publishing(&self) {
        if let Some(sk) = self.skeleton {
            sk.publishing();
        }
    }

    fn observes_cells(&self) -> bool {
        self.skeleton.is_some_and(BuildObserver::observes_cells)
    }
}

#[allow(clippy::too_many_arguments)]
fn build_thread(
    source: &Path,
    over: Option<PathBuf>,
    budget: &ViewerBudget,
    threads: usize,
    skeleton: Option<Arc<Skeleton>>,
    tx: &Sender<Msg>,
    shared: &Shared,
    cancel: CancelFlag,
) {
    let options = IndexOptions {
        memory_budget: budget.build,
        threads,
        cancel: Some(cancel),
        ..IndexOptions::default()
    };
    let watch = Watch {
        skeleton: skeleton.as_deref(),
        shared,
    };
    let mut progress = |p: Progress| {
        shared.update(|s| {
            s.phase = Some(p.phase);
            s.done = p.done;
            s.total = p.total;
        });
    };
    match open_or_build_observed(source, over.as_deref(), &options, &mut progress, &watch) {
        Ok((index, _report)) => {
            let _ = tx.send(Msg::Indexed(Arc::new(index)));
        }
        // The document was closed: nobody is listening.
        Err(IndexError::Cancelled) => {}
        Err(e) => {
            let _ = tx.send(Msg::Failed(explain_error(&e, budget.build, budget.total)));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_thread_that_will_not_end_is_detached_at_the_deadline() {
        let (release, wait) = mpsc::channel::<()>();
        let stuck = std::thread::spawn(move || {
            let _ = wait.recv();
        });
        let ended = std::thread::spawn(|| {});
        let started = Instant::now();
        assert!(!join_within(vec![ended, stuck], Duration::from_millis(100)));
        assert!(started.elapsed() < Duration::from_secs(2));
        // Let it go, so the test leaves nothing behind.
        let _ = release.send(());
    }

    #[test]
    fn threads_that_end_are_joined() {
        let threads = (0..3).map(|_| std::thread::spawn(|| {})).collect();
        assert!(join_within(threads, Duration::from_secs(10)));
    }
}
