// SPDX-License-Identifier: MIT OR Apache-2.0
//! The on-disk record layouts: fixed-size, little-endian, read in place with `zerocopy`.
use zerocopy::little_endian::{F64, I64, U32, U64};
use zerocopy::{FromBytes, Immutable, IntoBytes, KnownLayout};

/// The first eight bytes of every index: what the file is, and which version of this
/// writer made it.
pub const MAGIC: [u8; 8] = *b"RCTIDX01";
/// The index file's extension, without its dot: the index beside `chip.oas` is
/// `chip.oas.rctidx`. Defined here, with the magic it agrees with, so that the name of an index
/// on disk is written once; `store::sidecar_path` is the way to build that path.
/// `crates/rectilis-cli/tests/brand.rs` fails if this and the magic disagree with `brand.toml`.
pub const EXTENSION: &str = "rctidx";
/// 4: blocks are at most `blocks::MAX_BLOCK_RAW` raw bytes (parts of 8 MiB at most, explicit
/// repetitions of more than `blocks::MAX_REP_OFFSETS` offsets written as several records).
/// 5: the `LayerNames` section holds the OASIS LAYERNAME records.
/// 6: the `PropertyDir` and `PropertyData` sections hold the file's, cells' and elements'
/// properties, and shape, text and instance records carry a reference into them.
pub const FORMAT_VERSION: u32 = 6;
/// The header's length in bytes, fixed so that what follows it does not move.
pub const HEADER_LEN: u32 = 128;

#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
/// Which format the indexed file is in.
pub enum SourceKind {
    /// A GDSII stream.
    Gds = 1,
    /// An OASIS file.
    Oasis = 2,
}

impl SourceKind {
    /// The kind a stored byte stands for, or `None` for a byte this version does not know.
    pub fn from_u8(v: u8) -> Option<SourceKind> {
        match v {
            1 => Some(SourceKind::Gds),
            2 => Some(SourceKind::Oasis),
            _ => None,
        }
    }
}

/// What the writer takes to fill in a header.
#[derive(Clone, Debug, PartialEq)]
pub struct HeaderFields {
    /// Which format the source is in.
    pub source_kind: SourceKind,
    /// The source is a strict-mode OASIS file.
    pub strict: bool,
    /// The source holds at least one CBLOCK.
    pub cblock: bool,
    /// The source arrived gzip-wrapped.
    pub gzip: bool,
    /// Every cell was tiled, rather than only those the build chose.
    pub tile_all: bool,
    /// The source's length in bytes, which is half of what says an index is stale.
    pub source_len: u64,
    /// The source's modification time in nanoseconds, which is the other half.
    pub source_mtime_ns: u64,
    /// A hash over parts of the source, to catch a change that kept the length and the
    /// time.
    pub source_hash: [u8; 16],
    /// Metres per database unit: the physical size of one coordinate step.
    pub meters_per_dbu: f64,
    /// User units per database unit, as the source declares them.
    pub user_units_per_dbu: f64,
    /// The version of rectilis that wrote the index.
    pub tool_version: String,
    /// When the index was built, in seconds since the epoch.
    pub build_unix_secs: u64,
    /// What the biggest record of a cell that is read from the source (not tiled) decodes to.
    pub untiled_record_decoded: u64,
    /// What the biggest such cell decodes to altogether.
    pub untiled_cell_decoded: u64,
}

/// A [`Header::source_flags`] bit: the source is a strict-mode OASIS file.
pub const SOURCE_STRICT: u8 = 1;
/// A [`Header::source_flags`] bit: the source holds at least one CBLOCK.
pub const SOURCE_CBLOCK: u8 = 1 << 1;
/// A [`Header::source_flags`] bit: the source arrived gzip-wrapped.
pub const SOURCE_GZIP: u8 = 1 << 2;
/// A [`Header::source_flags`] bit: every cell was tiled, not only those the build chose.
pub const SOURCE_TILE_ALL: u8 = 1 << 3;

#[derive(FromBytes, IntoBytes, Immutable, KnownLayout, Clone, Copy, Debug)]
#[repr(C)]
/// The index's first bytes: what the source was, what wrote this, and where the section
/// table is.
pub struct Header {
    /// [`MAGIC`].
    pub magic: [u8; 8],
    /// [`FORMAT_VERSION`] as it was written. An index of another version is rebuilt,
    /// never read.
    pub format_version: U32,
    /// [`HEADER_LEN`] as it was written.
    pub header_len: U32,
    /// A [`SourceKind`] as its byte.
    pub source_kind: u8,
    /// The `SOURCE_*` bits.
    pub source_flags: u8,
    /// Zero, held for a later field.
    pub reserved: [u8; 6],
    /// The source's length in bytes.
    pub source_len: U64,
    /// The source's modification time in nanoseconds.
    pub source_mtime_ns: U64,
    /// A hash over parts of the source.
    pub source_hash: [u8; 16],
    /// Metres per database unit.
    pub meters_per_dbu: F64,
    /// User units per database unit.
    pub user_units_per_dbu: F64,
    /// Where the section table starts.
    pub section_table_offset: U64,
    /// How many entries it has.
    pub section_count: U32,
    /// A string id.
    pub tool_version: U32,
    /// When the index was built, in seconds since the epoch.
    pub build_unix_secs: U64,
    /// What the biggest record of a cell read from the source (not tiled) decodes to, in bytes.
    /// Like the footprints of tiles and blocks, it only sizes a reader's memory.
    pub untiled_record_decoded: U64,
    /// What the biggest such cell decodes to altogether.
    pub untiled_cell_decoded: U64,
    /// Over the preceding bytes.
    pub header_crc32: U32,
    /// Zero, to the fixed header length.
    pub pad: [u8; 12],
}

const _: () = {
    use std::mem::size_of;
    assert!(size_of::<Header>() == 128);
    assert!(size_of::<SectionEntry>() == 32);
    assert!(size_of::<CellRecord>() == 152);
    assert!(size_of::<LayerKeyRecord>() == 16);
    assert!(size_of::<InstanceBlockRecord>() == 32);
    assert!(size_of::<TileRecord>() == 56);
    assert!(size_of::<TileSummaryRecord>() == 32);
    assert!(size_of::<TextTableRecord>() == 16);
    assert!(size_of::<NodeSummaryRecord>() == 16);
    assert!(size_of::<CoverageRecord>() == 16);
    assert!(size_of::<LayerNameRecord>() == 48);
    assert!(size_of::<PropertyDirRecord>() == 32);
};

/// `SectionEntry::kind` values.
pub mod section {
    /// Every string the index holds, by id.
    pub const STRINGS: u32 = 1;
    /// One `CellRecord` per cell, in the order the source holds them.
    pub const CELLS: u32 = 2;
    /// Per-cell runs of varint layer counts; see `layers`.
    pub const LAYER_COUNTS: u32 = 3;
    /// One `InstanceBlockRecord` per block of instances.
    pub const INSTANCE_BLOCK_DIR: u32 = 4;
    /// The encoded instances those records point at.
    pub const INSTANCE_BLOCK_DATA: u32 = 5;
    /// The R-tree nodes over a cell's instance blocks.
    pub const INSTANCE_TREES: u32 = 6;
    /// One `TileRecord` per tile part.
    pub const TILE_DIR: u32 = 7;
    /// One `TileSummaryRecord` per layer of a tile part.
    pub const TILE_SUMMARIES: u32 = 8;
    /// The encoded shapes the tile records point at.
    pub const TILE_DATA: u32 = 9;
    /// One `TextTableRecord` per OASIS text-string number.
    pub const TEXT_TABLE: u32 = 10;
    /// The cell indices of the top cells.
    pub const TOPS: u32 = 11;
    /// The cell indices ordered by name, so a lookup needs no scan.
    pub const CELLS_BY_NAME: u32 = 12;
    /// Facts about the build that no record has a field for.
    pub const META: u32 = 13;
    /// The distinct `(layer, datatype)` pairs, ascending; layer counts refer to them by index.
    pub const LAYERS: u32 = 14;
    /// Per cell, its distinct children with their total multiplicity; see `children`.
    pub const CHILD_COUNTS: u32 = 15;
    /// One `NodeSummaryRecord` per node of every instance tree of two or more nodes, in order.
    pub const NODE_SUMMARIES: u32 = 16;
    /// One `CoverageRecord` per `TileDir` record, then the coverage blobs they point at; see
    /// `coverage`.
    pub const TILE_COVERAGE: u32 = 17;
    /// One `CoverageRecord` per `TileDir` record, then the fine coverage blobs they point at; see
    /// `coverage::encode_fine`.
    pub const TILE_FINE_COVERAGE: u32 = 18;
    /// One `LayerNameRecord` per OASIS LAYERNAME record, in file order; empty for GDSII.
    pub const LAYER_NAMES: u32 = 19;
    /// One `PropertyDirRecord` per cell that has properties, by ascending cell, then one for the
    /// file's own under `properties::FILE_PROPERTIES`; see `properties`.
    pub const PROPERTY_DIR: u32 = 20;
    /// The compressed property blocks those records point at.
    pub const PROPERTY_DATA: u32 = 21;
    /// The highest kind this version knows.
    pub const LAST: u32 = 21;
}

/// `SectionEntry::flags` bit 0: the CRC32 is checked when the index is opened.
pub const SECTION_CHECK_CRC: u32 = 1;

/// Every section starts on an 8-byte boundary.
pub const SECTION_ALIGN: u64 = 8;

#[derive(FromBytes, IntoBytes, Immutable, KnownLayout, Clone, Copy, Debug)]
#[repr(C)]
/// One entry of the section table: which section, where it is, and its checksum.
pub struct SectionEntry {
    /// One of the `section` constants.
    pub kind: U32,
    /// [`SECTION_CHECK_CRC`], and nothing else yet.
    pub flags: U32,
    /// Where the section starts, aligned to [`SECTION_ALIGN`].
    pub offset: U64,
    /// Its length in bytes.
    pub len: U64,
    /// A CRC32 over those bytes.
    pub crc32: U32,
    /// Zero, to a 32-byte entry.
    pub pad: U32,
}

/// A [`CellRecord::flags`] bit: the bounding box is known, so the four `bbox_` fields mean
/// something.
pub const CELL_HAS_BBOX: u32 = 1;
/// A [`CellRecord::flags`] bit: the cell's shapes are tiled, so `tile_first` and `tile_count`
/// mean something.
pub const CELL_TILED: u32 = 1 << 1;
/// A [`CellRecord::flags`] bit: the cell is placed somewhere but never defined, so it holds
/// nothing.
pub const CELL_GHOST: u32 = 1 << 2;

/// The last `ghost_block_count` of a cell's blocks hold only instances of ghost cells and belong
/// to no leaf; the first `block_count - ghost_block_count` blocks are the tree's leaves in order.
#[derive(FromBytes, IntoBytes, Immutable, KnownLayout, Clone, Copy, Debug)]
#[repr(C)]
pub struct CellRecord {
    /// A string id.
    pub name: U32,
    /// The `CELL_*` bits.
    pub flags: U32,
    /// Where the cell's bytes start in the source.
    pub source_start: U64,
    /// Where they end, or a lower bound on it when the cell sits inside a CBLOCK.
    pub source_end: U64,
    /// The bounding box's lower x, if [`CELL_HAS_BBOX`].
    pub bbox_min_x: I64,
    /// The bounding box's lower y, if [`CELL_HAS_BBOX`].
    pub bbox_min_y: I64,
    /// The bounding box's upper x, if [`CELL_HAS_BBOX`].
    pub bbox_max_x: I64,
    /// The bounding box's upper y, if [`CELL_HAS_BBOX`].
    pub bbox_max_y: I64,
    /// The x of the tile grid's origin.
    pub tile_root_x: I64,
    /// The y of the tile grid's origin.
    pub tile_root_y: I64,
    /// The base-two logarithm of a leaf tile's side, in database units.
    pub tile_log2_side: u8,
    /// Which level the leaf tiles are at, the root being level 0.
    pub tile_leaf_level: u8,
    /// Zero, to keep what follows aligned.
    pub pad: [u8; 6],
    /// How many shape records the cell's own definition holds.
    pub shape_records: U64,
    /// How many text records it holds.
    pub text_records: U64,
    /// How many placements it holds, repetitions counted.
    pub instance_count: U64,
    /// Byte offset of the cell's run in the `LayerCounts` section.
    pub layer_first: U64,
    /// Entries in that run.
    pub layer_count: U32,
    /// How far the hierarchy goes below this cell.
    pub depth_below: U32,
    /// The cell's first entry in the tile directory.
    pub tile_first: U64,
    /// How many entries follow it.
    pub tile_count: U32,
    /// Node index into the `InstanceTrees` section.
    pub tree_first: U32,
    /// How many nodes its tree has; a single-node tree has no records at all.
    pub tree_count: U32,
    /// The cell's first entry in the instance-block directory.
    pub block_first: U32,
    /// How many entries follow it.
    pub block_count: U32,
    /// How many of those hold only instances of ghost cells.
    pub ghost_block_count: U32,
}

/// A `Layers` entry; the table is strictly ascending by `(layer, datatype)`.
#[derive(FromBytes, IntoBytes, Immutable, KnownLayout, Clone, Copy, Debug)]
#[repr(C)]
pub struct LayerKeyRecord {
    /// The layer number.
    pub layer: U64,
    /// The datatype number.
    pub datatype: U64,
}

/// `LayerNameRecord::flags` bit 0: the record names text (LAYERNAME record 12), so its ranges are
/// textlayer and texttype ranges.
pub const LAYER_NAME_TEXT: u32 = 1;

/// A `LayerNames` entry (OASIS §19). Bounds are inclusive and an open end is `u64::MAX`.
#[derive(FromBytes, IntoBytes, Immutable, KnownLayout, Clone, Copy, Debug)]
#[repr(C)]
pub struct LayerNameRecord {
    /// A string id.
    pub name: U32,
    /// [`LAYER_NAME_TEXT`], and nothing else yet.
    pub flags: U32,
    /// The layer range's lower bound.
    pub layer_lo: U64,
    /// The layer range's upper bound.
    pub layer_hi: U64,
    /// The datatype range's lower bound.
    pub datatype_lo: U64,
    /// The datatype range's upper bound.
    pub datatype_hi: U64,
    /// Zero, to a 48-byte record.
    pub pad: U64,
}

/// Block `k` of a cell, for `k < block_count - ghost_block_count`, is leaf `k` of its tree.
#[derive(FromBytes, IntoBytes, Immutable, KnownLayout, Clone, Copy, Debug)]
#[repr(C)]
pub struct InstanceBlockRecord {
    /// Where the block's bytes are in the instance-block data section.
    pub data_offset: U64,
    /// How many bytes they are as stored.
    pub data_len: U32,
    /// How many they inflate to.
    pub raw_len: U32,
    /// A CRC32 over the stored bytes.
    pub crc32: U32,
    /// How many instances the block holds.
    pub count: U32,
    /// Ordinal of the block's first instance in the cell's Hilbert order.
    pub first_item: U32,
    /// What the block takes once decoded, in bytes (see `iblocks::decoded_size`). The reader
    /// decodes within its own budget whatever this says; it is only for sizing one.
    pub decoded: U32,
}

/// Sorted by `(level, ty, tx, part)` within a cell.
#[derive(FromBytes, IntoBytes, Immutable, KnownLayout, Clone, Copy, Debug)]
#[repr(C)]
pub struct TileRecord {
    /// Which level of the tile tree, the root being 0.
    pub level: u8,
    /// What decoding the part takes, in KiB rounded up, little-endian: its raw bytes and what its
    /// biggest record decodes to. Only for sizing a decode; the reader charges the real thing.
    pub footprint_kib: [u8; 3],
    /// The tile's column at that level.
    pub tx: U32,
    /// The tile's row at that level.
    pub ty: U32,
    /// 0, 1, ... when one tile is split.
    pub part: U32,
    /// Where the part's bytes are in the tile data section.
    pub data_offset: U64,
    /// How many bytes they are as stored.
    pub data_len: U32,
    /// How many they inflate to.
    pub raw_len: U32,
    /// A CRC32 over the stored bytes.
    pub crc32: U32,
    /// How many shapes the part holds.
    pub shape_count: U32,
    /// The part's first entry in the tile summaries section.
    pub summary_first: U64,
    /// How many entries follow it, which is how many layers the part touches.
    pub summary_count: U32,
    /// How many texts the part holds.
    pub text_count: U32,
}

impl TileRecord {
    /// The bytes decoding the part is said to take; see `footprint_kib`.
    pub fn footprint(&self) -> u64 {
        let [a, b, c] = self.footprint_kib;
        u64::from(u32::from_le_bytes([a, b, c, 0])) << 10
    }

    /// `footprint_kib` for `bytes`, rounded up and saturating at 16 GiB.
    pub fn footprint_kib_of(bytes: u64) -> [u8; 3] {
        let kib = u32::try_from(bytes.div_ceil(1 << 10)).map_or(0xFF_FFFF, |k| k.min(0xFF_FFFF));
        let [a, b, c, _] = kib.to_le_bytes();
        [a, b, c]
    }
}

#[derive(FromBytes, IntoBytes, Immutable, KnownLayout, Clone, Copy, Debug)]
#[repr(C)]
/// What one layer of one tile part holds, which is what a summary query answers
/// without decoding a shape.
pub struct TileSummaryRecord {
    /// The layer number.
    pub layer: U64,
    /// The datatype number.
    pub datatype: U64,
    /// How many shapes of that layer the part holds.
    pub count: U64,
    /// Their total area in square database units, saturating.
    pub area: U64,
}

/// A `TextTable` entry; the table is sorted by `number`.
#[derive(FromBytes, IntoBytes, Immutable, KnownLayout, Clone, Copy, Debug)]
#[repr(C)]
pub struct TextTableRecord {
    /// The OASIS text-string reference number.
    pub number: U64,
    /// A string id.
    pub string: U32,
    /// Zero, to a 16-byte record.
    pub pad: U32,
}

/// A tree of a single node has no records (its one block is read instead), so the records of a
/// cell start where the previous cell's multi-node trees end.
///
/// What an R-tree node stands for without its blocks being read: the placements below it
/// (repetition counts included, saturating) and the sum, over those placements, of the area of
/// one placement's box in the parent's coordinates (saturating). An inner node's record is the
/// saturating sum of its children's. Only the inner nodes' sums can be checked when the index is
/// opened; a leaf's record is protected by the section checksum alone, which is verified at open
/// only for sections under `writer::CRC_AT_OPEN_LIMIT` (64 MiB), so a larger section that was
/// altered in place can mis-shade a view but never makes a read unsafe.
#[derive(FromBytes, IntoBytes, Immutable, KnownLayout, Clone, Copy, Debug, PartialEq, Eq)]
#[repr(C)]
pub struct NodeSummaryRecord {
    /// The placements below the node, repetition counts included, saturating.
    pub placements: U64,
    /// The summed area of one placement's box over those placements, saturating.
    pub area: U64,
}

/// Where the coverage grids of one tile part are, parallel to `TileDir` (the same record serves
/// `section::TILE_FINE_COVERAGE`, whose blob holds the fine grids of the part instead). The blob is DEFLATE
/// data holding `summary_count` grids of `COVERAGE_GRID^2` bytes, in the order of the part's
/// summaries; `data_len == 0` means the part has none. `data_offset` is from the end of the
/// directory.
#[derive(FromBytes, IntoBytes, Immutable, KnownLayout, Clone, Copy, Debug)]
#[repr(C)]
pub struct CoverageRecord {
    /// Where the blob is, counted from the end of the directory.
    pub data_offset: U64,
    /// How many bytes it is; 0 means the part has no coverage.
    pub data_len: U32,
    /// A CRC32 over those bytes.
    pub crc32: U32,
}

/// Cells a tile's coverage grid has along each side; the grid spans the tile's loose bounds.
pub const COVERAGE_GRID: usize = 32;

/// Cells a tile part's fine coverage grid has along each side; the grid spans the part's own
/// shapes (see `coverage::decode_fine`), and a cell holds four bits.
pub const FINE_GRID: usize = 64;

/// Where one cell's properties are: a block of `PropertyData`, which `properties::decode_block`
/// reads.
#[derive(FromBytes, IntoBytes, Immutable, KnownLayout, Clone, Copy, Debug)]
#[repr(C)]
pub struct PropertyDirRecord {
    /// The cell, or `properties::FILE_PROPERTIES` for the file's own.
    pub cell: U32,
    /// How many properties the block holds.
    pub count: U32,
    /// Where the block's bytes are in the property data section.
    pub data_offset: U64,
    /// How many bytes they are as stored.
    pub data_len: U32,
    /// How many they inflate to.
    pub raw_len: U32,
    /// A CRC32 over the stored bytes.
    pub crc32: U32,
    /// Zero, to a 32-byte record.
    pub pad: U32,
}
