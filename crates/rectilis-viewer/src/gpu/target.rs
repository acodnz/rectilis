// SPDX-License-Identifier: MIT OR Apache-2.0
//! The viewer's own render target: a 4x MSAA texture the tiles are drawn into and the
//! single-sample texture it resolves to. Both are `Rgba8Unorm` and sized in physical pixels.
//!
//! The multisampled one is never read after the pass (`StoreOp::Discard`, loaded with `Clear`), but
//! that alone does not free its memory: a plain texture is allocated for as long as it exists.
//! Where the adapter says a transient attachment saves memory (`transient_saves_memory ==
//! Some(true)`: Apple silicon and mobile GPUs, where it then has no backing memory at all), it is
//! created with `RENDER_ATTACHMENT | TRANSIENT_ATTACHMENT` and [`ViewTarget::bytes`] does not count
//! it. Everywhere else it is `RENDER_ATTACHMENT` only and counted in full. The resolved texture is
//! never transient: it is read back and copied from.
use wgpu::{
    Device, Extent3d, Texture, TextureDescriptor, TextureDimension, TextureUsages, TextureView,
};

use super::{SAMPLE_COUNT, TARGET_FORMAT};

/// What the frame is drawn into: a multisampled texture and the one it resolves to.
pub struct ViewTarget {
    size: [u32; 2],
    /// The multisampled texture is transient and takes no memory.
    transient: bool,
    msaa: Texture,
    pub(super) msaa_view: TextureView,
    resolve: Texture,
    pub(super) resolve_view: TextureView,
}

impl ViewTarget {
    /// A target of `size` physical pixels; `None` for a side of zero, which wgpu rejects, and
    /// for a side beyond what the device can make.
    pub fn new(device: &Device, size: [u32; 2]) -> Option<ViewTarget> {
        let max = device.limits().max_texture_dimension_2d;
        if size[0] == 0 || size[1] == 0 || size[0] > max || size[1] > max {
            return None;
        }
        let transient = device.adapter_info().transient_saves_memory == Some(true);
        let make = |label, sample_count, usage| {
            device.create_texture(&TextureDescriptor {
                label: Some(label),
                size: Extent3d {
                    width: size[0],
                    height: size[1],
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count,
                dimension: TextureDimension::D2,
                format: TARGET_FORMAT,
                usage,
                view_formats: &[],
            })
        };
        let msaa_usage = if transient {
            TextureUsages::RENDER_ATTACHMENT | TextureUsages::TRANSIENT_ATTACHMENT
        } else {
            TextureUsages::RENDER_ATTACHMENT
        };
        let msaa = make("rectilis msaa", SAMPLE_COUNT, msaa_usage);
        let resolve = make(
            "rectilis resolved",
            1,
            TextureUsages::RENDER_ATTACHMENT
                | TextureUsages::TEXTURE_BINDING
                | TextureUsages::COPY_SRC,
        );
        Some(ViewTarget {
            size,
            transient,
            msaa_view: msaa.create_view(&Default::default()),
            resolve_view: resolve.create_view(&Default::default()),
            msaa,
            resolve,
        })
    }

    /// Makes `slot` hold a target of `size`: kept when it already is, recreated when it differs,
    /// and emptied at zero. Returns whether there is a target afterwards.
    pub fn ensure(slot: &mut Option<ViewTarget>, device: &Device, size: [u32; 2]) -> bool {
        if slot.as_ref().is_some_and(|t| t.size == size) {
            return true;
        }
        *slot = ViewTarget::new(device, size);
        slot.is_some()
    }

    /// How large it is, in physical pixels.
    pub fn size(&self) -> [u32; 2] {
        self.size
    }

    /// The single-sample texture the frame resolves to.
    pub fn resolved(&self) -> &Texture {
        &self.resolve
    }

    /// What the textures take on the GPU: the resolved one, and the multisampled one at its full
    /// sample count unless it is transient.
    pub fn bytes(&self) -> u64 {
        target_bytes(self.size, self.transient)
    }

    /// The usage the multisampled texture was really created with.
    pub fn msaa_usage(&self) -> TextureUsages {
        self.msaa.usage()
    }

    /// The usage the resolved texture was really created with.
    pub fn resolved_usage(&self) -> TextureUsages {
        self.resolve.usage()
    }

    /// Whether the multisampled texture is transient (takes no memory).
    pub fn is_transient(&self) -> bool {
        self.transient
    }
}

/// The bytes of a target of `size` pixels, with the multisampled texture counted unless
/// `transient`.
pub fn target_bytes(size: [u32; 2], transient: bool) -> u64 {
    let px = u64::from(size[0]) * u64::from(size[1]);
    let msaa = if transient {
        0
    } else {
        px * 4 * u64::from(SAMPLE_COUNT)
    };
    px * 4 + msaa
}
