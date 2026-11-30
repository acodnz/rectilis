// SPDX-License-Identifier: MIT OR Apache-2.0
//! The inflation cap: a few hundred bytes of gzip or CBLOCK must not expand into millions of
//! elements. Each fully modal two-byte RECTANGLE (`14 00`) grows the model by one element, so
//! the inflated size, not the raw size, would otherwise set the model size.
mod common;

use common::*;
use rectilis_oasis::{OasisError, ReadOptions, parse_oasis};

/// One RECTANGLE with every field present, then `blocks` CBLOCKs of `1 MiB` of two-byte fully
/// modal RECTANGLEs (about 1 KB each once deflated).
fn rect_file(blocks: usize) -> Vec<u8> {
    rect_file_sized(blocks, 1 << 19)
}

fn rect_file_sized(blocks: usize, rects: usize) -> Vec<u8> {
    let mut rec = cell("TOP");
    rec.extend([20u8, 0x7B]);
    uint(&mut rec, 1);
    uint(&mut rec, 0);
    uint(&mut rec, 5);
    uint(&mut rec, 5);
    sint(&mut rec, 0);
    sint(&mut rec, 0);
    let inner = [20u8, 0x00].repeat(rects);
    let block = cblock(&inner);
    for _ in 0..blocks {
        rec.extend(&block);
    }
    file(&rec, Scheme::Crc32)
}

fn capped(r: Result<rectilis_oasis::OasisLibrary, OasisError>) -> bool {
    matches!(
        r,
        Err(OasisError::CblockTooLarge { .. }
            | OasisError::GzipTooLarge { .. }
            | OasisError::ModelTooLarge { .. })
    )
}

fn small_cap() -> ReadOptions {
    ReadOptions {
        inflate_base: 1 << 20,
        ..ReadOptions::default()
    }
}

#[test]
fn cblocks_cannot_inflate_past_the_ratio() {
    // 8 MiB of records from a file of about 8 KB: a ratio of 1000.
    let bytes = rect_file(8);
    assert!(bytes.len() < 20_000, "file is {} bytes", bytes.len());
    assert!(capped(parse_oasis(&bytes, &small_cap())));
}

#[test]
fn gzip_cannot_inflate_past_the_ratio() {
    let bytes = gzip(&rect_file(8));
    assert!(bytes.len() < 2_000, "file is {} bytes", bytes.len());
    assert!(capped(parse_oasis(&bytes, &small_cap())));
}

#[test]
fn the_default_cap_stops_a_tiny_gzip_file_from_making_millions_of_elements() {
    // 16 MiB of records (8 million elements) from under 2 KB, past the 8 MiB base.
    let bytes = gzip(&rect_file(16));
    assert!(bytes.len() < 2_000, "file is {} bytes", bytes.len());
    assert!(capped(parse_oasis(&bytes, &ReadOptions::default())));
}

#[test]
fn the_default_cap_stops_a_small_cblock_file() {
    // 64 MiB of records from about 64 KB: past 8 MiB plus 256 per raw byte (about 24 MiB).
    let bytes = rect_file(64);
    assert!(bytes.len() < 100_000, "file is {} bytes", bytes.len());
    assert!(capped(parse_oasis(&bytes, &ReadOptions::default())));
}

#[test]
fn ordinary_ratios_are_untouched() {
    // 16,384 rectangles in 32 KB inflated: well inside both the inflation and model allowances.
    let bytes = rect_file_sized(1, 1 << 14);
    let lib = parse_oasis(&bytes, &ReadOptions::default()).unwrap();
    assert_eq!(lib.cells[0].elements.len(), 1 + (1 << 14));
}

#[test]
fn the_hard_ceiling_still_applies() {
    let opts = ReadOptions {
        max_inflated_bytes: 1 << 14,
        ..ReadOptions::default()
    };
    assert!(capped(parse_oasis(&rect_file_sized(1, 1 << 14), &opts)));
}
