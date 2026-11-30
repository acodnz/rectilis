// SPDX-License-Identifier: MIT OR Apache-2.0
// Triangles in index order. The colour comes from the layer slot's entry in the colour table and
// the alpha from the vertex; a pixel the slot's stipple leaves out is not drawn. `vs_instanced`
// draws the first copy of a repeated shape once per copy of its run, moved by the copy's offset
// (`runs.wgsl`).

struct In {
    @location(0) pos: vec2<f32>,
    @location(1) slot: u32,
    @location(2) alpha: f32,
}

struct Out {
    @builtin(position) clip: vec4<f32>,
    @location(0) @interpolate(flat) colour: vec4<f32>,
    @location(1) @interpolate(flat) alpha: f32,
    @location(2) @interpolate(flat) row: u32,
}

@vertex
fn vs_main(v: In) -> Out {
    var o: Out;
    o.clip = to_clip(v.pos);
    o.colour = slot_colour(v.slot);
    o.alpha = v.alpha;
    o.row = slot_row(v.slot);
    return o;
}

struct InstanceIn {
    @location(0) pos: vec2<f32>,
    @location(1) slot: u32,
    @location(2) run: u32,
}

@vertex
fn vs_instanced(v: InstanceIn, @builtin(instance_index) k: u32) -> Out {
    // Both are whole eighths well inside 2^24, so the sum is the copy's own vertex exactly.
    var o: Out;
    o.clip = to_clip(v.pos + run_offset(v.run, k));
    o.colour = slot_colour(v.slot);
    o.alpha = FILL_ALPHA;
    o.row = slot_row(v.slot);
    return o;
}

@fragment
fn fs_main(i: Out) -> @location(0) vec4<f32> {
    let a = i.alpha * i.colour.a;
    if a <= 0.0 || outside_clip(i.clip) || stippled_out(i.row, i.clip) {
        discard;
    }
    return vec4<f32>(i.colour.rgb, a);
}
