// SPDX-License-Identifier: MIT OR Apache-2.0
// Shared by the fill, coverage and tile-line shaders. The renderer prepends this file.

// One tile of the frame: where its pixels land (an affine map from tile pixels, y up, to clip
// space) and where its colours start in the frame's colour table. A tile's table holds one entry
// per layer slot, then the neutral colour and then the depth cut's; `rgb` is the colour and `a`
// is 1 for a visible layer and 0 for a hidden one.
struct Tile {
    // The target pixels the tile owns and may draw in: left, top, right and bottom, worked out
    // on the CPU as whole pixels (see `tile_pixels`). A pixel is the tile's when its centre is
    // inside; the scissor rectangle alone is not exact on every driver with multisampling. A
    // scene is cut a pixel wider than its tile so that edges stay smooth, and the margin falls
    // in the neighbour's pixels, which this test leaves to the neighbour.
    clip: vec4<f32>,
    scale: vec2<f32>,
    offset: vec2<f32>,
    colour_base: u32,
    colour_count: u32,
    // The target's size in pixels.
    view: vec2<f32>,
}

@group(0) @binding(0) var<uniform> tile: Tile;
@group(0) @binding(1) var<storage, read> colours: array<vec4<f32>>;
// The look of each row of `colours`, four words a row at the same index: where the row's stipple
// starts in this buffer (0 for a solid fill); its outline as red, green and blue in the low three
// bytes and the width in pixels in the top one (0 for none); and its outline's line style, its
// length in pixels and then its pattern, bit i for step i. A stipple is its width, its height,
// then one word a row, top row first, bit x for column x; it is laid from the target's top left
// pixel, as `rectilis render` lays it from the picture's.
@group(0) @binding(2) var<storage, read> looks: array<u32>;

const FILL_ALPHA: f32 = {{FILL_ALPHA}};

fn to_clip(p: vec2<f32>) -> vec4<f32> {
    return vec4<f32>(p * tile.scale + tile.offset, 0.0, 1.0);
}

// The row of the colour table a layer slot is read from.
fn slot_row(slot: u32) -> u32 {
    let last = tile.colour_count - 1u;
    return tile.colour_base + min(slot, last);
}

fn slot_colour(slot: u32) -> vec4<f32> {
    return colours[slot_row(slot)];
}

// Whether the row's stipple leaves the target pixel under `frag` (a fragment position) unfilled.
fn stippled_out(row: u32, frag: vec4<f32>) -> bool {
    let at = looks[row * 4u];
    if at == 0u {
        return false;
    }
    let w = looks[at];
    let h = looks[at + 1u];
    let x = u32(max(frag.x, 0.0)) % w;
    let y = u32(max(frag.y, 0.0)) % h;
    return ((looks[at + 2u + y] >> x) & 1u) == 0u;
}

fn neutral_colour() -> vec4<f32> {
    return colours[tile.colour_base + tile.colour_count];
}

// The colour of a placement the reader's own depth closed, the row after the neutral one.
fn depth_colour() -> vec4<f32> {
    return colours[tile.colour_base + tile.colour_count + 1u];
}

fn outside_clip(frag: vec4<f32>) -> bool {
    return frag.x < tile.clip.x || frag.y < tile.clip.y || frag.x >= tile.clip.z || frag.y >= tile.clip.w;
}
