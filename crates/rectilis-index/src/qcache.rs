// SPDX-License-Identifier: MIT OR Apache-2.0
//! A cache shared between queries of one index: the cell rasters and decoded untiled cells that a
//! query would otherwise build again for the next one. A cached entry is a pure function of the
//! index and the options (see `cellraster`), so a hit changes how long a query takes and nothing it
//! returns, except the instance budget a raster would have spent (see
//! [`QueryOptions::raster_cache_bytes`](crate::query::QueryOptions::raster_cache_bytes)).
//!
//! Each kind is a least-recently-used map of `Arc`s behind one `Mutex`, bounded in bytes. The
//! cache serves one index at a time: the first lookup or insert made for another one (by path and
//! build time) clears the entry kind it touches, so a stale entry is never handed out. Rasters are
//! also tied to the options that shape them, for the same reason.
use std::collections::{BTreeMap, HashMap};
use std::hash::Hash;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use crate::cellraster::CellRaster;
use crate::model::CellId;
use crate::query::{CellData, QueryOptions};
use crate::reader::Index;

/// Which index (and, for rasters, which options) the entries of a kind belong to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Ident {
    path: PathBuf,
    built_at: u64,
    /// What a raster depends on besides the index, `0` for a kind that depends on nothing else.
    options: [u64; 4],
}

impl Ident {
    /// The identity of the entries of `idx` for the cells.
    pub(crate) fn cells(idx: &Index) -> Ident {
        Ident {
            path: idx.path().to_owned(),
            built_at: idx.header().built_at,
            options: [0; 4],
        }
    }

    /// The identity of the rasters of `idx` built under `opts`: every option that reaches a
    /// raster's own query.
    pub(crate) fn rasters(idx: &Index, opts: &QueryOptions) -> Ident {
        let mut ident = Ident::cells(idx);
        ident.options = [
            u64::from(opts.max_depth) | (u64::from(opts.lod_node_px) << 32),
            u64::from(opts.lod_instance_px) | (u64::from(opts.lod_tile_px) << 32),
            u64::from(opts.lod_raster_px),
            opts.max_instances,
        ];
        ident
    }
}

/// Entries by least recent use, bounded in bytes.
struct Lru<K, V> {
    ident: Option<Ident>,
    map: HashMap<K, Entry<V>>,
    /// Keys by last use.
    order: BTreeMap<u64, K>,
    bytes: u64,
    budget: u64,
    clock: u64,
}

struct Entry<V> {
    value: Arc<V>,
    bytes: u64,
    stamp: u64,
}

impl<K: Copy + Eq + Hash, V> Lru<K, V> {
    fn new(budget: u64) -> Lru<K, V> {
        Lru {
            ident: None,
            map: HashMap::new(),
            order: BTreeMap::new(),
            bytes: 0,
            budget,
            clock: 0,
        }
    }

    fn clear(&mut self) {
        self.map.clear();
        self.order.clear();
        self.bytes = 0;
    }

    /// Makes the entries those of `ident`, dropping what another had left.
    fn serve(&mut self, ident: &Ident) {
        if self.ident.as_ref() != Some(ident) {
            self.clear();
            self.ident = Some(ident.clone());
        }
    }

    fn get(&mut self, ident: &Ident, key: K) -> Option<Arc<V>> {
        self.serve(ident);
        self.clock += 1;
        let e = self.map.get_mut(&key)?;
        self.order.remove(&e.stamp);
        e.stamp = self.clock;
        self.order.insert(self.clock, key);
        Some(Arc::clone(&e.value))
    }

    fn insert(&mut self, ident: &Ident, key: K, value: Arc<V>, bytes: u64) {
        self.serve(ident);
        if let Some(old) = self.map.remove(&key) {
            self.order.remove(&old.stamp);
            self.bytes -= old.bytes;
        }
        // An entry bigger than the whole budget would only push everything else out.
        if bytes > self.budget {
            return;
        }
        self.clock += 1;
        self.bytes += bytes;
        self.order.insert(self.clock, key);
        self.map.insert(
            key,
            Entry {
                value,
                bytes,
                stamp: self.clock,
            },
        );
        while self.bytes > self.budget {
            let Some((_, oldest)) = self.order.pop_first() else {
                break;
            };
            if let Some(e) = self.map.remove(&oldest) {
                self.bytes -= e.bytes;
            }
        }
    }
}

fn locked<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    // Nothing here panics while it holds the lock, so a poisoned one is still consistent.
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Cell rasters and decoded untiled cells kept between queries, for index queries only. Share one
/// by reference (it is `Send + Sync`) through [`QueryContext`](crate::query::QueryContext).
pub struct QueryCache {
    rasters: Mutex<Lru<(u32, u8, u64), CellRaster>>,
    cells: Mutex<Lru<u32, CellData>>,
    capacity: u64,
}

impl QueryCache {
    /// A cache of about `bytes`: half for cell rasters and half for decoded untiled cells.
    pub fn new(bytes: u64) -> QueryCache {
        QueryCache {
            rasters: Mutex::new(Lru::new(bytes / 2)),
            cells: Mutex::new(Lru::new(bytes / 2)),
            capacity: bytes,
        }
    }

    /// What the cache holds now, which is never more than the `bytes` it was given.
    pub fn bytes(&self) -> u64 {
        locked(&self.rasters).bytes + locked(&self.cells).bytes
    }

    /// The `bytes` the cache was given.
    pub fn capacity(&self) -> u64 {
        self.capacity
    }

    /// Drops everything.
    pub fn clear(&self) {
        locked(&self.rasters).clear();
        locked(&self.cells).clear();
    }

    /// The raster of cell `id` at `res`, built with the hidden cells `hidden` names
    /// ([`HiddenCells::raster_key`](crate::query::HiddenCells::raster_key)) left out.
    pub(crate) fn raster(
        &self,
        ident: &Ident,
        id: CellId,
        res: u8,
        hidden: u64,
    ) -> Option<Arc<CellRaster>> {
        locked(&self.rasters).get(ident, (id.0, res, hidden))
    }

    pub(crate) fn put_raster(
        &self,
        ident: &Ident,
        id: CellId,
        res: u8,
        hidden: u64,
        raster: &Arc<CellRaster>,
    ) {
        locked(&self.rasters).insert(ident, (id.0, res, hidden), Arc::clone(raster), raster.bytes);
    }

    pub(crate) fn cell(&self, ident: &Ident, id: CellId) -> Option<Arc<CellData>> {
        locked(&self.cells).get(ident, id.0)
    }

    pub(crate) fn put_cell(&self, ident: &Ident, id: CellId, data: &Arc<CellData>) {
        locked(&self.cells).insert(ident, id.0, Arc::clone(data), data.bytes);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::build::IndexOptions;
    use crate::model::{CancelFlag, Control};
    use crate::open_or_build;
    use crate::query::{Query, QueryContext, QueryEvent, hooks};
    use rectilis_geom::Point;
    use rectilis_oasis::{
        Cell, Element, NameMode, NameRef, OasisLibrary, Rectangle, Validation, WriteOptions,
        write_oasis,
    };

    fn rect(layer: u64, x: i64, w: u64) -> Element {
        Element::Rectangle(Rectangle {
            layer,
            datatype: 0,
            at: Point::new(x, 0),
            width: w,
            height: 30,
            repetition: None,
            properties: vec![],
        })
    }

    fn cell(name: &str, elements: Vec<Element>) -> Cell {
        Cell {
            name: name.into(),
            elements,
            properties: vec![],
            name_properties: vec![],
        }
    }

    /// TOP places `n` cells of ten shapes each, one apiece.
    fn layout(n: i64) -> Vec<u8> {
        let mut cells = vec![cell(
            "TOP",
            (0..n)
                .map(|c| {
                    Element::Placement(rectilis_oasis::Placement {
                        cell: NameRef::Name(format!("C{c}")),
                        at: Point::new(1_000 * c, 0),
                        flip: false,
                        magnification: 1.0,
                        angle_deg: 0.0,
                        repetition: None,
                        properties: vec![],
                    })
                })
                .collect(),
        )];
        for c in 0..n {
            let els = (0..10)
                .map(|i| rect(1 + i as u64 % 3, 40 * i, 30))
                .collect();
            cells.push(cell(&format!("C{c}"), els));
        }
        let lib = OasisLibrary {
            version: "1.0".into(),
            unit: 1000.0,
            cells,
            layer_names: vec![],
            properties: vec![],
            name_table_properties: vec![],
            table_offsets: None,
            was_gzipped: false,
        };
        let options = WriteOptions {
            names: NameMode::Inline,
            strict: false,
            cblocks: false,
            validation: Validation::Crc32,
            table_offsets_in_end: false,
            use_modal: false,
        };
        let mut bytes = Vec::new();
        write_oasis(&lib, &options, &mut bytes).unwrap();
        bytes
    }

    fn events(
        idx: &Index,
        q: &Query,
        opts: &QueryOptions,
        ctx: QueryContext<'_>,
    ) -> (Vec<String>, crate::query::QueryStats) {
        let mut out = Vec::new();
        let stats = idx
            .query_with(q, opts, ctx, &mut |e: QueryEvent| {
                out.push(format!("{e:?}"));
                Control::Continue
            })
            .unwrap();
        (out, stats)
    }

    /// C1, at the point a thread of a test cannot be made to hit: the flag goes up as the first
    /// raster's own walk is about to start, so that walk ends having built nothing. The raster it
    /// would have made, empty or part-built, must be kept nowhere.
    #[test]
    fn a_raster_walk_cancelled_as_it_starts_publishes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("layout.bin");
        std::fs::write(&src, layout(8)).unwrap();
        let (idx, _) = open_or_build(&src, None, &IndexOptions::default(), &mut |_| {}).unwrap();
        let q = Query {
            min_feature: 20,
            texts: false,
            ..Query::flat(idx.cell_by_name("TOP").unwrap())
        };
        let opts = QueryOptions::with_lod();
        let (fresh, fresh_stats) = events(&idx, &q, &opts, QueryContext::default());
        assert_eq!(fresh_stats.cell_rasters_built, 8, "{fresh_stats:?}");

        let cache = QueryCache::new(32 << 20);
        let flag = CancelFlag::new();
        let ctx = QueryContext {
            cache: Some(&cache),
            cancel: Some(&flag),
            hidden: None,
            context: None,
        };
        let on_build = flag.clone();
        hooks::RASTER_BUILD.with(|h| *h.borrow_mut() = Some(Box::new(move || on_build.cancel())));
        let (cut, cut_stats) = events(&idx, &q, &opts, ctx);
        hooks::RASTER_BUILD.with(|h| *h.borrow_mut() = None);
        assert!(cut_stats.cancelled && cut_stats.stopped, "{cut_stats:?}");
        assert_eq!(cut_stats.cell_rasters_built, 0);
        assert!(cut.is_empty(), "{cut:?}");
        assert_eq!(locked(&cache.rasters).bytes, 0, "a raster was published");
        assert!(locked(&cache.rasters).map.is_empty());

        // The same query, not cancelled, on the same cache, is the full answer.
        let (again, again_stats) = events(&idx, &q, &opts, with_cache(&cache));
        assert!(!again_stats.cancelled);
        assert_eq!(again_stats.cell_rasters_built, 8);
        assert_eq!(again, fresh);
    }

    fn with_cache(cache: &QueryCache) -> QueryContext<'_> {
        QueryContext {
            cache: Some(cache),
            cancel: None,
            hidden: None,
            context: None,
        }
    }
}
