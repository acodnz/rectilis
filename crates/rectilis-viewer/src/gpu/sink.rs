// SPDX-License-Identifier: MIT OR Apache-2.0
//! One place a device's errors and its loss are collected.
//!
//! wgpu keeps a single uncaptured-error handler and a single device-lost callback per device, and
//! the last one installed wins. So the sink is installed once per device ([`ErrorSink::install`])
//! and handed to every renderer on that device, including the one `render_still` makes on the
//! window's device; a renderer that installed its own would silently take the others' messages.
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

/// The message `errors()` carries once the device is gone.
pub const DEVICE_LOST: &str = "GPU lost; reopen the window";

/// The most messages kept.
const MAX_ERRORS: usize = 64;

/// The errors a device reported and whether it was lost. Cloning shares the same state.
#[derive(Clone, Debug, Default)]
pub struct ErrorSink {
    errors: Arc<Mutex<Vec<String>>>,
    lost: Arc<AtomicBool>,
}

impl ErrorSink {
    /// Makes the sink of `device`: replaces its uncaptured-error handler and its device-lost
    /// callback with ones that fill it, taking them from any sink installed before. Call it once
    /// per device and clone the result.
    ///
    /// There is no way to ask a device whether it has a sink, and a wgpu `Device`'s identity is
    /// only unique within its instance (a second instance numbers its devices from the same start),
    /// so a registry keyed by device cannot make this idempotent. Hence the other constructors that
    /// install a sink are named `standalone`.
    pub fn install(device: &wgpu::Device) -> ErrorSink {
        let sink = ErrorSink::default();
        let errors = sink.clone();
        device.on_uncaptured_error(Arc::new(move |e: wgpu::Error| errors.note(e.to_string())));
        let lost = sink.clone();
        device.set_device_lost_callback(move |_, _| lost.lost.store(true, Ordering::SeqCst));
        sink
    }

    /// Adds a message (not when the same as the last one, not past the cap, and not after the
    /// device is lost: what a dead device reports is a consequence of the loss).
    pub fn note(&self, message: String) {
        if self.is_lost() {
            return;
        }
        if let Ok(mut list) = self.errors.lock()
            && list.len() < MAX_ERRORS
            && list.last() != Some(&message)
        {
            list.push(message);
        }
    }

    /// Whether the device-lost callback has fired.
    pub fn is_lost(&self) -> bool {
        self.lost.load(Ordering::SeqCst)
    }

    /// The messages, oldest first, and [`DEVICE_LOST`] last once the device is lost.
    pub fn errors(&self) -> Vec<String> {
        let mut out = self.errors.lock().map(|e| e.clone()).unwrap_or_default();
        if self.is_lost() {
            out.push(DEVICE_LOST.to_string());
        }
        out
    }

    /// Forgets the messages collected so far. A lost device stays reported.
    pub fn clear(&self) {
        if let Ok(mut e) = self.errors.lock() {
            e.clear();
        }
    }
}
