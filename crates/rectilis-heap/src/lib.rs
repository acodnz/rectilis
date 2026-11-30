// SPDX-License-Identifier: MIT OR Apache-2.0
//! The live heap of a process, counted when `RECTILIS_COUNT_HEAP=1` is set: the peak of the bytes
//! allocated and not yet freed. This is what `--memory-budget` governs; it leaves out what the
//! allocator holds on to after a free and the pages of the files the process maps, which the
//! operating system counts in the process's footprint.
//!
//! The counting allocator is behind the `count-heap` cargo feature, which only the tests and the
//! benchmarks enable. Without it this crate holds no allocator and no `unsafe`, and the shipped
//! binaries use the system's allocator unchanged; [`peak_bytes`] is then always `None`.
#![deny(unsafe_code)]
#![deny(missing_docs)]

#[cfg(feature = "count-heap")]
pub use counting::{Heap, start_from_env};

/// The peak live heap in bytes since counting started; `None` when it is not counting.
pub fn peak_bytes() -> Option<u64> {
    #[cfg(feature = "count-heap")]
    {
        counting::peak_bytes()
    }
    #[cfg(not(feature = "count-heap"))]
    {
        None
    }
}

#[cfg(feature = "count-heap")]
#[allow(unsafe_code)]
mod counting {
    use std::alloc::{GlobalAlloc, Layout, System};
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    /// The counting global allocator: the system allocator, with the live and the peak
    /// bytes tracked around every allocation and free.
    pub struct Heap;

    static ON: AtomicBool = AtomicBool::new(false);
    static LIVE: AtomicUsize = AtomicUsize::new(0);
    static PEAK: AtomicUsize = AtomicUsize::new(0);

    fn grow(by: usize) {
        let now = LIVE.fetch_add(by, Ordering::Relaxed) + by;
        PEAK.fetch_max(now, Ordering::Relaxed);
    }

    // SAFETY: every call is forwarded unchanged to the system allocator; the counters only observe.
    unsafe impl GlobalAlloc for Heap {
        unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
            // SAFETY: the caller's contract for `alloc` is passed on as it came.
            let p = unsafe { System.alloc(layout) };
            if !p.is_null() && ON.load(Ordering::Relaxed) {
                grow(layout.size());
            }
            p
        }

        unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
            // SAFETY: the caller's contract for `alloc_zeroed` is passed on as it came.
            let p = unsafe { System.alloc_zeroed(layout) };
            if !p.is_null() && ON.load(Ordering::Relaxed) {
                grow(layout.size());
            }
            p
        }

        unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
            if ON.load(Ordering::Relaxed) {
                // Memory allocated before counting started is freed without having been counted.
                let _ = LIVE.try_update(Ordering::Relaxed, Ordering::Relaxed, |v| {
                    Some(v.saturating_sub(layout.size()))
                });
            }
            // SAFETY: `ptr` and `layout` are those of an earlier `alloc` through this allocator.
            unsafe { System.dealloc(ptr, layout) }
        }

        unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
            // SAFETY: the caller's contract for `realloc` is passed on as it came.
            let p = unsafe { System.realloc(ptr, layout, new_size) };
            if !p.is_null() && ON.load(Ordering::Relaxed) {
                if new_size >= layout.size() {
                    grow(new_size - layout.size());
                } else {
                    let _ = LIVE.try_update(Ordering::Relaxed, Ordering::Relaxed, |v| {
                        Some(v.saturating_sub(layout.size() - new_size))
                    });
                }
            }
            p
        }
    }

    /// Starts counting if `RECTILIS_COUNT_HEAP` is `1`.
    pub fn start_from_env() {
        if std::env::var_os("RECTILIS_COUNT_HEAP").is_some_and(|v| v == "1") {
            ON.store(true, Ordering::Relaxed);
        }
    }

    /// The peak live heap in bytes since counting started; `None` when it is not counting.
    pub fn peak_bytes() -> Option<u64> {
        ON.load(Ordering::Relaxed)
            .then(|| PEAK.load(Ordering::Relaxed) as u64)
    }
}
