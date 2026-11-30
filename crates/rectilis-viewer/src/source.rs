// SPDX-License-Identifier: MIT OR Apache-2.0
//! Where a view gets its layout from: the finished index, or, while the index is still being made,
//! a preview from the skeleton. The scheduler and the tree ask a [`DataSource`] and need not know
//! which one it is.
//!
//! A source is immutable: it holds the snapshot or index it was made with and the generation the
//! [`Document`](crate::document::Document) gave it. The answer to a query of a source is a
//! function of the source and the query, so a tile built from it is the same whenever it is built.
use std::fmt;
use std::sync::Arc;

use rectilis_geom::Rect;
use rectilis_index::model::{CancelFlag, CellId, LayerKey};
use rectilis_index::pick::PathStep;
use rectilis_index::qcache::QueryCache;
use rectilis_index::query::{
    HiddenCells, Query, QueryContext, QueryOptions, QuerySink, QueryStats, Side,
};
use rectilis_index::skeleton::{Skeleton, SkeletonSnapshot};
use rectilis_index::{Index, IndexError, QuerySizing};

/// What the viewer sets [`QueryOptions::keep_repetitions`] to: a shape repeated at least this
/// many times comes as one repeated shape, which a scene draws instanced (see
/// [`crate::scene`]). A constant, so a tile's scene stays a function of its source, generation,
/// top, depth, texts flag and key. The preview's walk does not keep repetitions: it sends copies
/// as before.
pub const KEEP_REPETITIONS: u64 = 16;

/// What a query of a [`DataSource`] did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SourceStats {
    /// What the query itself did.
    pub stats: QueryStats,
    /// The cells a preview answer was built from, with their versions: while
    /// [`DataSource::unchanged`] holds for them in a later source, the answer would be the same.
    /// `None` for an index (it never changes) and for a preview answer that must always be built
    /// again (more cells than are listed, or an early end).
    pub deps: Option<Vec<(CellId, u32)>>,
}

/// A layout to draw.
#[derive(Clone)]
pub enum DataSource {
    /// What the skeleton knew when the snapshot was taken. The skeleton is where the decoded
    /// shapes are (see [`Skeleton::query_snapshot`]) and who decodes a visible cell on demand;
    /// its [`PreviewCache`](rectilis_index::skeleton::PreviewCache) is a different type from the
    /// index's [`QueryCache`], so the two cannot be mixed up.
    Preview {
        /// What the skeleton knew when the snapshot was taken.
        snapshot: Arc<SkeletonSnapshot>,
        /// The skeleton itself, which decodes a visible cell on demand.
        skeleton: Arc<Skeleton>,
        /// Which generation of the source this is, so a stale scene can be told.
        generation: u64,
    },
    /// The finished index, with the query cache shared by every query of it.
    Indexed {
        /// The finished index.
        index: Arc<Index>,
        /// The query cache every query of it shares.
        cache: Arc<QueryCache>,
        /// Which generation of the source this is, so a stale scene can be told.
        generation: u64,
    },
}

impl fmt::Debug for DataSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            DataSource::Preview {
                snapshot,
                generation,
                ..
            } => f
                .debug_struct("Preview")
                .field("cells", &snapshot.cell_count())
                .field("generation", generation)
                .finish_non_exhaustive(),
            DataSource::Indexed {
                index, generation, ..
            } => f
                .debug_struct("Indexed")
                .field("cells", &index.cell_count())
                .field("generation", generation)
                .finish_non_exhaustive(),
        }
    }
}

impl DataSource {
    /// Which source this is among those its document handed out: no two share one.
    pub fn generation(&self) -> u64 {
        match self {
            DataSource::Preview { generation, .. } | DataSource::Indexed { generation, .. } => {
                *generation
            }
        }
    }

    /// Whether this is the finished index.
    pub fn is_indexed(&self) -> bool {
        matches!(self, DataSource::Indexed { .. })
    }

    /// Answers `q`, delivering the events to `sink`. A cancelled query ends early with `Ok` and
    /// `stats.cancelled` set.
    pub fn query(
        &self,
        q: &Query,
        opts: &QueryOptions,
        cancel: &CancelFlag,
        sink: &mut dyn QuerySink,
    ) -> Result<SourceStats, IndexError> {
        self.query_in(q, opts, cancel, None, None, sink)
    }

    /// [`query`](Self::query) leaving out the `hidden` cells and answering with one side of
    /// `context` ([`QueryContext`]'s fields of those names). The preview knows neither, and
    /// draws the whole top once and undimmed: the side inside the context answers as `query`
    /// does and the side around it with nothing, so a view's two passes over a preview are not
    /// the whole picture dimmed with the whole picture again on top of it. Hidden cells are drawn
    /// until the index is ready.
    pub fn query_in(
        &self,
        q: &Query,
        opts: &QueryOptions,
        cancel: &CancelFlag,
        hidden: Option<&HiddenCells>,
        context: Option<(&[PathStep], Side)>,
        sink: &mut dyn QuerySink,
    ) -> Result<SourceStats, IndexError> {
        match self {
            DataSource::Preview {
                snapshot, skeleton, ..
            } => {
                if matches!(context, Some((_, Side::Around))) {
                    // Nothing, from no cell: the same answer from any later preview.
                    return Ok(SourceStats {
                        stats: QueryStats::default(),
                        deps: Some(Vec::new()),
                    });
                }
                let r = skeleton.query_snapshot(snapshot, q, opts, Some(cancel), sink)?;
                Ok(SourceStats {
                    stats: r.stats,
                    deps: r.deps,
                })
            }
            DataSource::Indexed { index, cache, .. } => {
                let ctx = QueryContext {
                    cache: Some(cache),
                    cancel: Some(cancel),
                    hidden,
                    context,
                };
                let stats = index.query_with(q, opts, ctx, sink)?;
                Ok(SourceStats { stats, deps: None })
            }
        }
    }

    /// Whether every `(cell, version)` of `deps`, as an earlier source's answer lists them, is
    /// still what this source holds, so that the answer would be the same. Always `false` for an
    /// index: a preview's answer is never the index's.
    pub fn unchanged(&self, deps: &[(CellId, u32)]) -> bool {
        match self {
            DataSource::Preview { snapshot, .. } => snapshot.unchanged(deps),
            DataSource::Indexed { .. } => false,
        }
    }

    /// The layers with shapes: those decoded cells use, for a preview.
    pub fn layers(&self) -> Vec<LayerKey> {
        match self {
            DataSource::Preview { snapshot, .. } => snapshot.layers().to_vec(),
            DataSource::Indexed { index, .. } => index.layers().unwrap_or_default(),
        }
    }

    /// The file's name for a layer, when it gave one (a preview knows none).
    pub fn layer_name(&self, key: LayerKey, text: bool) -> Option<String> {
        match self {
            DataSource::Preview { .. } => None,
            DataSource::Indexed { index, .. } => index.layer_name(key, text).ok().flatten(),
        }
    }

    /// The cells nothing places, the biggest box first and then by name. For a preview these are
    /// the cells nothing decoded so far places, so the list can shrink as cells are decoded. (The
    /// index stores its tops by name; they are put in this order here, a cell without a box
    /// counting as empty.)
    pub fn top_cells(&self) -> Vec<CellId> {
        match self {
            DataSource::Preview { snapshot, .. } => snapshot.top_cells().to_vec(),
            DataSource::Indexed { index, .. } => {
                let mut tops: Vec<(u128, &str, CellId)> = index
                    .top_cells()
                    .into_iter()
                    .filter_map(|id| {
                        let c = index.cell(id).ok()?;
                        Some((c.bbox.map_or(0, |b| b.area()), c.name, id))
                    })
                    .collect();
                tops.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(b.1)));
                tops.into_iter().map(|(_, _, id)| id).collect()
            }
        }
    }

    /// How many cells the source holds.
    pub fn cell_count(&self) -> usize {
        match self {
            DataSource::Preview { snapshot, .. } => snapshot.cell_count(),
            DataSource::Indexed { index, .. } => index.cell_count() as usize,
        }
    }

    /// One cell's name.
    pub fn cell_name(&self, id: CellId) -> Option<String> {
        match self {
            DataSource::Preview { snapshot, .. } => snapshot.cell(id).map(|c| c.name.clone()),
            DataSource::Indexed { index, .. } => index.cell(id).ok().map(|c| c.name.to_owned()),
        }
    }

    /// The cell's box, `None` when it is not known: a preview has none for a cell it has not
    /// decoded and the file gave no box for, and a cell with more than 4,096 instances has none
    /// until the index lands. A view of such a cell starts from the camera's default.
    pub fn cell_bbox(&self, id: CellId) -> Option<Rect> {
        match self {
            DataSource::Preview { snapshot, .. } => snapshot.cell(id).and_then(|c| c.bbox),
            DataSource::Indexed { index, .. } => index.cell(id).ok().and_then(|c| c.bbox),
        }
    }

    /// The distinct cells `id` places, with the copies of each. A preview lists them only for a
    /// cell it has decoded.
    pub fn children(&self, id: CellId) -> Vec<(CellId, u64)> {
        match self {
            DataSource::Preview { snapshot, .. } => snapshot.children(id).to_vec(),
            DataSource::Indexed { index, .. } => index.child_counts(id).unwrap_or_default(),
        }
    }

    /// Whether the cell's content has been read: always for an index; for a preview, once the
    /// cell is decoded (until then its children are not known).
    pub fn is_decoded(&self, id: CellId) -> bool {
        match self {
            DataSource::Preview { snapshot, .. } => snapshot.cell(id).is_some_and(|c| c.decoded),
            DataSource::Indexed { .. } => true,
        }
    }

    /// Whether the cell places any cell, as far as the source knows (see [`children`]).
    ///
    /// [`children`]: DataSource::children
    pub fn has_children(&self, id: CellId) -> bool {
        match self {
            DataSource::Preview { snapshot, .. } => !snapshot.children(id).is_empty(),
            DataSource::Indexed { index, .. } => index
                .cell(id)
                .is_ok_and(|c| !c.ghost && c.instance_count > 0),
        }
    }

    /// How many levels of placements lie below the cell (0 for a leaf), `None` for a preview,
    /// which does not know until the index is built.
    pub fn depth_below(&self, id: CellId) -> Option<u32> {
        match self {
            DataSource::Preview { .. } => None,
            DataSource::Indexed { index, .. } => index.cell(id).ok().map(|c| c.depth_below),
        }
    }

    /// A cell's id by name.
    pub fn cell_by_name(&self, name: &str) -> Option<CellId> {
        match self {
            DataSource::Preview { snapshot, .. } => snapshot.cell_by_name(name),
            DataSource::Indexed { index, .. } => index.cell_by_name(name),
        }
    }

    /// Metres per database unit: the physical size of one coordinate step.
    pub fn meters_per_dbu(&self) -> f64 {
        match self {
            DataSource::Preview { snapshot, .. } => snapshot.meters_per_dbu(),
            DataSource::Indexed { index, .. } => index.header().meters_per_dbu,
        }
    }

    /// The options of a query of `top` and everything below it under `budget`, and what it takes
    /// (N2): [`QueryOptions::sized`] for the index and [`SkeletonSnapshot::sizing`] for a
    /// preview, which needs no index.
    /// The options keep repetitions ([`KEEP_REPETITIONS`]).
    pub fn sizing(&self, top: CellId, budget: u64) -> Result<QuerySizing, IndexError> {
        let mut sizing = match self {
            DataSource::Preview { snapshot, .. } => snapshot.sizing(budget),
            DataSource::Indexed { index, .. } => QueryOptions::sized(index, top, budget)?,
        };
        sizing.options.keep_repetitions = KEEP_REPETITIONS;
        Ok(sizing)
    }
}
