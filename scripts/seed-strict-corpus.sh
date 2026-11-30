#!/usr/bin/env bash
# Writes the seed corpus for the strict_random_access fuzz target into the directory given: a
# strict-mode rewrite (`rectilis rewrite --strict`, with and without CBLOCKs) of every generated
# fixture it accepts, which gives the target files with name tables, S_CELL_OFFSET properties and
# table offsets to mutate. A seed already in the directory is written over (`--overwrite`).
set -euo pipefail

cd "$(dirname "${BASH_SOURCE[0]}")/.."

out="${1:?usage: seed-strict-corpus.sh <output directory>}"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

cargo build --release -p rectilis-cli -p rectilis-fixtures
target="$(cargo metadata --format-version 1 --no-deps | python3 -c 'import json,sys; print(json.load(sys.stdin)["target_directory"])')"
"$target/release/gen-fixtures" "$work/fixtures" --random 0 >/dev/null

mkdir -p "$out"
for src in "$work"/fixtures/*.gds "$work"/fixtures/*.oas; do
  name="$(basename "$src")"
  # A fixture that cannot be indexed or rewritten on purpose (duplicate cell names) has no seed.
  "$target/release/rectilis" rewrite "$src" --quiet --overwrite --strict --index "$work/$name.rctidx" \
    --out "$out/$name.strict.oas" >/dev/null 2>&1 || continue
  "$target/release/rectilis" rewrite "$src" --quiet --overwrite --strict --no-cblock --index "$work/$name.rctidx" \
    --out "$out/$name.strict-plain.oas" >/dev/null 2>&1 || true
done
