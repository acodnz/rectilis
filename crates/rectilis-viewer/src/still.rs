// SPDX-License-Identifier: MIT OR Apache-2.0
//! A still picture of a view: every tile built at its exact level, one after another, and drawn
//! with the renderer the window uses, so the picture is what the window shows once it has
//! settled. Nothing here is cancelled or scheduled; it is for the golden images (Task 14), the
//! benchmark and the tests.
use std::sync::Arc;

use rectilis_index::model::CancelFlag;
use rectilis_index::query::QueryEvent;

use crate::camera::Camera;
use crate::gpu::offscreen::render_settled;
use crate::gpu::{ErrorSink, LayoutRenderer, Overlay, StyleSheet, TARGET_FORMAT, TileDraw};
use crate::scene::{SceneBuilder, SlotTable, TileScene};
use crate::scheduler::{QueryShape, ViewFilter, tile_query, tile_shape};
use crate::source::{DataSource, KEEP_REPETITIONS};
use crate::style::LayerStyles;
use crate::tilekey::{TileKey, level_for_scale, tiles_covering};
use crate::ui::measure::text_level;

/// The memory the queries of a still are sized for (the options of a query depend on it).
const STILL_BUDGET: u64 = 4 << 30;

/// The most tiles a still is built from.
const MAX_TILES: u128 = 1 << 14;

/// The RGBA8 picture of `cam`'s view of `source`, `cam.size()` pixels, rows top to bottom. Layers
/// are coloured by `styles`, which is indexed by the position in `source.layers()`; the picture
/// is opaque, `background` where nothing is drawn. A view of size 0 x 0 gives no bytes.
///
/// Every tile is built to its end at the level the camera's scale calls for, so the picture
/// does not depend on timing. It is drawn over as many frames as the scenes need to land within
/// the renderer's per-frame upload allowance, at most one a tile
/// ([`render_settled`]), so a view whose scenes come to
/// more than one frame's allowance is still drawn whole.
///
/// All the view's scenes are held on the CPU and then on a renderer with no GPU limit at once,
/// not in batches: a view of up to 16,384 tiles (`MAX_TILES`) can take as much as those tiles'
/// scenes come to (Task 0 measured a worst tile of 51 MiB). That is fine for the golden images,
/// the
/// benchmark and tests, which look at views of a few dozen tiles; a caller with a huge view should
/// draw it in pieces. An error from the query, or one the device reported while drawing,
/// is returned as the message.
///
/// This installs a new [`ErrorSink`] on `device`, replacing its error handler and device-lost
/// callback. On a device that already has a sink (the window's) use [`render_still_with`].
pub fn render_still_standalone(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    source: &DataSource,
    shape: &QueryShape,
    cam: &Camera,
    styles: &LayerStyles,
    background: [u8; 3],
) -> Result<Vec<u8>, String> {
    let sink = ErrorSink::install(device);
    render_still_with(device, queue, &sink, source, shape, cam, styles, background)
}

/// [`render_still_standalone`] reporting to `sink`, the one installed on `device` for all its renderers.
#[allow(clippy::too_many_arguments)]
pub fn render_still_with(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    sink: &ErrorSink,
    source: &DataSource,
    shape: &QueryShape,
    cam: &Camera,
    styles: &LayerStyles,
    background: [u8; 3],
) -> Result<Vec<u8>, String> {
    render_still_keeping(
        device,
        queue,
        sink,
        source,
        shape,
        cam,
        styles,
        background,
        KEEP_REPETITIONS,
    )
}

/// [`render_still_with`] with the queries' `keep_repetitions` set to `keep` instead of the
/// viewer's [`KEEP_REPETITIONS`]; 0 draws every copy one by one. For the tests that compare the
/// two.
#[allow(clippy::too_many_arguments)]
pub fn render_still_keeping(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    sink: &ErrorSink,
    source: &DataSource,
    shape: &QueryShape,
    cam: &Camera,
    styles: &LayerStyles,
    background: [u8; 3],
    keep: u64,
) -> Result<Vec<u8>, String> {
    let size = cam.size();
    if size[0] == 0 || size[1] == 0 {
        return Ok(Vec::new());
    }
    draw_still(
        device,
        queue,
        sink,
        source,
        &[*shape],
        &ViewFilter::default(),
        cam,
        styles,
        background,
        keep,
    )
}

/// The still of a view that leaves cells out and may look into a placement: every shape of
/// `shapes` (one, or the two passes of `rectilis_index::query::view_passes`) drawn in order with
/// what `filter` leaves out, a dimmed pass's tiles dimmed. Each shape's `filter` is `filter.id`.
/// What the window draws for that view once it has settled, and what `rectilis render --view`
/// draws for the view document.
#[allow(clippy::too_many_arguments)]
pub fn render_view_still(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    sink: &ErrorSink,
    source: &DataSource,
    shapes: &[QueryShape],
    filter: &ViewFilter,
    cam: &Camera,
    styles: &LayerStyles,
    background: [u8; 3],
) -> Result<Vec<u8>, String> {
    draw_still(
        device,
        queue,
        sink,
        source,
        shapes,
        filter,
        cam,
        styles,
        background,
        KEEP_REPETITIONS,
    )
}

#[allow(clippy::too_many_arguments)]
fn draw_still(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    sink: &ErrorSink,
    source: &DataSource,
    shapes: &[QueryShape],
    filter: &ViewFilter,
    cam: &Camera,
    styles: &LayerStyles,
    background: [u8; 3],
    keep: u64,
) -> Result<Vec<u8>, String> {
    let size = cam.size();
    if size[0] == 0 || size[1] == 0 {
        return Ok(Vec::new());
    }
    let layers = Arc::new(source.layers());
    let generation = source.generation();
    // The polygons of an outlined layer keep their edges for the outline, and the scenes take in
    // as far as the widest outline reaches.
    let framed: Vec<u32> = styles
        .iter()
        .map(|s| if s.frame.is_some() { s.width.max(1) } else { 0 })
        .collect();
    let mut tiles: Vec<TileDraw> = Vec::new();
    for shape in shapes {
        let dimmed = shape.pass.is_some_and(|p| p.dimmed);
        tiles.extend(
            scenes_of(source, shape, filter, cam, keep, framed.clone())?
                .into_iter()
                .map(|s| TileDraw::new(s).dimmed(dimmed)),
        );
    }
    let mut renderer = LayoutRenderer::with_sink(device, u64::MAX, TARGET_FORMAT, 1, sink.clone());
    let list = layers.clone();
    let layers_of = move |g: u64| (g == generation).then(|| list.clone());
    let sheet = StyleSheet {
        styles,
        current: layers.as_slice(),
        layers_of: &layers_of,
    };
    render_settled(
        &mut renderer,
        device,
        queue,
        cam,
        &tiles,
        &sheet,
        background,
        &Overlay::default(),
    )
}

/// The scenes of every tile `cam` shows, each built to its end at the level the camera's scale
/// calls for: what [`render_still_with`] draws. Their `stats` count what the queries returned.
pub fn still_scenes(
    source: &DataSource,
    shape: &QueryShape,
    cam: &Camera,
) -> Result<Vec<Arc<TileScene>>, String> {
    still_scenes_keeping(source, shape, cam, KEEP_REPETITIONS)
}

/// [`still_scenes`] with the queries' `keep_repetitions` set to `keep`.
pub fn still_scenes_keeping(
    source: &DataSource,
    shape: &QueryShape,
    cam: &Camera,
    keep: u64,
) -> Result<Vec<Arc<TileScene>>, String> {
    scenes_of(source, shape, &ViewFilter::default(), cam, keep, Vec::new())
}

/// The scenes of `shape` with what `filter` leaves out, the polygons of each slot `framed` gives
/// an outline width keeping their edges for the outline.
fn scenes_of(
    source: &DataSource,
    shape: &QueryShape,
    filter: &ViewFilter,
    cam: &Camera,
    keep: u64,
    framed: Vec<u32>,
) -> Result<Vec<Arc<TileScene>>, String> {
    let level = level_for_scale(cam.scale());
    let range = tiles_covering(cam.visible(), level);
    if range.count_tiles() > MAX_TILES {
        return Err(format!(
            "the view needs {} tiles; a still is built from at most {MAX_TILES}",
            range.count_tiles()
        ));
    }
    let slots = SlotTable::new(source.layers()).with_frames(framed);
    let mut sizing = source
        .sizing(shape.top, STILL_BUDGET)
        .map_err(|e| e.to_string())?;
    sizing.options.keep_repetitions = keep;
    let generation = source.generation();
    range
        .into_iter()
        .map(|key| {
            build_tile(
                source,
                shape,
                filter,
                &sizing.options,
                &slots,
                generation,
                key,
            )
            .map(Arc::new)
        })
        .collect()
}

fn build_tile(
    source: &DataSource,
    shape: &QueryShape,
    filter: &ViewFilter,
    options: &rectilis_index::query::QueryOptions,
    slots: &SlotTable,
    generation: u64,
    key: TileKey,
) -> Result<TileScene, String> {
    let charge = |_: u64| true;
    let mut builder = SceneBuilder::new(key, generation, slots, &charge);
    // As the window asks: texts only for tiles at the text level or finer.
    let shape = tile_shape(*shape, key, text_level(source.meters_per_dbu()));
    let Some(q) = tile_query(shape, key, slots.reach()) else {
        // A tile wholly outside the coordinate range holds nothing.
        return Ok(builder.finish());
    };
    let mut sink = |e: QueryEvent| builder.event(&e);
    // As a tile job does: what the filter leaves out, when the shape names it.
    let (hidden, context) = filter.of_shape(&shape);
    let stats = source
        .query_in(&q, options, &CancelFlag::new(), hidden, context, &mut sink)
        .map_err(|e| e.to_string())?;
    if stats.stats.cancelled {
        return Err(format!("the query of tile {key:?} was cancelled"));
    }
    builder.set_deps(stats.deps);
    let scene = builder.finish();
    if scene.over_budget {
        return Err(format!("tile {key:?} was refused its memory"));
    }
    Ok(scene)
}
