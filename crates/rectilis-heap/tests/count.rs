// SPDX-License-Identifier: MIT OR Apache-2.0
//! The counting allocator sees a live allocation. The test binary installs the allocator, and the
//! counting is switched on through the environment, so the test runs itself again as a child with
//! `RECTILIS_COUNT_HEAP=1` rather than setting the variable in this process.

#[cfg(feature = "count-heap")]
#[global_allocator]
static HEAP: rectilis_heap::Heap = rectilis_heap::Heap;

const EIGHT_MIB: usize = 8 << 20;

#[test]
fn peak_counts_a_live_allocation() {
    #[cfg(not(feature = "count-heap"))]
    {
        let held = vec![1u8; EIGHT_MIB];
        assert_eq!(rectilis_heap::peak_bytes(), None);
        assert_eq!(held.len(), EIGHT_MIB);
    }
    #[cfg(feature = "count-heap")]
    {
        if std::env::var_os("RECTILIS_COUNT_HEAP").is_some_and(|v| v == "1") {
            rectilis_heap::start_from_env();
            let held = vec![1u8; EIGHT_MIB];
            let peak = rectilis_heap::peak_bytes();
            assert!(
                peak.is_some_and(|p| p >= EIGHT_MIB as u64),
                "peak was {peak:?}"
            );
            assert_eq!(held.len(), EIGHT_MIB);
        } else {
            let exe = std::env::current_exe().expect("test executable path");
            let out = std::process::Command::new(exe)
                .args(["peak_counts_a_live_allocation", "--exact", "--nocapture"])
                .env("RECTILIS_COUNT_HEAP", "1")
                .output()
                .expect("run the child test");
            assert!(
                out.status.success(),
                "child failed: {}{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            );
        }
    }
}
