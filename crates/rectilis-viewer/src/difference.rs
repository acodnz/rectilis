// SPDX-License-Identifier: MIT OR Apache-2.0
//! The difference of the two layouts open in the window, over the window on screen.
//!
//! Computed on a thread of its own by the engine's walk of a window's difference
//! ([`window_pieces`], which `rectilis render --view` draws by too), cut into pieces as
//! `rectilis diff --findings` cuts them, so a piece on screen is the piece that file holds. A new window
//! cancels the comparison of the one before. The walk is bounded by the bytes of geometry it may
//! read, which is charged to the queries share while it runs: a window holding more than that is
//! answered [`DifferenceState::TooLarge`] and nothing is drawn for it, since a difference of part
//! of the window drawn as the whole cannot be told from the truth.
use std::sync::Arc;
use std::sync::mpsc::{Receiver, RecvTimeoutError, TryRecvError, channel};
use std::thread;
use std::time::Duration;

use rectilis_geom::Rect;
use rectilis_index::diff::{DiffError, Side};
use rectilis_index::findings::{DifferencePiece, WindowError, window_pieces};
use rectilis_index::model::{CancelFlag, CellId};
use rectilis_index::query::LayerFilter;
use rectilis_index::{Index, IndexError};

use crate::scheduler::Reserver;

/// One side of a comparison: an index and the cell compared in it.
#[derive(Clone)]
pub struct Layout {
    /// The index.
    pub index: Arc<Index>,
    /// The cell compared.
    pub top: CellId,
    /// The generation of the source the index came with, so a new index is a new comparison.
    pub generation: u64,
}

/// The difference over one window.
#[derive(Clone, Debug)]
pub struct Compared {
    /// The window compared.
    pub window: Rect,
    /// One piece per connected part per layer per side, as `rectilis diff --findings` writes
    /// them.
    pub pieces: Vec<DifferencePiece>,
    /// Whether every layer was compared exactly: nothing refused, nothing rounded.
    pub complete: bool,
    /// Layers the boolean engine could not take, one per side and layer.
    pub refused: usize,
    /// Cells whose placement could not be put on the grid, one per side and cell.
    pub rounded: usize,
}

/// Where the comparison of the window is.
#[derive(Clone, Debug)]
pub enum DifferenceState {
    /// Nothing asked: there is no second layout, or one of the two indexes is not built yet.
    Idle,
    /// The window is being compared.
    Comparing(Rect),
    /// The window was compared.
    Done(Compared),
    /// The window holds more geometry than the comparison may read, which is the bound in bytes.
    TooLarge {
        /// The window that was too large.
        window: Rect,
        /// The bytes of geometry the comparison may read.
        bound: u64,
    },
    /// The comparison could not be made.
    Failed(String),
}

type Answer = Result<Compared, DifferenceState>;

/// What a comparison is known by: the window, and the source generation and cell of each side.
type Asked = (Rect, (u64, CellId), (u64, CellId));

struct Running {
    cancel: CancelFlag,
    answer: Receiver<Answer>,
}

/// The comparison of the window on screen, and the last answer.
pub struct Difference {
    state: DifferenceState,
    running: Option<Running>,
    /// What was last asked.
    asked: Option<Asked>,
    /// The last window answered in full, kept on screen while the next is compared.
    shown: Option<Compared>,
}

impl Default for Difference {
    fn default() -> Difference {
        Difference {
            state: DifferenceState::Idle,
            running: None,
            asked: None,
            shown: None,
        }
    }
}

impl Difference {
    /// Compares `window` of `first` against `second`, reading at most `bound` bytes of geometry,
    /// charged to `reserver` while it runs. Nothing is done when that is what was last asked;
    /// otherwise the comparison under way is cancelled. Never waits.
    pub fn ask(
        &mut self,
        first: &Layout,
        second: &Layout,
        window: Rect,
        bound: u64,
        reserver: Option<Reserver>,
    ) {
        let key = (
            window,
            (first.generation, first.top),
            (second.generation, second.top),
        );
        if self.asked == Some(key) {
            return;
        }
        self.cancel();
        self.asked = Some(key);
        if window.width() == 0 || window.height() == 0 {
            self.state = DifferenceState::Idle;
            return;
        }
        let (a, b) = (first.clone(), second.clone());
        let cancel = CancelFlag::new();
        let (tx, answer) = channel();
        let flag = cancel.clone();
        let spawned = thread::Builder::new()
            .name("rectilis-difference".to_string())
            .spawn(move || {
                let reserved = reserver.map(|r| r.reserve(bound));
                let result = compare(&a, &b, window, bound, &flag);
                drop((a, b, reserved));
                let _ = tx.send(result);
            });
        match spawned {
            Ok(_) => {
                self.running = Some(Running { cancel, answer });
                self.state = DifferenceState::Comparing(window);
            }
            Err(e) => self.state = DifferenceState::Failed(format!("cannot compare: {e}")),
        }
    }

    /// Takes the answer of the comparison under way once it has come; whether one came.
    pub fn poll(&mut self) -> bool {
        let Some(r) = self.running.as_ref() else {
            return false;
        };
        let answer = match r.answer.try_recv() {
            Ok(answer) => answer,
            Err(TryRecvError::Empty) => return false,
            Err(TryRecvError::Disconnected) => Err(DifferenceState::Failed(
                "the comparison ended without an answer".to_string(),
            )),
        };
        self.running = None;
        match answer {
            Ok(done) => {
                self.shown = Some(done.clone());
                self.state = DifferenceState::Done(done);
            }
            Err(state) => {
                // A difference of another window is not drawn over one that could not be
                // compared.
                self.shown = None;
                self.state = state;
            }
        }
        true
    }

    /// Where the comparison is.
    pub fn state(&self) -> &DifferenceState {
        &self.state
    }

    /// The pieces to draw: those of the last window answered in full, while it or the window
    /// after it is on screen.
    pub fn shown(&self) -> Option<&Compared> {
        self.shown.as_ref()
    }

    /// Whether a comparison is under way.
    pub fn comparing(&self) -> bool {
        self.running.is_some()
    }

    /// Cancels the comparison under way and forgets every answer. Never waits.
    pub fn clear(&mut self) {
        self.cancel();
        self.asked = None;
        self.shown = None;
        self.state = DifferenceState::Idle;
    }

    /// As [`clear`](Self::clear), with `why` the two cannot be compared as the answer.
    pub fn refuse(&mut self, why: String) {
        self.clear();
        self.state = DifferenceState::Failed(why);
    }

    /// As [`clear`](Self::clear), waiting up to `limit` for the comparison under way to let go of
    /// its indexes; whether it did.
    pub fn release(&mut self, limit: Duration) -> bool {
        self.asked = None;
        self.shown = None;
        self.state = DifferenceState::Idle;
        let Some(r) = self.running.take() else {
            return true;
        };
        r.cancel.cancel();
        !matches!(r.answer.recv_timeout(limit), Err(RecvTimeoutError::Timeout))
    }

    fn cancel(&mut self) {
        if let Some(r) = self.running.take() {
            r.cancel.cancel();
        }
    }
}

/// The difference over `window`, cut into pieces, within `bound` bytes of geometry read.
fn compare(a: &Layout, b: &Layout, window: Rect, bound: u64, cancel: &CancelFlag) -> Answer {
    let first = Side {
        index: &a.index,
        top: a.top,
    };
    let second = Side {
        index: &b.index,
        top: b.top,
    };
    let (pieces, summary) = window_pieces(
        &first,
        &second,
        window,
        &LayerFilter::All,
        Some(bound),
        Some(cancel),
        thread::available_parallelism().map_or(1, usize::from),
    )
    .map_err(|e| match e {
        WindowError::Walk(DiffError::Query(IndexError::BudgetExceeded { .. })) => {
            DifferenceState::TooLarge { window, bound }
        }
        WindowError::Walk(DiffError::Query(IndexError::Cancelled)) => DifferenceState::Idle,
        e => DifferenceState::Failed(e.to_string()),
    })?;
    Ok(Compared {
        window,
        pieces,
        complete: summary.is_complete(),
        refused: summary.refused().len(),
        rounded: summary.rounded().len(),
    })
}
