# Contributing

## Clean room

- GDSII behaviour comes from the public Calma *GDS II Stream Format Manual* (Release 6.0) and from
  observed output of reference tools. See [PROVENANCE.md](PROVENANCE.md).
- Another layout tool may be run as a black box, in a separate process, to compare results. Its
  source is not read for algorithms or data structures. Any unavoidable exception is logged in
  `PROVENANCE.md` with the date and the reason.
- No other layout tool is ever a build or runtime dependency of any crate.
- No material from the author's former employers, in any form.
- Other layout tools are not named anywhere in this repository: code, comments, tests, docs,
  commit messages. Formats, keys, panels, flags and names are designed here or taken from a
  published standard, never borrowed from another product.
- Non-strict and gzip-wrapped OASIS is read whole, never by region and never in parallel; only the
  strict-mode offset-table path splits a file. This is the patent boundary: the reading behind it
  is kept outside this repository, and a change that reads such a file in pieces is not accepted.

## Publishing

Every crate is `publish = false` until the owner decides to release. Before a release, run
`cargo package --list -p <crate> --allow-dirty` for each crate and check that it lists no tests
and nothing under `bench/`; each crate has an `exclude` that keeps its `tests/` out.

## Source files

- Every Rust source file starts with `// SPDX-License-Identifier: MIT OR Apache-2.0`.
- English with NZ/AU spelling in code, comments, docs and commit messages.
- Before committing: `cargo test`, `cargo clippy -- -D warnings`, `cargo fmt --check` and
  `RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps`. The API documentation is the only
  documentation of the library surface, so a broken intra-doc link or a doc example that stopped
  compiling is a failure here, not a warning. Prefer an example that runs; `no_run` where it would
  need a file.
- Every library crate carries `#![deny(missing_docs)]`: a public item without documentation fails
  the build, because the generated reference is the only reference the library has. Where something
  is public for the crate's own binary or tests rather than for a caller, it is `#[doc(hidden)]`
  with the reason written beside it.
- A new page under `docs/` is listed in `docs/SUMMARY.md`, which is the documentation site's table
  of contents; `crates/rectilis-cli/tests/site.rs` holds the two to each other in both directions, so
  a page nobody is led to and a listing of a page that was renamed are both failures.
- Any change to the layout of the index file must bump `FORMAT_VERSION` in
  `crates/rectilis-index/src/format.rs`; an index of another version is rebuilt, never read.
- `unsafe` appears in three places in the engine and its clients: `map.rs` and `sparse.rs` in
  `rectilis-index` (the file mapping and `FSCTL_SET_SPARSE`) and `rss.rs` in `rectilis-cli`
  (`getrusage`). `rectilis-capi` is the exception and is unsafe throughout, because a C ABI is: it
  takes raw pointers from callers who are not checked by a compiler. What it keeps instead is
  written at the top of its `lib.rs` and in `docs/c-api.md`, and `crates/rectilis-capi/tests/abi.rs`
  holds each of those rules - a null refused, a double free impossible, an out parameter untouched
  on failure, a panic turned into an error. The counting global
  allocator in `heap.rs` is behind the `count-heap` cargo feature, which only tests and benchmarks
  enable (`--all-features` does); the shipped binary has no allocator override.

## Viewer

- `rectilis-viewer` reaches layout data only through the public query API of `rectilis-index`
  (`Index`, `Skeleton` and `Query`, with their options and events). Outside its tests it depends
  on no workspace crate but `rectilis-geom`, `rectilis-index` and, under the `count-heap` feature,
  `rectilis-heap` (`rectilis-fixtures` is a dev-dependency), and it uses no `#[doc(hidden)]` item of
  `rectilis-index`. A view that needs more is a change to the query API first, so the CLI and any
  later client get it too.
- The golden images in `crates/rectilis-viewer/tests/golden` are `rectilis render` output, and the GPU
  tests compare the viewer's frames against them within a stated limit. After a renderer change,
  regenerate them with `scripts/regen-viewer-goldens.sh crates/rectilis-viewer/tests/golden` and
  review the difference; `scripts/check.sh` fails when they are stale.
- `rectilis-py` is outside the workspace, because a pyo3 extension does not link outside maturin on
  every platform and nobody building the engine should need a Python interpreter for it.
  `scripts/py-smoke.sh` is the only thing that builds it: without that stage a change to the
  Python surface is never compiled. Its reference is its docstrings, and a test holds every public
  class, method, property and module function to having one. That stage also runs
  `scripts/check-surface-parity.py`, which holds each of those to having a C entry point
  behind it or a written reason why C needs none - three gaps found in two days were all methods
  reachable from Python and from nowhere else. Both of those walked only the classes until
  2026-11-03, so the module's own functions were held to neither; they all happened to be
  documented and to reach C, which is why nothing had shown it. From the same day the parity
  check also runs the other way, holding every C entry point to something in Python or a written
  reason, by families where a family is honest (freeing, counting, stepping) and by single calls
  otherwise. Add a C call without one and that stage fails, which is the direction it matters in:
  the last three capabilities all reached C first.
- The command line is held to the libraries the same way, from 2026-11-06, by
  `scripts/check-cli-parity.py`: every subcommand names the calls that answer the same question,
  or says why the command line keeps it alone, and read backwards the same table says what the
  libraries carry that no subcommand can reach. It needs no build, so it is a stage of its own
  rather than part of `py-smoke`. `rectilis stats` reached the libraries on 2026-11-03, long after the
  commands beside it, and only because somebody compared the two lists by hand - which is the
  failure it exists to stop; the
  four commands that produce a file are in it as the recorded gap the roadmap already calls one.
  A new region operation fails it on a count, so somebody has to say whether the command line
  should carry it - which is the question, not the paperwork.
- `crates/rectilis-capi/include/rectilis.h` is generated from the Rust source by
  `scripts/gen-capi-header.sh` and committed, so a C caller needs no Rust tooling. Never edit it:
  `scripts/capi-smoke.sh` regenerates it and fails if the committed copy differs, which is what
  keeps its documentation and the code from drifting. `rectilis.hpp` beside it is written by hand,
  because what it adds has no C equivalent to generate from.
- `docs/cli.md` is held to the binary's own help in both directions by
  `crates/rectilis-cli/tests/docs.rs`: a command or option the help prints and the document does not
  mention is a failure, and so is an option the document names that the binary does not have. The
  prose stays written by hand - wording, order and whether an explanation is any good are not
  checked - and only the drift is gated. A generated reference cannot be wrong and is not read; a
  written one is read and drifts.
- A failure on any surface carries a code from `ErrorCode` in `crates/rectilis-index/src/error.rs`,
  which is the only table: the exit code is the code's class, and `docs/errors.md` is held to the
  table by `crates/rectilis-index/tests/error_codes.rs`. A new failure gets a new row there and
  nowhere else. The command line and the C ABI cannot make a failure without a code because their
  error types have no such constructor; Python cannot be held by a type, so a test holds its
  source to making exceptions in one function. A code is never renamed or reused.
- `off_by_default_changes_nothing` in `crates/rectilis-index/tests/repeated.rs` is one digest over
  the event streams of every default-option query of every fixture, and it is taken over each
  event's `Debug` text, so a field added to a type an event carries moves it although no answer
  changed. Re-take it only with an account of what moved, written into the test's comment beside
  the takes before it. The account is a diff: `dump_streams`, beside it and ignored by default,
  writes every stream to a file, and the two dumps to compare are the failing commit's and that of
  the last commit whose digest held.
- The GPU tests skip when there is no adapter, unless `RECTILIS_REQUIRE_GPU=1`, which `check.sh` sets
  on macOS. For Linux, run `scripts/linux-gate.sh` (needs Docker, OrbStack or another container
  runtime): it runs the workspace tests in a container on Vulkan through Mesa's software driver
  (lavapipe), with a GPU required. Any `cargo test` arguments can follow it, for example
  `scripts/linux-gate.sh -p rectilis-viewer --test gpu`.

## Checks and fuzzing

`scripts/check.sh` runs formatting, clippy, the workspace tests, the index, query and CLI tests
in release, the viewer's tests with a GPU required (macOS), the viewer's tests again under
`WGPU_STRICT_WEBGPU_COMPLIANCE=1` so a request outside WebGPU core fails here rather than in a
browser (ADR 0004), the Linux gate in a container
(`scripts/linux-gate.sh`; with no container runtime it is reported as blocked and the script
exits 2), the Windows cross-check (`scripts/windows-check.sh`), the dependency licence check
(`scripts/check-licences.py`), the exact version pins (`scripts/check-pins.py`: a pin no crate
inherits fails, a pin upstream has moved past is blocked on the owner, and with no network the
stage skips itself), the command line against the libraries
(`scripts/check-cli-parity.py`), the documentation site (`scripts/build-docs.sh`, skipped when
mdbook is not installed), a freshness check of the viewer's golden images, a smoke run of
every command (`scripts/cli-smoke.sh`), and a 60-second run of each fuzz target
when a nightly toolchain and `cargo-fuzz` are installed. The targets are in `fuzz/`: `records`,
`library`, `oasis`, `oasis_stream`, `index_file` (a mutated index with every checksum put right,
so the mutations reach the decoders and the query path) and `tile_stream` (the tile and
instance-block decoders), `build_source`, `strict_random_access`, `gds_convert` and `skeleton` (the
viewer's preview of an untrusted file: open, prepass and the flat answer of every top cell). Seeds
are in `fuzz/seeds`; `fuzz/corpus` is not committed. Every stage of `check.sh` runs whatever an
earlier one did; each writes its full output to `target/check-logs/<stage>.log`, and the screen shows
one `PASS`, `FAIL`, `BLOCKED` or `SKIP` line per stage (a failing stage with its last 20 lines) and a
total.
