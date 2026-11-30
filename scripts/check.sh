#!/usr/bin/env bash
# Local gate: fmt, clippy, tests (debug and release), the API documentation and the documentation
# site, the viewer on this machine's GPU and again under strict WebGPU compliance, the Linux gate
# in a container, the Windows cross-check, licences, the version pins, goldens, the CLI smoke run,
# then the fuzz smoke when its tools exist.
#
# Every stage runs, whatever an earlier one did. Its full output goes to
# target/check-logs/<stage>.log; the screen gets one line per stage,
#   PASS|FAIL|BLOCKED|SKIP <stage> <seconds>s <log>
# with the last 20 lines of a failing stage's log, and a one-line total at the end. Exit status:
# 1 when a stage failed; else 2 when one is blocked on the owner (the Linux gate with no container
# runtime), which is not a pass; else 0. A skipped stage says why on its line.
set -euo pipefail

cd "$(dirname "${BASH_SOURCE[0]}")/.."

logs="target/check-logs"
mkdir -p "$logs"
rm -f "$logs"/*.log

# A stage function ends with status 0 (pass), 75 (blocked on the owner), 77 (skipped, its last
# line saying why) or anything else (failed). It runs in a subshell with `set -e` in force: the
# subshell's status is read afterwards rather than tested in place, since bash ignores `set -e`
# inside anything run under `if`, `||` or `&&`.
passed=0 failed=0 blocked=0 skipped=0
total_start=$SECONDS
run_stage() {
  local name="$1" fn="$2" log="$logs/$1.log" start=$SECONDS rc
  set +e
  (set -e; "$fn") >"$log" 2>&1
  rc=$?
  set -e
  local took=$((SECONDS - start))
  case "$rc" in
    0) passed=$((passed + 1)); printf 'PASS %s %ss %s\n' "$name" "$took" "$log" ;;
    75) blocked=$((blocked + 1)); printf 'BLOCKED %s %ss %s: %s\n' "$name" "$took" "$log" "$(tail -n 1 "$log")" ;;
    77) skipped=$((skipped + 1)); printf 'SKIP %s %ss %s: %s\n' "$name" "$took" "$log" "$(tail -n 1 "$log")" ;;
    *)
      failed=$((failed + 1))
      printf 'FAIL %s %ss %s (exit %s)\n' "$name" "$took" "$log" "$rc"
      tail -n 20 "$log" | sed 's/^/    /'
      ;;
  esac
}

stage_fmt() { cargo fmt --check; }

stage_clippy() { cargo clippy --workspace --all-targets --all-features -- -D warnings; }

# `--no-fail-fast` so one failing target does not hide the ones after it. Without it cargo stops at
# the first failure, and a stale doc example at the end of the run is invisible for as long as
# anything before it is red.
stage_tests() { cargo test --workspace --all-features --no-fail-fast; }

# The API documentation is the only documentation of the library surface, so a broken intra-doc
# link or a doc example that stopped compiling is a failure, not a warning. `--document-private-items`
# is deliberately off: this gates what a caller can read.
stage_docs() {
  RUSTDOCFLAGS="-D warnings" cargo doc --workspace --all-features --no-deps
  # Two targets with the same name share a directory and the one documented last hides the other,
  # which neither rustdoc nor this build would otherwise say.
  python3 scripts/check-api-docs.py
}

# The documentation site: the prose as one book with the reference beside it, and every relative
# link in it resolved. Needs mdbook, which is not part of the toolchain, so the stage says so
# rather than passing without having built anything.
stage_docs_site() {
  if ! command -v mdbook >/dev/null 2>&1; then
    echo "the documentation site needs: cargo install mdbook --locked"
    exit 77
  fi
  scripts/build-docs.sh
}

# Some tests are ignored in a debug build as too slow (the rewrite peak-RSS bound) and the query
# depth limit differs between profiles, so the index, query and CLI tests also run optimised.
stage_release_tests() { cargo test --release --all-features -p rectilis-index -p rectilis-cli; }

# The viewer's GPU tests skip without an adapter; here a missing adapter fails. Only macOS has a
# GPU to require; on Linux the container gate does the same through lavapipe.
stage_viewer_gpu() {
  if [[ "$(uname -s)" != Darwin ]]; then
    echo "not macOS; the Linux gate runs the GPU tests"
    exit 77
  fi
  # `tests/view_render.rs` compares against the command line's own picture.
  cargo build -p rectilis-cli
  RECTILIS_REQUIRE_GPU=1 cargo test -p rectilis-viewer
}

# The renderer must ask for nothing outside WebGPU core, or the client-side WASM mode breaks
# silently a year after the feature was adopted (ADR 0004). `WGPU_STRICT_WEBGPU_COMPLIANCE=1` makes
# wgpu mask the adapter's features to the WebGPU set and zero the native-only limits, so a request
# for a native-only feature fails at device creation here. The whole viewer suite runs again rather
# than only its GPU tests: the point is to cover every path that builds a device, and a path reached
# by one test alone is exactly the one a grep over the source would also miss.
stage_webgpu_core() {
  if [[ "$(uname -s)" != Darwin ]]; then
    echo "not macOS; this needs a real adapter, and lavapipe reports its own feature set"
    exit 77
  fi
  cargo build -p rectilis-cli
  RECTILIS_REQUIRE_GPU=1 WGPU_STRICT_WEBGPU_COMPLIANCE=1 cargo test -p rectilis-viewer
}

# Exact version pins: one no crate inherits is a defect and fails; one upstream has moved past is a
# decision for the owner and is reported as blocked. Needs crates.io; offline it skips itself.
stage_pins() { python3 scripts/check-pins.py; }

# linux-gate.sh exits 2 when there is no container runtime: a blocker for the owner.
stage_linux_gate() {
  local rc=0
  LINUX_GATE_LOG="$logs/linux-gate-cargo.log" scripts/linux-gate.sh || rc=$?
  case "$rc" in
    0) exit 0 ;;
    2)
      echo "no container runtime; the owner must install one"
      exit 75
      ;;
    # Any other status is a failure, whatever its number: 75 and 77 mean something only when a
    # stage function itself ends with them.
    *) exit 1 ;;
  esac
}

stage_windows_check() {
  # Captured first, as with the toolchain list below: `grep -q` can lose the pipe to SIGPIPE.
  local targets
  targets="$(rustup target list --installed)"
  if [[ ! "$targets" =~ (^|$'\n')x86_64-pc-windows-msvc($'\n'|$) ]]; then
    echo "the Windows check needs: rustup target add x86_64-pc-windows-msvc"
    exit 1
  fi
  scripts/windows-check.sh
}

stage_licences() { python3 scripts/check-licences.py; }

# The command line against the libraries, in both directions: a capability on one surface and not
# the others has to be a written decision rather than a gap nobody noticed. Reads the three
# sources and builds nothing, so it is the cheapest stage here. The other half of that seam,
# Python against the C ABI, rides in the py-smoke stage below.
stage_cli_parity() { python3 scripts/check-cli-parity.py; }

# The viewer's golden images are `rectilis render` output; regenerate them into a temporary directory
# and fail on any difference, so a renderer change cannot leave them stale.
stage_viewer_goldens() {
  fresh="$(mktemp -d)"
  trap 'rm -rf "$fresh"' EXIT
  scripts/regen-viewer-goldens.sh "$fresh"
  diff -r "$fresh" crates/rectilis-viewer/tests/golden --exclude=views.txt
}

stage_cli_smoke() { scripts/cli-smoke.sh; }

# The C ABI: the committed header against what the source generates, then the C and C++ programs
# built and run against the static library.
stage_capi_smoke() { scripts/capi-smoke.sh; }

# The Python extension is outside the workspace, so this stage is the only thing that builds it.
stage_py_smoke() { scripts/py-smoke.sh; }

stage_fuzz_smoke() {
  # Capture the list first: `rustup toolchain list | grep -q` can lose to SIGPIPE under pipefail
  # (grep exits on the first match, rustup gets EPIPE) and skip the stage falsely.
  toolchains="$(rustup toolchain list 2>/dev/null || true)"
  missing=()
  if [[ ! "$toolchains" =~ (^|$'\n')nightly ]]; then
    missing+=("a nightly toolchain (rustup toolchain install nightly)")
  fi
  if ! cargo fuzz --help >/dev/null 2>&1; then
    missing+=("cargo-fuzz (cargo install cargo-fuzz)")
  fi
  if [[ ${#missing[@]} -eq 0 ]]; then
    (
      cd fuzz
      cargo clippy --all-targets -- -D warnings
      # Seeds are built in a temp dir and moved into place whole, so a failure part-way never
      # leaves a half-filled corpus directory that would stop the next run from reseeding.
      # Inside fuzz/ (same filesystem as corpus/), so the final mv is a rename.
      seed_dir="$(mktemp -d "$PWD/.seed.XXXXXX")"
      trap 'rm -rf "$seed_dir"' EXIT
      if [[ -z "$(ls -A corpus/library 2>/dev/null)" ]]; then
        echo "seeding fuzz/corpus/library"
        (cd .. && cargo run -p rectilis-fixtures --bin gen-fixtures -- "$seed_dir/library" --random 20)
        mkdir -p corpus
        rm -rf corpus/library
        mv "$seed_dir/library" corpus/library
      fi
      if [[ -z "$(ls -A corpus/oasis 2>/dev/null)" ]]; then
        echo "seeding fuzz/corpus/oasis"
        # gen-fixtures writes .gds and .oas together; the oasis target takes only the .oas files.
        # --random only adds .gds libraries, so it is left at zero. The committed adversarial
        # seeds in fuzz/seeds/oasis go in alongside.
        (cd .. && cargo run -p rectilis-fixtures --bin gen-fixtures -- "$seed_dir/generated" --random 0)
        mkdir -p "$seed_dir/oasis"
        find "$seed_dir/generated" -name '*.oas' -exec cp {} "$seed_dir/oasis/" \;
        cp seeds/oasis/* "$seed_dir/oasis/"
        mkdir -p corpus
        rm -rf corpus/oasis
        mv "$seed_dir/oasis" corpus/oasis
      fi
      # The index_file target does not patch the format version, so a corpus left from an older
      # format would test little beyond the version check: reseed it when none of its files starts
      # with the magic and version the code writes now, not only when it is empty.
      index_prefix="$(python3 - <<'PY'
import re, struct
src = open("../crates/rectilis-index/src/format.rs").read()
magic = re.search(r'MAGIC: \[u8; 8\] = \*b"([^"]+)"', src).group(1).encode()
version = int(re.search(r"FORMAT_VERSION: u32 = (\d+);", src).group(1))
print((magic + struct.pack("<I", version)).hex())
PY
  )"
      index_corpus_current() {
        python3 - "$index_prefix" corpus/index_file <<'PY'
import os, sys
prefix = bytes.fromhex(sys.argv[1])
for entry in os.scandir(sys.argv[2]):
    with open(entry.path, "rb") as f:
        if f.read(len(prefix)) == prefix:
            sys.exit(0)
sys.exit(1)
PY
      }
      if [[ -z "$(ls -A corpus/index_file 2>/dev/null)" ]] || ! index_corpus_current; then
        echo "seeding fuzz/corpus/index_file"
        (cd .. && scripts/seed-index-corpus.sh "$seed_dir/index_file")
        mkdir -p corpus
        rm -rf corpus/index_file
        mv "$seed_dir/index_file" corpus/index_file
      fi
      if [[ -z "$(ls -A corpus/tile_stream 2>/dev/null)" ]]; then
        echo "seeding fuzz/corpus/tile_stream"
        mkdir -p corpus
        rm -rf corpus/tile_stream
        cp -R seeds/tile_stream corpus/tile_stream
      fi
      if [[ -z "$(ls -A corpus/oasis_stream 2>/dev/null)" ]]; then
        echo "seeding fuzz/corpus/oasis_stream from the oasis corpus"
        mkdir -p corpus
        rm -rf corpus/oasis_stream
        cp -R corpus/oasis corpus/oasis_stream
      fi
      if [[ -z "$(ls -A corpus/strict_random_access 2>/dev/null)" ]]; then
        echo "seeding fuzz/corpus/strict_random_access"
        (cd .. && scripts/seed-strict-corpus.sh "$seed_dir/strict_random_access")
        mkdir -p corpus
        rm -rf corpus/strict_random_access
        mv "$seed_dir/strict_random_access" corpus/strict_random_access
      fi
      if [[ -z "$(ls -A corpus/gds_convert 2>/dev/null)" ]]; then
        echo "seeding fuzz/corpus/gds_convert from the library corpus"
        # gen-fixtures writes .oas files beside the .gds ones; this target takes only GDSII.
        mkdir -p "$seed_dir/gds_convert"
        find corpus/library -name '*.gds' -exec cp {} "$seed_dir/gds_convert/" \;
        mkdir -p corpus
        rm -rf corpus/gds_convert
        mv "$seed_dir/gds_convert" corpus/gds_convert
      fi
      if [[ -z "$(ls -A corpus/lyp 2>/dev/null)" ]]; then
        echo "seeding fuzz/corpus/lyp"
        mkdir -p corpus
        rm -rf corpus/lyp
        cp -R seeds/lyp corpus/lyp
      fi
      if [[ -z "$(ls -A corpus/skeleton 2>/dev/null)" ]]; then
        echo "seeding fuzz/corpus/skeleton from the oasis, gds_convert and strict corpora"
        mkdir -p "$seed_dir/skeleton"
        cp corpus/oasis/* corpus/gds_convert/* corpus/strict_random_access/* "$seed_dir/skeleton/"
        mkdir -p corpus
        rm -rf corpus/skeleton
        mv "$seed_dir/skeleton" corpus/skeleton
      fi
      for target in records library oasis index_file tile_stream oasis_stream build_source \
        strict_random_access gds_convert skeleton lyp; do
        echo "-- fuzzing $target for 60 s"
        cargo +nightly fuzz run "$target" -- -max_total_time=60 -rss_limit_mb=2048
      done
    )
  else
    printf 'skipped: missing %s\n' "${missing[@]}"
    exit 77
  fi
}

run_stage fmt stage_fmt
run_stage clippy stage_clippy
run_stage tests stage_tests
run_stage docs stage_docs
run_stage docs-site stage_docs_site
run_stage release-tests stage_release_tests
run_stage viewer-gpu stage_viewer_gpu
run_stage webgpu-core stage_webgpu_core
run_stage linux-gate stage_linux_gate
run_stage windows-check stage_windows_check
run_stage licences stage_licences
run_stage pins stage_pins
run_stage cli-parity stage_cli_parity
run_stage viewer-goldens stage_viewer_goldens
run_stage cli-smoke stage_cli_smoke
run_stage capi-smoke stage_capi_smoke
run_stage py-smoke stage_py_smoke
run_stage fuzz-smoke stage_fuzz_smoke

printf 'TOTAL %s passed, %s failed, %s blocked, %s skipped in %ss (logs in %s)\n' \
  "$passed" "$failed" "$blocked" "$skipped" "$((SECONDS - total_start))" "$logs"
if [[ "$failed" -ne 0 ]]; then
  exit 1
elif [[ "$blocked" -ne 0 ]]; then
  exit 2
fi
