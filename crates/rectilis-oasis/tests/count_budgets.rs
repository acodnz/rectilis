// SPDX-License-Identifier: MIT OR Apache-2.0
//! A count read from the input must not drive an allocation larger than the model budget
//! (§31.3): a PROPERTY's value count in gzip-wrapped input, a point list's vertex count and an
//! explicit repetition's offset count are all charged before anything is allocated. A counting
//! allocator watches the peak. The tests share it, so they take turns.
use std::alloc::{GlobalAlloc, Layout, System};
use std::io::Write;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use flate2::Compression;
use flate2::write::GzEncoder;
use rectilis_oasis::{OasisError, OasisStream, ReadOptions};

struct Counting;

static CURRENT: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);
static TURN: Mutex<()> = Mutex::new(());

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

/// START, the given records, then END.
fn file(records: &[u8]) -> Vec<u8> {
    let mut bytes = b"%SEMI-OASIS\r\n".to_vec();
    bytes.extend_from_slice(&[1, 3, b'1', b'.', b'0', 0, 0xE8, 0x07, 0]);
    bytes.extend(std::iter::repeat_n(0u8, 12));
    bytes.extend_from_slice(records);
    bytes.extend_from_slice(&[2, 0xFC, 0x01]);
    bytes.extend(std::iter::repeat_n(0u8, 252));
    bytes.push(0);
    bytes
}

fn gzip(bytes: &[u8]) -> Vec<u8> {
    let mut e = GzEncoder::new(Vec::new(), Compression::best());
    e.write_all(bytes).expect("deflate");
    e.finish().expect("finish")
}

/// Opens `bytes`, reads until the first error and returns it with the growth in peak allocation.
fn first_error(bytes: &[u8], opts: &ReadOptions) -> (OasisError, usize) {
    let before = CURRENT.load(Ordering::Relaxed);
    PEAK.store(before, Ordering::Relaxed);
    let (mut stream, _) = OasisStream::open(bytes, opts).expect("open");
    let err = loop {
        match stream.next() {
            Err(e) => break e,
            Ok(Some(_)) => {}
            Ok(None) => panic!("the file was read without an error"),
        }
    };
    let grown = PEAK.load(Ordering::Relaxed).saturating_sub(before);
    (err, grown)
}

const CELL_A: [u8; 3] = [14, 1, b'A'];

#[test]
fn a_gzip_property_count_is_charged_against_the_raw_length() {
    const VALUES: u64 = 2_000_000;
    let _turn = TURN.lock().unwrap_or_else(|e| e.into_inner());
    let mut records = vec![28, 0xF4, 1, b'X'];
    uint(&mut records, VALUES);
    for _ in 0..VALUES {
        records.extend_from_slice(&[8, 0]); // an unsigned integer, 0
    }
    let inflated = file(&records);
    let bytes = gzip(&inflated);
    assert!(bytes.len() < 32 << 10, "{} bytes of gzip", bytes.len());
    // The allowance is 1 MiB plus 128 B per raw byte, well under what 2 million values take.
    // Counted from the inflated length it would be about 500 MB.
    let opts = ReadOptions {
        max_model_bytes: 1 << 20,
        ..ReadOptions::default()
    };
    let (err, grown) = first_error(&bytes, &opts);
    assert!(matches!(err, OasisError::ModelTooLarge { .. }), "{err:?}");
    // The inflated input and the budget are allowed; the value list is not.
    let allowed = inflated.len() + (1 << 20) + (2 << 20);
    assert!(grown < allowed, "peak allocation grew by {grown} bytes");
}

#[test]
fn a_huge_point_list_is_refused_before_it_is_allocated() {
    const POINTS: u64 = 2_000_000;
    let _turn = TURN.lock().unwrap_or_else(|e| e.into_inner());
    let mut records = CELL_A.to_vec();
    records.extend_from_slice(&[21, 0x23, 1, 0]); // POLYGON: point list, layer 1, datatype 0
    records.push(0); // type 0, alternating horizontal and vertical deltas
    uint(&mut records, POINTS);
    records.extend(std::iter::repeat_n(0u8, POINTS as usize));
    let opts = ReadOptions {
        max_model_bytes: 1 << 20,
        model_bytes_per_input_byte: 0,
        ..ReadOptions::default()
    };
    let (err, grown) = first_error(&file(&records), &opts);
    assert!(matches!(err, OasisError::ModelTooLarge { .. }), "{err:?}");
    assert!(grown < 2 << 20, "peak allocation grew by {grown} bytes");
}

#[test]
fn a_huge_path_point_list_is_refused_before_it_is_allocated() {
    const POINTS: u64 = 2_000_000;
    let _turn = TURN.lock().unwrap_or_else(|e| e.into_inner());
    let mut records = CELL_A.to_vec();
    // PATH: layer 1, datatype 0, half-width 2, flush ends, point list.
    records.extend_from_slice(&[22, 0xE3, 1, 0, 2, 5, 0]);
    uint(&mut records, POINTS);
    records.extend(std::iter::repeat_n(0u8, POINTS as usize));
    let opts = ReadOptions {
        max_model_bytes: 1 << 20,
        model_bytes_per_input_byte: 0,
        ..ReadOptions::default()
    };
    let (err, grown) = first_error(&file(&records), &opts);
    assert!(matches!(err, OasisError::ModelTooLarge { .. }), "{err:?}");
    assert!(grown < 2 << 20, "peak allocation grew by {grown} bytes");
}

#[test]
fn a_huge_repetition_is_refused_before_it_is_allocated() {
    const OFFSETS: u64 = 2_000_000;
    let _turn = TURN.lock().unwrap_or_else(|e| e.into_inner());
    let mut records = CELL_A.to_vec();
    // RECTANGLE, square: layer 1, datatype 0, side 1, repetition type 10 with its count.
    records.extend_from_slice(&[20, 0xC7, 1, 0, 1, 10]);
    uint(&mut records, OFFSETS - 2);
    records.extend(std::iter::repeat_n(0u8, OFFSETS as usize - 1));
    let opts = ReadOptions {
        max_model_bytes: 1 << 20,
        model_bytes_per_input_byte: 0,
        ..ReadOptions::default()
    };
    let (err, grown) = first_error(&file(&records), &opts);
    assert!(matches!(err, OasisError::ModelTooLarge { .. }), "{err:?}");
    assert!(grown < 2 << 20, "peak allocation grew by {grown} bytes");
}

#[test]
fn a_count_the_input_cannot_hold_stays_truncated() {
    let _turn = TURN.lock().unwrap_or_else(|e| e.into_inner());
    let opts = ReadOptions {
        max_model_bytes: 1 << 20,
        model_bytes_per_input_byte: 0,
        ..ReadOptions::default()
    };
    let mut list = CELL_A.to_vec();
    list.extend_from_slice(&[21, 0x23, 1, 0, 0]);
    uint(&mut list, 1 << 40);
    list.extend_from_slice(&[0, 0]);
    let (err, _) = first_error(&file(&list), &opts);
    assert!(matches!(err, OasisError::Truncated { .. }), "{err:?}");

    let mut rep = CELL_A.to_vec();
    rep.extend_from_slice(&[20, 0xC7, 1, 0, 1, 10]);
    uint(&mut rep, 1 << 40);
    rep.extend_from_slice(&[0, 0]);
    let (err, _) = first_error(&file(&rep), &opts);
    assert!(matches!(err, OasisError::Truncated { .. }), "{err:?}");
}
