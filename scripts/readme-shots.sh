#!/usr/bin/env bash
# SPDX-License-Identifier: MIT OR Apache-2.0
#
# Regenerates the README's pictures of what the engine does, beside the hero and the zoom that
# `scripts/readme-media.sh` makes. They are drawn from a layout this repository writes itself: a
# 64 MiB system on chip from `gen-soc` (seed 1; FIXTURES.md, "Generated deep hierarchy"), with no
# real design in it.
#
#   scripts/readme-shots.sh
#
# Every picture is engine output. `compare.webp` and `check.png` are `rectilis render`; the panels
# of `gates.png` are the rings the Python extension returned, drawn as they came. Nothing is drawn
# by hand or retouched: panels are put side by side with a plain line of text under each
# (`readme-shots/sheet.py`), and that is all.
#
# Needs: a Rust toolchain, python3 with Pillow.
#
# Writes:
#   docs/media/compare.webp a second revision that leaves one standard cell out, and the difference
#                           drawn over the first: a whole logic block, and 45 um of it
#   docs/media/check.png    a spacing rule on one metal layer, every finding outlined over a render
#   docs/media/gates.png    `readme-shots/gates.py` run on one row of standard cells: the gate,
#                           source and drain layers derived by booleans, and selection by contact
# The work folder is target/readme-shots, which holds the two layouts (64 MiB each) and their
# indexes; it is kept between runs, since the same seed gives the same bytes.
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT"
WORK="$ROOT/target/readme-shots"
OUT="$ROOT/docs/media"
HERE="$ROOT/scripts/readme-shots"
mkdir -p "$WORK/py" "$OUT"
# The panels before they are put together. Small, and on the local disk, since a PNG written to a
# build volume on a network share costs seconds.
PANELS="$(mktemp -d)"
trap 'rm -rf "$PANELS"' EXIT

cargo build --release --quiet -p rectilis-cli -p rectilis-fixtures --bin rectilis --bin gen-soc
TARGET="$(cargo metadata --format-version 1 --no-deps |
    python3 -c 'import json,sys; print(json.load(sys.stdin)["target_directory"])')"
BIN="$TARGET/release"
R="$BIN/rectilis"

# The Python extension is outside the workspace and builds on its own (as scripts/py-smoke.sh
# says); renamed, it is importable straight from the folder.
(cd crates/rectilis-py && cargo build --release --quiet)
PYTARGET="$(cd crates/rectilis-py && cargo metadata --format-version 1 --no-deps |
    python3 -c 'import json,sys; print(json.load(sys.stdin)["target_directory"])')"
for lib in librectilis.dylib librectilis.so; do
    if [[ -f "$PYTARGET/release/$lib" ]]; then cp "$PYTARGET/release/$lib" "$WORK/py/rectilis.so"; fi
done

cd "$WORK"
[[ -f soc-64m.oas ]] || "$BIN/gen-soc" --out soc-64m.oas --target-bytes 64M --seed 1
"$R" --quiet index soc-64m.oas >/dev/null

# --------------------------------------------------------------------------------------- compare
# The second revision: the same layout with every placement of one standard cell left out, as a
# recipe writes it. An edit inside a cell is an edit at every placement of it.
cat > edit.json <<'EOF'
{
  "inputs": [{ "path": "soc-64m.oas" }],
  "ops": [{ "op": "prune", "cells": ["SC_17"] }],
  "output": { "path": "soc-64m-edit.oas", "overwrite": true }
}
EOF
"$R" --quiet apply edit.json >/dev/null
"$R" --quiet index soc-64m-edit.oas >/dev/null

# A logic block near the die's top left corner, and a window inside it, found by looking. The
# n-well (10/0) is hidden: it covers half of every row and buries the rest under one colour.
BLOCK=360000,9851000,556000,10037000
ZOOM=427500,9917350,472500,9960050
for name in block zoom; do
    box=BLOCK; [[ $name == zoom ]] && box=ZOOM
    "$R" view soc-64m.oas --against soc-64m-edit.oas --box "${!box}" --hide 10/0 \
        --out "cmp-$name.json" >/dev/null
    "$R" --json render --view "cmp-$name.json" --png "$PANELS/cmp-$name.png" --width 900 \
        --background 0d1117 |
        python3 -c 'import json,sys; d=json.load(sys.stdin)["difference"]; print(
            "compare:", sys.argv[1], d["pieces"], "pieces, complete", d["complete"])' "$name"
done
python3 "$HERE/sheet.py" "$OUT/compare.webp" 2 \
    "$PANELS/cmp-block.png" "One logic block, 184 µm across" \
        "orange: what the second revision no longer has" \
    "$PANELS/cmp-zoom.png" "45 µm of the same block" \
        "each orange shape is one placement of the cell the edit left out"

# ----------------------------------------------------------------------------------------- check
# A spacing rule on metal 2 over the same block, and a window of it drawn with only that layer, so
# that each red outline is plainly the gap between two shapes.
"$R" --json check soc-64m.oas --box 365520,9857400,550440,10031480 --space 6/0:140nm \
    --findings m2-space.jsonl >/dev/null || [[ $? -eq 4 ]]
"$R" --json render soc-64m.oas --box 473000,9960000,477500,9964200 --layers 6/0 \
    --png "$PANELS/check.png" --width 900 --background 0d1117 --annotate m2-space.jsonl |
    python3 -c 'import json,sys; a=json.load(sys.stdin)["annotated"]; print(
        "check:", a["drawn"], "of", a["findings"], "findings drawn in the window")'
python3 "$HERE/sheet.py" "$OUT/check.png" 1 \
    "$PANELS/check.png" "Metal 2, 4.5 µm across, checked for 140 nm spacing" \
        "each finding is the gap itself, outlined in red"

# ----------------------------------------------------------------------------------------- gates
PYTHONPATH="$WORK/py" python3 "$HERE/draw_gates.py" "$OUT/gates.png"

ls -l "$OUT"
