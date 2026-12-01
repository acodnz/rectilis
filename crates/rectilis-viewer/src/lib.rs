// SPDX-License-Identifier: MIT OR Apache-2.0
//! The desktop viewer: a surface on the layout query engine. It reaches layout data only through
//! the public query API of `rectilis-index`.
//!
//! Every public item carries its own documentation, which the crate root denies going
//! without: the generated reference is the only reference this library has.
#![deny(missing_docs)]
#![deny(unsafe_code)]
// Proving `Send` for a type that holds a wgpu resource walks a chain of nested types deeper than
// the default limit of 128. The compiler used not to count that chain and now does
// (rust-lang/rust#159228), as a future-incompatibility warning for the moment and an error later,
// so the limit is raised here rather than waited for. It costs nothing at run time: it is a bound
// on the trait solver, not on anything this crate does. Visible only under a nightly compiler
// today, which is why a fuzz target built with it found it and `cargo clippy` did not.
#![recursion_limit = "256"]

pub mod app;
// The benchmark harness: public because the `rectilis-view` binary and this crate's own tests
// live outside the library and run it, not because a caller uses it. Hidden from the
// reference for that reason, as `rectilis-oasis` hides what is reachable only through its
// record reader.
#[doc(hidden)]
pub mod bench;
pub mod budget;
pub mod camera;
pub mod difference;
pub mod document;
pub mod gpu;
// The recorder of a headless benchmark run (`--record`): hidden for the reason `bench` is.
#[doc(hidden)]
pub mod record;
pub mod scene;
pub mod scheduler;
pub mod source;
pub mod still;
pub mod style;
pub mod tilekey;
pub mod ui;
