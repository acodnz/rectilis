// SPDX-License-Identifier: MIT OR Apache-2.0
//! Drawing tile scenes with wgpu: the viewer's own multisampled target, the pipelines that fill it
//! and the renderer that owns both, on screen (inside an egui paint callback) or headless
//! (`render_still`). Shaders are in `shaders/`; all blending is on `Rgba8Unorm` bytes.
use std::future::Future;
use std::pin::pin;
use std::sync::Arc;
use std::task::{Context, Poll, Wake, Waker};
use std::thread::{self, Thread};

pub mod offscreen;
mod renderer;
mod sink;
mod target;

pub use renderer::{
    FrameStats, LayoutRenderer, Overlay, OverlayBox, OverlayFill, OverlayLine, OverlayOutline,
    StyleSheet, TileDraw,
};
pub use renderer::{UPLOAD_BYTES_PER_FRAME, scene_gpu_size, scene_limit, tile_pixels};
pub use sink::{DEVICE_LOST, ErrorSink};
pub use target::{ViewTarget, target_bytes};

/// What the tiles are drawn into. Not sRGB: egui's surface is not either (confirmed in Task 0),
/// so the bytes on screen are the bytes drawn here.
pub const TARGET_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;

/// Samples per pixel of the viewer's own target. egui's pass needs none (I8).
pub const SAMPLE_COUNT: u32 = 4;

struct ThreadWaker(Thread);

impl Wake for ThreadWaker {
    fn wake(self: Arc<Self>) {
        self.0.unpark();
    }
}

/// Runs a future to its end on this thread. wgpu's adapter and device requests are ready at once
/// on native targets, so this does not wait long.
pub(crate) fn block_on<F: Future>(future: F) -> F::Output {
    let mut future = pin!(future);
    let waker = Waker::from(Arc::new(ThreadWaker(thread::current())));
    let mut cx = Context::from_waker(&waker);
    loop {
        match future.as_mut().poll(&mut cx) {
            Poll::Ready(v) => return v,
            Poll::Pending => thread::park(),
        }
    }
}

/// Polls a future once; `None` if it is not ready. wgpu's error-scope futures are ready when the
/// scope is popped on native targets.
pub(crate) fn poll_once<F: Future>(future: F) -> Option<F::Output> {
    let mut future = pin!(future);
    let mut cx = Context::from_waker(Waker::noop());
    match future.as_mut().poll(&mut cx) {
        Poll::Ready(v) => Some(v),
        Poll::Pending => None,
    }
}

/// A device and queue for tests and headless drawing, or `None` when there is no adapter. The
/// backends are those of `WGPU_BACKEND` (`vulkan`, `metal`, ...), or all of them.
///
/// The instance flags come from the environment, which is how `WGPU_STRICT_WEBGPU_COMPLIANCE=1`
/// reaches these tests: with it set, `wgpu` masks the adapter's features to the WebGPU set and
/// zeroes the native-only limits, so a request for anything outside WebGPU core fails here instead
/// of succeeding on a desktop and failing in a browser (ADR 0004). `eframe`'s own instance already
/// reads the same variable, so the window needs nothing added for it; `bench::headless_state`
/// builds its own and takes the same line.
pub fn test_device() -> Option<(wgpu::Device, wgpu::Queue)> {
    let backends = wgpu::Backends::from_env().unwrap_or_else(wgpu::Backends::all);
    let instance = wgpu::Instance::new(wgpu::InstanceDescriptor {
        backends,
        flags: wgpu::InstanceFlags::from_env_or_default(),
        ..wgpu::InstanceDescriptor::new_without_display_handle()
    });
    let adapter = block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
        power_preference: wgpu::PowerPreference::HighPerformance,
        ..Default::default()
    }))
    .ok()?;
    block_on(adapter.request_device(&wgpu::DeviceDescriptor {
        label: Some("rectilis"),
        ..Default::default()
    }))
    .ok()
}
