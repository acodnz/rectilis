// SPDX-License-Identifier: MIT OR Apache-2.0
// Copies the resolved target into whatever pass it is drawn in, texel for texel: no filtering, so
// the bytes on screen are the bytes `render_still` returns.

@group(0) @binding(0) var resolved: texture_2d<f32>;

struct Out {
    @builtin(position) clip: vec4<f32>,
    @location(0) uv: vec2<f32>,
}

@vertex
fn vs_main(@builtin(vertex_index) vi: u32) -> Out {
    var corner = array<vec2<f32>, 6>(
        vec2(0.0, 0.0), vec2(1.0, 0.0), vec2(0.0, 1.0),
        vec2(0.0, 1.0), vec2(1.0, 0.0), vec2(1.0, 1.0),
    );
    let c = corner[vi];
    var o: Out;
    o.clip = vec4<f32>(c.x * 2.0 - 1.0, 1.0 - c.y * 2.0, 0.0, 1.0);
    o.uv = c;
    return o;
}

@fragment
fn fs_main(i: Out) -> @location(0) vec4<f32> {
    let dims = vec2<f32>(textureDimensions(resolved));
    let texel = vec2<i32>(clamp(floor(i.uv * dims), vec2<f32>(0.0), dims - vec2<f32>(1.0)));
    return textureLoad(resolved, texel, 0);
}
