// SPDX-License-Identifier: MIT OR Apache-2.0
//! The live heap of this process, counted when `RECTILIS_COUNT_HEAP=1` is set. The counting
//! allocator lives in the `rectilis-heap` crate, behind its `count-heap` feature, which this crate's
//! own `count-heap` feature turns on. Without it [`peak_bytes`] is always `None` and the shipped
//! binary uses the system's allocator unchanged.
#[cfg(feature = "count-heap")]
pub use rectilis_heap::start_from_env;

/// The peak live heap in bytes since counting started; `None` when it is not counting.
pub fn peak_bytes() -> Option<u64> {
    rectilis_heap::peak_bytes()
}
