// SPDX-License-Identifier: MIT OR Apache-2.0
//! What the build's tables may hold: the per-cell records, the names and the label strings that
//! stay in memory from the scan to the end of the build. They are charged here as they are made,
//! so that a layout that does not fit the memory budget is refused with the figure it needs, and
//! not found out by running the machine out of memory.
//!
//! The charges are estimates (`CELL_BYTES`, `string_bytes`), checked against the footprint of
//! builds of layouts of very many cells and labels (see `tests/many_cells.rs`). What is not
//! charged is listed in the README: allocator retention, the bookkeeping of the mapped source,
//! the encoder and reader buffers of each thread and the spill block a reader holds.
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};

use crate::error::IndexError;
use crate::format::CellRecord;
use crate::model::CancelFlag;
use crate::source::{table_limit, tables_over_budget, tables_past_limit};

use super::scan::CellScan;

type Result<T> = std::result::Result<T, IndexError>;

/// What each defined cell holds for the whole build, apart from what depends on its name or its
/// contents: the scan record, the cell record, the hierarchy's vectors and the name interner's
/// entry.
pub(super) const CELL_BYTES: u64 = (size_of::<CellScan>() + size_of::<CellRecord>()) as u64 + 256;

/// What a cell's layer counts hold: a node of the map (11 entries in about 500 bytes, so the
/// first entry of a cell costs the whole node), taken as half full for the cells with more.
pub(super) fn counts_bytes(entries: usize) -> u64 {
    512 * (entries as u64).div_ceil(6)
}

/// What a name or a label of `len` bytes holds: the string in the scan, again in the hierarchy
/// or the label list, and in the interner with its hash entry.
pub(super) fn string_bytes(len: usize) -> u64 {
    3 * len as u64 + 96
}

/// What a distinct label number holds while its cell is scanned (the set) and afterwards (the
/// list).
pub(super) const NUMBER_SET_BYTES: u64 = 40;
pub(super) const NUMBER_BYTES: u64 = 8;

/// The label sets of the cells being scanned, which each worker holds while its cell is scanned
/// and, for a cell that will not be tiled, drops at its end. Workers whose sets would not fit
/// beside the tables wait for the lowest-numbered chunk in flight, which never waits, so that the
/// scan always goes on; whether a build is refused does not depend on how many workers there
/// are (see [`TableBudget::check_transient`]).
#[derive(Default)]
struct Gate {
    state: Mutex<GateState>,
    changed: Condvar,
}

#[derive(Default)]
struct GateState {
    /// Chunks in flight and the label bytes each holds.
    active: BTreeMap<u32, u64>,
    total: u64,
}

pub(super) struct TableBudget {
    limit: u64,
    memory_budget: u64,
    /// The kept charges.
    used: AtomicU64,
    peak: AtomicU64,
    gate: Arc<Gate>,
    /// The build's cancel flag; a waiter at the gate gives up when it is set.
    cancel: Option<CancelFlag>,
    /// What the flag calls when it is cancelled, to wake the waiters (the flag holds it weakly).
    _wake: Option<Arc<dyn Fn() + Send + Sync>>,
    /// The biggest label set any cell that stayed untiled held while it was scanned.
    max_transient: AtomicU64,
}

/// A chunk in flight; dropping it lets the others know and gives back what it still holds.
pub(super) struct ChunkGuard<'a> {
    budget: &'a TableBudget,
    chunk: u32,
}

impl Drop for ChunkGuard<'_> {
    fn drop(&mut self) {
        let mut st = self.budget.lock();
        if let Some(held) = st.active.remove(&self.chunk) {
            st.total = st.total.saturating_sub(held);
        }
        self.budget.gate.changed.notify_all();
    }
}

impl ChunkGuard<'_> {
    /// Takes `n` more bytes of label set for the cell being scanned. A chunk that is not the
    /// lowest in flight waits until it fits beside the kept charges and the other sets. The
    /// lowest does not wait; it is refused only when the kept charges and its own set alone pass
    /// the limit, which would refuse the build whatever the schedule.
    pub fn grow(&self, n: u64) -> Result<()> {
        let b = self.budget;
        let mut st = b.lock();
        loop {
            let kept = b.used();
            let mine = st.active.get(&self.chunk).copied().unwrap_or(0);
            if b.cancel.as_ref().is_some_and(CancelFlag::is_cancelled) {
                return Err(IndexError::Cancelled);
            }
            if st.active.keys().next() == Some(&self.chunk) {
                if kept.saturating_add(mine).saturating_add(n) > b.limit {
                    return Err(tables_past_limit("label strings", b.limit, b.memory_budget));
                }
                break;
            }
            if kept.saturating_add(st.total).saturating_add(n) <= b.limit {
                break;
            }
            st = b
                .gate
                .changed
                .wait(st)
                .unwrap_or_else(|poisoned| poisoned.into_inner());
        }
        *st.active.entry(self.chunk).or_default() += n;
        st.total += n;
        b.peak
            .fetch_max(b.used().saturating_add(st.total), Ordering::Relaxed);
        Ok(())
    }

    /// Gives back `n` bytes of the label set; `untiled_peak` is the biggest the cell's set got
    /// when the cell is not tiled (a tiled cell's strings are kept and charged as such).
    pub fn release(&self, n: u64, untiled_peak: Option<u64>) {
        let b = self.budget;
        if let Some(p) = untiled_peak {
            b.max_transient.fetch_max(p, Ordering::Relaxed);
        }
        let mut st = b.lock();
        if let Some(held) = st.active.get_mut(&self.chunk) {
            *held = held.saturating_sub(n);
        }
        st.total = st.total.saturating_sub(n);
        b.gate.changed.notify_all();
    }
}

impl TableBudget {
    pub fn new(memory_budget: u64, cancel: Option<CancelFlag>) -> TableBudget {
        let gate = Arc::new(Gate::default());
        // The flag is set before the hook runs, and a waiter looks at it holding the lock it
        // waits on, so taking that lock before notifying means no waiter misses the wake-up.
        let wake: Option<Arc<dyn Fn() + Send + Sync>> = cancel.as_ref().map(|flag| {
            let gate = gate.clone();
            let hook: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
                let _held = gate
                    .state
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                gate.changed.notify_all();
            });
            flag.on_cancel(&hook);
            hook
        });
        TableBudget {
            limit: table_limit(memory_budget),
            memory_budget,
            used: AtomicU64::new(0),
            peak: AtomicU64::new(0),
            gate,
            cancel,
            _wake: wake,
            max_transient: AtomicU64::new(0),
        }
    }

    fn lock(&self) -> MutexGuard<'_, GateState> {
        self.gate
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Registers chunk `chunk` as being scanned.
    pub fn enter(&self, chunk: u32) -> ChunkGuard<'_> {
        self.lock().active.insert(chunk, 0);
        ChunkGuard {
            budget: self,
            chunk,
        }
    }

    /// Adds `n` bytes of `what` to the kept charges. Over the limit is a refusal that says the
    /// need is more than the limit: the charges still to come are not known.
    pub fn charge(&self, n: u64, what: &'static str) -> Result<()> {
        let now = self.used.fetch_add(n, Ordering::Relaxed).saturating_add(n);
        self.peak.fetch_max(now, Ordering::Relaxed);
        if now > self.limit {
            return Err(tables_past_limit(what, self.limit, self.memory_budget));
        }
        Ok(())
    }

    /// As [`charge`](Self::charge), for the whole of a table whose size is known before it is
    /// built: the refusal names the figure it needs.
    pub fn reserve(&self, n: u64, what: &'static str) -> Result<()> {
        let now = self.used.fetch_add(n, Ordering::Relaxed).saturating_add(n);
        self.peak.fetch_max(now, Ordering::Relaxed);
        if now > self.limit {
            return Err(tables_over_budget(
                what,
                now,
                self.limit,
                self.memory_budget,
            ));
        }
        Ok(())
    }

    /// At the end of the scan: the kept charges and the biggest label set of a cell that stayed
    /// untiled must fit together. This depends only on the input, not on how many workers there
    /// were or in what order the cells were scanned.
    pub fn check_transient(&self) -> Result<()> {
        let need = self
            .used()
            .saturating_add(self.max_transient.load(Ordering::Relaxed));
        if need > self.limit {
            return Err(tables_past_limit(
                "label strings",
                self.limit,
                self.memory_budget,
            ));
        }
        Ok(())
    }

    pub fn release(&self, n: u64) {
        let mut now = self.used.load(Ordering::Relaxed);
        while let Err(seen) = self.used.compare_exchange_weak(
            now,
            now.saturating_sub(n),
            Ordering::Relaxed,
            Ordering::Relaxed,
        ) {
            now = seen;
        }
    }

    pub fn used(&self) -> u64 {
        self.used.load(Ordering::Relaxed)
    }

    /// The most charged at once.
    pub fn peak(&self) -> u64 {
        self.peak.load(Ordering::Relaxed)
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::*;

    /// A worker waiting at the gate for room is woken by the build's cancel and returns, and one
    /// that arrives after the cancel does not wait at all.
    #[test]
    fn cancel_wakes_budget_waiters() {
        let flag = CancelFlag::new();
        let budget = TableBudget::new(256 << 20, Some(flag.clone()));
        let limit = budget.limit;
        // Chunk 0 is the lowest in flight and never waits; it takes almost everything.
        let first = budget.enter(0);
        first.grow(limit - 1_000).expect("the lowest chunk fits");
        let started = Instant::now();
        let took = std::thread::scope(|s| {
            let waiters: Vec<_> = (1..=4u32)
                .map(|chunk| {
                    let budget = &budget;
                    s.spawn(move || {
                        let guard = budget.enter(chunk);
                        guard.grow(10_000)
                    })
                })
                .collect();
            // They are waiting for room, not finished.
            std::thread::sleep(Duration::from_millis(200));
            assert!(
                waiters.iter().all(|w| !w.is_finished()),
                "waiters wait for room"
            );
            let at = Instant::now();
            flag.cancel();
            for w in waiters {
                let r = w.join().expect("no panic");
                assert!(matches!(r, Err(IndexError::Cancelled)), "{r:?}");
            }
            at.elapsed()
        });
        assert!(took < Duration::from_millis(500), "took {took:?}");
        assert!(started.elapsed() < Duration::from_secs(5));
        let late = budget.enter(9);
        assert!(matches!(late.grow(10_000), Err(IndexError::Cancelled)));
    }
}
