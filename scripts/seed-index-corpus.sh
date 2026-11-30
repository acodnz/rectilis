#!/usr/bin/env bash
# Writes the seed corpus for the index_file fuzz target into the directory given: the committed
# seeds in fuzz/seeds/index_file, plus the index of every generated fixture that can be indexed
# (`rectilis index` over `gen-fixtures` output, once plain and once with --tile-all).
set -euo pipefail

cd "$(dirname "${BASH_SOURCE[0]}")/.."

out="${1:?usage: seed-index-corpus.sh <output directory>}"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

cargo build --release -p rectilis-cli -p rectilis-fixtures
target="$(cargo metadata --format-version 1 --no-deps | python3 -c 'import json,sys; print(json.load(sys.stdin)["target_directory"])')"
"$target/release/gen-fixtures" "$work/fixtures" --random 0 >/dev/null

mkdir -p "$out"
cp fuzz/seeds/index_file/* "$out/"
for src in "$work"/fixtures/*.gds "$work"/fixtures/*.oas; do
  name="$(basename "$src")"
  # A fixture the indexer refuses on purpose (duplicate cell names) has no index to seed with.
  "$target/release/rectilis" index "$src" --quiet --index "$out/$name.rctidx" >/dev/null 2>&1 || continue
  "$target/release/rectilis" index "$src" --quiet --force --tile-all --index "$out/$name.tiled.rctidx" >/dev/null 2>&1 || true
done
rm -f "$out"/*.lock "$out"/*.verified
