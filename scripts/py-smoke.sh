#!/usr/bin/env bash
# Builds the Python extension with maturin into a throwaway virtual environment and runs its
# tests, including the gate that everything public is documented and the check that every method
# of it reaches the C ABI.
#
# `rectilis-py` is outside the workspace, so this is the only thing that builds it: without this
# stage a change to the Python surface is never compiled.
set -euo pipefail
cd "$(dirname "$0")/.."
root="$PWD"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

for tool in python3; do
  command -v "$tool" >/dev/null 2>&1 || { echo "$tool is not installed" >&2; exit 2; }
done

# Every Python method has a C call behind it or a written reason why not. Cheap, and before the
# build, because a surface that has drifted should say so without waiting for a wheel.
python3 scripts/check-surface-parity.py

python3 -m venv "$work/venv"
venv="$work/venv/bin"
"$venv/python" -m pip install --quiet --upgrade pip
"$venv/python" -m pip install --quiet "maturin>=1.9,<2" pytest

# A fixture generated in this repository, in a scratch directory so the index built beside it
# leaves the tree alone.
cargo build --release -p rectilis-fixtures -p rectilis-cli
target/release/gen-fixtures "$work/fixtures" --random 0 >/dev/null
export RECTILIS_TEST_GDS="$work/fixtures/sref_orthogonal.gds"
# A second fixture whose placements are turned by thirty degrees, so the tests can reach
# the one case the streaming query refuses instead of answering.
export RECTILIS_TEST_TURNED_GDS="$work/fixtures/sref_mag_angle.gds"

cd crates/rectilis-py
# The workspace gates do not reach this crate, so its own formatting and lints are checked here.
cargo fmt --check
cargo clippy --all-targets -- -D warnings
"$venv/maturin" build --release --out "$work/wheels" --quiet
cd "$root"
"$venv/python" -m pip install --quiet --no-index --find-links "$work/wheels" rectilis
"$venv/python" -m pytest crates/rectilis-py/tests -q

# The drawn reference is the engine's own output, so it is checked where the engine is built. A
# figure on that page is what the operation did on the day it was generated; if an operation
# changes and the page is not regenerated, the page is a drawing of what the engine used to do.
"$venv/python" scripts/gallery.py --check

echo "python smoke: ok"
