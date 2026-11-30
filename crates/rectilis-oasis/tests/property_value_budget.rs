// SPDX-License-Identifier: MIT OR Apache-2.0
//! A PROPERTY's value count must not drive an allocation larger than the model budget (§31.3):
//! the count is charged before the list is allocated or decoded. This is the only test in this
//! binary, so that the counting allocator sees nothing else.
use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering};

use rectilis_oasis::{OasisError, OasisStream, ReadOptions};

struct Counting;

static CURRENT: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);

// SAFETY: every call is forwarded unchanged to the system allocator; the counters only observe.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // SAFETY: the caller's contract for `alloc` is passed on as it came.
        let p = unsafe { System.alloc(layout) };
        if !p.is_null() {
            let now = CURRENT.fetch_add(layout.size(), Ordering::Relaxed) + layout.size();
            PEAK.fetch_max(now, Ordering::Relaxed);
        }
        p
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        CURRENT.fetch_sub(layout.size(), Ordering::Relaxed);
        // SAFETY: `ptr` and `layout` are those of an earlier `alloc` through this allocator.
        unsafe { System.dealloc(ptr, layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        // SAFETY: the caller's contract for `realloc` is passed on as it came.
        let p = unsafe { System.realloc(ptr, layout, new_size) };
        if !p.is_null() {
            CURRENT.fetch_sub(layout.size(), Ordering::Relaxed);
            let now = CURRENT.fetch_add(new_size, Ordering::Relaxed) + new_size;
            PEAK.fetch_max(now, Ordering::Relaxed);
        }
        p
    }
}

#[global_allocator]
static ALLOC: Counting = Counting;

fn uint(out: &mut Vec<u8>, mut v: u64) {
    loop {
        let low = (v & 0x7F) as u8;
        v >>= 7;
        if v == 0 {
            out.push(low);
            return;
        }
        out.push(low | 0x80);
    }
}

#[test]
fn a_huge_value_count_is_refused_before_it_is_allocated() {
    const VALUES: u64 = 10_000_000;
    let mut bytes = b"%SEMI-OASIS\r\n".to_vec();
    bytes.extend_from_slice(&[1, 3, b'1', b'.', b'0', 0, 0xE8, 0x07, 0]);
    bytes.extend(std::iter::repeat_n(0u8, 12));
    bytes.extend_from_slice(&[28, 0xF4, 1, b'X']); // count field 15: the count follows; name in place
    uint(&mut bytes, VALUES);
    for _ in 0..VALUES {
        bytes.extend_from_slice(&[8, 0]); // an unsigned integer, 0
    }
    bytes.extend_from_slice(&[2, 0xFC, 0x01]);
    bytes.extend(std::iter::repeat_n(0u8, 252));
    bytes.push(0);

    let opts = ReadOptions {
        max_model_bytes: 4 << 20,
        model_bytes_per_input_byte: 0,
        ..ReadOptions::default()
    };
    let before = CURRENT.load(Ordering::Relaxed);
    PEAK.store(before, Ordering::Relaxed);
    let (mut stream, _) = OasisStream::open(&bytes, &opts).expect("open");
    let err = stream
        .next()
        .expect_err("the value list is over the budget");
    assert!(matches!(err, OasisError::ModelTooLarge { .. }), "{err:?}");
    let grown = PEAK.load(Ordering::Relaxed).saturating_sub(before);
    // The budget is 4 MiB; ten million values would take over 300 MB if allocated up front.
    assert!(grown < 16 << 20, "peak allocation grew by {grown} bytes");
}
