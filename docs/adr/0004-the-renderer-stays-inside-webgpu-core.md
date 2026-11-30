---
status: accepted
date: 2026-11-01
---

# The renderer asks for nothing outside WebGPU core

A client-side WASM mode is a deployment target, so the renderer has to run on WebGPU as a browser
implements it. Native `wgpu` offers more than that: `MULTI_DRAW_INDIRECT` would collapse the
per-tile draw calls into one, `BINDING_ARRAY` would bind every coverage texture at once,
`PUSH_CONSTANTS` would carry a tile's affine map without a buffer write, `TIMESTAMP_QUERY` would
time a pass on the device. Each would make some pass faster and none of them exists in a browser.

The renderer therefore requests no feature and no raised limit. Every device is asked for with
`DeviceDescriptor::default()`, which is `Features::empty()` and `Limits::default()` - the set
`wgpu` documents as "guaranteed to be supported by WebGPU". Where the code needs to know a limit it
reads the device's own value instead of assuming one, as `gpu/target.rs` does for
`max_texture_dimension_2d`; where a constant has to stay under a limit, the limit is named beside
it, as `scene.rs` does for its 65 texture layers against the guaranteed 256.

This is written down because the breakage is silent. One added `required_features` line compiles,
passes every test on a desktop machine and passes the Linux gate too - software Vulkan supports
more than a browser does - and fails only when the WASM build is first attempted, by which time the
pass has been built around the feature. Nothing in the type system says "core only".

## Considered options

- **Decide it when the WASM build is attempted.** Rejected: that is the silent-breakage case
  itself. The cost is never the feature, it is the pass written around it.
- **Two renderers, one core and one native.** Rejected: two pipelines to keep correct for one
  product, and the measured bottleneck is the query rather than the draw.
- **A native-only fast path with a core fallback.** Not taken now and not ruled out, on one
  condition: the fallback must be what the tests run, so the core path cannot rot unseen.
- **A grep over the source for a feature request.** Not taken. It would read as the cheaper check
  and it is the weaker one: it sees the spelling `Features::` and not a feature arrived at any
  other way, and it has to be kept in step with however the request happens to be written. The
  run-time check below asks the question of the thing that actually runs.

## Consequences

- `InstanceFlags::STRICT_WEBGPU_COMPLIANCE` enforces this rather than asserting it. With the flag
  set, `wgpu` masks the adapter's features to the WebGPU set and zeroes the native-only limits, so
  a request for a native-only feature fails at device creation instead of succeeding quietly. It
  also hides an adapter that is not WebGPU compliant, which is why the stage that uses it is macOS
  only: the Linux gate's software driver answers for itself, not for a browser.
- The flag is set by `WGPU_STRICT_WEBGPU_COMPLIANCE=1` and nothing else, so it is a variable and
  not a second code path. `eframe` reads that variable already
  (`InstanceFlags::from_build_config().with_env()`), and its own device asks for
  `Features::empty()` with `Limits::default()`, so the window itself needed nothing added.
  `gpu::test_device` and `bench::headless_state` build their own instances, where
  `InstanceDescriptor::new_without_display_handle` leaves the flags at `from_build_config`, which
  does not read the environment; both now ask for `from_env_or_default` instead, which is the whole
  code change this decision needed. `scripts/check.sh` runs the viewer's whole suite under the
  flag, rather than its GPU tests alone, because the point is to cover every path that builds a
  device.
- GPU-side timing is not available, so the benchmark's timings stay on the CPU side.
- Adopting a native-only feature is a decision to revisit here, not a local change.
