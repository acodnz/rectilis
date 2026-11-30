// SPDX-License-Identifier: MIT OR Apache-2.0
//! Counts the disk an index build holds at once: the files in its work directory and the part
//! of the index file written so far. Every writer adds the bytes it puts on disk and every
//! deleter or truncation takes them off, so the high-water mark is exact to within the buffers
//! of the writers (a few KiB each) and does not depend on when anything is sampled.
use std::sync::atomic::{AtomicU64, Ordering};

#[derive(Default)]
pub(crate) struct DiskMeter {
    now: AtomicU64,
    peak: AtomicU64,
}

impl DiskMeter {
    pub fn add(&self, bytes: u64) {
        let now = self.now.fetch_add(bytes, Ordering::Relaxed) + bytes;
        self.peak.fetch_max(now, Ordering::Relaxed);
    }

    pub fn sub(&self, bytes: u64) {
        let mut now = self.now.load(Ordering::Relaxed);
        while let Err(seen) = self.now.compare_exchange_weak(
            now,
            now.saturating_sub(bytes),
            Ordering::Relaxed,
            Ordering::Relaxed,
        ) {
            now = seen;
        }
    }

    /// Starts the peak over from what is held now; returns that.
    pub fn restart_peak(&self) -> u64 {
        let now = self.now.load(Ordering::Relaxed);
        self.peak.store(now, Ordering::Relaxed);
        now
    }

    /// The most bytes held at any one time.
    pub fn peak(&self) -> u64 {
        self.peak.load(Ordering::Relaxed)
    }
}
