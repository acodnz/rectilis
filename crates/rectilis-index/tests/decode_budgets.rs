// SPDX-License-Identifier: MIT OR Apache-2.0
//! The index is untrusted: what a tile or an instance block decodes to is charged against the
//! budget a decode is given before it is allocated, however small the block is compressed and
//! whatever its checksum says (the checksum is the file's own). A counting allocator watches the
//! peak. The tests share it, so they take turns.
use std::alloc::{GlobalAlloc, Layout, System};
use std::fs;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, PoisonError};

use rectilis_geom::Point;
use rectilis_index::blocks::{
    BLOCK_SPLIT_RAW, DEFAULT_DECODE_BYTES, MAX_BLOCK_RAW, MAX_LONE_FOOTPRINT, MAX_RECORD_DECODED,
    MAX_RECORD_FOOTPRINT, compress, inflate, inflate_within,
};
use rectilis_index::build::IndexOptions;
use rectilis_index::iblocks::{
    INSTANCES_PER_BLOCK, admit, decode_instances, decode_instances_within,
};
use rectilis_index::model::Control;
use rectilis_index::query::{Query, QueryEvent, QueryOptions};
use rectilis_index::tiles::{decode_tile, decode_tile_within};
use rectilis_index::{IndexError, open_or_build};
use rectilis_oasis::{
    Cell, Element, NameMode, NameRef, OasisLibrary, Polygon, Rectangle, Repetition, Validation,
    WriteOptions, write_oasis,
};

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

/// Runs `f` and returns its result and how far the live bytes rose above where they started.
fn peak_growth<T>(f: impl FnOnce() -> T) -> (T, usize) {
    let base = CURRENT.load(Ordering::Relaxed);
    PEAK.store(base, Ordering::Relaxed);
    let out = f();
    (out, PEAK.load(Ordering::Relaxed).saturating_sub(base))
}

fn take_turn() -> std::sync::MutexGuard<'static, ()> {
    // A test that failed holds the lock while it unwinds; the others should say why they fail.
    TURN.lock().unwrap_or_else(PoisonError::into_inner)
}

fn uv(out: &mut Vec<u8>, mut v: u64) {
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

fn sv(out: &mut Vec<u8>, v: i64) {
    uv(out, ((v << 1) ^ (v >> 63)) as u64);
}

/// A sealed block: the compressed bytes, the raw length and the CRC the file would carry.
struct Block {
    data: Vec<u8>,
    raw_len: u32,
    crc32: u32,
}

fn seal(raw: &[u8]) -> Block {
    let (data, crc32) = compress(raw);
    Block {
        data,
        raw_len: raw.len() as u32,
        crc32,
    }
}

/// A tile of one Manhattan polygon of `n` vertices, each a unit step of one byte, which
/// compresses a thousandfold and decodes to 16 bytes a vertex.
fn polygon_tile(n: u64) -> Block {
    let mut raw = Vec::new();
    for v in [1, 0, 0, 1] {
        uv(&mut raw, v); // layer 1, datatype 0, shapes, one of them
    }
    raw.push(1 | 4); // polygon, Manhattan
    uv(&mut raw, n);
    sv(&mut raw, 0);
    sv(&mut raw, 0);
    for i in 1..n {
        uv(&mut raw, 1 << 2 | (i & 3)); // a step of one, turning each time
    }
    seal(&raw)
}

/// A tile of one rectangle with an explicit repetition of `n` offsets, two bytes each.
fn repeated_tile(n: u64) -> Block {
    let mut raw = Vec::new();
    for v in [1, 0, 0, 1] {
        uv(&mut raw, v);
    }
    raw.push(2); // rectangle with a repetition
    for v in [0, 0] {
        sv(&mut raw, v);
    }
    uv(&mut raw, 10);
    uv(&mut raw, 10);
    raw.push(1); // explicit
    uv(&mut raw, n);
    raw.extend(std::iter::repeat_n(0u8, 2 * n as usize));
    seal(&raw)
}

/// An instance block of one instance of cell 0 with an explicit repetition of `n` offsets.
fn repeated_block(n: u64) -> Block {
    let mut raw = Vec::new();
    uv(&mut raw, 0); // child
    raw.push(2 << 1 | 1 << 3); // explicit repetition, angle 0 as a quarter turn
    sv(&mut raw, 0);
    sv(&mut raw, 0);
    uv(&mut raw, n);
    raw.extend(std::iter::repeat_n(0u8, 2 * n as usize));
    seal(&raw)
}

fn no_strings(_: u32) -> Result<String, IndexError> {
    Ok(String::new())
}

fn tile_within(b: &Block, budget: u64) -> Result<(), IndexError> {
    decode_tile_within(
        &b.data,
        b.raw_len,
        b.crc32,
        budget,
        &no_strings,
        &mut |_| Control::Continue,
    )
}

fn is_budget(r: &Result<(), IndexError>) -> bool {
    matches!(r, Err(IndexError::BudgetExceeded { .. }))
}

/// What the peak may rise by for a decode given `budget` bytes: the inflated bytes may be held
/// twice over while the buffer doubles, and the reader and decoder keep a little.
fn allowed(budget: u64) -> usize {
    2 * budget as usize + (256 << 10)
}

const N: u64 = 1_000_000;

#[test]
fn polygon_vertices_are_charged_before_they_are_reserved() {
    let _turn = take_turn();
    let tile = polygon_tile(N);
    assert!(
        tile.data.len() < 4 << 10,
        "the tile compresses to {}",
        tile.data.len()
    );
    // Without a budget the attack is real: a million points, 16 bytes each.
    let (r, grown) = peak_growth(|| {
        decode_tile(
            &tile.data,
            tile.raw_len,
            tile.crc32,
            &no_strings,
            &mut |_| Control::Continue,
        )
    });
    assert!(r.is_ok());
    assert!(grown >= 16 << 20, "the unbudgeted decode took {grown}");
    // With the inflated bytes and a little over, it is refused before the points are made.
    let budget = u64::from(tile.raw_len) + (64 << 10);
    let (r, grown) = peak_growth(|| tile_within(&tile, budget));
    assert!(is_budget(&r), "{r:?}");
    assert!(
        grown <= allowed(budget),
        "grew by {grown} on a budget of {budget}"
    );
}

#[test]
fn a_polygon_that_fits_the_budget_decodes() {
    let _turn = take_turn();
    let tile = polygon_tile(N);
    let points = N * size_of::<Point>() as u64;
    let exact = u64::from(tile.raw_len) + points;
    assert!(tile_within(&tile, exact).is_ok());
    assert!(is_budget(&tile_within(&tile, exact - 1)));
}

#[test]
fn explicit_offsets_of_a_tile_are_charged() {
    let _turn = take_turn();
    let tile = repeated_tile(500_000);
    let budget = u64::from(tile.raw_len) + (64 << 10);
    let (r, grown) = peak_growth(|| tile_within(&tile, budget));
    assert!(is_budget(&r), "{r:?}");
    assert!(
        grown <= allowed(budget),
        "grew by {grown} on a budget of {budget}"
    );
    let offsets = 500_000 * size_of::<Point>() as u64;
    assert!(tile_within(&tile, u64::from(tile.raw_len) + offsets).is_ok());
}

#[test]
fn explicit_offsets_of_an_instance_are_charged() {
    let _turn = take_turn();
    let block = repeated_block(500_000);
    let run = |budget: u64| {
        decode_instances_within(
            &block.data,
            block.raw_len,
            block.crc32,
            1,
            1,
            budget,
            &mut |_| Control::Continue,
        )
    };
    let budget = u64::from(block.raw_len) + (64 << 10);
    let (r, grown) = peak_growth(|| run(budget));
    assert!(is_budget(&r), "{r:?}");
    assert!(
        grown <= allowed(budget),
        "grew by {grown} on a budget of {budget}"
    );
    // Without a budget they are real.
    let (r, grown) = peak_growth(|| {
        decode_instances(&block.data, block.raw_len, block.crc32, 1, 1, &mut |_| {
            Control::Continue
        })
    });
    assert!(r.is_ok());
    assert!(grown >= 8 << 20, "the unbudgeted decode took {grown}");
}

#[test]
fn an_instance_count_over_the_block_limit_is_corrupt() {
    let _turn = take_turn();
    // 250,000 plain instances of four bytes each: a count the bytes could hold, which a sink that
    // collects the block would make a quarter of a million `Instance`s.
    let mut raw = Vec::new();
    for _ in 0..250_000 {
        raw.extend_from_slice(&[0, 1 << 3, 0, 0]);
    }
    let block = seal(&raw);
    let mut kept = Vec::new();
    let (r, grown) = peak_growth(|| {
        decode_instances(
            &block.data,
            block.raw_len,
            block.crc32,
            250_000,
            1,
            &mut |i| {
                kept.push(i);
                Control::Continue
            },
        )
    });
    assert!(matches!(r, Err(IndexError::Corrupt { .. })), "{r:?}");
    assert!(kept.is_empty());
    assert!(
        grown <= allowed(u64::from(block.raw_len)),
        "grew by {grown}"
    );
    // The instances themselves are charged: a block of the most the writer makes, and nothing to
    // spare for them.
    let plain = seal(&raw[..4 * INSTANCES_PER_BLOCK]);
    let r = decode_instances_within(
        &plain.data,
        plain.raw_len,
        plain.crc32,
        INSTANCES_PER_BLOCK as u32,
        1,
        u64::from(plain.raw_len),
        &mut |_| Control::Continue,
    );
    assert!(matches!(r, Err(IndexError::BudgetExceeded { .. })), "{r:?}");
    // A block at the limit still decodes.
    let ok = &raw[..4 * INSTANCES_PER_BLOCK];
    let block = seal(ok);
    let mut n = 0;
    decode_instances(
        &block.data,
        block.raw_len,
        block.crc32,
        INSTANCES_PER_BLOCK as u32,
        1,
        &mut |_| {
            n += 1;
            Control::Continue
        },
    )
    .unwrap();
    assert_eq!(n, INSTANCES_PER_BLOCK);
}

#[test]
fn inflating_is_refused_over_the_budget_before_anything_is_read() {
    let _turn = take_turn();
    // A megabyte of zeros is a kilobyte compressed.
    let block = seal(&vec![0u8; 1 << 20]);
    let (r, grown) =
        peak_growth(|| inflate_within(&block.data, block.raw_len, block.crc32, 512 << 10));
    assert!(matches!(r, Err(IndexError::BudgetExceeded { .. })), "{r:?}");
    assert!(grown < 64 << 10, "grew by {grown}");
    assert!(inflate_within(&block.data, block.raw_len, block.crc32, 1 << 20).is_ok());
    // The plain call takes the default budget, which is more than a block may be.
    assert!(inflate(&block.data, block.raw_len, block.crc32).is_ok());
    // A length over the block limit is corrupt whatever the budget.
    let r = inflate_within(&block.data, MAX_BLOCK_RAW as u32 + 1, block.crc32, u64::MAX);
    assert!(matches!(r, Err(IndexError::Corrupt { .. })));
}

#[test]
fn a_hostile_length_cannot_size_the_buffer() {
    let _turn = take_turn();
    // The block claims the most it may and holds a few bytes: refused when it inflates short.
    let block = seal(&[1, 2, 3]);
    let (r, grown) = peak_growth(|| {
        inflate_within(
            &block.data,
            MAX_BLOCK_RAW as u32,
            block.crc32,
            DEFAULT_DECODE_BYTES,
        )
    });
    assert!(matches!(r, Err(IndexError::Corrupt { .. })), "{r:?}");
    // It reserves what it declares, which the budget has allowed, and no more.
    assert!(
        grown <= MAX_BLOCK_RAW as usize + (1 << 20),
        "grew by {grown}"
    );
}

#[test]
fn the_block_limits_are_what_the_writer_can_emit() {
    // A part ends under a quarter over `BLOCK_SPLIT_RAW`, or holds one record, which is under
    // 13.4 MiB raw because its raw bytes and what it decodes to share `MAX_RECORD_FOOTPRINT`.
    const { assert!(MAX_BLOCK_RAW >= BLOCK_SPLIT_RAW + BLOCK_SPLIT_RAW / 4) };
    const { assert!(MAX_BLOCK_RAW >= MAX_RECORD_FOOTPRINT * 5 / 9) };
    assert_eq!(BLOCK_SPLIT_RAW, 8 << 20);
    assert_eq!(MAX_BLOCK_RAW, 32 << 20);
    // The most a decode of one block takes with nothing held: the raw bytes of a part (or of an
    // instance block) and what its records decode to, under the floor the CLI gives a block.
    const { assert!(BLOCK_SPLIT_RAW + BLOCK_SPLIT_RAW / 4 + MAX_RECORD_DECODED <= 32 << 20) };
    const { assert!(BLOCK_SPLIT_RAW + MAX_RECORD_DECODED <= 32 << 20) };
    const { assert!(MAX_RECORD_FOOTPRINT <= 32 << 20) };
    // The writer refuses an instance over the limits and takes one at them into an empty block.
    assert!(admit(0, 0, MAX_BLOCK_RAW, 0, MAX_RECORD_DECODED).unwrap());
    assert!(matches!(
        admit(0, 0, MAX_BLOCK_RAW + 1, 0, 0),
        Err(IndexError::BudgetExceeded { .. })
    ));
    assert!(matches!(
        admit(0, 0, 1, 0, MAX_RECORD_DECODED + 1),
        Err(IndexError::BudgetExceeded { .. })
    ));
    // A block closes when it would pass the decoded limit, not only the raw one.
    assert!(!admit(1, 10, 10, MAX_RECORD_DECODED - 5, 6).unwrap());
    assert!(admit(1, 10, 10, MAX_RECORD_DECODED - 6, 6).unwrap());
    const { assert!(DEFAULT_DECODE_BYTES >= MAX_BLOCK_RAW + MAX_RECORD_DECODED) };
}

// ---------------------------------------------------------------------------------------
// Through the writer and a query.
// ---------------------------------------------------------------------------------------

fn oasis(cells: Vec<Cell>) -> Vec<u8> {
    let lib = OasisLibrary {
        version: "1.0".into(),
        unit: 1000.0,
        cells,
        layer_names: vec![],
        properties: vec![],
        name_table_properties: vec![],
        table_offsets: None,
        was_gzipped: false,
    };
    let opts = WriteOptions {
        names: NameMode::Inline,
        strict: false,
        cblocks: false,
        validation: Validation::Crc32,
        table_offsets_in_end: false,
        use_modal: false,
    };
    let mut bytes = Vec::new();
    write_oasis(&lib, &opts, &mut bytes).unwrap();
    bytes
}

fn cell(name: &str, elements: Vec<Element>) -> Cell {
    Cell {
        name: name.into(),
        elements,
        properties: vec![],
        name_properties: vec![],
    }
}

fn zigzag(n: usize) -> Polygon {
    Polygon {
        layer: 1,
        datatype: 0,
        points: (0..n as i64).map(|i| Point::new(i, i & 1)).collect(),
        repetition: None,
        properties: vec![],
    }
}

fn build(
    bytes: &[u8],
    tile_all: bool,
) -> (tempfile::TempDir, Result<rectilis_index::Index, IndexError>) {
    let dir = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let src = dir.path().join("layout.bin");
    fs::write(&src, bytes).unwrap();
    let opts = IndexOptions {
        tile_all,
        ..IndexOptions::default()
    };
    let r = open_or_build(&src, None, &opts, &mut |_| {}).map(|(idx, _)| idx);
    (dir, r)
}

#[test]
fn a_record_alone_in_a_part_may_pass_the_footprint_and_one_over_the_raw_limit_may_not() {
    let _turn = take_turn();
    // A polygon of 13 or so raw bytes and 16 decoded for each vertex: 2,000,000 of them are 27 MiB
    // raw and 59 MiB with the points, over `MAX_RECORD_FOOTPRINT` and so alone in a part.
    let lone = oasis(vec![cell(
        "TOP",
        vec![Element::Polygon(heavy_polygon(2_000_000))],
    )]);
    let (_dir, r) = build(&lone, true);
    let idx = r.unwrap();
    let top = idx.cell_by_name("TOP").unwrap();
    let parts = idx.tiles(top).unwrap();
    assert_eq!(parts.len(), 1);
    let fp = parts[0].footprint();
    assert!(
        fp > MAX_RECORD_FOOTPRINT && fp <= MAX_LONE_FOOTPRINT,
        "{fp}"
    );
    assert_eq!(idx.decode_needs().max_part_footprint, fp);
    assert!(fp >= 2_000_000 * 16 + u64::from(parts[0].raw_len.get()));
    // It decodes within the footprint it says, and within no less than that.
    let run = |block_bytes: u64, lone_bytes: u64| {
        let opts = QueryOptions {
            block_bytes,
            lone_bytes,
            ..QueryOptions::default()
        };
        let mut n = 0usize;
        idx.query(&Query::flat(top), &opts, &mut |e: QueryEvent| {
            if let QueryEvent::Shapes(b) = e {
                n += b.starts.len() - 1;
            }
            Control::Continue
        })
        .map(|_| n)
    };
    assert_eq!(run(FLOOR, MAX_LONE_FOOTPRINT).unwrap(), 1);
    assert_eq!(run(FLOOR, fp).unwrap(), 1);
    let r = run(FLOOR, fp / 2);
    assert!(matches!(r, Err(IndexError::BudgetExceeded { .. })), "{r:?}");
    let r = run(FLOOR, 0);
    assert!(matches!(r, Err(IndexError::BudgetExceeded { .. })), "{r:?}");
    // Over `MAX_BLOCK_RAW` of raw bytes no part can hold it: forced tiling is refused with a hint
    // to un-gzip, and an unforced cell is left untiled.
    let over = oasis(vec![cell(
        "TOP",
        vec![Element::Polygon(heavy_polygon(2_700_000))],
    )]);
    let (_dir, r) = build(&over, true);
    let e = r.err().expect("refused");
    assert!(
        matches!(e, IndexError::BudgetExceeded { .. }) && e.to_string().contains("un-gzip"),
        "{e}"
    );
}

#[test]
fn a_query_decodes_blocks_within_its_block_bytes() {
    let _turn = take_turn();
    let rects: Vec<Element> = (0..64)
        .map(|i| {
            Element::Rectangle(Rectangle {
                layer: 1,
                datatype: 0,
                at: Point::new(i * 100, 0),
                width: 50,
                height: 50,
                repetition: None,
                properties: vec![],
            })
        })
        .collect();
    let place = |x: i64| {
        Element::Placement(rectilis_oasis::Placement {
            cell: NameRef::Name("LEAF".into()),
            at: Point::new(x, 0),
            flip: false,
            magnification: 1.0,
            angle_deg: 0.0,
            repetition: Some(Repetition::Grid {
                cols: 2,
                rows: 2,
                col_step: Point::new(10, 0),
                row_step: Point::new(0, 10),
            }),
            properties: vec![],
        })
    };
    let bytes = oasis(vec![
        cell("LEAF", rects),
        cell("TOP", vec![place(0), place(10_000)]),
    ]);
    let (_dir, r) = build(&bytes, false);
    let untiled = r.unwrap();
    let top = untiled.cell_by_name("TOP").unwrap();
    // Only instance blocks are decoded here: the leaf is read from the source.
    let blocks_only = |block_bytes: u64| {
        let opts = QueryOptions {
            block_bytes,
            ..QueryOptions::default()
        };
        untiled.query(&Query::flat(top), &opts, &mut |_: QueryEvent| {
            Control::Continue
        })
    };
    assert!(blocks_only(DEFAULT_DECODE_BYTES).is_ok());
    let r = blocks_only(16);
    assert!(matches!(r, Err(IndexError::BudgetExceeded { .. })), "{r:?}");
    let (_dir, r) = build(&bytes, true);
    let idx = r.unwrap();
    let top = idx.cell_by_name("TOP").unwrap();
    let run = |block_bytes: u64| {
        let opts = QueryOptions {
            block_bytes,
            ..QueryOptions::default()
        };
        let mut shapes = 0usize;
        let stats = idx.query(&Query::flat(top), &opts, &mut |e: QueryEvent| {
            if let QueryEvent::Shapes(b) = e {
                shapes += b.starts.len().saturating_sub(1);
            }
            Control::Continue
        });
        stats.map(|_| shapes)
    };
    let leaf = idx.cell_by_name("LEAF").unwrap();
    let tiles_only = |block_bytes: u64| {
        let opts = QueryOptions {
            block_bytes,
            // A part is decoded within what it says it takes if the caller allows that much.
            lone_bytes: 0,
            ..QueryOptions::default()
        };
        idx.query(&Query::flat(leaf), &opts, &mut |_: QueryEvent| {
            Control::Continue
        })
    };
    assert!(tiles_only(DEFAULT_DECODE_BYTES).is_ok());
    // A tile is refused the same way, apart from the instance blocks above it.
    let r = tiles_only(16);
    assert!(matches!(r, Err(IndexError::BudgetExceeded { .. })), "{r:?}");
    let all = run(DEFAULT_DECODE_BYTES).unwrap();
    assert_eq!(all, 2 * 4 * 64);
    // Too little for the smallest block's inflated bytes: refused, never a panic.
    for tiny in [0, 1, 16] {
        let r = run(tiny);
        assert!(
            matches!(r, Err(IndexError::BudgetExceeded { .. })),
            "{tiny}: {r:?}"
        );
    }
    // Enough for a block and the few records it holds.
    assert_eq!(run(1 << 20).unwrap(), all);
}

#[test]
fn ghost_blocks_are_decoded_within_the_block_bytes_too() {
    let _turn = take_turn();
    // An instance of a cell that is not defined goes into a ghost block, counted once per query.
    let bytes = oasis(vec![cell(
        "TOP",
        vec![Element::Placement(rectilis_oasis::Placement {
            cell: NameRef::Name("MISSING".into()),
            at: Point::new(5, 5),
            flip: false,
            magnification: 1.0,
            angle_deg: 0.0,
            repetition: None,
            properties: vec![],
        })],
    )]);
    let (_dir, r) = build(&bytes, false);
    let idx = r.unwrap();
    let top = idx.cell_by_name("TOP").unwrap();
    let run = |block_bytes: u64| {
        let opts = QueryOptions {
            block_bytes,
            ..QueryOptions::default()
        };
        idx.query(&Query::flat(top), &opts, &mut |_: QueryEvent| {
            Control::Continue
        })
    };
    assert_eq!(run(DEFAULT_DECODE_BYTES).unwrap().ghost_instances, 1);
    let r = run(16);
    assert!(matches!(r, Err(IndexError::BudgetExceeded { .. })), "{r:?}");
}

/// A polygon of 1,024 vertices (16 KB of points), placed in a `side` by `side` grid.
fn circles(layer: u64, side: u64) -> Polygon {
    let points = (0..1_024)
        .map(|i| {
            let a = f64::from(i) * std::f64::consts::TAU / 1_024.0;
            Point::new(
                (5_000.0 * a.cos()).round() as i64,
                (5_000.0 * a.sin()).round() as i64,
            )
        })
        .collect();
    Polygon {
        layer,
        datatype: 0,
        points,
        repetition: Some(Repetition::Grid {
            cols: side,
            rows: side,
            col_step: Point::new(20_000, 0),
            row_step: Point::new(0, 20_000),
        }),
        properties: vec![],
    }
}

/// Every polygon of a flat query in the order it arrives, as one hash, and how many events
/// carried them.
fn polygon_stream(
    idx: &rectilis_index::Index,
    top: rectilis_index::model::CellId,
    opts: &QueryOptions,
) -> (u64, usize, usize) {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    let (mut polygons, mut events) = (0usize, 0usize);
    idx.query(&Query::flat(top), opts, &mut |e: QueryEvent| {
        if let QueryEvent::Shapes(b) = e {
            events += 1;
            for w in b.starts.windows(2) {
                polygons += 1;
                b.key.hash(&mut h);
                for p in &b.points[w[0] as usize..w[1] as usize] {
                    (p.x, p.y).hash(&mut h);
                }
            }
        }
        Control::Continue
    })
    .unwrap();
    (h.finish(), polygons, events)
}

#[test]
fn what_a_query_delivers_does_not_depend_on_its_block_bytes() {
    let _turn = take_turn();
    // Two cells with a layer-1 and a layer-2 polygon each, repeated 2,025 times: 32 MB of points
    // a layer, more than a query holds before it sends what it has. Where it sends decides how
    // the layers of the first cell interleave with those of the second, so it must not follow
    // `block_bytes`.
    let both = |name: &str| {
        cell(
            name,
            vec![
                Element::Polygon(circles(1, 45)),
                Element::Polygon(circles(2, 45)),
            ],
        )
    };
    let place = |name: &str, y: i64| {
        Element::Placement(rectilis_oasis::Placement {
            cell: NameRef::Name(name.into()),
            at: Point::new(0, y),
            flip: false,
            magnification: 1.0,
            angle_deg: 0.0,
            repetition: None,
            properties: vec![],
        })
    };
    let bytes = oasis(vec![
        both("A"),
        both("B"),
        cell("TOP", vec![place("A", 0), place("B", 2_000_000)]),
    ]);
    let (_dir, r) = build(&bytes, true);
    let idx = r.unwrap();
    let top = idx.cell_by_name("TOP").unwrap();
    let run = |block_bytes: u64| {
        let opts = QueryOptions {
            block_bytes,
            ..QueryOptions::default()
        };
        polygon_stream(&idx, top, &opts)
    };
    let small = run(1 << 20);
    let large = run(DEFAULT_DECODE_BYTES);
    assert_eq!(small, large);
    assert_eq!(small.1, 4 * 2_025);
}

// ---------------------------------------------------------------------------------------
// Layouts that index at the default budgets must draw within the CLI's floor of 32 MiB for a
// block, with the same placements as they always had.
// ---------------------------------------------------------------------------------------

/// What the CLI gives a block at its smallest budget.
const FLOOR: u64 = 32 << 20;

fn mix(x: i64, y: i64) -> u64 {
    let mut z = (x as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ (y as u64).rotate_left(29);
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB)
}

/// The count, sum and mixed xor of the first points of the polygons: the same whatever order they
/// arrive in.
#[derive(Debug, Default, PartialEq, Eq)]
struct Digest {
    count: u64,
    sum: u64,
    xor: u64,
}

impl Digest {
    fn add(&mut self, x: i64, y: i64) {
        self.count += 1;
        self.sum = self.sum.wrapping_add(x as u64).wrapping_add(y as u64);
        self.xor ^= mix(x, y);
    }
}

fn flat_digest(idx: &rectilis_index::Index, top: &str, block_bytes: u64) -> Digest {
    let top = idx.cell_by_name(top).unwrap();
    let opts = QueryOptions {
        block_bytes,
        ..QueryOptions::default()
    };
    let mut d = Digest::default();
    idx.query(&Query::flat(top), &opts, &mut |e: QueryEvent| {
        if let QueryEvent::Shapes(b) = e {
            for w in b.starts.windows(2) {
                let first = b.points[w[0] as usize];
                d.add(first.x, first.y);
            }
        }
        Control::Continue
    })
    .unwrap();
    d
}

fn square_cell(name: &str) -> Cell {
    cell(
        name,
        vec![Element::Rectangle(Rectangle {
            layer: 1,
            datatype: 0,
            at: Point::new(0, 0),
            width: 2,
            height: 2,
            repetition: None,
            properties: vec![],
        })],
    )
}

fn place_explicit(offsets: Vec<Point>) -> Element {
    place_explicit_at(Point::new(0, 0), offsets)
}

fn place_explicit_at(at: Point, offsets: Vec<Point>) -> Element {
    place_explicit_to("SQ", at, offsets)
}

fn place_explicit_to(child: &str, at: Point, offsets: Vec<Point>) -> Element {
    Element::Placement(rectilis_oasis::Placement {
        cell: NameRef::Name(child.into()),
        at,
        flip: false,
        magnification: 1.0,
        angle_deg: 0.0,
        repetition: Some(Repetition::Explicit { offsets }),
        properties: vec![],
    })
}

fn expected(offsets: &[Point]) -> Digest {
    let mut d = Digest::default();
    for o in offsets {
        d.add(o.x, o.y);
    }
    d
}

#[test]
fn a_placement_of_two_million_offsets_draws_within_the_floor() {
    let _turn = take_turn();
    let offsets: Vec<Point> = (0..2_000_000i64)
        .map(|i| Point::new(i * 4, (i % 7) * 4))
        .collect();
    let bytes = oasis(vec![
        square_cell("SQ"),
        cell("TOP", vec![place_explicit(offsets.clone())]),
    ]);
    let (_dir, r) = build(&bytes, false);
    let idx = r.unwrap();
    assert_eq!(flat_digest(&idx, "TOP", FLOOR), expected(&offsets));
}

#[test]
fn sixty_four_placements_of_thirty_two_thousand_offsets_draw_within_the_floor() {
    let _turn = take_turn();
    let mut all = Vec::new();
    let mut elements = Vec::new();
    for k in 0..64i64 {
        let offsets: Vec<Point> = (0..32_000i64).map(|i| Point::new(i * 4, i % 2)).collect();
        all.extend(offsets.iter().map(|o| Point::new(o.x, o.y + k * 8)));
        elements.push(place_explicit_at(Point::new(0, k * 8), offsets));
    }
    let bytes = oasis(vec![square_cell("SQ"), cell("TOP", elements)]);
    let (_dir, r) = build(&bytes, false);
    let idx = r.unwrap();
    assert_eq!(flat_digest(&idx, "TOP", FLOOR), expected(&all));
}

/// A polygon of `n` vertices whose steps are about 2^60 in both directions: eighteen bytes a
/// vertex.
fn heavy_polygon(n: usize) -> Polygon {
    let pts = (0..n as i64).map(|i| {
        let x = (i & 1) << 60;
        let y = ((i >> 1) & 1) << 60;
        Point::new(x, y)
    });
    Polygon {
        layer: 1,
        datatype: 0,
        points: pts.collect(),
        repetition: None,
        properties: vec![],
    }
}

#[test]
fn a_polygon_of_a_million_high_delta_vertices_draws_within_the_floor() {
    let _turn = take_turn();
    let mut elements: Vec<Element> = (0..70_000i64)
        .map(|i| {
            Element::Rectangle(Rectangle {
                layer: 2,
                datatype: 0,
                at: Point::new((i % 300) * 10, (i / 300) * 10),
                width: 5,
                height: 5,
                repetition: None,
                properties: vec![],
            })
        })
        .collect();
    elements.push(Element::Polygon(heavy_polygon(1_048_576)));
    let bytes = oasis(vec![cell("TOP", elements)]);
    // Its raw bytes and what it decodes to pass what a block holds, so it is alone in a part with
    // a footprint of its own.
    let (_dir, r) = build(&bytes, false);
    let idx = r.unwrap();
    let top = idx.cell_by_name("TOP").unwrap();
    let fp = idx.decode_needs().max_part_footprint;
    assert!(fp > MAX_RECORD_FOOTPRINT && fp <= FLOOR, "{fp}");
    assert!(!idx.tiles(top).unwrap().is_empty());
    let mut want = Digest::default();
    for i in 0..70_000i64 {
        want.add((i % 300) * 10, (i / 300) * 10);
    }
    want.add(0, 0);
    assert_eq!(flat_digest(&idx, "TOP", FLOOR), want);
}

/// A polygon whose every vertex moves both coordinates by about 2^60: 18 or so raw bytes a vertex.
fn heavier_polygon(n: usize) -> Polygon {
    let pts =
        (0..n as i64).map(|i| Point::new((i & 1) << 60, ((i & 1) << 59) | (((i >> 1) & 1) << 60)));
    Polygon {
        points: pts.collect(),
        ..heavy_polygon(0)
    }
}

/// A cell with enough shapes to tile that holds a record too big for any part is read from the
/// source, like a cell too small to tile, and the header's untiled sizes count it.
#[test]
fn a_cell_left_untiled_by_an_oversize_record_is_in_the_untiled_sizes() {
    let _turn = take_turn();
    let mut elements: Vec<Element> = (0..70_000i64)
        .map(|i| {
            Element::Rectangle(Rectangle {
                layer: 2,
                datatype: 0,
                at: Point::new((i % 300) * 10, (i / 300) * 10),
                width: 5,
                height: 5,
                repetition: None,
                properties: vec![],
            })
        })
        .collect();
    elements.push(Element::Polygon(heavier_polygon(2_000_000)));
    let bytes = oasis(vec![cell("TOP", elements)]);
    assert!(bytes.len() as u64 > MAX_BLOCK_RAW, "{}", bytes.len());
    let (_dir, r) = build(&bytes, false);
    let idx = r.unwrap();
    let top = idx.cell_by_name("TOP").unwrap();
    assert!(idx.tiles(top).unwrap().is_empty(), "the cell was tiled");
    let needs = idx.decode_needs();
    assert!(needs.untiled_record_decoded >= 2_000_000 * 16, "{needs:?}");
    assert!(
        needs.untiled_cell_decoded >= needs.untiled_record_decoded + 70_000 * 16,
        "{needs:?}"
    );
}

#[test]
fn a_big_ordinary_polygon_keeps_its_cell_tiled() {
    let _turn = take_turn();
    let mut elements: Vec<Element> = (0..70_000i64)
        .map(|i| {
            Element::Rectangle(Rectangle {
                layer: 2,
                datatype: 0,
                at: Point::new((i % 300) * 10, (i / 300) * 10),
                width: 5,
                height: 5,
                repetition: None,
                properties: vec![],
            })
        })
        .collect();
    // Over a million vertices, which the 16 MiB a record decoded to used to leave untiled.
    elements.push(Element::Polygon(zigzag(1_100_000)));
    let bytes = oasis(vec![cell("TOP", elements)]);
    let (_dir, r) = build(&bytes, true);
    let idx = r.unwrap();
    let top = idx.cell_by_name("TOP").unwrap();
    assert!(!idx.tiles(top).unwrap().is_empty(), "the cell was untiled");
    let mut want = Digest::default();
    for i in 0..70_000i64 {
        want.add((i % 300) * 10, (i / 300) * 10);
    }
    want.add(0, 0);
    assert_eq!(flat_digest(&idx, "TOP", FLOOR), want);
}

#[test]
fn instance_blocks_held_down_a_chain_are_charged_together() {
    let _turn = take_turn();
    // Five cells, each placing the next with 600,000 explicit offsets (9.6 MB decoded, in two
    // pieces of one block) of which a small region reaches the first. The walk holds the block
    // of every cell above the one it is in.
    let offsets: Vec<Point> = (0..600_000i64).map(|i| Point::new(i * 1_000, 0)).collect();
    let mut cells = vec![square_cell("SQ")];
    let mut below = "SQ".to_string();
    for level in 0..5 {
        let name = format!("C{level}");
        let place = Element::Placement(rectilis_oasis::Placement {
            cell: NameRef::Name(below.clone()),
            at: Point::new(0, 0),
            flip: false,
            magnification: 1.0,
            angle_deg: 0.0,
            repetition: Some(Repetition::Explicit {
                offsets: offsets.clone(),
            }),
            properties: vec![],
        });
        cells.push(cell(&name, vec![place]));
        below = name;
    }
    let (_dir, r) = build(&oasis(cells), false);
    let idx = r.unwrap();
    let top = idx.cell_by_name("C4").unwrap();
    let run = |held_bytes: u64| {
        let q = Query {
            region: Some(rectilis_geom::Rect {
                min: Point::new(0, 0),
                max: Point::new(10, 10),
            }),
            ..Query::flat(top)
        };
        let opts = QueryOptions {
            held_bytes,
            ..QueryOptions::default()
        };
        let mut shapes = 0usize;
        idx.query(&q, &opts, &mut |e: QueryEvent| {
            if let QueryEvent::Shapes(b) = e {
                shapes += b.starts.len() - 1;
            }
            Control::Continue
        })
        .map(|_| shapes)
    };
    assert_eq!(run(512 << 20).unwrap(), 1);
    // A level takes about 10 MB, held while the cells below it are walked: 32 MiB holds three of
    // them, and the fourth is refused.
    let r = run(32 << 20);
    assert!(matches!(r, Err(IndexError::BudgetExceeded { .. })), "{r:?}");
}

#[test]
fn a_big_build_budget_does_not_make_bigger_parts() {
    let _turn = take_turn();
    // One tile of 2.4 million rectangles, about 15 MB of records, built with a budget that used to
    // let a part grow to 64 MiB: the parts close at 8 MiB.
    let dir = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let src = dir.path().join("flat.oas");
    {
        let out = std::io::BufWriter::new(fs::File::create(&src).unwrap());
        let mut w = rectilis_oasis::OasisStreamWriter::new(
            out,
            "1.0",
            1000.0,
            rectilis_oasis::StreamWriteOptions::default(),
        )
        .unwrap();
        w.begin_cell("FLAT", &[]).unwrap();
        for i in 0..2_400_000i64 {
            w.element(&Element::Rectangle(Rectangle {
                layer: 1,
                datatype: 0,
                at: Point::new((i % 1_500) * 7_919, (i / 1_500) * 104_729 % 1_000_003),
                width: 1 + (i % 50) as u64,
                height: 1 + (i % 70) as u64,
                repetition: None,
                properties: vec![],
            }))
            .unwrap();
        }
        w.end_cell().unwrap();
        std::io::Write::flush(&mut w.finish().unwrap()).unwrap();
    }
    let opts = IndexOptions {
        tile_all: true,
        max_tile_levels: 0,
        memory_budget: 16 << 30,
        ..IndexOptions::default()
    };
    let (idx, _) = open_or_build(&src, None, &opts, &mut |_| {}).unwrap();
    let top = idx.cell_by_name("FLAT").unwrap();
    let parts = idx.tiles(top).unwrap();
    assert!(parts.len() >= 2, "{} parts", parts.len());
    for t in parts {
        let raw = u64::from(t.raw_len.get());
        assert!(
            raw <= BLOCK_SPLIT_RAW + BLOCK_SPLIT_RAW / 4,
            "a part of {raw} bytes"
        );
    }
}

#[test]
fn the_pieces_of_a_cut_up_repetition_are_summarised_as_one_box() {
    let _turn = take_turn();
    // 2,000,000 offsets are cut into eight pieces in four blocks. Below a pixel they are one box
    // of 2,000,000 placements, as they were before: the hull of the pieces, not eight boxes.
    let offsets: Vec<Point> = (0..2_000_000i64)
        .map(|i| Point::new(i * 4, (i % 7) * 4))
        .collect();
    let bytes = oasis(vec![
        square_cell("SQ"),
        cell("TOP", vec![place_explicit(offsets)]),
    ]);
    let (_dir, r) = build(&bytes, false);
    let idx = r.unwrap();
    let top = idx.cell_by_name("TOP").unwrap();
    let run = |region: Option<rectilis_geom::Rect>| {
        let q = Query {
            min_feature: 100,
            region,
            ..Query::flat(top)
        };
        let mut boxes = Vec::new();
        idx.query(&q, &QueryOptions::with_lod(), &mut |e: QueryEvent| {
            if let QueryEvent::CellBoxes(v) = e {
                boxes.extend(v);
            }
            Control::Continue
        })
        .unwrap();
        boxes
    };
    let boxes = run(None);
    assert_eq!(boxes.len(), 1, "{boxes:?}");
    assert_eq!(boxes[0].count, 2_000_000);
    assert_eq!(
        boxes[0].bbox,
        rectilis_geom::Rect {
            min: Point::new(0, 0),
            max: Point::new(7_999_996 + 2, 24 + 2),
        }
    );
    // Cut to a region, the box is the hull cut to it and counts the placements inside.
    let region = rectilis_geom::Rect {
        min: Point::new(1_000_000, 0),
        max: Point::new(3_000_000, 1_000),
    };
    let boxes = run(Some(region));
    assert_eq!(boxes.len(), 1, "{boxes:?}");
    assert_eq!(
        boxes[0].bbox,
        rectilis_geom::Rect {
            min: Point::new(1_000_000, 0),
            max: Point::new(3_000_000, 26),
        }
    );
    assert!(
        (499_000..=501_000).contains(&boxes[0].count),
        "{}",
        boxes[0].count
    );
}

#[test]
fn two_levels_of_explicit_repetitions_walk_within_the_floor() {
    let _turn = take_turn();
    // TOP places MID 64 times with 32,000 offsets each, and MID places LEAF the same: fill cells
    // placed by arbitrary repetitions inside regions placed the same way. Each level's block is
    // 16 MiB decoded and the walk holds the one above while it decodes the one below.
    let place = |child: &str, k: i64| {
        let offsets: Vec<Point> = (0..32_000i64)
            .map(|i| Point::new(i * 1_000, i % 2))
            .collect();
        place_explicit_to(child, Point::new(0, k * 100_000), offsets)
    };
    let bytes = oasis(vec![
        square_cell("SQ"),
        cell("MID", (0..64).map(|k| place("SQ", k)).collect()),
        cell("TOP", (0..64).map(|k| place("MID", k)).collect()),
    ]);
    let (_dir, r) = build(&bytes, false);
    let idx = r.unwrap();
    let top = idx.cell_by_name("TOP").unwrap();
    // A walk holds one block of TOP and one of MID, not all of either.
    let needs = idx.decode_needs();
    assert!(needs.max_held_chain >= 2 * 15 * (1 << 20), "{needs:?}");
    assert!(
        needs.max_held_chain <= needs.total_block_decoded / 2,
        "{needs:?}"
    );
    let q = Query {
        region: Some(rectilis_geom::Rect {
            min: Point::new(0, 0),
            max: Point::new(50, 50),
        }),
        ..Query::flat(top)
    };
    let opts = QueryOptions {
        block_bytes: FLOOR,
        held_bytes: needs.max_held_chain,
        ..QueryOptions::default()
    };
    let mut got = Digest::default();
    idx.query(&q, &opts, &mut |e: QueryEvent| {
        if let QueryEvent::Shapes(b) = e {
            for w in b.starts.windows(2) {
                let p = b.points[w[0] as usize];
                got.add(p.x, p.y);
            }
        }
        Control::Continue
    })
    .unwrap();
    let mut want = Digest::default();
    want.add(0, 0);
    assert_eq!(got, want);
}

fn lod_boxes(
    idx: &rectilis_index::Index,
    top: &str,
    min_feature: u64,
) -> Vec<rectilis_index::query::CellBox> {
    let top = idx.cell_by_name(top).unwrap();
    let q = Query {
        min_feature,
        ..Query::flat(top)
    };
    let mut boxes = Vec::new();
    idx.query(&q, &QueryOptions::with_lod(), &mut |e: QueryEvent| {
        if let QueryEvent::CellBoxes(v) = e {
            boxes.extend(v);
        }
        Control::Continue
    })
    .unwrap();
    boxes
}

#[test]
fn summary_boxes_join_only_the_pieces_of_one_repetition() {
    let _turn = take_turn();
    let list = || vec![Point::new(0, 0), Point::new(100, 0), Point::new(200, 0)];
    // G places P three times in a grid, and P holds a wide rectangle and one placement of SQ with
    // three explicit offsets. The copies of P are visited one after another, and each draws its
    // own box of SQ.
    let p = cell(
        "P",
        vec![
            Element::Rectangle(Rectangle {
                layer: 2,
                datatype: 0,
                at: Point::new(0, 0),
                width: 400_000,
                height: 10,
                repetition: None,
                properties: vec![],
            }),
            place_explicit_to("SQ", Point::new(0, 0), list()),
        ],
    );
    let g = cell(
        "G",
        vec![Element::Placement(rectilis_oasis::Placement {
            cell: NameRef::Name("P".into()),
            at: Point::new(0, 0),
            flip: false,
            magnification: 1.0,
            angle_deg: 0.0,
            repetition: Some(Repetition::Grid {
                cols: 1,
                rows: 3,
                col_step: Point::new(0, 0),
                row_step: Point::new(0, 50_000),
            }),
            properties: vec![],
        })],
    );
    let (_dir, r) = build(&oasis(vec![square_cell("SQ"), p, g]), false);
    let idx = r.unwrap();
    let sq = idx.cell_by_name("SQ").unwrap();
    let boxes: Vec<_> = lod_boxes(&idx, "G", 977)
        .into_iter()
        .filter(|b| b.cell == sq)
        .collect();
    assert_eq!(boxes.len(), 3, "{boxes:?}");
    assert!(boxes.iter().all(|b| b.count == 3), "{boxes:?}");

    // Two placements of the same cell, in the same place, with the same offsets, are two
    // summaries, as they were before pieces were marked.
    let twice = oasis(vec![
        square_cell("SQ"),
        cell("TOP", vec![place_explicit(list()), place_explicit(list())]),
    ]);
    let (_dir, r) = build(&twice, false);
    let idx = r.unwrap();
    let boxes = lod_boxes(&idx, "TOP", 977);
    assert_eq!(boxes.len(), 2, "{boxes:?}");
    assert!(boxes.iter().all(|b| b.count == 3), "{boxes:?}");
}

#[test]
fn held_instances_are_released_as_they_are_walked() {
    let _turn = take_turn();
    // TOP places MID with 786,432 explicit offsets, a million dbu apart: three pieces of 4 MiB
    // decoded, in one block. MID is 750,000 dbu wide with a block of 12 MiB (750,000 offsets of
    // LEAF). A small region reaches only the last piece, so the walk is in MID with TOP's block
    // held, but the two pieces before the last are done with by then: 4 + 12 MiB fits 18 MiB,
    // 12 + 12 does not.
    let top_offsets: Vec<Point> = (0..786_432i64)
        .map(|i| Point::new(i * 1_000_000, 0))
        .collect();
    let mid_offsets: Vec<Point> = (0..750_000i64).map(|i| Point::new(i, 0)).collect();
    let bytes = oasis(vec![
        square_cell("SQ"),
        cell(
            "MID",
            vec![place_explicit_to("SQ", Point::new(0, 0), mid_offsets)],
        ),
        cell(
            "TOP",
            vec![place_explicit_to("MID", Point::new(0, 0), top_offsets)],
        ),
    ]);
    let (_dir, r) = build(&bytes, false);
    let idx = r.unwrap();
    let top = idx.cell_by_name("TOP").unwrap();
    let x = 700_000i64 * 1_000_000;
    let q = Query {
        region: Some(rectilis_geom::Rect {
            min: Point::new(x, 0),
            max: Point::new(x + 1, 1),
        }),
        ..Query::flat(top)
    };
    let run = |held_bytes: u64| {
        let opts = QueryOptions {
            held_bytes,
            ..QueryOptions::default()
        };
        let mut shapes = 0usize;
        idx.query(&q, &opts, &mut |e: QueryEvent| {
            if let QueryEvent::Shapes(b) = e {
                shapes += b.starts.len() - 1;
            }
            Control::Continue
        })
        .map(|_| shapes)
    };
    assert!(run(18 << 20).unwrap() >= 1);
    let r = run(14 << 20);
    assert!(matches!(r, Err(IndexError::BudgetExceeded { .. })), "{r:?}");
}

#[test]
fn a_query_without_texts_does_not_copy_their_strings() {
    let _turn = take_turn();
    let mut elements: Vec<Element> = (0..100i64)
        .map(|i| {
            Element::Rectangle(Rectangle {
                layer: 1,
                datatype: 0,
                at: Point::new(i * 10, 0),
                width: 5,
                height: 5,
                repetition: None,
                properties: vec![],
            })
        })
        .collect();
    elements.push(Element::Text(rectilis_oasis::Text {
        string: NameRef::Name("x".repeat(2_000_000)),
        layer: 3,
        texttype: 0,
        at: Point::new(1, 1),
        repetition: None,
        properties: vec![],
    }));
    let (_dir, r) = build(&oasis(vec![cell("TOP", elements)]), true);
    let idx = r.unwrap();
    let top = idx.cell_by_name("TOP").unwrap();
    // The part says it takes the string; a caller that allows only 1 MiB for it is refused if it
    // wants texts, and drawn if it does not.
    assert!(idx.decode_needs().max_part_footprint >= 2_000_000);
    let run = |texts: bool| {
        let q = Query {
            texts,
            ..Query::flat(top)
        };
        let opts = QueryOptions {
            block_bytes: 1 << 20,
            lone_bytes: 0,
            ..QueryOptions::default()
        };
        idx.query(&q, &opts, &mut |_: QueryEvent| Control::Continue)
    };
    let r = run(true);
    assert!(matches!(r, Err(IndexError::BudgetExceeded { .. })), "{r:?}");
    assert_eq!(run(false).unwrap().shapes, 100);
}
