// SPDX-License-Identifier: MIT OR Apache-2.0
//! The tile scheduler. Tests that need a request to stay in flight use the scheduler's delay hook
//! and release it when they are done; every wait is a bounded poll, not a sleep that hopes.
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use rectilis_fixtures::{LargeMode, LargeOptions, cases, generate_large, library_bytes};
use rectilis_geom::{Point, Rect, Transform};
use rectilis_index::model::{CancelFlag, CellId, LayerKey};
use rectilis_index::qcache::QueryCache;
use rectilis_index::query::{LayerFilter, Query, QueryEvent, ResultForm};
use rectilis_index::skeleton::{Skeleton, SkeletonOptions};
use rectilis_index::{IndexOptions, QuerySizing, open_or_build};
use rectilis_viewer::camera::Camera;
use rectilis_viewer::scene::{SceneBuilder, SlotTable, TileScene, scene_digest};
use rectilis_viewer::scheduler::{DrawTile, QueryShape, TileScheduler};
use rectilis_viewer::source::DataSource;
use rectilis_viewer::tilekey::{
    TileKey, level_for_scale, min_feature, parent, tile_rect, tiles_covering,
};

const WAIT: Duration = Duration::from_secs(60);
const BUDGET: u64 = 4 << 30;

fn scratch() -> tempfile::TempDir {
    tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap()
}

// ---------------------------------------------------------------------------------------
// Fixtures.
// ---------------------------------------------------------------------------------------

/// A strict OASIS file of hierarchical copies of a small design, `bytes` long or a little more.
fn strict_file(dir: &Path, name: &str, bytes: u64) -> PathBuf {
    let case = cases()
        .into_iter()
        .find(|c| c.name == "deep_hierarchy")
        .expect("a fixture case");
    let seed = dir.join("seed.gds");
    fs::write(&seed, library_bytes(&case.library).unwrap()).unwrap();
    let out = dir.join(name);
    generate_large(
        &seed,
        &out,
        &LargeOptions {
            target_bytes: bytes,
            mode: LargeMode::Hierarchical,
            seed: 5,
            fill: false,
        },
    )
    .unwrap();
    out
}

/// One layout, as an index and as a skeleton, ready to be handed out as sources.
struct Layout {
    _dir: tempfile::TempDir,
    index: Arc<rectilis_index::Index>,
    cache: Arc<QueryCache>,
    skeleton: Arc<Skeleton>,
}

impl Layout {
    fn new(bytes: u64) -> Layout {
        let dir = scratch();
        let path = strict_file(dir.path(), "layout.oas", bytes);
        let idx = dir.path().join("layout.rctidx");
        let (index, _) = open_or_build(&path, Some(&idx), &IndexOptions::default(), &mut |_| {})
            .expect("an index");
        let skeleton = Skeleton::open(&path, &SkeletonOptions::default()).expect("a skeleton");
        skeleton
            .prepass(&CancelFlag::new(), &mut |_| {})
            .expect("a prepass");
        Layout {
            _dir: dir,
            index: Arc::new(index),
            cache: Arc::new(QueryCache::new(32 << 20)),
            skeleton: Arc::new(skeleton),
        }
    }

    fn indexed(&self, generation: u64) -> DataSource {
        DataSource::Indexed {
            index: self.index.clone(),
            cache: self.cache.clone(),
            generation,
        }
    }

    /// A preview of what the skeleton knows now.
    fn preview(&self, generation: u64) -> DataSource {
        DataSource::Preview {
            snapshot: self.skeleton.snapshot(),
            skeleton: self.skeleton.clone(),
            generation,
        }
    }

    fn top(&self) -> CellId {
        self.indexed(1).top_cells()[0]
    }

    fn bbox(&self) -> Rect {
        self.indexed(1).cell_bbox(self.top()).expect("a box")
    }

    fn shape(&self) -> QueryShape {
        QueryShape {
            top: self.top(),
            depth: u32::MAX,
            texts: false,
            filter: 0,
            pass: None,
        }
    }
}

fn sizing(src: &DataSource, top: CellId) -> QuerySizing {
    src.sizing(top, BUDGET).expect("a sizing")
}

/// A level whose tiles are about as wide as the layout.
fn level_of(bbox: Rect) -> i8 {
    level_for_scale(bbox.width().max(bbox.height()) as f64 / 256.0)
}

/// A camera at `1.5 * 2^level` dbu a pixel, `size` pixels wide, centred on the layout.
fn centred(bbox: Rect, level: i8, size: [u32; 2]) -> Camera {
    let scale = 1.5 * 2f64.powi(i32::from(level));
    let mid = |lo: i64, hi: i64| (i128::from(lo) + i128::from(hi)) * (1 << 15);
    Camera::new(
        (mid(bbox.min.x, bbox.max.x), mid(bbox.min.y, bbox.max.y)),
        scale,
        size,
    )
}

/// A camera whose window, 100 pixels square, covers exactly two tiles of `level`: it straddles
/// the edge between two columns and sits inside one row, near the middle of the layout.
fn two_tiles(bbox: Rect, level: i8) -> Camera {
    let span = 1i128 << (i32::from(level) + 8);
    let cx = (i128::from(bbox.min.x) + i128::from(bbox.max.x)) / 2;
    let cy = (i128::from(bbox.min.y) + i128::from(bbox.max.y)) / 2;
    let x = (cx + span / 2).div_euclid(span) * span;
    let y = cy.div_euclid(span) * span + span / 2;
    Camera::new(
        (x << 16, y << 16),
        1.5 * 2f64.powi(i32::from(level)),
        [100, 100],
    )
}

fn visible_of(cam: &Camera) -> Vec<TileKey> {
    tiles_covering(cam.visible(), level_for_scale(cam.scale())).collect()
}

fn until(what: &str, mut cond: impl FnMut() -> bool) {
    let started = Instant::now();
    while !cond() {
        assert!(started.elapsed() < WAIT, "gave up waiting for {what}");
        thread::sleep(Duration::from_millis(1));
    }
}

/// Collects scenes until nothing is running and nothing wanted is left to ask for.
fn settle(s: &mut TileScheduler, got: &mut Vec<Arc<TileScene>>) {
    let started = Instant::now();
    loop {
        got.extend(s.poll());
        if s.idle() {
            // Everything a query finished is in the list by the time it stops being in flight.
            got.extend(s.poll());
            return;
        }
        assert!(started.elapsed() < WAIT, "gave up waiting; {:?}", s.stats());
        thread::sleep(Duration::from_millis(1));
    }
}

/// A scheduler over the index with no view yet, so that a hook can be set before work starts.
fn unviewed(l: &Layout, max_workers: usize) -> TileScheduler {
    let src = l.indexed(1);
    let mut s = TileScheduler::new(BUDGET / 8, BUDGET / 8, max_workers);
    s.set_source(src.clone(), sizing(&src, l.top()));
    s
}

fn scheduler(l: &Layout, max_workers: usize, cam: &Camera) -> TileScheduler {
    let mut s = unviewed(l, max_workers);
    s.set_view(cam, l.shape());
    s
}

fn dist2(cam: &Camera, k: TileKey) -> f64 {
    let span = 2f64.powi(i32::from(k.level) + 8) * 65_536.0;
    let (cx, cy) = cam.centre();
    let (dx, dy) = (
        k.ix as f64 + 0.5 - cx as f64 / span,
        k.iy as f64 + 0.5 - cy as f64 / span,
    );
    dx * dx + dy * dy
}

/// A tile built straight from the source, with no scheduler: what the scheduler must equal.
fn reference_scene(
    src: &DataSource,
    shape: QueryShape,
    key: TileKey,
    sizing: &QuerySizing,
) -> TileScene {
    let table = SlotTable::new(src.layers());
    let mut b = SceneBuilder::new(key, src.generation(), &table, &|_| true);
    let r = tile_rect(key).unwrap();
    let pixel = i64::try_from(min_feature(key.level)).unwrap();
    let region = Rect {
        min: Point::new(r.min.x - pixel, r.min.y - pixel),
        max: Point::new(r.max.x + pixel, r.max.y + pixel),
    };
    let q = Query {
        top: shape.top,
        transform: Transform::IDENTITY,
        region: Some(region),
        layers: LayerFilter::All,
        depth: shape.depth,
        min_feature: min_feature(key.level),
        form: ResultForm::Flat,
        texts: shape.texts,
    };
    let stats = src
        .query(
            &q,
            &sizing.options,
            &CancelFlag::new(),
            &mut |e: QueryEvent| b.event(&e),
        )
        .expect("a query");
    b.set_deps(stats.deps);
    b.finish()
}

// ---------------------------------------------------------------------------------------
// Tests.
// ---------------------------------------------------------------------------------------

#[test]
fn requests_go_centre_first() {
    let l = Layout::new(1 << 20);
    let level = level_of(l.bbox()) - 1;
    let cam = centred(l.bbox(), level, [1100, 1100]);
    let visible: HashSet<TileKey> = visible_of(&cam).into_iter().collect();
    assert!(
        visible.len() >= 9,
        "a view of several tiles: {}",
        visible.len()
    );

    // One worker runs the requests one at a time, so the order they land in is the order asked.
    let mut s = scheduler(&l, 1, &cam);
    let mut got = Vec::new();
    settle(&mut s, &mut got);
    let order: Vec<TileKey> = got.iter().map(|g| g.key).collect();
    let n = visible.len();
    assert!(order.len() > n, "the margin is asked for too");
    assert_eq!(
        order[..n].iter().copied().collect::<HashSet<_>>(),
        visible,
        "the visible ring comes before the margin"
    );
    for pair in order[..n].windows(2) {
        assert!(dist2(&cam, pair[0]) <= dist2(&cam, pair[1]), "{pair:?}");
    }
    for pair in order[n..].windows(2) {
        assert!(dist2(&cam, pair[0]) <= dist2(&cam, pair[1]), "{pair:?}");
    }
    assert_eq!(s.stats().requested as usize, order.len());
}

#[test]
fn panning_away_cancels() {
    let l = Layout::new(1 << 20);
    let level = level_of(l.bbox());
    let cam = two_tiles(l.bbox(), level);
    let src = l.indexed(1);
    let mut s = TileScheduler::new(BUDGET / 8, BUDGET / 8, 2);
    s.set_source(src.clone(), sizing(&src, l.top()));
    s.set_delay(Duration::from_secs(120));
    // Requests are in flight, waiting.
    s.set_view(&cam, l.shape());
    until("a request in flight", || s.stats().in_flight > 0);
    assert_eq!(s.stats().cancelled, 0);

    // Far enough that neither the view nor its margin overlaps the old ones.
    let span = 1i128 << (i32::from(level) + 8);
    let (cx, cy) = cam.centre();
    let far = Camera::new((cx + ((span * 20) << 16), cy), cam.scale(), cam.size());
    s.set_view(&far, l.shape());
    until("the old requests cancelled", || s.stats().cancelled >= 1);

    // Dropping with a request still waiting is prompt.
    let started = Instant::now();
    drop(s);
    assert!(started.elapsed() < Duration::from_secs(2));
}

#[test]
fn cache_stays_within_bytes() {
    let l = Layout::new(1 << 20);
    let level = level_of(l.bbox()) - 2;
    let cam = centred(l.bbox(), level, [500, 500]);
    let want = visible_of(&cam).len();
    assert!(want >= 9, "{want}");

    // What a scene weighs here, from a scheduler with room.
    let mut roomy = scheduler(&l, 4, &cam);
    let mut got = Vec::new();
    settle(&mut roomy, &mut got);
    let vis: HashSet<TileKey> = visible_of(&cam).into_iter().collect();
    let visible_bytes: u64 = got
        .iter()
        .filter(|g| vis.contains(&g.key))
        .map(|g| g.bytes())
        .sum();
    let biggest = got.iter().map(|g| g.bytes()).max().unwrap();
    let total: u64 = got.iter().map(|g| g.bytes()).sum();
    assert!(biggest > 0);
    drop(roomy);

    // Room for the visible tiles and a few more: the margin does not fit.
    let margin_bytes = total - visible_bytes;
    assert!(margin_bytes > 0, "the margin has something in it");
    let limit = visible_bytes + margin_bytes / 2;
    let src = l.indexed(1);
    let mut s = TileScheduler::new(limit, BUDGET / 8, 4);
    s.set_source(src.clone(), sizing(&src, l.top()));
    s.set_view(&cam, l.shape());
    let watch = |s: &mut TileScheduler| {
        let started = Instant::now();
        loop {
            s.poll();
            let st = s.stats();
            assert!(st.cache_bytes <= limit, "{} > {limit}", st.cache_bytes);
            if s.idle() {
                return;
            }
            assert!(
                started.elapsed() < WAIT,
                "a cache that cannot hold the view thrashes: {st:?}"
            );
            thread::sleep(Duration::from_millis(1));
        }
    };
    watch(&mut s);
    let st = s.stats();
    assert_eq!(st.failed, 0, "{st:?}");
    assert!(
        st.completed as usize >= want,
        "every visible tile was built: {st:?}"
    );
    assert!(
        s.draw_list(&cam)
            .iter()
            .all(|d| matches!(d, DrawTile::Exact(_)))
            && s.draw_list(&cam).len() == want
    );

    // Panning evicts what left the view, not what is in it.
    let (cx, cy) = cam.centre();
    let span = 1i128 << (i32::from(level) + 8);
    let moved = Camera::new((cx + ((span * 3) << 16), cy), cam.scale(), cam.size());
    s.set_view(&moved, l.shape());
    watch(&mut s);
    assert_eq!(s.stats().failed, 0);
    let list = s.draw_list(&moved);
    assert_eq!(list.len(), visible_of(&moved).len());
    assert!(list.iter().all(|d| matches!(d, DrawTile::Exact(_))));
}

#[test]
fn missing_tile_drawn_from_parent() {
    let l = Layout::new(1 << 20);
    let level = level_of(l.bbox()) + 1;
    let coarse = centred(l.bbox(), level, [300, 300]);
    let mut s = scheduler(&l, 2, &coarse);
    let mut got = Vec::new();
    settle(&mut s, &mut got);
    let exact = s.draw_list(&coarse);
    assert!(!exact.is_empty());
    assert!(exact.iter().all(|d| matches!(d, DrawTile::Exact(_))));

    // Zoom in two levels with nothing able to finish: the tiles come from their ancestors.
    s.set_delay(Duration::from_secs(120));
    let fine = centred(l.bbox(), level - 2, [300, 300]);
    s.set_view(&fine, l.shape());
    let list = s.draw_list(&fine);
    let wanted: HashSet<TileKey> = visible_of(&fine).into_iter().collect();
    assert!(!list.is_empty());
    for d in &list {
        let DrawTile::Stand(scene) = d else {
            panic!("nothing is exact yet: {d:?}");
        };
        assert_eq!(scene.key.level, level, "the cached ancestor, two levels up");
        assert!(
            wanted
                .iter()
                .any(|&k| parent(parent(k).unwrap()) == Some(scene.key)),
            "{:?} stands for a wanted tile",
            scene.key
        );
    }
    // An ancestor stands in once, however many tiles it covers.
    let keys: HashSet<TileKey> = list
        .iter()
        .map(|d| match d {
            DrawTile::Stand(s) | DrawTile::Exact(s) => s.key,
        })
        .collect();
    assert_eq!(keys.len(), list.len());

    // And the other way: fine tiles stand in for the coarse one when that is missing.
    let mut up = scheduler(&l, 2, &fine);
    let mut got = Vec::new();
    settle(&mut up, &mut got);
    up.set_delay(Duration::from_secs(120));
    let zoomed_out = centred(l.bbox(), level - 1, [300, 300]);
    up.set_view(&zoomed_out, l.shape());
    let list = up.draw_list(&zoomed_out);
    let wanted: HashSet<TileKey> = visible_of(&zoomed_out).into_iter().collect();
    assert!(
        list.iter()
            .any(|d| matches!(d, DrawTile::Stand(s) if s.key.level == level - 2)),
        "children stand in"
    );
    for d in &list {
        match d {
            DrawTile::Stand(s) if s.key.level == level - 2 => {
                assert!(wanted.contains(&parent(s.key).unwrap()));
            }
            DrawTile::Exact(s) => assert!(wanted.contains(&s.key)),
            DrawTile::Stand(s) => {
                // Level - 1 tiles are not cached, but an ancestor may be.
                assert!(s.key.level > level - 1, "{:?}", s.key);
            }
        }
    }
}

#[test]
fn swap_keeps_old_scenes_until_new_arrive() {
    let l = Layout::new(1 << 20);
    let level = level_of(l.bbox());
    let cam = centred(l.bbox(), level, [400, 400]);
    let src = l.preview(1);
    let mut s = TileScheduler::new(BUDGET / 8, BUDGET / 8, 2);
    s.set_source(src.clone(), sizing(&src, l.top()));
    s.set_view(&cam, l.shape());
    let mut got = Vec::new();
    settle(&mut s, &mut got);
    let wanted = visible_of(&cam);
    assert!(got.iter().all(|g| g.generation == 1));

    // The index arrives; its tiles take a while.
    s.set_delay(Duration::from_secs(120));
    let done = l.indexed(2);
    s.set_source(done.clone(), sizing(&done, l.top()));
    assert_eq!(s.stats().retained, 0, "a swap to the index retains nothing");
    let list = s.draw_list(&cam);
    assert_eq!(list.len(), wanted.len());
    for d in &list {
        let DrawTile::Stand(scene) = d else {
            panic!("no scene of the index yet: {d:?}");
        };
        assert_eq!(scene.generation, 1, "the preview's scene stands in");
    }

    // They land, and replace the old ones.
    s.set_delay(Duration::ZERO);
    let mut fresh = Vec::new();
    settle(&mut s, &mut fresh);
    assert!(fresh.iter().all(|g| g.generation == 2));
    let list = s.draw_list(&cam);
    assert_eq!(list.len(), wanted.len());
    for d in &list {
        let DrawTile::Exact(scene) = d else {
            panic!("exact now: {d:?}");
        };
        assert_eq!(scene.generation, 2);
    }
}

#[test]
fn slow_tiles_land_despite_generation_churn() {
    let l = Layout::new(1 << 20);
    let level = level_of(l.bbox());
    let cam = two_tiles(l.bbox(), level);
    let visible: HashSet<TileKey> = visible_of(&cam).into_iter().collect();
    assert_eq!(visible.len(), 2);

    let top = l.top();
    let src = l.preview(1);
    let mut s = TileScheduler::new(BUDGET / 8, BUDGET / 8, 1);
    s.set_source(src.clone(), sizing(&src, top));
    s.set_view(&cam, l.shape());
    // 600 ms a tile, and a new generation, with every cell changed, each second. A tile "lands"
    // when any scene of it does, a stand-in of an older generation included: that is what the
    // viewer shows while the current one is made.
    s.set_delay(Duration::from_millis(600));
    let bbox = l.bbox();
    let mut landed: HashSet<TileKey> = HashSet::new();
    let mut generation = 1u64;
    'churn: loop {
        let until = Instant::now() + Duration::from_secs(1);
        while Instant::now() < until {
            for g in s.poll() {
                if visible.contains(&g.key) {
                    landed.insert(g.key);
                }
            }
            if landed.len() == visible.len() {
                break 'churn;
            }
            thread::sleep(Duration::from_millis(5));
        }
        assert!(
            generation < 3,
            "landed {landed:?} of {visible:?} in 3 generations"
        );
        generation += 1;
        l.skeleton.edit(|e| e.set_own_bbox(top, Some(bbox)));
        let next = l.preview(generation);
        s.set_source(next.clone(), sizing(&next, top));
    }
    assert!(generation <= 3);
    // Once the churn stops, the current generation's scenes land too.
    s.set_delay(Duration::ZERO);
    let mut rest = Vec::new();
    settle(&mut s, &mut rest);
    let list = s.draw_list(&cam);
    assert_eq!(list.len(), visible.len());
    for d in &list {
        assert!(
            matches!(d, DrawTile::Exact(e) if e.generation == generation),
            "{d:?}"
        );
    }
    assert_eq!(s.stats().failed, 0);
}

#[test]
fn unchanged_deps_are_retained() {
    let l = Layout::new(1 << 20);
    let level = level_of(l.bbox());
    let cam = centred(l.bbox(), level, [400, 400]);
    let src = l.preview(1);
    let mut s = TileScheduler::new(BUDGET / 8, BUDGET / 8, 2);
    s.set_source(src.clone(), sizing(&src, l.top()));
    s.set_view(&cam, l.shape());
    let mut got = Vec::new();
    settle(&mut s, &mut got);
    let built = s.stats().requested;
    assert!(got.iter().any(|g| g.deps.is_some()));

    // A new layer moves the generation and no cell: whatever listed its cells is still right.
    l.skeleton.edit(|e| {
        e.add_layers(&[LayerKey {
            layer: 60_000,
            datatype: 0,
        }])
    });
    let next = l.preview(2);
    let expect = got
        .iter()
        .filter(|g| g.deps.as_deref().is_some_and(|d| next.unchanged(d)))
        .count() as u64;
    assert!(expect > 0);
    s.set_source(next.clone(), sizing(&next, l.top()));
    assert_eq!(s.stats().retained, expect);
    // The rest are built at once, so some of them may be in this poll too.
    let mut after = s.poll();
    settle(&mut s, &mut after);
    assert!(after.iter().all(|m| m.generation == 2));
    assert_eq!(
        after.len(),
        got.len(),
        "every tile has a scene of the new generation"
    );
    // Nothing asked again for the retained ones.
    assert_eq!(s.stats().requested, built + got.len() as u64 - expect);
    let list = s.draw_list(&cam);
    assert!(
        list.iter()
            .all(|d| matches!(d, DrawTile::Exact(s) if s.generation == 2))
    );

    // A cell that changes is not retained.
    let before = s.stats().retained;
    let top = l.top();
    let bbox = l.bbox();
    l.skeleton.edit(|e| e.set_own_bbox(top, Some(bbox)));
    let changed = l.preview(3);
    let kept = after
        .iter()
        .filter(|g| g.deps.as_deref().is_some_and(|d| changed.unchanged(d)))
        .count();
    assert!(kept < got.len(), "the changed cell is in some tile's deps");
    s.set_source(changed.clone(), sizing(&changed, top));
    assert_eq!(s.stats().retained - before, kept as u64);
}

#[test]
fn reload_never_shows_old_scenes() {
    let a = Layout::new(1 << 20);
    let b = Layout::new(2 << 20);
    let level = level_of(a.bbox());
    let cam = centred(a.bbox(), level, [400, 400]);
    let mut s = scheduler(&a, 2, &cam);
    let mut old = Vec::new();
    settle(&mut s, &mut old);
    assert!(!old.is_empty());
    assert!(!s.draw_list(&cam).is_empty());

    // A reload with a request in flight: nothing of the old document is kept or lands later.
    s.set_delay(Duration::from_secs(120));
    s.set_view(&centred(a.bbox(), level + 1, [400, 400]), a.shape());
    until("a request in flight", || s.stats().in_flight > 0);
    s.reload();
    assert!(s.poll().is_empty());
    assert!(s.draw_list(&cam).is_empty());
    assert_eq!(s.stats().cache_bytes, 0);
    // The cancelled queries let go of the old index, which a reload needs (Windows cannot
    // rename over a mapped file).
    assert!(s.wait_quiescent(Duration::from_secs(10)));
    assert!(s.quiescent());
    assert_eq!(
        Arc::strong_count(&a.index),
        1,
        "nothing holds the old index"
    );

    // Another document, first generation again: the same keys, none of the old scenes.
    let src = b.indexed(1);
    let sz = sizing(&src, b.top());
    s.set_source(src.clone(), sz);
    s.set_view(&cam, b.shape());
    assert!(
        s.draw_list(&cam).is_empty(),
        "no stand-in from the old document"
    );
    s.set_delay(Duration::ZERO);
    let mut fresh = Vec::new();
    settle(&mut s, &mut fresh);
    assert!(!fresh.is_empty());
    let mut differs = false;
    for g in &fresh {
        let want = reference_scene(&src, b.shape(), g.key, &sz);
        assert_eq!(scene_digest(g), scene_digest(&want), "{:?}", g.key);
        differs |= old
            .iter()
            .any(|o| o.key == g.key && scene_digest(o) != scene_digest(g));
    }
    assert!(
        differs,
        "the two layouts differ in some tile, so the check means something"
    );

    // A first generation after a later one is a reload too, without being told.
    s.set_delay(Duration::from_secs(120));
    let again = a.indexed(1);
    s.set_source(again.clone(), sizing(&again, a.top()));
    s.set_view(&cam, a.shape());
    assert!(s.draw_list(&cam).is_empty());
    s.set_delay(Duration::ZERO);
}

#[test]
fn a_new_document_is_noticed_without_a_reload() {
    let a = Layout::new(1 << 20);
    let b = Layout::new(2 << 20);
    let cam = centred(a.bbox(), level_of(a.bbox()), [400, 400]);

    // Another index, at a later generation (a reloaded document keeps counting).
    let mut s = scheduler(&a, 2, &cam);
    let mut got = Vec::new();
    settle(&mut s, &mut got);
    assert!(!s.draw_list(&cam).is_empty());
    s.set_delay(Duration::from_secs(120));
    let next = b.indexed(2);
    s.set_source(next.clone(), sizing(&next, b.top()));
    s.set_view(&cam, b.shape());
    assert!(s.draw_list(&cam).is_empty(), "index after another index");
    s.set_delay(Duration::ZERO);
    drop(s);

    // Another skeleton, with unchanged cells and a later generation: nothing is retained either.
    let src = a.preview(1);
    let mut s = TileScheduler::new(BUDGET / 8, BUDGET / 8, 2);
    s.set_source(src.clone(), sizing(&src, a.top()));
    s.set_view(&cam, a.shape());
    settle(&mut s, &mut got);
    s.set_delay(Duration::from_secs(120));
    let next = b.preview(2);
    s.set_source(next.clone(), sizing(&next, b.top()));
    s.set_view(&cam, b.shape());
    assert!(
        s.draw_list(&cam).is_empty(),
        "preview after another preview"
    );
    assert_eq!(s.stats().retained, 0);
    s.set_delay(Duration::ZERO);
    drop(s);

    // A preview after the index it was swapped for is a new document too.
    let mut s = scheduler(&a, 2, &cam);
    settle(&mut s, &mut got);
    s.set_delay(Duration::from_secs(120));
    let back = a.preview(2);
    s.set_source(back.clone(), sizing(&back, a.top()));
    s.set_view(&cam, a.shape());
    assert!(s.draw_list(&cam).is_empty(), "preview after the index");
    s.set_delay(Duration::ZERO);
}

#[test]
fn retention_needs_the_layers_to_extend_the_old_list() {
    let l = Layout::new(1 << 20);
    let cam = centred(l.bbox(), level_of(l.bbox()), [400, 400]);
    let l0 = l.preview(1).layers();
    let last = *l0.last().expect("the preview has layers");
    // A layer that sorts inside the list, and one past its end.
    let mid = l0
        .iter()
        .map(|k| LayerKey {
            layer: k.layer,
            datatype: k.datatype + 1000,
        })
        .find(|k| !l0.contains(k) && *k < last)
        .unwrap_or_else(|| panic!("a gap in {l0:?}"));
    let end = |n: u64| LayerKey {
        layer: last.layer + 1000 * n,
        datatype: 0,
    };
    let top = l.top();
    let src = l.preview(1);
    let mut s = TileScheduler::new(BUDGET / 8, BUDGET / 8, 2);
    s.set_source(src.clone(), sizing(&src, top));
    s.set_view(&cam, l.shape());
    let mut first = Vec::new();
    settle(&mut s, &mut first);
    assert!(first.iter().any(|g| g.deps.is_some()));

    // The next generations build nothing until released. Generation 2 inserts a layer into the
    // list, so its slots move; generation 3 only appends, but the scenes of generation 1 were
    // made with a list that generation 2 broke into, and are not of this one.
    s.set_delay(Duration::from_secs(120));
    l.skeleton.edit(|e| e.add_layers(&[mid]));
    let two = l.preview(2);
    assert_eq!(two.layers().len(), l0.len() + 1);
    s.set_source(two.clone(), sizing(&two, top));
    until("a request of generation 2", || s.stats().in_flight > 0);
    l.skeleton.edit(|e| e.add_layers(&[end(1)]));
    let three = l.preview(3);
    s.set_source(three.clone(), sizing(&three, top));
    assert_eq!(s.stats().retained, 0, "no scene of generation 1 moves up");
    assert_eq!(s.layers_of(1).as_deref(), Some(&l0));

    // Generation 3's scenes are made with the list that an append extends, so generation 4's
    // append retains those whose cells are unchanged.
    s.set_delay(Duration::ZERO);
    let mut third = Vec::new();
    settle(&mut s, &mut third);
    third.retain(|g| g.generation == 3);
    assert!(!third.is_empty());
    let before = s.stats().retained;
    l.skeleton.edit(|e| e.add_layers(&[end(2)]));
    let four = l.preview(4);
    let expect = third
        .iter()
        .filter(|g| g.deps.as_deref().is_some_and(|d| four.unchanged(d)))
        .count() as u64;
    assert!(expect > 0);
    s.set_source(four.clone(), sizing(&four, top));
    assert_eq!(s.stats().retained - before, expect);
}

#[test]
fn layers_of_follows_the_generations() {
    let l = Layout::new(1 << 20);
    let cam = centred(l.bbox(), level_of(l.bbox()), [400, 400]);
    let preview = l.preview(1);
    let mut s = TileScheduler::new(BUDGET / 8, BUDGET / 8, 2);
    s.set_source(preview.clone(), sizing(&preview, l.top()));
    s.set_view(&cam, l.shape());
    let mut got = Vec::new();
    settle(&mut s, &mut got);
    assert!(!got.is_empty());
    let table = s.layers_of(1).expect("the preview's layers");
    assert_eq!(*table, preview.layers());
    for g in &got {
        assert!(
            g.vertices
                .iter()
                .all(|v| (v.slot as usize) < table.len().max(1))
        );
    }
    assert!(s.layers_of(2).is_none());

    // The index's list is its own, and the preview's stays while its scenes stand in.
    s.set_delay(Duration::from_secs(120));
    let done = l.indexed(2);
    s.set_source(done.clone(), sizing(&done, l.top()));
    assert_eq!(*s.layers_of(2).unwrap(), done.layers());
    assert_eq!(*s.layers_of(1).unwrap(), preview.layers());

    // Once the index's scenes replace them, the preview's list is let go.
    s.set_delay(Duration::ZERO);
    settle(&mut s, &mut got);
    assert!(s.layers_of(1).is_none());
    assert!(s.layers_of(2).is_some());
}

#[test]
fn scene_is_independent_of_workers_and_order() {
    let l = Layout::new(1 << 20);
    let level = level_of(l.bbox()) - 1;
    let cam = centred(l.bbox(), level, [900, 900]);
    // The same tiles asked for in another order: the view moves a little.
    let (cx, cy) = cam.centre();
    let nudged = Camera::new((cx + (3 << 16), cy - (5 << 16)), cam.scale(), cam.size());
    let src = l.indexed(1);
    let sz = sizing(&src, l.top());

    let mut by_key: HashMap<TileKey, u64> = HashMap::new();
    for (workers, view) in [(1, &cam), (8, &cam), (3, &nudged), (2, &nudged)] {
        let mut s = TileScheduler::new(BUDGET / 8, BUDGET / 8, workers);
        s.set_source(src.clone(), sz);
        s.set_view(view, l.shape());
        let mut got = Vec::new();
        settle(&mut s, &mut got);
        assert!(!got.is_empty());
        for g in &got {
            let digest = scene_digest(g);
            let first = *by_key.entry(g.key).or_insert(digest);
            assert_eq!(first, digest, "{:?} differs between runs", g.key);
            if workers == 1 && std::ptr::eq(view, &cam) {
                let want = reference_scene(&src, l.shape(), g.key, &sz);
                assert_eq!(
                    scene_digest(&want),
                    digest,
                    "{:?} differs from a direct build",
                    g.key
                );
            }
        }
    }
    assert!(by_key.len() > 9);
}

#[test]
fn worker_panic_is_a_failed_tile() {
    let l = Layout::new(1 << 20);
    let level = level_of(l.bbox());
    let cam = centred(l.bbox(), level, [400, 400]);
    let visible = visible_of(&cam);
    let bad = visible[0];
    let mut s = unviewed(&l, 2);
    s.set_fault(bad);
    s.set_view(&cam, l.shape());
    let mut got = Vec::new();
    settle(&mut s, &mut got);

    let st = s.stats();
    assert_eq!(st.failed, 1);
    assert!(s.last_failure().unwrap().contains("fault injected"));
    assert!(got.iter().all(|g| g.key != bad));
    assert_eq!(got.len() as u64, st.completed);
    for k in &visible[1..] {
        assert!(got.iter().any(|g| g.key == *k), "{k:?} landed");
    }
    // It is not asked for again, and the rest of the view draws.
    assert_eq!(st.requested, st.completed + 1);
    let list = s.draw_list(&cam);
    assert_eq!(list.len(), visible.len() - 1);
    // The workers survived: a new view is served.
    let other = centred(l.bbox(), level - 1, [400, 400]);
    s.set_view(&other, l.shape());
    let mut more = Vec::new();
    settle(&mut s, &mut more);
    assert!(!more.is_empty());
    assert_eq!(s.stats().failed, 1);
}

#[test]
fn a_scene_the_memory_refuses_is_tried_alone_once() {
    let l = Layout::new(1 << 20);
    let level = level_of(l.bbox());
    let cam = centred(l.bbox(), level, [400, 400]);
    let src = l.indexed(1);
    let sz = sizing(&src, l.top());
    // The queries share holds one query and nothing for a scene: every scene that needs memory
    // is refused, tried again alone, refused again, and failed. None loops, none is dropped.
    let mut s = TileScheduler::new(BUDGET / 8, sz.per_query_bytes, 4);
    s.set_source(src, sz);
    assert_eq!(s.workers(), 1);
    s.set_view(&cam, l.shape());
    let mut got = Vec::new();
    settle(&mut s, &mut got);
    let st = s.stats();
    let wanted = wanted_count(&s, &cam);
    assert!(st.failed > 0, "{st:?}");
    assert_eq!(st.completed + st.failed, wanted as u64, "{st:?}");
    assert_eq!(st.requested, st.completed + 2 * st.failed, "{st:?}");
}

/// The tiles asked for: the visible ones and a one-tile margin.
fn wanted_count(_s: &TileScheduler, cam: &Camera) -> usize {
    let level = level_for_scale(cam.scale());
    let rect = cam.visible();
    let span = 1i64 << (i32::from(level) + 8);
    let grown = Rect {
        min: Point::new(rect.min.x - span, rect.min.y - span),
        max: Point::new(rect.max.x + span, rect.max.y + span),
    };
    tiles_covering(grown, level).count()
}

#[test]
fn workers_follow_the_memory() {
    let l = Layout::new(1 << 20);
    let src = l.indexed(1);
    let sz = sizing(&src, l.top());
    let cores = thread::available_parallelism().map_or(1, usize::from);
    let each = sz.per_query_bytes + (16 << 20);

    let mut s = TileScheduler::new(BUDGET / 8, 64 * each, 64);
    s.set_source(src.clone(), sz);
    assert_eq!(s.workers(), 64.min(cores.saturating_sub(1)).max(1));

    let mut s = TileScheduler::new(BUDGET / 8, 2 * each + each / 2, 64);
    s.set_source(src.clone(), sz);
    assert_eq!(s.workers(), 2.min(cores.saturating_sub(1)).max(1));

    let mut s = TileScheduler::new(BUDGET / 8, 1, 64);
    s.set_source(src, sz);
    assert_eq!(s.workers(), 1, "at least one");
}

#[test]
fn idle_without_a_source_or_view() {
    let l = Layout::new(1 << 20);
    let mut s = TileScheduler::new(BUDGET / 8, BUDGET / 8, 2);
    assert!(s.idle());
    assert!(s.poll().is_empty());
    let cam = centred(l.bbox(), 0, [100, 100]);
    assert!(s.draw_list(&cam).is_empty());
    s.set_view(&cam, l.shape());
    assert!(s.idle(), "no source, nothing to ask");
    // A zero-sized window wants nothing.
    let src = l.indexed(1);
    s.set_source(src.clone(), sizing(&src, l.top()));
    s.set_view(&centred(l.bbox(), 0, [0, 0]), l.shape());
    // The source arrived while the 100 x 100 view was set, so jobs for it may still be running;
    // once they end, nothing more is asked for.
    assert!(s.wait_quiescent(WAIT));
    assert!(s.idle());
}

#[test]
fn swap_to_index_releases_the_preview() {
    let l = Layout::new(1 << 20);
    let cam = centred(l.bbox(), level_of(l.bbox()), [400, 400]);
    let mut s = TileScheduler::new(BUDGET / 8, BUDGET / 8, 2);
    {
        let preview = l.preview(1);
        s.set_source(preview.clone(), sizing(&preview, l.top()));
    }
    s.set_view(&cam, l.shape());
    s.set_delay(Duration::from_secs(120));
    until("a request in flight", || s.stats().in_flight > 0);
    assert!(
        Arc::strong_count(&l.skeleton) > 1,
        "the scheduler holds the preview"
    );

    // The index replaces it: the running preview queries are cancelled and let go of the skeleton.
    let done = l.indexed(2);
    s.set_source(done.clone(), sizing(&done, l.top()));
    until("the skeleton to be let go", || {
        Arc::strong_count(&l.skeleton) == 1
    });
    s.set_delay(Duration::ZERO);
    let mut got = Vec::new();
    settle(&mut s, &mut got);
    assert!(got.iter().all(|g| g.generation == 2));
}

#[test]
fn a_scene_the_cache_has_no_room_for_is_skipped_not_failed() {
    let l = Layout::new(1 << 20);
    let level = level_of(l.bbox()) - 1;
    let cam = centred(l.bbox(), level, [500, 500]);
    let mut roomy = scheduler(&l, 4, &cam);
    let mut got = Vec::new();
    settle(&mut roomy, &mut got);
    let biggest = got.iter().map(|g| g.bytes()).max().unwrap();
    drop(roomy);

    // Room for about two scenes: most of the view cannot be cached.
    let src = l.indexed(1);
    let mut s = TileScheduler::new(2 * biggest, BUDGET / 8, 2);
    s.set_source(src.clone(), sizing(&src, l.top()));
    s.set_view(&cam, l.shape());
    let mut kept = Vec::new();
    settle(&mut s, &mut kept);
    let st = s.stats();
    assert_eq!(st.failed, 0, "{st:?}");
    assert!(st.skipped > 0, "{st:?}");
    assert!(st.cache_bytes <= 2 * biggest);

    // The same view asked again changes nothing; a view that moves asks for its tiles again.
    let asked = st.requested;
    s.set_view(&cam, l.shape());
    assert!(s.idle());
    let (cx, cy) = cam.centre();
    let span = 1i128 << (i32::from(level) + 8);
    let moved = Camera::new((cx + ((span * 2) << 16), cy), cam.scale(), cam.size());
    s.set_view(&moved, l.shape());
    settle(&mut s, &mut kept);
    assert!(s.stats().requested > asked);
    assert_eq!(s.stats().failed, 0);
}

#[test]
fn a_tile_draws_at_the_minimum_budget() {
    use rectilis_viewer::budget::ViewerBudget;
    let l = Layout::new(1 << 20);
    let b = ViewerBudget::split(1 << 30).expect("1 GiB is the minimum");
    let cam = centred(l.bbox(), level_of(l.bbox()), [400, 400]);
    for src in [l.indexed(1), l.preview(1)] {
        let sz = src.sizing(l.top(), b.total).expect("a sizing");
        let mut s = TileScheduler::new(b.scenes, b.queries, 4);
        s.set_source(src.clone(), sz);
        s.set_view(&cam, l.shape());
        let mut got = Vec::new();
        settle(&mut s, &mut got);
        let st = s.stats();
        assert_eq!(
            st.failed,
            0,
            "{:?}: {st:?} {:?}",
            src.is_indexed(),
            s.last_failure()
        );
        assert!(st.completed > 0);
        assert!(
            got.iter()
                .any(|g| !g.vertices.is_empty() || !g.coverage.is_empty()),
            "a tile with something in it"
        );
        assert!(
            s.draw_list(&cam)
                .iter()
                .all(|d| matches!(d, DrawTile::Exact(_))),
            "indexed: {}",
            src.is_indexed()
        );
    }
}
