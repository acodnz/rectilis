// SPDX-License-Identifier: MIT OR Apache-2.0
//! Byte builders for OASIS test streams. Shared by the record, element and reader tests, so not
//! every helper is used by every test binary.
#![allow(dead_code)]

use std::io::Write;

use flate2::Compression;
use flate2::write::{DeflateEncoder, GzEncoder};

/// The 13 magic bytes (§6.4).
pub const MAGIC: &[u8; 13] = b"%SEMI-OASIS\r\n";

/// Table offsets as (strict flag, byte offset) pairs in the order of §13.5.
pub type Offsets = [(u64, u64); 6];

/// Appends an unsigned integer (§7.2.1).
pub fn uint(out: &mut Vec<u8>, mut v: u64) {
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

/// Appends a signed integer (§7.2.2).
pub fn sint(out: &mut Vec<u8>, v: i64) {
    let raw = (v.unsigned_abs() << 1) | u64::from(v < 0);
    uint(out, raw);
}

/// Appends a real of type 0, a positive whole number (§7.3).
pub fn real_int(out: &mut Vec<u8>, v: u64) {
    uint(out, 0);
    uint(out, v);
}

/// Appends a real of type 7, an IEEE double (§7.3).
pub fn real_f64(out: &mut Vec<u8>, v: f64) {
    uint(out, 7);
    out.extend_from_slice(&v.to_le_bytes());
}

/// Appends a b-string (§7.4.1): length, then bytes.
pub fn bstring(out: &mut Vec<u8>, bytes: &[u8]) {
    uint(out, bytes.len() as u64);
    out.extend_from_slice(bytes);
}

/// Appends an a-string or n-string. Both are length-prefixed on the wire.
pub fn astring(out: &mut Vec<u8>, s: &str) {
    bstring(out, s.as_bytes());
}

/// Appends a table-offsets structure (§13.5).
pub fn table_offsets(out: &mut Vec<u8>, offsets: &Offsets) {
    for &(flag, offset) in offsets {
        uint(out, flag);
        uint(out, offset);
    }
}

/// A START record (§13) with unit given as a whole number. `offsets` is written inside it when
/// `Some`, which also sets offset-flag to 0; `None` sets offset-flag to 1 (offsets in END).
pub fn start(version: &str, unit: u64, offsets: Option<&Offsets>) -> Vec<u8> {
    let mut out = vec![1];
    astring(&mut out, version);
    real_int(&mut out, unit);
    match offsets {
        Some(t) => {
            uint(&mut out, 0);
            table_offsets(&mut out, t);
        }
        None => uint(&mut out, 1),
    }
    out
}

/// Which validation scheme END uses (§14.3).
#[derive(Clone, Copy)]
pub enum Scheme {
    None,
    Crc32,
    Checksum32,
}

/// Builds an END record (§14) of exactly 256 bytes. `before` is every byte of the file from the
/// START record id up to (not including) END, which the signature covers together with the END
/// bytes before the signature. `offsets` is written when `Some` (offset-flag 1 in START).
pub fn end(before: &[u8], scheme: Scheme, offsets: Option<&Offsets>) -> Vec<u8> {
    let sig_len = match scheme {
        Scheme::None => 0,
        _ => 4,
    };
    let mut head = vec![2];
    if let Some(t) = offsets {
        table_offsets(&mut head, t);
    }
    // Pick the padding length so that the whole record is 256 bytes. The length prefix is one
    // byte below 128 and two bytes above.
    let fixed = head.len() + 1 + sig_len;
    let pad_len = (0..=256usize)
        .rev()
        .find(|&l| {
            let mut p = Vec::new();
            uint(&mut p, l as u64);
            fixed + p.len() + l == 256
        })
        .expect("a padding length exists");
    bstring(&mut head, &vec![0u8; pad_len]);
    uint(
        &mut head,
        match scheme {
            Scheme::None => 0,
            Scheme::Crc32 => 1,
            Scheme::Checksum32 => 2,
        },
    );
    let mut covered = before.to_vec();
    covered.extend_from_slice(&head);
    match scheme {
        Scheme::None => {}
        Scheme::Crc32 => head.extend_from_slice(&crc32fast::hash(&covered).to_le_bytes()),
        Scheme::Checksum32 => {
            let sum = covered
                .iter()
                .fold(0u32, |a, &b| a.wrapping_add(u32::from(b)));
            head.extend_from_slice(&sum.to_le_bytes());
        }
    }
    assert_eq!(head.len(), 256);
    head
}

/// A CELLNAME record with implicit numbering (§15, record 3).
pub fn cellname(name: &str) -> Vec<u8> {
    let mut out = vec![3];
    astring(&mut out, name);
    out
}

/// Raw DEFLATE of `data` (RFC 1951), as CBLOCK carries it (§35.3).
pub fn deflate(data: &[u8]) -> Vec<u8> {
    let mut e = DeflateEncoder::new(Vec::new(), Compression::default());
    e.write_all(data).unwrap();
    e.finish().unwrap()
}

/// A CBLOCK record (§35) around `inner` with the correct counts.
pub fn cblock(inner: &[u8]) -> Vec<u8> {
    let comp = deflate(inner);
    cblock_raw(0, inner.len() as u64, &comp)
}

/// A CBLOCK record with arbitrary header values, for error tests.
pub fn cblock_raw(comp_type: u64, uncomp: u64, comp: &[u8]) -> Vec<u8> {
    let mut out = vec![34];
    uint(&mut out, comp_type);
    uint(&mut out, uncomp);
    uint(&mut out, comp.len() as u64);
    out.extend_from_slice(comp);
    out
}

/// Wraps a whole file in gzip.
pub fn gzip(data: &[u8]) -> Vec<u8> {
    let mut e = GzEncoder::new(Vec::new(), Compression::default());
    e.write_all(data).unwrap();
    e.finish().unwrap()
}

/// Assembles a complete file: magic, START (unit 1000, offsets in START all zero), `records`,
/// then END with `scheme`.
pub fn file(records: &[u8], scheme: Scheme) -> Vec<u8> {
    let mut body = start("1.0", 1000, Some(&[(0, 0); 6]));
    body.extend_from_slice(records);
    let end = end(&body, scheme, None);
    let mut out = MAGIC.to_vec();
    out.extend_from_slice(&body);
    out.extend_from_slice(&end);
    out
}

/// A CELL record naming the cell in place (§20, record 14).
pub fn cell(name: &str) -> Vec<u8> {
    let mut out = vec![14];
    astring(&mut out, name);
    out
}

/// A record: its id followed by `body`.
pub fn rec(id: u64, body: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    uint(&mut out, id);
    out.extend_from_slice(body);
    out
}

/// Appends a repetition of type 2 (§7.6.4): `count` elements spaced `step` apart along x.
pub fn rep_line_x(out: &mut Vec<u8>, count: u64, step: u64) {
    uint(out, 2);
    uint(out, count - 2);
    uint(out, step);
}
