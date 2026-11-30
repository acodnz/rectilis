// SPDX-License-Identifier: MIT OR Apache-2.0
// Lines one pixel wide: a tile's outlines of placements that were not opened, and the overlay
// (already in clip space, with its own colour). An outline is drawn in the depth cut's colour or
// the neutral one, which `depth_cut` on each end of the segment says; both ends carry the same
// value, so the flat interpolation loses nothing.

struct TileLine {
    @builtin(position) clip: vec4<f32>,
    @location(0) @interpolate(flat) depth_cut: f32,
}

@vertex
fn vs_tile(@location(0) pos: vec2<f32>, @location(1) depth_cut: f32) -> TileLine {
    var o: TileLine;
    o.clip = to_clip(pos);
    o.depth_cut = depth_cut;
    return o;
}

@fragment
fn fs_tile(i: TileLine) -> @location(0) vec4<f32> {
    if outside_clip(i.clip) {
        discard;
    }
    var colour = neutral_colour();
    if i.depth_cut > 0.5 {
        colour = depth_colour();
    }
    return vec4<f32>(colour.rgb, 1.0);
}

// The outline of a polygon of an outlined layer: one edge an instance, by the core's rules
// (`rectilis_index::style`), which `rectilis render` draws by too. Each end is placed on an eighth
// of a target pixel (`frame_end`). The edge is drawn as a band the outline's width across,
// centred on it and run on by half the width at each end (`frame_pixels`, `slanted_band`), so two
// edges meet at a square corner, in the outline's colour at full strength. The width is in target
// pixels whatever the tile's scale. A horizontal or vertical edge covers whole pixels, its band's
// bounds rounded as `frame_pixels` rounds them, so every sample of a pixel is in or out. A line
// style leaves out the pixels whose step of its pattern is not set (`dash_drawn`): the step is
// the pixel centre's distance along the edge's axis, pointing right or down, from the target's
// top left. A slot with no outline, or hidden, draws nothing, and neither does a polygon whose box
// is under `OUTLINE_MIN` target pixels on its longer side (`outline_shown`). `vs_run_frame` draws
// the outline of an instanced run's first copy once per copy, moved by the copy's offset
// (`runs.wgsl`). The constants are the core's, written in by the renderer.
const FRAME_BIAS: f32 = {{FRAME_BIAS}};
const FRAME_STEP: f32 = {{FRAME_STEP}};
// `rectilis_index::style::OUTLINE_MIN_PX` less its slack.
const OUTLINE_MIN: f32 = {{OUTLINE_MIN}};

// `rectilis_index::style::frame_end`.
fn frame_end(v: f32) -> f32 {
    return floor(v * FRAME_STEP + 0.5) / FRAME_STEP;
}

fn frame_snap(v: f32) -> f32 {
    return floor(v + 0.5 + FRAME_BIAS);
}

// `rectilis_index::style::dash_axis`.
fn dash_axis(d: vec2<f32>) -> vec2<f32> {
    let u = normalize(d);
    if u.x < 0.0 || (u.x == 0.0 && u.y < 0.0) {
        return -u;
    }
    return u;
}

struct FrameOut {
    @builtin(position) clip: vec4<f32>,
    @location(0) @interpolate(flat) colour: vec4<f32>,
    @location(1) @interpolate(flat) axis: vec2<f32>,
    // The line style: its length and its pattern.
    @location(2) @interpolate(flat) line: vec2<u32>,
}

fn clip_to_px(c: vec4<f32>) -> vec2<f32> {
    return vec2<f32>((c.x * 0.5 + 0.5) * tile.view.x, (0.5 - c.y * 0.5) * tile.view.y);
}

// Corner `vi` (0 to 5) of the band of the outline of `slot` along the edge from `a` to `b`, in
// tile pixels.
fn frame_corner(vi: u32, a: vec2<f32>, b: vec2<f32>, slot: u32) -> FrameOut {
    var o = no_frame();
    let row = slot_row(slot);
    let word = looks[row * 4u + 1u];
    let width = f32(word >> 24u);
    let ua = clip_to_px(to_clip(a));
    let ub = clip_to_px(to_clip(b));
    let pa = vec2<f32>(frame_end(ua.x), frame_end(ua.y));
    let pb = vec2<f32>(frame_end(ub.x), frame_end(ub.y));
    let d = pb - pa;
    let len = length(d);
    if width == 0.0 || colours[row].a == 0.0 || len == 0.0 {
        return o;
    }
    var corner: array<vec2<f32>, 6>;
    if pa.x == pb.x || pa.y == pb.y {
        let half = width * 0.5;
        let lo = vec2<f32>(frame_snap(min(pa.x, pb.x) - half), frame_snap(min(pa.y, pb.y) - half));
        let hi = vec2<f32>(frame_snap(max(pa.x, pb.x) + half), frame_snap(max(pa.y, pb.y) + half));
        corner = array<vec2<f32>, 6>(
            lo, vec2<f32>(hi.x, lo.y), vec2<f32>(lo.x, hi.y),
            vec2<f32>(lo.x, hi.y), vec2<f32>(hi.x, lo.y), hi,
        );
    } else {
        let t = d / len * width * 0.5;
        let n = vec2<f32>(-t.y, t.x);
        corner = array<vec2<f32>, 6>(
            pa - t - n, pb + t - n, pa - t + n,
            pa - t + n, pb + t - n, pb + t + n,
        );
    }
    let p = corner[vi];
    o.clip = vec4<f32>(p.x / tile.view.x * 2.0 - 1.0, 1.0 - p.y / tile.view.y * 2.0, 0.0, 1.0);
    o.colour = vec4<f32>(
        f32(word & 0xffu) / 255.0,
        f32((word >> 8u) & 0xffu) / 255.0,
        f32((word >> 16u) & 0xffu) / 255.0,
        1.0,
    );
    o.axis = dash_axis(d);
    o.line = vec2<u32>(max(looks[row * 4u + 2u], 1u), looks[row * 4u + 3u]);
    return o;
}

// Nothing drawn: a vertex outside the target.
fn no_frame() -> FrameOut {
    var o: FrameOut;
    o.clip = vec4<f32>(2.0, 2.0, 0.0, 1.0);
    o.colour = vec4<f32>(0.0);
    o.axis = vec2<f32>(1.0, 0.0);
    o.line = vec2<u32>(1u, 1u);
    return o;
}

// One edge an instance; `size` is the longer side of its polygon's box in tile pixels.
@vertex
fn vs_frame(
    @builtin(vertex_index) vi: u32,
    @location(0) a: vec2<f32>,
    @location(1) b: vec2<f32>,
    @location(2) slot: u32,
    @location(3) size: f32,
) -> FrameOut {
    // A tile pixel in target pixels: the clip scale is twice that over the target's width.
    if size * tile.scale.x * tile.view.x * 0.5 < OUTLINE_MIN {
        return no_frame();
    }
    return frame_corner(vi, a, b, slot);
}

// Six vertices an edge of `run_frames`, one instance a copy; the renderer draws a run's edges only
// when its copies are large enough on screen.
@vertex
fn vs_run_frame(
    @builtin(vertex_index) vi: u32,
    @builtin(instance_index) k: u32,
) -> FrameOut {
    let e = run_frames[vi / 6u];
    let off = run_offset(e.run, k);
    return frame_corner(vi % 6u, e.a + off, e.b + off, e.slot);
}

@fragment
fn fs_frame(i: FrameOut) -> @location(0) vec4<f32> {
    if outside_clip(i.clip) {
        discard;
    }
    // `rectilis_index::style::dash_drawn`: the step of the pattern under the pixel's centre.
    let steps = i32(i.line.x);
    let step = i32(floor(dot(i.clip.xy, i.axis)));
    let at = u32(((step % steps) + steps) % steps);
    if ((i.line.y >> at) & 1u) == 0u {
        discard;
    }
    return i.colour;
}

struct OverlayOut {
    @builtin(position) clip: vec4<f32>,
    @location(0) colour: vec4<f32>,
}

@vertex
fn vs_overlay(@location(0) clip: vec2<f32>, @location(1) colour: vec4<f32>) -> OverlayOut {
    var o: OverlayOut;
    o.clip = vec4<f32>(clip, 0.0, 1.0);
    o.colour = colour;
    return o;
}

@fragment
fn fs_overlay(i: OverlayOut) -> @location(0) vec4<f32> {
    return i.colour;
}
