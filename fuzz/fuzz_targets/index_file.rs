// SPDX-License-Identifier: MIT OR Apache-2.0
#![no_main]

use std::mem::{offset_of, size_of};
use std::sync::{Arc, OnceLock};

use libfuzzer_sys::fuzz_target;
use rectilis_index::Index;
use rectilis_index::format::{
    HEADER_LEN, Header, InstanceBlockRecord, SectionEntry, TileRecord, section,
};
use rectilis_index::hash::content_hash;
use rectilis_index::model::{CellId, Control};
use rectilis_index::query::{Query, QueryEvent, QueryOptions};
use rectilis_index::totals::expanded_totals;

/// The mtime both the patched header and the harness claim, so the source is never hashed twice.
const MTIME: u64 = 1;
/// Cells whose stored content is decoded per input; keeps one input from running long.
const MAX_CELLS: u32 = 256;

type Bytes = Arc<dyn AsRef<[u8]> + Send + Sync>;

type Source = (Arc<Vec<u8>>, [u8; 16]);

/// Every generated fixture, GDSII and OASIS (strict and CBLOCK among them), which is what the
/// seeded indexes are built from.
fn sources() -> &'static [Source] {
    static SOURCES: OnceLock<Vec<Source>> = OnceLock::new();
    SOURCES.get_or_init(|| {
        let mut all: Vec<Vec<u8>> = Vec::new();
        for case in rectilis_fixtures::cases() {
            all.push(rectilis_fixtures::library_bytes(&case.library).expect("serialising to a Vec"));
        }
        for case in rectilis_fixtures::oasis_cases() {
            all.push(rectilis_fixtures::oasis_bytes(&case).expect("serialising to a Vec"));
        }
        for case in rectilis_fixtures::oasis_raw_cases() {
            all.push(case.bytes);
        }
        all.into_iter()
            .map(|bytes| {
                let hash = content_hash(&bytes);
                (Arc::new(bytes), hash)
            })
            .collect()
    })
}

/// The source whose hash the input's header names, so each seed meets the file it was built from;
/// for a mutated hash, one picked by the input's first byte.
fn choose_source(data: &[u8]) -> &'static Source {
    let all = sources();
    let named = data
        .get(offset_of!(Header, source_hash)..offset_of!(Header, source_hash) + 16)
        .and_then(|h| all.iter().find(|s| s.1 == h));
    named.unwrap_or(&all[usize::from(data.first().copied().unwrap_or(0)) % all.len()])
}

fn u32_at(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(at..at + 4)?.try_into().ok()?))
}

fn u64_at(b: &[u8], at: usize) -> Option<u64> {
    Some(u64::from_le_bytes(b.get(at..at + 8)?.try_into().ok()?))
}

/// `base + len` bytes as a range inside `b`, when they fit.
fn within(b: &[u8], base: u64, len: u64) -> Option<std::ops::Range<usize>> {
    let end = base.checked_add(len)?;
    (end <= b.len() as u64).then_some(base as usize..end as usize)
}

/// Sets every checksum the reader verifies, innermost first: the tile and instance block CRCs,
/// then each section's, then the header's. A field that points outside the file is left alone;
/// the reader's rejection of it is part of what is being fuzzed.
fn recompute_checksums(b: &mut [u8], source_len: u64, source_hash: [u8; 16]) {
    if b.len() < HEADER_LEN as usize {
        return;
    }
    b[offset_of!(Header, source_len)..][..8].copy_from_slice(&source_len.to_le_bytes());
    b[offset_of!(Header, source_mtime_ns)..][..8].copy_from_slice(&MTIME.to_le_bytes());
    b[offset_of!(Header, source_hash)..][..16].copy_from_slice(&source_hash);

    let table_at = u64_at(b, offset_of!(Header, section_table_offset)).unwrap_or(0);
    let count = u32_at(b, offset_of!(Header, section_count)).unwrap_or(0);
    let entry = size_of::<SectionEntry>();
    let entries: Vec<(usize, u32, u64, u64)> = (0..u64::from(count))
        .map_while(|i| {
            let at = table_at.checked_add(i * entry as u64)?;
            let r = within(b, at, entry as u64)?;
            let kind = u32_at(b, r.start + offset_of!(SectionEntry, kind))?;
            let offset = u64_at(b, r.start + offset_of!(SectionEntry, offset))?;
            let len = u64_at(b, r.start + offset_of!(SectionEntry, len))?;
            Some((r.start, kind, offset, len))
        })
        .collect();
    let find = |b: &[u8], kind: u32| {
        entries
            .iter()
            .find(|e| e.1 == kind)
            .and_then(|e| within(b, e.2, e.3))
    };

    // (directory, data, record size, crc field, offset field, length field)
    let dirs = [
        (
            section::TILE_DIR,
            section::TILE_DATA,
            size_of::<TileRecord>(),
            offset_of!(TileRecord, crc32),
            offset_of!(TileRecord, data_offset),
            offset_of!(TileRecord, data_len),
        ),
        (
            section::INSTANCE_BLOCK_DIR,
            section::INSTANCE_BLOCK_DATA,
            size_of::<InstanceBlockRecord>(),
            offset_of!(InstanceBlockRecord, crc32),
            offset_of!(InstanceBlockRecord, data_offset),
            offset_of!(InstanceBlockRecord, data_len),
        ),
    ];
    for (dir_kind, data_kind, rec, crc_at, off_at, len_at) in dirs {
        let (Some(dir), Some(data)) = (find(b, dir_kind), find(b, data_kind)) else {
            continue;
        };
        for r in (dir.start..dir.end).step_by(rec) {
            if r + rec > dir.end {
                break;
            }
            let (Some(off), Some(len)) =
                (u64_at(b, r + off_at), u32_at(b, r + len_at).map(u64::from))
            else {
                continue;
            };
            let Some(range) = within(&b[data.clone()], off, len) else {
                continue;
            };
            let crc = crc32fast::hash(&b[data.start + range.start..data.start + range.end]);
            b[r + crc_at..r + crc_at + 4].copy_from_slice(&crc.to_le_bytes());
        }
    }
    for &(at, _, offset, len) in &entries {
        if let Some(r) = within(b, offset, len) {
            let crc = crc32fast::hash(&b[r]);
            let f = at + offset_of!(SectionEntry, crc32);
            b[f..f + 4].copy_from_slice(&crc.to_le_bytes());
        }
    }
    let crc_at = offset_of!(Header, header_crc32);
    let crc = crc32fast::hash(&b[..crc_at]);
    b[crc_at..crc_at + 4].copy_from_slice(&crc.to_le_bytes());
}

fuzz_target!(|data: &[u8]| {
    let (source, hash) = choose_source(data);
    let mut bytes = data.to_vec();
    recompute_checksums(&mut bytes, source.len() as u64, *hash);

    let index: Bytes = Arc::new(bytes);
    let source: Bytes = source.clone();
    let Ok((idx, _)) = Index::from_bytes(index, source.clone(), source_len(&source), MTIME, None)
    else {
        return;
    };

    // A crafted exponential hierarchy costs time, not memory; these keep it short.
    let opts = QueryOptions {
        max_instances: 100_000,
        max_depth: 64,
        ..QueryOptions::default()
    };
    for top in idx.top_cells() {
        let _ = idx.query(&Query::flat(top), &opts, &mut |_: QueryEvent| {
            Control::Continue
        });
    }
    // The level of detail reads the node summaries, the instance threshold, the coverage grids
    // and, for cells a few pixels across, rasters built by queries of their own; the feature size
    // follows the input so that each of them is reached.
    let lod = QueryOptions {
        max_instances: 100_000,
        max_depth: 64,
        ..QueryOptions::with_lod()
    };
    // The last byte of every seed lies inside the last section, so mutating it does change the
    // file; the harness recomputes the checksums, which is what lets such an input still open.
    let scale = 1 + u64::from(data.last().copied().unwrap_or(0)) % 128;
    for top in idx.top_cells() {
        let bbox = idx.cell(top).ok().and_then(|c| c.bbox);
        let q = Query {
            region: bbox,
            min_feature: bbox.map_or(1, |b| (b.width().max(b.height()) / scale).max(1)),
            texts: false,
            ..Query::flat(top)
        };
        let _ = idx.query(&q, &lod, &mut |_: QueryEvent| Control::Continue);
    }
    let _ = expanded_totals(&idx, &idx.top_cells());
    for id in 0..idx.cell_count().min(MAX_CELLS) {
        let _ = idx.cell_content(CellId(id));
        let _ = idx.child_counts(CellId(id));
        let _ = idx.node_summaries(CellId(id));
        for n in 0..idx.tiles(CellId(id)).map_or(0, |t| t.len().min(64)) {
            let _ = idx.tile_coverage(CellId(id), n);
            let _ = idx.tile_fine_coverage(CellId(id), n);
        }
    }
});

fn source_len(b: &Bytes) -> u64 {
    AsRef::<[u8]>::as_ref(&**b).len() as u64
}
