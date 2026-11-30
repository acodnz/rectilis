// SPDX-License-Identifier: MIT OR Apache-2.0
//! Index files written by hand through `IndexWriter` and read back through `Index::from_bytes`.
use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::sync::Arc;

use rectilis_geom::{Point, Rect};
use rectilis_index::error::IndexError;
use rectilis_index::format::*;
use rectilis_index::hash::content_hash;
use rectilis_index::iblocks::BlockEncoder;
use rectilis_index::layers::LayerEntry;
use rectilis_index::model::{CellId, Control, Geometry, Instance, LayerKey, Placement, Shape};
use rectilis_index::reader::Index;
use rectilis_index::rtree;
use rectilis_index::tiles::TileEncoder;
use rectilis_index::writer::IndexWriter;
use zerocopy::little_endian::{I64, U32, U64};
use zerocopy::{FromBytes, FromZeros};

/// Records the largest single allocation, to show that bad counts size nothing.
struct Counting;
thread_local! {
    static LARGEST: Cell<usize> = const { Cell::new(0) };
}

fn note(size: usize) {
    LARGEST.with(|l| l.set(l.get().max(size)));
}

unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        note(layout.size());
        unsafe { System.alloc(layout) }
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) }
    }
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        note(new_size);
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

#[global_allocator]
static ALLOC: Counting = Counting;

const SOURCE_LEN: usize = 4096;
const MTIME: u64 = 1_700_000_000_000_000_000;

fn source() -> Vec<u8> {
    (0..SOURCE_LEN).map(|i| (i * 7) as u8).collect()
}

fn pt(x: i64, y: i64) -> Point {
    Point::new(x, y)
}

type CellEdit = Box<dyn Fn(&mut CellRecord)>;
type TileEdit = Box<dyn Fn(&mut TileRecord)>;
type TreeEdit = Box<dyn Fn(Vec<rectilis_index::rtree::Node>) -> Vec<rectilis_index::rtree::Node>>;
type BytesEdit = Box<dyn Fn(&mut Vec<u8>)>;

#[derive(Default)]
struct Knobs {
    /// Child id of the third instance.
    bad_child: Option<u32>,
    block_crc: Option<u32>,
    tile_crc: Option<u32>,
    cell_edit: Option<CellEdit>,
    tile_edit: Option<TileEdit>,
    /// Extra tiles pushed after the first, for ordering tests.
    extra_tiles: Vec<TileRecord>,
    tree_edit: Option<TreeEdit>,
    top_edit: Option<CellEdit>,
    /// Push a copy of the block for the second cell to point at.
    second_block: bool,
    big_tile_data: usize,
    by_name: Option<Vec<u32>>,
    string_ref: Option<u32>,
    /// Encoded layer entries and their count, in place of the top cell's two.
    layer_run: Option<(Vec<u8>, u32)>,
    /// The layer table, in place of layers 5/0 and 6/1.
    layers: Option<Vec<LayerKey>>,
}

fn header_fields(source: &[u8]) -> HeaderFields {
    HeaderFields {
        source_kind: SourceKind::Oasis,
        strict: true,
        cblock: false,
        gzip: false,
        tile_all: true,
        source_len: source.len() as u64,
        source_mtime_ns: MTIME,
        source_hash: content_hash(source),
        meters_per_dbu: 1e-9,
        user_units_per_dbu: 0.001,
        tool_version: "rectilis-test 1".to_owned(),
        build_unix_secs: 1_700_000_000,
        untiled_record_decoded: 0,
        untiled_cell_decoded: 0,
    }
}

fn instance(child: u32, x: i64) -> Instance {
    Instance {
        properties: None,
        child: CellId(child),
        placement: Placement {
            at: pt(x, 0),
            mirror_x: false,
            angle_deg: 90.0,
            magnification: 1.0,
        },
        rep: None,
        continues: false,
    }
}

/// Cells TOP (0, three instances of SUB in one block) and SUB (1, one tile); returns the file.
fn build(knobs: &Knobs) -> Vec<u8> {
    let dir = tempfile::tempdir().unwrap();
    let src = source();
    let mut w = IndexWriter::create(dir.path()).unwrap();
    let top = w.strings().intern("TOP");
    let sub = w.strings().intern("SUB");
    let label = w.strings().intern("label");

    let mut enc = BlockEncoder::new();
    let boxes: Vec<(Rect, u32)> = (0..3)
        .map(|i| {
            let r = Rect {
                min: pt(i * 100, 0),
                max: pt(i * 100 + 50, 50),
            };
            (r, i as u32)
        })
        .collect();
    for (i, _) in boxes.iter().enumerate() {
        let child = if i == 2 {
            knobs.bad_child.unwrap_or(1)
        } else {
            1
        };
        assert!(enc.push(&instance(child, i as i64 * 100)).unwrap());
    }
    let block = enc.finish();
    let nodes = rtree::build(&boxes, &[3]);
    let nodes = match &knobs.tree_edit {
        Some(edit) => edit(nodes),
        None => nodes,
    };
    let (tree_first, tree_count) = w.push_tree(&nodes);
    w.set_layers(&knobs.layers.clone().unwrap_or_else(|| {
        vec![
            LayerKey {
                layer: 5,
                datatype: 0,
            },
            LayerKey {
                layer: 6,
                datatype: 1,
            },
        ]
    }));
    let (layer_first, layer_count) = match &knobs.layer_run {
        Some((run, count)) => w.push_layer_run(run, *count),
        None => w.push_layer_counts(&[
            LayerEntry {
                id: 0,
                text: false,
                records: 1,
                expanded: 1,
            },
            LayerEntry {
                id: 1,
                text: true,
                records: 1,
                expanded: 1,
            },
        ]),
    };
    let block_record = InstanceBlockRecord {
        data_offset: U64::new(0),
        data_len: U32::new(0),
        raw_len: U32::new(block.raw_len),
        crc32: U32::new(knobs.block_crc.unwrap_or(block.crc32)),
        count: U32::new(block.count),
        first_item: U32::new(0),
        decoded: U32::new(block.decoded),
    };
    let block_index = w.push_instance_block(block_record, &block.data);
    if knobs.second_block {
        w.push_instance_block(block_record, &block.data);
    }
    let zero_cell = |name: u32, flags: u32| CellRecord {
        name: U32::new(name),
        flags: U32::new(flags),
        source_start: U64::new(0),
        source_end: U64::new(0),
        bbox_min_x: I64::new(0),
        bbox_min_y: I64::new(0),
        bbox_max_x: I64::new(0),
        bbox_max_y: I64::new(0),
        tile_root_x: I64::new(0),
        tile_root_y: I64::new(0),
        tile_log2_side: 0,
        tile_leaf_level: 0,
        pad: [0; 6],
        shape_records: U64::new(0),
        text_records: U64::new(0),
        instance_count: U64::new(0),
        layer_first: U64::new(0),
        layer_count: U32::new(0),
        depth_below: U32::new(0),
        tile_first: U64::new(0),
        tile_count: U32::new(0),
        tree_first: U32::new(0),
        tree_count: U32::new(0),
        block_first: U32::new(0),
        block_count: U32::new(0),
        ghost_block_count: U32::new(0),
    };
    let mut top_cell = zero_cell(top, CELL_HAS_BBOX);
    top_cell.bbox_max_x = I64::new(250);
    top_cell.bbox_max_y = I64::new(50);
    top_cell.source_start = U64::new(10);
    top_cell.source_end = U64::new(200);
    top_cell.instance_count = U64::new(3);
    top_cell.depth_below = U32::new(1);
    top_cell.tree_first = U32::new(tree_first);
    top_cell.tree_count = U32::new(tree_count);
    top_cell.block_first = U32::new(block_index);
    top_cell.block_count = U32::new(1);
    top_cell.layer_first = U64::new(layer_first);
    top_cell.layer_count = U32::new(layer_count);
    if let Some(edit) = &knobs.top_edit {
        edit(&mut top_cell);
    }
    w.push_cell(&top_cell);

    let mut tile = TileEncoder::new();
    tile.shape(&Shape {
        properties: None,
        key: LayerKey {
            layer: 5,
            datatype: 0,
        },
        geometry: Geometry::Rect(Rect {
            min: pt(0, 0),
            max: pt(10, 10),
        }),
        rep: None,
    });
    let tile = tile.finish();
    let (summary_first, summary_count) = w.push_summaries(
        &tile
            .summaries
            .iter()
            .map(|s| TileSummaryRecord {
                layer: U64::new(s.key.layer),
                datatype: U64::new(s.key.datatype),
                count: U64::new(s.count),
                area: U64::new(s.area),
            })
            .collect::<Vec<_>>(),
    );
    let mut rec = TileRecord {
        level: 0,
        footprint_kib: [0; 3],
        tx: U32::new(0),
        ty: U32::new(0),
        part: U32::new(0),
        data_offset: U64::new(0),
        data_len: U32::new(0),
        raw_len: U32::new(tile.raw_len),
        crc32: U32::new(knobs.tile_crc.unwrap_or(tile.crc32)),
        shape_count: U32::new(tile.shape_count),
        summary_first: U64::new(summary_first),
        summary_count: U32::new(summary_count),
        text_count: U32::new(0),
    };
    if let Some(edit) = &knobs.tile_edit {
        edit(&mut rec);
    }
    w.push_tile(rec, &tile.data);
    let mut tile_count = 1;
    for extra in &knobs.extra_tiles {
        w.push_tile(*extra, &tile.data);
        tile_count += 1;
    }
    if knobs.big_tile_data > 0 {
        let big = vec![3u8; knobs.big_tile_data];
        let mut r = rec;
        r.part = U32::new(9);
        r.crc32 = U32::new(crc32fast::hash(&big));
        w.push_tile(r, &big);
        tile_count += 1;
    }
    let mut sub_cell = zero_cell(knobs.string_ref.unwrap_or(sub), CELL_HAS_BBOX | CELL_TILED);
    sub_cell.bbox_max_x = I64::new(10);
    sub_cell.bbox_max_y = I64::new(10);
    sub_cell.tile_log2_side = 10;
    sub_cell.tile_leaf_level = 2;
    sub_cell.tile_count = U32::new(tile_count);
    sub_cell.shape_records = U64::new(1);
    if let Some(edit) = &knobs.cell_edit {
        edit(&mut sub_cell);
    }
    let sub_id = w.push_cell(&sub_cell);
    w.patch_cell(sub_id, |c| c.text_records = U64::new(1));
    w.set_text_table(&[(9, label), (7, label)]);
    w.set_tops(&[0]);
    w.set_cells_by_name(knobs.by_name.as_deref().unwrap_or(&[1, 0]));
    w.set_meta("{\"k\":1}");

    let out = dir.path().join("index");
    let n = w.publish(&header_fields(&src), &out).unwrap();
    let bytes = std::fs::read(&out).unwrap();
    assert_eq!(n, bytes.len() as u64);
    bytes
}

fn open(index: Vec<u8>) -> Result<(Index, bool), IndexError> {
    open_with(index, source(), SOURCE_LEN as u64, MTIME)
}

fn open_with(
    index: Vec<u8>,
    src: Vec<u8>,
    len: u64,
    mtime: u64,
) -> Result<(Index, bool), IndexError> {
    Index::from_bytes(Arc::new(index), Arc::new(src), len, mtime, None)
}

fn corrupt(index: Vec<u8>) -> String {
    match open(index) {
        Err(IndexError::Corrupt { what, .. }) => what.to_owned(),
        Err(e) => panic!("expected Corrupt, got {e:?}"),
        Ok(_) => panic!("expected Corrupt, but the index opened"),
    }
}

fn section_range(index: &[u8], kind: u32) -> std::ops::Range<usize> {
    let table = <[SectionEntry]>::ref_from_bytes(&index[128..128 + 14 * 32]).unwrap();
    let e = table.iter().find(|e| e.kind.get() == kind).unwrap();
    e.offset.get() as usize..(e.offset.get() + e.len.get()) as usize
}

#[test]
fn round_trip_all_sections() {
    let (idx, hashed) = open(build(&Knobs::default())).unwrap();
    assert!(!hashed, "the header's mtime matches, so nothing is hashed");
    let h = idx.header();
    assert_eq!(
        (h.kind, h.strict, h.cblock, h.gzip, h.tile_all),
        (SourceKind::Oasis, true, false, false, true)
    );
    assert_eq!((h.meters_per_dbu, h.user_units_per_dbu), (1e-9, 0.001));
    assert_eq!(
        (h.tool_version, h.built_at),
        ("rectilis-test 1", 1_700_000_000)
    );
    assert_eq!(idx.cell_count(), 2);
    assert_eq!(idx.cells().collect::<Vec<_>>(), [CellId(0), CellId(1)]);
    assert_eq!(idx.top_cells(), [CellId(0)]);
    assert_eq!(idx.cell_by_name("SUB"), Some(CellId(1)));
    assert_eq!(idx.cell_by_name("NOPE"), None);

    let top = idx.cell(CellId(0)).unwrap();
    assert_eq!(top.name, "TOP");
    assert_eq!(
        top.bbox,
        Some(Rect {
            min: pt(0, 0),
            max: pt(250, 50)
        })
    );
    assert_eq!(top.source_range, 10..200);
    assert_eq!((top.instance_count, top.depth_below), (3, 1));
    assert!(!top.tiled && !top.ghost);
    let sub = idx.cell(CellId(1)).unwrap();
    assert!(sub.tiled);
    assert_eq!((sub.shape_records, sub.text_records), (1, 1));
    assert!(idx.cell(CellId(2)).is_err());

    let counts = idx.layer_counts(CellId(0)).unwrap();
    assert_eq!(counts.len(), 2);
    assert!(!counts[0].text && counts[1].text);
    assert_eq!((counts[1].records, counts[1].expanded), (1, 1));
    assert_eq!(
        idx.layers().unwrap(),
        [
            LayerKey {
                layer: 5,
                datatype: 0
            },
            LayerKey {
                layer: 6,
                datatype: 1
            }
        ]
    );

    let mut seen = Vec::new();
    idx.instances(CellId(0), &mut |i| {
        seen.push((i.child, i.placement.at.x));
        Control::Continue
    })
    .unwrap();
    assert_eq!(seen, [(CellId(1), 0), (CellId(1), 100), (CellId(1), 200)]);
    let mut first = 0;
    idx.instance_block(CellId(0), 0, &mut |_| {
        first += 1;
        Control::Stop
    })
    .unwrap();
    assert_eq!(first, 1);
    assert!(
        idx.instance_block(CellId(0), 1, &mut |_| Control::Continue)
            .is_err()
    );
    assert_eq!(idx.instance_item_count(CellId(0)).unwrap(), 3);
    let tree = idx.instance_tree(CellId(0)).unwrap();
    assert_eq!(tree.len(), 1);
    let mut leaves = Vec::new();
    rtree::search(
        tree,
        3,
        &Rect {
            min: pt(0, 0),
            max: pt(10, 10),
        },
        &mut |leaf, items| {
            leaves.push((leaf, items));
            Control::Continue
        },
    )
    .unwrap();
    assert_eq!(leaves, [(0, 0..3)]);

    let tiles = idx.tiles(CellId(1)).unwrap();
    assert_eq!(tiles.len(), 1);
    let sums = idx.tile_summaries(&tiles[0]).unwrap();
    assert_eq!((sums.len(), sums[0].count.get()), (1, 1));
    let data = idx.tile_data(&tiles[0]).unwrap();
    let mut shapes = 0;
    rectilis_index::tiles::decode_tile(
        data,
        tiles[0].raw_len.get(),
        tiles[0].crc32.get(),
        &|_| Ok(String::new()),
        &mut |_| {
            shapes += 1;
            Control::Continue
        },
    )
    .unwrap();
    assert_eq!(shapes, 1);
    assert!(idx.tiles(CellId(0)).unwrap().is_empty());

    assert_eq!(idx.string(0).unwrap(), "TOP");
    assert!(idx.string(99).is_err());
    assert_eq!(idx.text_string(7).unwrap(), "label");
    assert_eq!(idx.text_string(9).unwrap(), "label");
    assert!(idx.text_string(8).is_err());
    assert_eq!(idx.source_bytes(), &source()[..]);
    assert_eq!(idx.meta(), "{\"k\":1}");
}

#[test]
fn interner_shares_identical_strings() {
    let dir = tempfile::tempdir().unwrap();
    let mut w = IndexWriter::create(dir.path()).unwrap();
    let a = w.strings().intern("a");
    let b = w.strings().intern("b");
    assert_eq!(
        (w.strings().intern("a"), a, b, w.strings().len()),
        (a, 0, 1, 2)
    );
}

#[test]
fn cell_by_name_binary_search() {
    let dir = tempfile::tempdir().unwrap();
    let src = source();
    let mut w = IndexWriter::create(dir.path()).unwrap();
    let mut names: Vec<String> = (0..100)
        .map(|i| format!("cell_{:03}", (i * 37) % 100))
        .collect();
    // A deterministic shuffle on top of the multiplicative one.
    let mut s = 0x2545_f491_4f6c_dd1du64;
    for i in (1..names.len()).rev() {
        s ^= s << 13;
        s ^= s >> 7;
        s ^= s << 17;
        names.swap(i, (s % (i as u64 + 1)) as usize);
    }
    for name in &names {
        let id = w.strings().intern(name);
        let mut c = CellRecord::new_zeroed();
        c.name = U32::new(id);
        w.push_cell(&c);
    }
    let mut order: Vec<u32> = (0..100).collect();
    order.sort_by_key(|&i| names[i as usize].clone());
    w.set_cells_by_name(&order);
    let out = dir.path().join("index");
    w.publish(&header_fields(&src), &out).unwrap();
    let (idx, _) = open(std::fs::read(&out).unwrap()).unwrap();
    for (i, name) in names.iter().enumerate() {
        assert_eq!(idx.cell_by_name(name), Some(CellId(i as u32)));
    }
    assert_eq!(idx.cell_by_name("cell_100"), None);
    assert_eq!(idx.cell_by_name(""), None);
}

#[test]
fn truncated_file_is_corrupt() {
    let full = build(&Knobs::default());
    for len in 0..full.len() {
        let prefix = full[..len].to_vec();
        LARGEST.with(|l| l.set(0));
        let result = open(prefix);
        let largest = LARGEST.with(Cell::get);
        match result {
            Err(
                IndexError::Corrupt { .. }
                | IndexError::FormatVersion { .. }
                | IndexError::Stale { .. },
            ) => {}
            other => panic!("prefix {len}: {:?}", other.map(|_| ())),
        }
        assert!(
            largest < 64 << 20,
            "prefix {len} allocated {largest} bytes at once"
        );
    }
    assert!(open(full).is_ok());
}

#[test]
fn instance_child_out_of_range_is_corrupt() {
    let (idx, _) = open(build(&Knobs {
        bad_child: Some(2),
        ..Knobs::default()
    }))
    .unwrap();
    let err = idx
        .instances(CellId(0), &mut |_| Control::Continue)
        .unwrap_err();
    assert!(
        matches!(err, IndexError::Corrupt { what, .. } if what.contains("child")),
        "{err:?}"
    );
}

#[test]
fn block_crc_mismatch_is_corrupt() {
    let good = build(&Knobs::default());
    let dir = section_range(&good, section::INSTANCE_BLOCK_DIR);
    let real = InstanceBlockRecord::read_from_bytes(&good[dir])
        .unwrap()
        .crc32
        .get();
    let (idx, _) = open(build(&Knobs {
        block_crc: Some(real ^ 1),
        ..Knobs::default()
    }))
    .unwrap();
    let err = idx
        .instance_block(CellId(0), 0, &mut |_| Control::Continue)
        .unwrap_err();
    assert!(
        matches!(err, IndexError::Corrupt { what, .. } if what.contains("checksum")),
        "{err:?}"
    );
}

#[test]
fn tile_crc_mismatch_is_corrupt() {
    let (idx, _) = open(build(&Knobs {
        tile_crc: Some(0x1234_5678),
        ..Knobs::default()
    }))
    .unwrap();
    let t = idx.tiles(CellId(1)).unwrap()[0];
    let err = idx.tile_data(&t).unwrap_err();
    assert!(
        matches!(err, IndexError::Corrupt { what, .. } if what.contains("checksum")),
        "{err:?}"
    );
}

#[test]
fn section_crc_mismatch_is_corrupt() {
    for kind in [
        section::CELLS,
        section::STRINGS,
        section::TILE_DATA,
        section::INSTANCE_BLOCK_DATA,
    ] {
        let mut bytes = build(&Knobs::default());
        let r = section_range(&bytes, kind);
        bytes[r.start + r.len() / 2] ^= 0x40;
        assert_eq!(
            corrupt(bytes),
            "section checksum mismatch",
            "section {kind}"
        );
    }
}

#[test]
fn large_section_is_not_crc_checked_at_open() {
    let mut bytes = build(&Knobs {
        big_tile_data: 65 << 20,
        ..Knobs::default()
    });
    let r = section_range(&bytes, section::TILE_DATA);
    assert!(r.len() > 64 << 20);
    let flip = r.end - 1000;
    bytes[flip] ^= 1;
    let (idx, _) = open(bytes).unwrap();
    let tiles = idx.tiles(CellId(1)).unwrap();
    assert!(idx.tile_data(&tiles[0]).is_ok());
    let err = idx.tile_data(&tiles[1]).unwrap_err();
    assert!(matches!(err, IndexError::Corrupt { .. }), "{err:?}");
}

#[test]
fn wrong_format_version() {
    let bytes = build(&Knobs::default());
    // Version 1 indexes (fixed 32-byte layer counts) are rebuilt, not read.
    for found in [1, FORMAT_VERSION + 1] {
        let mut bytes = bytes.clone();
        bytes[8..12].copy_from_slice(&found.to_le_bytes());
        assert!(matches!(
            open(bytes),
            Err(IndexError::FormatVersion { found: f }) if f == found
        ));
    }
    let mut bytes = build(&Knobs::default());
    bytes[0] = b'X';
    assert_eq!(corrupt(bytes), "bad magic");
}

#[test]
fn header_checksum_mismatch_is_corrupt() {
    let mut bytes = build(&Knobs::default());
    bytes[30] ^= 1;
    assert_eq!(corrupt(bytes), "header checksum mismatch");
    // The untiled sizes are under the checksum too.
    for at in [
        std::mem::offset_of!(Header, untiled_record_decoded),
        std::mem::offset_of!(Header, untiled_cell_decoded),
    ] {
        let mut bytes = build(&Knobs::default());
        bytes[at] ^= 1;
        assert_eq!(corrupt(bytes), "header checksum mismatch");
    }
}

#[test]
fn tile_fields_out_of_range_are_corrupt() {
    let cases: Vec<(&str, Knobs)> = vec![
        (
            "tile root side or depth out of range",
            Knobs {
                cell_edit: Some(Box::new(|c| c.tile_log2_side = 65)),
                ..Knobs::default()
            },
        ),
        (
            "tile root side or depth out of range",
            Knobs {
                cell_edit: Some(Box::new(|c| c.tile_leaf_level = 32)),
                ..Knobs::default()
            },
        ),
        (
            "tile level beyond the cell's levels",
            Knobs {
                tile_edit: Some(Box::new(|t| t.level = 3)),
                ..Knobs::default()
            },
        ),
        (
            "tile outside its level's grid",
            Knobs {
                tile_edit: Some(Box::new(|t| {
                    t.level = 1;
                    t.tx = U32::new(2);
                })),
                ..Knobs::default()
            },
        ),
        (
            "tile outside its level's grid",
            Knobs {
                tile_edit: Some(Box::new(|t| t.ty = U32::new(1))),
                ..Knobs::default()
            },
        ),
        (
            "untiled cell has tiles",
            Knobs {
                cell_edit: Some(Box::new(|c| c.flags = U32::new(CELL_HAS_BBOX))),
                ..Knobs::default()
            },
        ),
        (
            "tile data outside its section",
            Knobs {
                tile_edit: Some(Box::new(|t| t.raw_len = U32::new(u32::MAX))),
                ..Knobs::default()
            },
        ),
        (
            "tile summaries outside their section",
            Knobs {
                tile_edit: Some(Box::new(|t| t.summary_count = U32::new(50))),
                ..Knobs::default()
            },
        ),
    ];
    for (name, knobs) in cases {
        let bytes = build(&knobs);
        match open(bytes) {
            Err(IndexError::Corrupt { what, .. }) => assert_eq!(what, name),
            other => panic!("{name}: {:?}", other.map(|_| ())),
        }
    }
}

#[test]
fn a_leaf_node_beyond_the_leaf_blocks_is_corrupt() {
    use rectilis_index::rtree::Node;
    let knobs = Knobs {
        tree_edit: Some(Box::new(|nodes: Vec<Node>| {
            // [leaf 0, a second leaf with no block, root over both]
            let mut root = nodes[0];
            root.first = U32::new(0);
            root.count = U32::new(2);
            vec![nodes[0], nodes[0], root]
        })),
        ..Knobs::default()
    };
    assert_eq!(
        corrupt(build(&knobs)),
        "instance tree has a leaf without a block"
    );
}

#[test]
fn overlapping_tile_ranges_are_corrupt() {
    let knobs = Knobs {
        top_edit: Some(Box::new(|c| {
            c.flags = U32::new(c.flags.get() | CELL_TILED);
            c.tile_count = U32::new(1);
        })),
        ..Knobs::default()
    };
    assert_eq!(
        corrupt(build(&knobs)),
        "cell tiles overlap the previous cell's"
    );
}

#[test]
fn overlapping_block_ranges_are_corrupt() {
    let knobs = Knobs {
        cell_edit: Some(Box::new(|c| {
            c.block_count = U32::new(1);
            c.tree_count = U32::new(1);
        })),
        ..Knobs::default()
    };
    assert_eq!(
        corrupt(build(&knobs)),
        "cell instance blocks overlap the previous cell's"
    );
}

#[test]
fn overlapping_tree_ranges_are_corrupt() {
    let knobs = Knobs {
        second_block: true,
        cell_edit: Some(Box::new(|c| {
            c.block_first = U32::new(1);
            c.block_count = U32::new(1);
            c.tree_count = U32::new(1); // the same node as the first cell's tree
        })),
        ..Knobs::default()
    };
    assert_eq!(
        corrupt(build(&knobs)),
        "cell instance trees overlap the previous cell's"
    );
}

#[test]
fn unsorted_tiles_are_corrupt() {
    let mut second = TileRecord::new_zeroed();
    second.raw_len = U32::new(1);
    let knobs = Knobs {
        extra_tiles: vec![second], // (0, 0, 0, 0) again: not strictly ascending
        ..Knobs::default()
    };
    assert_eq!(corrupt(build(&knobs)), "tiles not in ascending order");
}

/// Tiles of one cell in ascending order: `n` of them, told apart by their part number.
fn parts(n: u32) -> Vec<TileRecord> {
    (1..=n)
        .map(|part| {
            let mut t = TileRecord::new_zeroed();
            t.raw_len = U32::new(1);
            t.part = U32::new(part);
            t
        })
        .collect()
}

#[test]
fn a_big_directory_is_checked_the_same_way() {
    // Enough directory entries to be checked on several threads, as a real index is.
    assert!(
        open(build(&Knobs {
            extra_tiles: parts(6_000),
            ..Knobs::default()
        }))
        .is_ok()
    );
    let mut tiles = parts(6_000);
    tiles.push(tiles[5_999]); // the last part again: not strictly ascending
    let knobs = Knobs {
        extra_tiles: tiles,
        ..Knobs::default()
    };
    assert_eq!(corrupt(build(&knobs)), "tiles not in ascending order");
}

#[test]
fn cell_records_out_of_range_are_corrupt() {
    let cases: Vec<(&str, CellEdit)> = vec![
        (
            "source range",
            Box::new(|c| c.source_end = U64::new(SOURCE_LEN as u64 + 1)),
        ),
        ("layer counts", Box::new(|c| c.layer_count = U32::new(9))),
        ("blocks", Box::new(|c| c.block_count = U32::new(9))),
        ("tree", Box::new(|c| c.tree_count = U32::new(9))),
        ("tiles", Box::new(|c| c.tile_count = U32::new(9))),
        ("flags", Box::new(|c| c.flags = U32::new(0x80))),
        ("name", Box::new(|c| c.name = U32::new(99))),
        (
            "bbox",
            Box::new(|c| {
                c.flags = U32::new(c.flags.get() | CELL_HAS_BBOX);
                c.bbox_min_x = I64::new(5);
                c.bbox_max_x = I64::new(1);
            }),
        ),
    ];
    for (name, edit) in cases {
        let bytes = build(&Knobs {
            cell_edit: Some(edit),
            ..Knobs::default()
        });
        match open(bytes) {
            Err(IndexError::Corrupt { .. }) => {}
            other => panic!("{name}: {:?}", other.map(|_| ())),
        }
    }
}

#[test]
fn name_order_must_be_ascending_and_complete() {
    for order in [vec![0, 1], vec![1, 1], vec![1], vec![1, 7]] {
        let bytes = build(&Knobs {
            by_name: Some(order.clone()),
            ..Knobs::default()
        });
        assert!(
            matches!(open(bytes), Err(IndexError::Corrupt { .. })),
            "{order:?}"
        );
    }
}

#[test]
fn section_table_damage_is_corrupt() {
    let entry_at = |kind: u32| 128 + (kind as usize - 1) * 32;
    let good = build(&Knobs::default());
    let edits: Vec<(&str, BytesEdit)> = vec![
        (
            "offset past end",
            Box::new(move |b| {
                let at = entry_at(section::CELLS) + 8;
                b[at..at + 8].copy_from_slice(&(1u64 << 40).to_le_bytes());
            }),
        ),
        (
            "misaligned",
            Box::new(move |b| {
                let at = entry_at(section::CELLS) + 8;
                let v = u64::from_le_bytes(b[at..at + 8].try_into().unwrap()) + 1;
                b[at..at + 8].copy_from_slice(&v.to_le_bytes());
            }),
        ),
        (
            "length overflow",
            Box::new(move |b| {
                let at = entry_at(section::CELLS) + 16;
                b[at..at + 8].copy_from_slice(&u64::MAX.to_le_bytes());
            }),
        ),
        (
            "ragged records",
            Box::new(move |b| {
                let at = entry_at(section::CELLS) + 16;
                let v = u64::from_le_bytes(b[at..at + 8].try_into().unwrap()) - 1;
                b[at..at + 8].copy_from_slice(&v.to_le_bytes());
            }),
        ),
        (
            "duplicate kind",
            Box::new(move |b| {
                let at = entry_at(section::TOPS);
                b[at..at + 4].copy_from_slice(&section::CELLS.to_le_bytes());
            }),
        ),
    ];
    for (name, edit) in edits {
        let mut b = good.clone();
        edit(&mut b);
        match open(b) {
            Err(IndexError::Corrupt { .. }) => {}
            other => panic!("{name}: {:?}", other.map(|_| ())),
        }
    }
}

#[test]
fn freshness_by_length_and_content() {
    let idx = build(&Knobs::default());
    assert!(matches!(
        open_with(idx.clone(), source(), SOURCE_LEN as u64 + 1, MTIME),
        Err(IndexError::Stale { reason: "length" })
    ));
    let mut edited = source();
    edited[100] ^= 1;
    // The same mtime is trusted; a different one forces the hash.
    assert!(open_with(idx.clone(), edited.clone(), SOURCE_LEN as u64, MTIME).is_ok());
    assert!(matches!(
        open_with(idx.clone(), edited, SOURCE_LEN as u64, MTIME + 1),
        Err(IndexError::Stale { reason: "content" })
    ));
    let (_, hashed) = open_with(idx.clone(), source(), SOURCE_LEN as u64, MTIME + 1).unwrap();
    assert!(hashed);
    let (_, hashed) = Index::from_bytes(
        Arc::new(idx.clone()),
        Arc::new(source()),
        SOURCE_LEN as u64,
        MTIME + 1,
        Some((SOURCE_LEN as u64, MTIME + 1)),
    )
    .unwrap();
    assert!(
        !hashed,
        "a verified (length, mtime) pair stands in for the hash"
    );
    let (_, hashed) = open_with(idx, source(), SOURCE_LEN as u64, 0).unwrap();
    assert!(hashed, "an unknown mtime is never trusted");
}

#[test]
fn random_bytes_never_panic() {
    let good = build(&Knobs::default());
    let mut s = 0x9e37_79b9_7f4a_7c15u64;
    for round in 0..400 {
        let mut b = good.clone();
        for _ in 0..1 + round % 4 {
            s ^= s << 13;
            s ^= s >> 7;
            s ^= s << 17;
            let at = (s % b.len() as u64) as usize;
            b[at] = (s >> 32) as u8;
        }
        if let Ok((idx, _)) = open(b) {
            for id in idx.cells() {
                let _ = idx.cell(id);
                let _ = idx.layer_counts(id);
                let _ = idx.instances(id, &mut |_| Control::Continue);
                let _ = idx.instance_tree(id);
                for t in idx.tiles(id).unwrap_or(&[]) {
                    let _ = idx.tile_summaries(t);
                    let _ = idx.tile_data(t);
                }
            }
            let _ = idx.layers();
            let _ = idx.header();
        }
    }
}

#[test]
fn corrupt_layer_runs_are_corrupt() {
    // The default run is two entries of three bytes each: [0, 1, 0, 3, 1, 0].
    let layer_key = |layer| LayerKey { layer, datatype: 0 };
    let cases: Vec<(&str, Knobs, &str)> = vec![
        (
            "id past the layer table",
            Knobs {
                layer_run: Some((vec![4, 1, 0], 1)),
                ..Knobs::default()
            },
            "layer id out of range",
        ),
        (
            "second entry repeats the first",
            Knobs {
                layer_run: Some((vec![2, 1, 0, 0, 1, 0], 2)),
                ..Knobs::default()
            },
            "layer counts not in ascending order",
        ),
        (
            "count past the section end",
            Knobs {
                top_edit: Some(Box::new(|c| c.layer_count = U32::new(3))),
                ..Knobs::default()
            },
            "cell layer counts outside their section",
        ),
        (
            "run cut short inside an entry",
            Knobs {
                layer_run: Some((vec![0, 1, 0x80], 1)),
                ..Knobs::default()
            },
            "varint past end of data",
        ),
        (
            "first offset past the section end",
            Knobs {
                top_edit: Some(Box::new(|c| c.layer_first = U64::new(1000))),
                ..Knobs::default()
            },
            "cell layer counts outside their section",
        ),
        (
            "an empty run past the section end",
            Knobs {
                cell_edit: Some(Box::new(|c| c.layer_first = U64::new(1000))),
                ..Knobs::default()
            },
            "cell layer counts outside their section",
        ),
        (
            "the next cell's run overlaps the previous cell's",
            Knobs {
                cell_edit: Some(Box::new(|c| {
                    c.layer_first = U64::new(3);
                    c.layer_count = U32::new(1);
                })),
                ..Knobs::default()
            },
            "cell layer counts overlap the previous cell's",
        ),
        (
            "layer table out of order",
            Knobs {
                layers: Some(vec![layer_key(6), layer_key(5)]),
                ..Knobs::default()
            },
            "layers not in ascending order",
        ),
        (
            "layer table with a repeat",
            Knobs {
                layers: Some(vec![layer_key(5), layer_key(5)]),
                ..Knobs::default()
            },
            "layers not in ascending order",
        ),
    ];
    for (name, knobs, want) in cases {
        assert_eq!(corrupt(build(&knobs)), want, "{name}");
    }
}

#[test]
fn well_formed_layer_runs_decode() {
    // Entries: (id 0, text, 7 records, 7 expanded) then (id 1, shape, 2 records, 0 expanded).
    let run = vec![
        1, 7, 0, 1, 2, 254, 255, 255, 255, 255, 255, 255, 255, 255, 1,
    ];
    let idx = open(build(&Knobs {
        layer_run: Some((run, 2)),
        ..Knobs::default()
    }))
    .unwrap()
    .0;
    let counts = idx.layer_counts(CellId(0)).unwrap();
    assert_eq!(counts.len(), 2);
    assert_eq!(
        (
            counts[0].key.layer,
            counts[0].text,
            counts[0].records,
            counts[0].expanded
        ),
        (5, true, 7, 7)
    );
    assert_eq!(
        (
            counts[1].key.layer,
            counts[1].text,
            counts[1].records,
            counts[1].expanded
        ),
        (6, false, 2, 0)
    );
}
