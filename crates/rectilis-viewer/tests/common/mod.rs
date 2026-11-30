// SPDX-License-Identifier: MIT OR Apache-2.0
//! Shared by the GPU test binaries. With no adapter the tests skip, unless `RECTILIS_REQUIRE_GPU=1`,
//! which makes a missing adapter a failure (the local gates set it).
//!
//! The tests of one binary share one device and take turns on it: Mesa's software Vulkan driver
//! crashes when several devices draw at once, and the tests count uploads and collect device
//! errors, which they could not do if they drew at the same time. The device has one
//! [`ErrorSink`], installed here once; every renderer a test makes on it must be made with
//! `LayoutRenderer::with_sink` and that sink, or it would take the handler from the others.
#![allow(dead_code)]
use std::sync::{Mutex, MutexGuard, OnceLock, PoisonError};

use rectilis_viewer::gpu::{ErrorSink, test_device};

pub mod pictures;

static TURN: Mutex<()> = Mutex::new(());
static DEVICE: OnceLock<Option<(wgpu::Device, wgpu::Queue, ErrorSink)>> = OnceLock::new();

pub struct Gpu {
    pub device: wgpu::Device,
    pub queue: wgpu::Queue,
    pub sink: ErrorSink,
    pub _turn: MutexGuard<'static, ()>,
}

fn require(found: bool) {
    if !found {
        assert!(
            std::env::var("RECTILIS_REQUIRE_GPU").as_deref() != Ok("1"),
            "RECTILIS_REQUIRE_GPU=1 and no GPU adapter was found"
        );
        eprintln!("skipped: no GPU adapter");
    }
}

/// The shared device, once the other tests are done with it.
pub fn gpu() -> Option<Gpu> {
    let turn = TURN.lock().unwrap_or_else(PoisonError::into_inner);
    let found = DEVICE.get_or_init(|| {
        test_device().map(|(device, queue)| {
            let sink = ErrorSink::install(&device);
            (device, queue, sink)
        })
    });
    require(found.is_some());
    found.as_ref().map(|(device, queue, sink)| Gpu {
        device: device.clone(),
        queue: queue.clone(),
        sink: sink.clone(),
        _turn: turn,
    })
}

/// A device of the test's own, for a test that destroys it. It still takes its turn, so no other
/// test is drawing while it is made or lost.
pub fn fresh_gpu() -> Option<Gpu> {
    let turn = TURN.lock().unwrap_or_else(PoisonError::into_inner);
    let made = test_device();
    require(made.is_some());
    made.map(|(device, queue)| {
        let sink = ErrorSink::install(&device);
        Gpu {
            device,
            queue,
            sink,
            _turn: turn,
        }
    })
}
