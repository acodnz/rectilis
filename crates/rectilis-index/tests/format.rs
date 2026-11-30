// SPDX-License-Identifier: MIT OR Apache-2.0
use std::mem::size_of;

use rectilis_index::format::*;

#[test]
fn magic_is_rctidx01() {
    assert_eq!(MAGIC, *b"RCTIDX01");
}

#[test]
fn record_sizes() {
    assert_eq!(size_of::<Header>(), 128);
    assert_eq!(size_of::<SectionEntry>(), 32);
    assert_eq!(size_of::<CellRecord>(), 152);
    assert_eq!(size_of::<LayerKeyRecord>(), 16);
    assert_eq!(size_of::<InstanceBlockRecord>(), 32);
    assert_eq!(size_of::<TileRecord>(), 56);
    assert_eq!(size_of::<TileSummaryRecord>(), 32);
    assert_eq!(size_of::<TextTableRecord>(), 16);
    assert_eq!(size_of::<rectilis_index::rtree::Node>(), 40);
}

#[test]
fn header_reads_back_in_place() {
    use zerocopy::{FromBytes, IntoBytes};
    let mut bytes = vec![0u8; 128];
    bytes[..8].copy_from_slice(&MAGIC);
    bytes[8..12].copy_from_slice(&FORMAT_VERSION.to_le_bytes());
    let header = Header::ref_from_bytes(&bytes).unwrap();
    assert_eq!(header.magic, MAGIC);
    assert_eq!(header.format_version.get(), FORMAT_VERSION);
    assert_eq!(header.as_bytes().len(), HEADER_LEN as usize);
    assert!(Header::ref_from_bytes(&bytes[..127]).is_err());
}

#[test]
fn source_kind_round_trips() {
    assert_eq!(
        SourceKind::from_u8(SourceKind::Gds as u8),
        Some(SourceKind::Gds)
    );
    assert_eq!(
        SourceKind::from_u8(SourceKind::Oasis as u8),
        Some(SourceKind::Oasis)
    );
    assert_eq!(SourceKind::from_u8(0), None);
}

#[test]
fn version_6_record_sizes() {
    assert_eq!(size_of::<NodeSummaryRecord>(), 16);
    assert_eq!(size_of::<CoverageRecord>(), 16);
    assert_eq!(FORMAT_VERSION, 6);
    assert_eq!(section::LAST, 21);
    assert_eq!(size_of::<LayerNameRecord>(), 48);
    assert_eq!(size_of::<PropertyDirRecord>(), 32);
}
