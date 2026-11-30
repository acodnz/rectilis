// SPDX-License-Identifier: MIT OR Apache-2.0
// The instanced runs of a tile, shared by the fill shader (which draws a run's first copy once per
// copy) and the outline shader (which draws the first copy's outline once per copy). The renderer
// prepends this file after `common.wgsl`.

// Where a run's copies are, in eighths of a tile pixel from its first copy (`RunOffsets` in
// scene.rs): copy k of a grid is at (k / rows) * col + (k % rows) * row; a list's copy k is
// offsets[list + k].
struct Run {
    col: vec2<i32>,
    row: vec2<i32>,
    rows: u32,
    list: u32,
    spare0: u32,
    spare1: u32,
}

const NO_LIST: u32 = 0xffffffffu;

@group(1) @binding(0) var<storage, read> runs: array<Run>;
@group(1) @binding(1) var<storage, read> offsets: array<vec2<i32>>;

// The outline edges of the runs' first copies (`RunFrameEdge` in scene.rs).
struct RunFrameEdge {
    a: vec2<f32>,
    b: vec2<f32>,
    slot: u32,
    run: u32,
}

@group(1) @binding(2) var<storage, read> run_frames: array<RunFrameEdge>;

// Where copy `k` of run `run` is from the run's first copy, in tile pixels: a whole number of
// eighths.
fn run_offset(run: u32, k: u32) -> vec2<f32> {
    let r = runs[run];
    var off: vec2<i32>;
    if r.list == NO_LIST {
        off = i32(k / r.rows) * r.col + i32(k % r.rows) * r.row;
    } else {
        off = offsets[r.list + k];
    }
    return vec2<f32>(off) * 0.125;
}
