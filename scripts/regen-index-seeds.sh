#!/usr/bin/env bash
# Rewrites the committed index_file fuzz seeds in fuzz/seeds/index_file from the current index
# format: `rectilis index` over a few generated fixtures, plus two cell-tiled. Run it after every
# change to `format::FORMAT_VERSION`; crates/rectilis-index/tests/seeds.rs fails until you do.
set -euo pipefail

cd "$(dirname "${BASH_SOURCE[0]}")/.."

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

cargo build --release -p rectilis-cli -p rectilis-fixtures
target="$(cargo metadata --format-version 1 --no-deps | python3 -c 'import json,sys; print(json.load(sys.stdin)["target_directory"])')"
"$target/release/gen-fixtures" "$work/fixtures" --random 0 >/dev/null

seeds=fuzz/seeds/index_file
for name in aref_grid.gds deep_hierarchy.gds modal_heavy.oas polygons_45.gds properties.gds \
  repetitions_all_types_on_placements.oas sref_orthogonal.gds strict_cblock.oas texts.gds; do
  "$target/release/rectilis" index "$work/fixtures/$name" --quiet --force --index "$seeds/$name.rctidx" >/dev/null
done
# 1,200 shapes in one tiled cell: a tile part with fine coverage grids.
"$target/release/rectilis" index "$work/fixtures/dense_tile.gds" --quiet --force --tile-all \
  --index "$seeds/dense_tile_tiled.rctidx" >/dev/null
"$target/release/rectilis" index "$work/fixtures/sref_orthogonal.gds" --quiet --force --tile-all \
  --index "$seeds/sref_orthogonal_tiled.rctidx" >/dev/null
rm -f "$seeds"/*.lock "$seeds"/*.verified
ls -l "$seeds"
