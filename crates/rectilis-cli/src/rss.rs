// SPDX-License-Identifier: MIT OR Apache-2.0
//! Peak resident memory of this process, where the platform reports it. One of the three places
//! with `unsafe` (with `map.rs` and `sparse.rs` of `rectilis-index`): a `getrusage` call.
#![allow(unsafe_code)]

/// `getrusage(RUSAGE_SELF).ru_maxrss` in bytes: already bytes on macOS, KiB elsewhere on unix.
#[cfg(unix)]
pub fn peak_rss_bytes() -> Option<u64> {
    // SAFETY: `rusage` is plain data that `getrusage` fills in; a zeroed one is a valid value.
    let mut usage: libc::rusage = unsafe { std::mem::zeroed() };
    // SAFETY: the pointer is to a live, writable `rusage`.
    if unsafe { libc::getrusage(libc::RUSAGE_SELF, &mut usage) } != 0 {
        return None;
    }
    let max = u64::try_from(usage.ru_maxrss).ok()?;
    if cfg!(target_os = "macos") {
        Some(max)
    } else {
        Some(max.saturating_mul(1024))
    }
}

#[cfg(not(unix))]
pub fn peak_rss_bytes() -> Option<u64> {
    None
}

/// `RssAnon` from `/proc/self/status` in bytes: the memory the process holds itself, without
/// mapped file pages.
#[cfg(target_os = "linux")]
pub fn rss_anon_bytes() -> Option<u64> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    let line = status.lines().find_map(|l| l.strip_prefix("RssAnon:"))?;
    let kib: u64 = line.trim().strip_suffix("kB")?.trim().parse().ok()?;
    Some(kib.saturating_mul(1024))
}

#[cfg(not(target_os = "linux"))]
pub fn rss_anon_bytes() -> Option<u64> {
    None
}
