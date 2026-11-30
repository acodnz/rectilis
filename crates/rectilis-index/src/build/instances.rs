// SPDX-License-Identifier: MIT OR Apache-2.0
//! Phase 4: one cell's instances as compressed blocks under a packed R-tree.
use std::collections::BTreeMap;

use rectilis_geom::Rect;
use zerocopy::little_endian::{U32, U64};

use super::hierarchy::{Hier, instance_boxes};
use super::scan::CellScan;
use super::spill::{SpillBlocks, SpillReader, for_each_instance};
use super::{Ctx, check_cancel};
use crate::blocks::MAX_REP_OFFSETS;
use crate::error::IndexError;
use crate::format::{InstanceBlockRecord, NodeSummaryRecord};
use crate::iblocks::{BlockEncoder, EncodedBlock};
use crate::model::{CellId, Instance, Rep};
use crate::rtree::{build, hilbert_sort, sum_up};
use crate::writer::IndexWriter;

type Result<T> = std::result::Result<T, IndexError>;

/// Where a cell's blocks and tree ended up.
#[derive(Default)]
pub(super) struct CellInstances {
    pub block_first: u32,
    pub block_count: u32,
    pub ghost_block_count: u32,
    pub tree_first: u32,
    pub tree_count: u32,
    /// Compressed bytes of the cell's blocks.
    pub bytes: u64,
    /// The cell's distinct children, ghosts included, with their total multiplicity, ascending.
    pub children: Vec<(u32, u64)>,
}

/// Writes one block; returns its compressed size.
fn push_block(w: &mut IndexWriter, b: EncodedBlock, first_item: u32) -> u64 {
    let len = b.data.len() as u64;
    w.push_instance_block(
        InstanceBlockRecord {
            data_offset: U64::new(0),
            data_len: U32::new(0),
            raw_len: U32::new(b.raw_len),
            crc32: U32::new(b.crc32),
            count: U32::new(b.count),
            first_item: U32::new(first_item),
            decoded: U32::new(b.decoded),
        },
        &b.data,
    );
    len
}

/// Encodes `order` (indices into `instances`) into blocks, closing a block whenever the encoder
/// refuses the next instance. Returns the size of each block in instances, and the blocks with
/// the index of the first item of each.
fn encode_blocks(
    instances: &[Instance],
    order: impl Iterator<Item = u32>,
    first_item: &mut u32,
    blocks: &mut Vec<(EncodedBlock, u32)>,
    cell: &str,
    limit: u64,
) -> Result<Vec<u32>> {
    let too_many = |count: usize| IndexError::TooManyInstances {
        cell: cell.to_string(),
        count: count as u64,
        limit,
    };
    let mut sizes = Vec::new();
    let mut enc = BlockEncoder::new();
    for id in order {
        let instance = &instances[id as usize];
        if !enc.push(instance).map_err(|_| too_many(instances.len()))? {
            let full = std::mem::take(&mut enc);
            let block = full.finish();
            sizes.push(block.count);
            *first_item += block.count;
            blocks.push((block, *first_item - sizes[sizes.len() - 1]));
            if !enc.push(instance).map_err(|_| too_many(instances.len()))? {
                return Err(too_many(instances.len()));
            }
        }
    }
    if !enc.is_empty() {
        let block = enc.finish();
        sizes.push(block.count);
        *first_item += block.count;
        blocks.push((block, *first_item - sizes[sizes.len() - 1]));
    }
    Ok(sizes)
}

/// A cell's instances encoded, not yet written.
#[derive(Default)]
pub(super) struct EncodedInstances {
    /// The tree's leaf blocks, then the ghost blocks.
    blocks: Vec<(EncodedBlock, u32)>,
    leaf_blocks: usize,
    nodes: Vec<crate::rtree::Node>,
    summaries: Vec<NodeSummaryRecord>,
    children: Vec<(u32, u64)>,
}

/// Writes what [`encode_instances`] made of a cell.
pub(super) fn write_instances(w: &mut IndexWriter, enc: EncodedInstances) -> CellInstances {
    let mut out = CellInstances {
        block_first: w.block_count(),
        block_count: enc.blocks.len() as u32,
        ghost_block_count: (enc.blocks.len() - enc.leaf_blocks) as u32,
        ..CellInstances::default()
    };
    for (i, (block, first_item)) in enc.blocks.into_iter().enumerate() {
        out.bytes += push_block(w, block, first_item);
        if i + 1 == enc.leaf_blocks && !enc.nodes.is_empty() {
            let (first, count) = w.push_tree_with(&enc.nodes, &enc.summaries);
            out.tree_first = first;
            out.tree_count = count;
        }
    }
    out.children = enc.children;
    out
}

pub(super) fn encode_instances(
    ctx: &Ctx,
    hier: &Hier,
    id: usize,
    scan: &CellScan,
    spill: &SpillBlocks,
    reader: &mut SpillReader,
) -> Result<EncodedInstances> {
    let mut out = EncodedInstances::default();
    if scan.instance_count == 0 {
        return Ok(out);
    }
    let name = &hier.names[id];
    let map = &hier.chunk_map[scan.chunk as usize];
    let limit =
        super::scan::instance_limit_bytes(ctx.opts.memory_budget) / super::scan::INSTANCE_BYTES;
    // The scan allowed a cell three quarters of the budget; the tables the build holds by now
    // (up to half of it) come out of that.
    let ceiling = ctx.opts.memory_budget.max(2 * crate::source::TABLE_FLOOR);
    let held = ctx.tables.used();
    if scan.weight.saturating_add(held) > ceiling {
        return Err(IndexError::TooManyInstances {
            cell: name.clone(),
            count: scan.weight / super::scan::INSTANCE_BYTES,
            limit: ceiling.saturating_sub(held) / super::scan::INSTANCE_BYTES,
        });
    }
    let mut instances: Vec<Instance> = Vec::with_capacity(scan.instance_count as usize);
    let mut items: Vec<(Rect, u32)> = Vec::new();
    let mut ghosts: Vec<u32> = Vec::new();
    // Per instance, the placements it stands for and the area they take up (ghosts: none).
    let mut weights: Vec<(u64, u64)> = Vec::with_capacity(scan.instance_count as usize);
    let mut children: BTreeMap<u32, u64> = BTreeMap::new();
    let mut ticks = 0u32;
    for_each_instance(reader, spill, scan.spill.clone(), &mut |s| {
        ticks += 1;
        if ticks.is_multiple_of(65_536) {
            check_cancel(ctx.opts.cancel.as_ref())?;
        }
        let child = map[s.child as usize];
        let placements = s.rep.as_ref().map_or(1, Rep::count);
        let multiplicity = children.entry(child).or_default();
        *multiplicity = multiplicity.saturating_add(placements);
        // A long explicit repetition becomes consecutive instances with a slice of the offsets
        // each, so that none is too big for a block; the placements are the same.
        // The pieces are placed in the tree by the box of the whole repetition, so that they sort
        // together and a reader can put them back into one.
        let whole = match &s.rep {
            Some(Rep::Explicit(o)) if o.len() > MAX_REP_OFFSETS && !hier.is_ghost(child) => {
                instance_boxes(
                    hier.bbox[child as usize].as_ref(),
                    &s.placement,
                    s.rep.as_ref(),
                )
                .map(|(_, all)| all)
            }
            _ => None,
        };
        let pieces: Vec<Option<Rep>> = match s.rep {
            Some(Rep::Explicit(offsets)) if offsets.len() > MAX_REP_OFFSETS => offsets
                .chunks(MAX_REP_OFFSETS)
                .map(|c| Some(Rep::Explicit(c.to_vec())))
                .collect(),
            rep => vec![rep],
        };
        for (k, rep) in pieces.into_iter().enumerate() {
            let n = instances.len() as u32;
            let count = rep.as_ref().map_or(1, Rep::count);
            if hier.is_ghost(child) {
                ghosts.push(n);
                weights.push((0, 0));
            } else {
                let (one, all) = instance_boxes(
                    hier.bbox[child as usize].as_ref(),
                    &s.placement,
                    rep.as_ref(),
                )
                .ok_or_else(|| IndexError::CoordinateOverflow { cell: name.clone() })?;
                let area = one.area().saturating_mul(u128::from(count));
                weights.push((count, u64::try_from(area).unwrap_or(u64::MAX)));
                items.push((whole.unwrap_or(all), n));
            }
            instances.push(Instance {
                child: CellId(child),
                placement: s.placement,
                rep,
                continues: k > 0,
                properties: s.properties,
            });
        }
        Ok(())
    })?;
    hilbert_sort(&mut items);
    let mut first_item = 0u32;
    let leaf_sizes = encode_blocks(
        &instances,
        items.iter().map(|&(_, n)| n),
        &mut first_item,
        &mut out.blocks,
        name,
        limit,
    )?;
    out.leaf_blocks = leaf_sizes.len();
    let nodes = build(&items, &leaf_sizes);
    if !nodes.is_empty() {
        let mut leaves = Vec::with_capacity(leaf_sizes.len());
        let mut at = 0usize;
        for &size in &leaf_sizes {
            let (mut placements, mut area) = (0u64, 0u64);
            for &(_, n) in &items[at..at + size as usize] {
                let (p, a) = weights[n as usize];
                placements = placements.saturating_add(p);
                area = area.saturating_add(a);
            }
            leaves.push(NodeSummaryRecord {
                placements: U64::new(placements),
                area: U64::new(area),
            });
            at += size as usize;
        }
        out.summaries = sum_up(&nodes, &leaves);
        out.nodes = nodes;
    }
    encode_blocks(
        &instances,
        ghosts.iter().copied(),
        &mut first_item,
        &mut out.blocks,
        name,
        limit,
    )?;
    out.children = children.into_iter().collect();
    Ok(out)
}
