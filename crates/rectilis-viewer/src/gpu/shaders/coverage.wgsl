// SPDX-License-Identifier: MIT OR Apache-2.0
// Coverage blocks of 32 x 32 pixels, one instance each, in the order the scene lists them (the
// neutral slot, then the depth cut's, then the layers by slot). A pixel is blended at FILL_ALPHA x min(1, coverage), the
// same as `rectilis render` composites its buffers.
//
// The coverage is on the tile's pixel grid and the screen's pixels are not on it unless the camera
// happens to sit there, so a screen pixel takes the coverage of the area it spans in tile pixels,
// each tile pixel weighted by how much of that area it holds (a box filter). That is what render
// does by adding exact areas to the pixels of the picture; sampling the nearest tile pixel
// instead moves fine structure by up to half a pixel and loses the blend where two layers share a
// pixel. The area reaches into the neighbouring blocks (and the pixel of margin a tile keeps past
// its edge, so into the neighbouring tile), which is why each block names its neighbours.

// Per block: a header of 16 words (slot, bx + 1, by + 1, a spare word, the positions of the 3 x 3
// blocks around it row by row from below, left to right, then three spare), then 256 words
// holding the 1,024 coverage bytes, four to a word, the lowest byte first.
const BLOCK_WORDS: u32 = 272u;
const HEADER_WORDS: u32 = 16u;
const NEUTRAL_SLOT: u32 = 0xffffffffu;
// A placement the reader's own depth closed; it carries no layer either, but takes its own colour
// (ADR 0003). Must agree with `DEPTH_SLOT` in `renderer.rs`.
const DEPTH_SLOT: u32 = 0xfffffffeu;
const ABSENT: u32 = 0xffffffffu;

@group(1) @binding(0) var<storage, read> blocks: array<u32>;

struct Out {
    @builtin(position) clip: vec4<f32>,
    @location(0) tile_px: vec2<f32>,
    @location(1) @interpolate(flat) block: u32,
}

@vertex
fn vs_main(@builtin(vertex_index) vi: u32, @builtin(instance_index) ii: u32) -> Out {
    var corner = array<vec2<f32>, 6>(
        vec2(0.0, 0.0), vec2(1.0, 0.0), vec2(0.0, 1.0),
        vec2(0.0, 1.0), vec2(1.0, 0.0), vec2(1.0, 1.0),
    );
    let base = ii * BLOCK_WORDS;
    let bx = i32(blocks[base + 1u]) - 1;
    let by = i32(blocks[base + 2u]) - 1;
    var o: Out;
    o.block = ii;
    let origin = vec2<f32>(f32(bx), f32(by)) * 32.0;
    let p = origin + corner[vi] * 32.0;
    o.clip = to_clip(p);
    o.tile_px = p;
    return o;
}

// The coverage, 0 to 1, of the pixel `(x, y)` counted from the corner of block `base`, which
// may be one pixel outside it (in the block next to it).
fn pixel(base: u32, x: i32, y: i32) -> f32 {
    let nx = select(select(1, 0, x < 0), 2, x > 31);
    let ny = select(select(1, 0, y < 0), 2, y > 31);
    let next = blocks[base + 4u + u32(ny * 3 + nx)];
    if next == ABSENT {
        return 0.0;
    }
    let lx = u32(select(select(x, x + 32, x < 0), x - 32, x > 31));
    let ly = u32(select(select(y, y + 32, y < 0), y - 32, y > 31));
    let idx = ly * 32u + lx;
    let word = blocks[next * BLOCK_WORDS + HEADER_WORDS + idx / 4u];
    return f32((word >> ((idx % 4u) * 8u)) & 0xffu) / 255.0;
}

@fragment
fn fs_main(i: Out) -> @location(0) vec4<f32> {
    // How many tile pixels one screen pixel spans along each axis: 1 when the camera is at the
    // tile's level, up to 2 between levels, less for a coarser tile drawn as a stand-in, and more
    // for a finer one (a cached child drawn for its parent's area). A block and its neighbours
    // hold one pixel past an edge, which serves a span of 2; a stand-in finer than that is
    // clamped to it, so its pixels at a block or tile edge are slightly off. It is transient.
    let span = clamp(abs(2.0 / (tile.scale * tile.view)), vec2<f32>(1e-3), vec2<f32>(2.0));
    let base = i.block * BLOCK_WORDS;
    let slot = blocks[base];
    let origin = vec2<f32>(f32(blocks[base + 1u]) - 1.0, f32(blocks[base + 2u]) - 1.0) * 32.0;
    var colour = slot_colour(slot);
    var row = slot_row(slot);
    if slot == NEUTRAL_SLOT {
        colour = neutral_colour();
        row = tile.colour_base + tile.colour_count;
    } else if slot == DEPTH_SLOT {
        colour = depth_colour();
        row = tile.colour_base + tile.colour_count + 1u;
    }
    // A layer's stipple holds for its summaries as for its polygons, as it does in render.
    if stippled_out(row, i.clip) {
        discard;
    }
    // The area of this screen pixel, in pixels from the block's corner.
    let lo = i.tile_px - origin - span * 0.5;
    let hi = lo + span;
    let first = vec2<i32>(floor(lo));
    let last = vec2<i32>(ceil(hi));
    var sum = 0.0;
    for (var y = first.y; y < last.y; y++) {
        let wy = min(hi.y, f32(y) + 1.0) - max(lo.y, f32(y));
        for (var x = first.x; x < last.x; x++) {
            let wx = min(hi.x, f32(x) + 1.0) - max(lo.x, f32(x));
            if wx > 0.0 && wy > 0.0 {
                sum += wx * wy * pixel(base, clamp(x, -1, 32), clamp(y, -1, 32));
            }
        }
    }
    let c = sum / (span.x * span.y);
    let a = FILL_ALPHA * min(1.0, c) * colour.a;
    if a <= 0.0 || outside_clip(i.clip) {
        discard;
    }
    return vec4<f32>(colour.rgb, a);
}
