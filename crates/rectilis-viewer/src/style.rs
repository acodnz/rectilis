// SPDX-License-Identifier: MIT OR Apache-2.0
//! How layers look. Every rule is `rectilis_index::style`'s, which `rectilis render` draws from
//! too, so a viewer tile and a rendered picture agree: the defaults by slot, a layer properties
//! file's table, and the user's changes by [`LayerKey`](rectilis_index::model::LayerKey)
//! ([`UserStyles`]). A new layer list (the index after a preview, which may list layers the
//! preview had not decoded) takes the default of each layer's slot in the new list and then the
//! user's changes for the layers they touched, so an untouched layer of the index is drawn as
//! `rectilis render` draws it. Nothing here is the viewer's own.
pub use rectilis_index::style::{
    DEFAULT_PALETTE, DEPTH_CUT, DEPTH_CUT_COVERAGE, FILL_ALPHA, LayerStyle, LayerStyles,
    MIN_CELLBOX_ALPHA, NEUTRAL, Stipple, StyleChange, UserStyles, default_colour,
};
