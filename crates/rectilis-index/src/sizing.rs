// SPDX-License-Identifier: MIT OR Apache-2.0
//! What a query takes of a memory budget: the options it runs with and the memory one query holds,
//! from what the index says its blocks decode to. `rectilis render` draws its bands from this, and
//! the viewer sizes its queries in flight and its shared cache from it. A flat query that is not
//! sized by the index takes [`QueryOptions::within`] the budget, on every surface.
use crate::blocks::{MAX_LONE_FOOTPRINT, MAX_RECORD_FOOTPRINT};
use crate::error::IndexError;
use crate::model::CellId;
use crate::query::{PENDING_BYTES, QueryOptions};
use crate::reader::Index;

/// The least memory the instance blocks held at once are given.
const MIN_HELD_BYTES: u64 = 1 << 20;

/// A query's options at one budget, and what it takes.
#[derive(Clone, Copy, Debug)]
pub struct QuerySizing {
    /// The options the sizing was computed for.
    pub options: QueryOptions,
    /// The memory one query holds: the block or tile part being decoded, the instance blocks of
    /// the cells being walked, the polygons waiting for the next event and the polygon being
    /// emitted. Without the caches, which are shared, and without what a client does with the
    /// events (a raster, pixels).
    pub per_query_bytes: u64,
    /// The biggest polygon one query emits, decoded: what a client sizes a raster or a vertex
    /// buffer from.
    pub polygon_bytes: u64,
    /// What the decoded-cell cache and the cell raster cache may hold between them.
    pub cache_bytes: u64,
    /// Memory a client reserves for one query that must not run beside others (a preview's
    /// build); 0 here, set by the client that has one.
    pub exclusive_bytes: u64,
}

impl QueryOptions {
    /// The options of a query of `top` and everything below it under `budget`, the level of
    /// detail on, and what the query takes. The options depend on the index and the budget alone.
    ///
    /// `HeldOverBudget` when walking down from `top` holds more instance blocks at once than a
    /// 16th of the budget allows (between 64 MiB and 512 MiB): the index says so, so the query
    /// need not run to find out.
    pub fn sized(index: &Index, top: CellId, budget: u64) -> Result<QuerySizing, IndexError> {
        let needs = index.decode_needs();
        let held = index.held_chain(top);
        let ceiling = held_ceiling(budget);
        check_held(index, top, ceiling)?;
        let mut options = QueryOptions::with_lod();
        // A cell read from the source (not tiled) can hold a polygon of any size: the build
        // recorded the biggest, and the biggest cell, which is decoded whole.
        let polygon = needs
            .max_record_decoded
            .min(MAX_LONE_FOOTPRINT)
            .max(needs.untiled_record_decoded.min(1 << 40));
        options.block_bytes = needs
            .max_block_footprint
            .clamp(1 << 20, MAX_RECORD_FOOTPRINT);
        options.lone_bytes = needs.max_part_footprint.min(MAX_LONE_FOOTPRINT);
        options.held_bytes = ceiling.min(held.max(MIN_HELD_BYTES));
        cap_caches(&mut options, budget);
        let per_query_bytes = options
            .block_bytes
            .max(options.lone_bytes)
            .max(needs.untiled_cell_decoded.min(1 << 40))
            + options.held_bytes
            + PENDING_BYTES
            + 2 * polygon;
        Ok(QuerySizing {
            options,
            per_query_bytes,
            polygon_bytes: polygon,
            cache_bytes: options.cell_cache_bytes + options.raster_cache_bytes,
            exclusive_bytes: 0,
        })
    }
}

/// The most memory the instance blocks a walk holds at once may take under `budget`: a 16th of
/// it, between 64 MiB and 512 MiB. This is for a query sized by the index, which runs beside
/// others; a flat query, which runs alone, takes [`QueryOptions::within`].
pub fn held_ceiling(budget: u64) -> u64 {
    (budget / 16).clamp(64 << 20, 512 << 20)
}

/// `HeldOverBudget` when walking down from `top` holds more instance blocks at once than
/// `ceiling`. The index records what the walk holds, so every surface asks this before its query
/// runs rather than failing part of the way through it.
pub fn check_held(index: &Index, top: CellId, ceiling: u64) -> Result<(), IndexError> {
    let need = index.held_chain(top);
    if need > ceiling {
        return Err(IndexError::HeldOverBudget { need, ceiling });
    }
    Ok(())
}

impl QueryOptions {
    /// The options of a query that is not sized by the index under `budget`: the flat queries
    /// a clip, a list of polygons or labels and a merged layer run, on the command line and from
    /// Python and C alike. A block decodes within an 8th of the budget (at least 32 MiB), a part
    /// holding one big record within half of it, and the instance blocks it holds at once within
    /// a quarter (at least 64 MiB); the caches keep their shares of it. The level of detail is
    /// off.
    ///
    /// At the default budget of 2 GiB that is what [`QueryOptions::default`] allows, 256 MiB a
    /// block and 512 MiB held, so no layout the defaults read is refused by them. A flat query
    /// runs alone, so it takes more of the budget than one of the queries a render runs at once.
    pub fn within(budget: u64) -> QueryOptions {
        let mut options = QueryOptions {
            block_bytes: (budget / 8).max(32 << 20),
            lone_bytes: (budget / 2).min(MAX_LONE_FOOTPRINT),
            held_bytes: (budget / 4).max(64 << 20),
            ..QueryOptions::default()
        };
        cap_caches(&mut options, budget);
        options
    }

    /// [`QueryOptions::within`] `budget` for a flat query of `top`, once [`check_held`] has
    /// found that the walk down from `top` fits what they hold.
    pub fn within_for(index: &Index, top: CellId, budget: u64) -> Result<QueryOptions, IndexError> {
        let options = QueryOptions::within(budget);
        check_held(index, top, options.held_bytes)?;
        Ok(options)
    }
}

/// Caps the decoded-cell cache and the cell raster cache at their shares of `budget`: a 16th and a
/// 64th. The index and the skeleton size their queries with the same shares.
pub(crate) fn cap_caches(options: &mut QueryOptions, budget: u64) {
    options.cell_cache_bytes = options.cell_cache_bytes.min(budget / 16);
    options.raster_cache_bytes = options.raster_cache_bytes.min(budget / 64);
}
