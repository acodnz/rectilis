#!/usr/bin/env bash
# Writes the viewer's golden images with `rectilis render` (no GPU needed):
#
#   scripts/regen-viewer-goldens.sh [OUT_DIR]     default crates/rectilis-viewer/tests/golden
#
# One PNG per fixture and view, <fixture>-<view>.png, from the boxes in
# crates/rectilis-viewer/tests/golden/views.txt (512 px wide, texts are never drawn); only its first seven fields are used here. It reads
# CARGO_TARGET_DIR, default `target`, to find the binaries it builds. Fixtures are
# generated into a temporary directory by gen-fixtures, so the output depends on nothing but this
# repository. check.sh runs this into a temporary directory and fails on any difference.
set -euo pipefail

cd "$(dirname "${BASH_SOURCE[0]}")/.."

golden=crates/rectilis-viewer/tests/golden
out="${1:-$golden}"
mkdir -p "$out"

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

cargo build --release --quiet -p rectilis-cli -p rectilis-fixtures
target="${CARGO_TARGET_DIR:-target}"
"$target/release/gen-fixtures" "$work/fixtures" --viewer-cases

count=0
# The last line is handled even with no newline after it.
while read -r fixture top view x1 y1 x2 y2 _ || [[ -n "$fixture" ]]; do
  [[ -z "$fixture" || "$fixture" == \#* ]] && continue
  "$target/release/rectilis" --quiet --index "$work/$fixture.rctidx" render \
    "$work/fixtures/$fixture.gds" --top "$top" --box "$x1,$y1,$x2,$y2" --width 512 --height 512 \
    --png "$out/$fixture-$view.png" >/dev/null
  count=$((count + 1))
done <"$golden/views.txt"
echo "wrote $count images to $out"
