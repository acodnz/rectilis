// SPDX-License-Identifier: MIT OR Apache-2.0
//! OASIS LAYERNAME records (§19) kept in the index: from strict and non-strict files, none for
//! GDSII, a damaged section refused, and an older index rebuilt.
use std::fs;
use std::path::Path;

use rectilis_fixtures::{cases, library_bytes};
use rectilis_geom::Point;
use rectilis_index::build::{BuildReason, IndexOptions};
use rectilis_index::format::{Header, LayerNameRecord, SectionEntry, section};
use rectilis_index::model::LayerKey;
use rectilis_index::{Index, IndexError, LayerNameEntry, open_or_build};
use rectilis_oasis::{
    Cell, Element, LayerName, NameMode, OasisLibrary, Rectangle, Validation, WriteOptions,
    write_oasis,
};
use zerocopy::little_endian::{U32, U64};
use zerocopy::{FromBytes, IntoBytes};

fn scratch() -> tempfile::TempDir {
    tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap()
}

fn ln(name: &str, text: bool, layers: (u64, u64), types: (u64, u64)) -> LayerName {
    LayerName {
        name: name.to_string(),
        text,
        layers,
        types,
    }
}

fn library(layer_names: Vec<LayerName>) -> OasisLibrary {
    OasisLibrary {
        version: "1.0".into(),
        unit: 1000.0,
        cells: vec![Cell {
            name: "TOP".into(),
            elements: vec![Element::Rectangle(Rectangle {
                layer: 1,
                datatype: 0,
                at: Point::new(0, 0),
                width: 100,
                height: 100,
                repetition: None,
                properties: vec![],
            })],
            properties: vec![],
            name_properties: vec![],
        }],
        layer_names,
        properties: vec![],
        name_table_properties: vec![],
        table_offsets: None,
        was_gzipped: false,
    }
}

fn oasis(lib: &OasisLibrary, strict: bool) -> Vec<u8> {
    let opts = WriteOptions {
        names: if strict {
            NameMode::ImplicitNumbers
        } else {
            NameMode::Inline
        },
        strict,
        cblocks: false,
        validation: Validation::Crc32,
        table_offsets_in_end: strict,
        use_modal: false,
    };
    let mut out = Vec::new();
    write_oasis(lib, &opts, &mut out).unwrap();
    out
}

fn build(dir: &Path, name: &str, bytes: &[u8]) -> (Index, rectilis_index::IndexReport) {
    let src = dir.join(name);
    fs::write(&src, bytes).unwrap();
    open_or_build(&src, None, &IndexOptions::default(), &mut |_| {}).unwrap()
}

fn entry(name: &str, layers: (u64, u64), types: (u64, u64), text: bool) -> LayerNameEntry {
    LayerNameEntry {
        name: name.to_string(),
        layers: layers.0..=layers.1,
        datatypes: types.0..=types.1,
        text,
    }
}

fn names() -> Vec<LayerName> {
    vec![
        ln("M1", false, (1, 1), (0, 0)),
        ln("M1_ALL", false, (1, 1), (0, u64::MAX)),
        ln("LBL", true, (5, 9), (0, 3)),
        ln("ANY", false, (0, u64::MAX), (4, u64::MAX)),
        ln("M1", false, (30, 31), (7, 7)),
    ]
}

#[test]
fn layer_names_round_trip() {
    let want = vec![
        entry("M1", (1, 1), (0, 0), false),
        entry("M1_ALL", (1, 1), (0, u64::MAX), false),
        entry("LBL", (5, 9), (0, 3), true),
        entry("ANY", (0, u64::MAX), (4, u64::MAX), false),
        entry("M1", (30, 31), (7, 7), false),
    ];
    for strict in [true, false] {
        let dir = scratch();
        let (idx, _) = build(dir.path(), "a.oas", &oasis(&library(names()), strict));
        assert_eq!(idx.layer_names().unwrap(), want, "strict={strict}");
        // The first entry that holds the key wins; text and geometry are separate.
        let key = |layer, datatype| LayerKey { layer, datatype };
        let name = |k, t| idx.layer_name(k, t).unwrap();
        assert_eq!(name(key(1, 0), false).as_deref(), Some("M1"));
        assert_eq!(name(key(1, 9), false).as_deref(), Some("M1_ALL"));
        assert_eq!(name(key(6, 2), true).as_deref(), Some("LBL"));
        assert_eq!(name(key(6, 2), false), None);
        assert_eq!(name(key(6, 4), false).as_deref(), Some("ANY"));
        // ANY comes first in file order, so it shadows the later M1 entry.
        assert_eq!(name(key(31, 7), false).as_deref(), Some("ANY"));
        assert_eq!(name(key(2, 0), false), None);
        // Reopening reads the same section.
        let again = Index::open(idx.path(), idx.source_path()).unwrap();
        assert_eq!(again.layer_names().unwrap(), want);
    }
}

#[test]
fn no_layer_names_is_an_empty_list() {
    let dir = scratch();
    let (idx, _) = build(dir.path(), "a.oas", &oasis(&library(vec![]), true));
    assert!(idx.layer_names().unwrap().is_empty());
    assert_eq!(
        idx.layer_name(
            LayerKey {
                layer: 1,
                datatype: 0
            },
            false
        )
        .unwrap(),
        None
    );
}

#[test]
fn gds_has_no_layer_names() {
    let dir = scratch();
    let case = &cases()[0];
    let (idx, _) = build(dir.path(), "a.gds", &library_bytes(&case.library).unwrap());
    assert!(idx.layer_names().unwrap().is_empty());
}

fn table_at(index: &[u8]) -> usize {
    let at = std::mem::offset_of!(Header, section_table_offset);
    u64::from_le_bytes(index[at..at + 8].try_into().unwrap()) as usize
}

fn entries(index: &[u8]) -> Vec<SectionEntry> {
    let n = std::mem::offset_of!(Header, section_count);
    let count = u32::from_le_bytes(index[n..n + 4].try_into().unwrap()) as usize;
    let at = table_at(index);
    <[SectionEntry]>::ref_from_bytes(&index[at..at + count * 32])
        .unwrap()
        .to_vec()
}

/// Edits the record `n` of the layer names section and fixes the section checksum.
fn corrupt_with(edit: impl FnOnce(&mut LayerNameRecord)) -> IndexError {
    let dir = scratch();
    let (idx, _) = build(dir.path(), "a.oas", &oasis(&library(names()), true));
    let mut bytes = fs::read(idx.path()).unwrap();
    let table_at = table_at(&bytes);
    let (i, e) = entries(&bytes)
        .into_iter()
        .enumerate()
        .find(|(_, e)| e.kind.get() == section::LAYER_NAMES)
        .expect("a LayerNames section");
    let (off, len) = (e.offset.get() as usize, e.len.get() as usize);
    let size = std::mem::size_of::<LayerNameRecord>();
    assert_eq!(len, 5 * size);
    let mut rec = LayerNameRecord::read_from_bytes(&bytes[off + size..off + 2 * size]).unwrap();
    edit(&mut rec);
    bytes[off + size..off + 2 * size].copy_from_slice(rec.as_bytes());
    let crc = crc32fast::hash(&bytes[off..off + len]);
    let crc_at = table_at + i * 32 + 24;
    bytes[crc_at..crc_at + 4].copy_from_slice(&crc.to_le_bytes());
    // The header checksum covers the preceding bytes only, not the section table.
    let src = fs::read(idx.source_path()).unwrap();
    let meta = fs::metadata(idx.source_path()).unwrap();
    let mtime = meta
        .modified()
        .unwrap()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos() as u64;
    match Index::from_bytes(
        std::sync::Arc::new(bytes),
        std::sync::Arc::new(src),
        meta.len(),
        mtime,
        None,
    ) {
        Err(e) => e,
        Ok(_) => panic!("the index opened"),
    }
}

#[test]
fn corrupt_layer_names_section_is_corrupt() {
    type Edit = Box<dyn FnOnce(&mut LayerNameRecord)>;
    let cases: Vec<(&str, Edit)> = vec![
        (
            "layer name string id out of range",
            Box::new(|r| r.name = U32::new(u32::MAX)),
        ),
        (
            "layer name range is reversed",
            Box::new(|r| {
                r.layer_lo = U64::new(5);
                r.layer_hi = U64::new(2);
            }),
        ),
        (
            "layer name range is reversed",
            Box::new(|r| {
                r.datatype_lo = U64::new(5);
                r.datatype_hi = U64::new(2);
            }),
        ),
        (
            "layer name has unknown flags",
            Box::new(|r| r.flags = U32::new(2)),
        ),
    ];
    for (want, edit) in cases {
        match corrupt_with(edit) {
            IndexError::Corrupt { what, .. } => assert_eq!(what, want),
            e => panic!("{want}: {e:?}"),
        }
    }
}

#[test]
fn a_ragged_layer_names_section_is_corrupt() {
    let dir = scratch();
    let (idx, _) = build(dir.path(), "a.oas", &oasis(&library(names()), true));
    let mut bytes = fs::read(idx.path()).unwrap();
    let table_at = table_at(&bytes);
    let i = entries(&bytes)
        .iter()
        .position(|e| e.kind.get() == section::LAYER_NAMES)
        .unwrap();
    // Shorten the section by a byte; the length field is at offset 16 of the entry.
    let at = table_at + i * 32 + 16;
    let len = u64::from_le_bytes(bytes[at..at + 8].try_into().unwrap()) - 1;
    bytes[at..at + 8].copy_from_slice(&len.to_le_bytes());
    let src = fs::read(idx.source_path()).unwrap();
    let r = Index::from_bytes(
        std::sync::Arc::new(bytes),
        std::sync::Arc::new(src),
        0,
        0,
        None,
    );
    assert!(
        matches!(r, Err(IndexError::Corrupt { .. })),
        "{:?}",
        r.map(|_| ())
    );
}

#[test]
fn v4_index_is_rebuilt() {
    let dir = scratch();
    let src = dir.path().join("a.oas");
    let index = dir.path().join("a.idx");
    fs::write(&src, oasis(&library(names()), true)).unwrap();
    let run = || open_or_build(&src, Some(&index), &IndexOptions::default(), &mut |_| {}).unwrap();
    let (_, r) = run();
    assert!(r.built);
    let mut bytes = fs::read(&index).unwrap();
    bytes[8..12].copy_from_slice(&4u32.to_le_bytes());
    fs::write(&index, bytes).unwrap();
    let (idx, r) = run();
    assert!(r.built);
    assert_eq!(r.reason, BuildReason::WrongVersion);
    assert_eq!(idx.layer_names().unwrap().len(), 5);
}
