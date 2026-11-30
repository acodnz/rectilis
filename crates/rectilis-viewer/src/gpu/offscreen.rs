// SPDX-License-Identifier: MIT OR Apache-2.0
//! Headless drawing: a frame into the view target and its bytes back to the CPU.
use std::sync::mpsc;

use super::{LayoutRenderer, Overlay, StyleSheet, TileDraw};
use crate::camera::Camera;

/// Bytes per pixel of every target.
const PIXEL: u32 = 4;

/// The RGBA8 bytes of `texture`, `size` pixels, rows top to bottom with no padding. The texture
/// must have been made with `COPY_SRC`. Waits for the GPU.
pub fn read_rgba(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    texture: &wgpu::Texture,
    size: [u32; 2],
) -> Result<Vec<u8>, String> {
    let [w, h] = size;
    if w == 0 || h == 0 {
        return Ok(Vec::new());
    }
    let row = w
        .checked_mul(PIXEL)
        .ok_or("the image is too wide to read back")?;
    let padded = row.next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT);
    let total = u64::from(padded) * u64::from(h);
    let buffer = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("rectilis readback"),
        size: total,
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
        label: Some("rectilis readback"),
    });
    encoder.copy_texture_to_buffer(
        texture.as_image_copy(),
        wgpu::TexelCopyBufferInfo {
            buffer: &buffer,
            layout: wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(padded),
                rows_per_image: Some(h),
            },
        },
        wgpu::Extent3d {
            width: w,
            height: h,
            depth_or_array_layers: 1,
        },
    );
    queue.submit([encoder.finish()]);
    let (tx, rx) = mpsc::channel();
    buffer.slice(..).map_async(wgpu::MapMode::Read, move |r| {
        let _ = tx.send(r);
    });
    device
        .poll(wgpu::PollType::wait_indefinitely())
        .map_err(|e| format!("waiting for the GPU failed: {e}"))?;
    rx.recv()
        .map_err(|_| "the readback was dropped".to_string())?
        .map_err(|e| format!("reading the image back failed: {e}"))?;
    let mapped = buffer
        .slice(..)
        .get_mapped_range()
        .map_err(|e| format!("reading the image back failed: {e}"))?;
    let mut out = Vec::with_capacity(row as usize * h as usize);
    for line in mapped.chunks_exact(padded as usize) {
        out.extend_from_slice(&line[..row as usize]);
    }
    drop(mapped);
    buffer.unmap();
    Ok(out)
}

/// Draws one frame in an encoder of its own, submits it and returns the RGBA8 bytes of the
/// resolved target (`cam.size()` pixels). A camera of size 0 x 0 gives no bytes. Errors the
/// device reported while drawing come back as `Err`.
#[allow(clippy::too_many_arguments)]
pub fn render_to_rgba(
    renderer: &mut LayoutRenderer,
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    cam: &Camera,
    tiles: &[TileDraw],
    styles: &StyleSheet<'_>,
    background: [u8; 3],
    overlay: &Overlay,
) -> Result<Vec<u8>, String> {
    renderer.clear_errors();
    let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
        label: Some("rectilis frame"),
    });
    renderer.prepare(
        device,
        queue,
        &mut encoder,
        cam,
        tiles,
        styles,
        background,
        overlay,
    );
    if renderer.is_lost() {
        return Err(renderer.errors().join("; "));
    }
    queue.submit([encoder.finish()]);
    resolved_rgba(renderer, device, queue, cam)
}

/// [`render_to_rgba`] drawn frame after frame until no scene of `tiles` waits for the upload
/// allowance ([`super::UPLOAD_BYTES_PER_FRAME`]), so the bytes are the settled picture whatever
/// the scenes come to: what a still wants. The window draws one frame at a time and does not use
/// this.
///
/// It takes at most one frame a tile (and at least one): the first upload of a frame always goes,
/// so a frame that leaves a scene waiting has landed at least one other, and after `tiles.len()`
/// frames none can be waiting. Scene bytes over the allowance would not bound it, since a frame
/// can land a single scene when the next one does not fit (scenes of just over half the
/// allowance land one a frame). If scenes still wait at the bound, which that rule rules out,
/// this is an error instead of another frame. Errors the device reported come back as `Err`.
#[allow(clippy::too_many_arguments)]
pub fn render_settled(
    renderer: &mut LayoutRenderer,
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    cam: &Camera,
    tiles: &[TileDraw],
    styles: &StyleSheet<'_>,
    background: [u8; 3],
    overlay: &Overlay,
) -> Result<Vec<u8>, String> {
    renderer.clear_errors();
    let bound = tiles.len().max(1);
    for frame in 1..=bound {
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("rectilis frame"),
        });
        renderer.prepare(
            device,
            queue,
            &mut encoder,
            cam,
            tiles,
            styles,
            background,
            overlay,
        );
        if renderer.is_lost() {
            return Err(renderer.errors().join("; "));
        }
        queue.submit([encoder.finish()]);
        let waiting = renderer.last_frame().deferred;
        if waiting == 0 {
            break;
        }
        if frame == bound {
            return Err(format!(
                "{waiting} scenes still wait for the upload allowance after {bound} frames"
            ));
        }
    }
    resolved_rgba(renderer, device, queue, cam)
}

/// The resolved target's bytes after a frame, or the errors the device reported.
fn resolved_rgba(
    renderer: &LayoutRenderer,
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    cam: &Camera,
) -> Result<Vec<u8>, String> {
    let bytes = match renderer.resolved() {
        Some(texture) => read_rgba(device, queue, texture, cam.size())?,
        None => Vec::new(),
    };
    let errors = renderer.errors();
    if errors.is_empty() {
        Ok(bytes)
    } else {
        Err(errors.join("; "))
    }
}
