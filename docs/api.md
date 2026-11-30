# The API reference

The Rust reference is generated from the source by rustdoc: every public item, with the doc
comment written beside it. Nothing in it is written by hand. Every library crate denies
`missing_docs`, so a public item added without documentation fails the build, and the reference is
built with warnings as errors, so a broken link between items fails the checks rather than reaching
a reader.

From a checkout it is one command:

```
cargo doc --workspace --all-features --no-deps --open
```

In the built documentation site it sits beside these pages, under `api/`. The links below are the
site's; in a checkout they are the directories `cargo doc` writes under `target/doc/`.

## Which crate to open

| Crate | What it holds |
| --- | --- |
| [`rectilis-index`](../api/rectilis_index/index.html) | The index: how it is built, what it holds, and every query that reads it. The crate most callers want. |
| [`rectilis-geom`](../api/rectilis_geom/index.html) | Integer geometry - points, rectangles, polygons, regions, octilinear shapes and the boolean operations over them. No dependencies, so it is also what a WebAssembly build carries. |
| [`rectilis-oasis`](../api/rectilis_oasis/index.html) | The OASIS reader and the strict-mode writer. |
| [`rectilis-gds`](../api/rectilis_gds/index.html) | The GDSII stream reader and writer. |
| [`rectilis-viewer`](../api/rectilis_viewer/index.html) | The viewer as a library: the viewport, the tile cache and the renderer the desktop binary is a shell around. |
| [`rectilis-capi`](../api/rectilis/index.html) | The C ABI over the engine. The C and C++ surface itself is [docs/c-api.md](c-api.md); this is the Rust side of it. |
| [`rectilis-heap`](../api/rectilis_heap/index.html) | A counting global allocator, for the tests and benchmarks that assert a memory bound. |
| [`rectilis-fixtures`](../api/rectilis_fixtures/index.html) | The synthetic fixture generators the tests and benchmarks are built on. |

Two surfaces are documented elsewhere, because their reference is not rustdoc's:

- The command line is [docs/cli.md](cli.md), held to the binary's own help in both directions by
  `crates/rectilis-cli/tests/docs.rs`. The binary itself is deliberately left out of the generated
  reference: it is named `rectilis`, as the C API library is, and rustdoc writes one directory per
  target name.
- The Python extension is [docs/python.md](python.md), and the extension carries its own
  docstrings: `help(rectilis)` in an interpreter is the reference, and a method without one fails
  the checks.
