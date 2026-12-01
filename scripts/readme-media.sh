#!/usr/bin/env bash
# SPDX-License-Identifier: MIT OR Apache-2.0
#
# Regenerates the pictures the README shows, in docs/media/, from a layout this repository draws
# itself: the system on chip `gen-soc` writes from a seeded random generator, with no seed design
# (FIXTURES.md, "Generated deep hierarchy"). Every picture is `rectilis render` output. Nothing
# is drawn by hand or retouched; the panels of the hero are put side by side, and that is all.
#
#   scripts/readme-media.sh [SOC.oas]
#
# SOC.oas defaults to $RECTILIS_SOC, then to the kept fixture
# $HOME/.cache/cae/fixtures/soc/soc-1g.oas. When neither exists, the 1 GiB file is generated
# (seed 1, about 70 s) into target/readme-media, the work folder. Its index is wherever
# `rectilis` keeps it (beside the file, or $RECTILIS_INDEX_DIR).
#
# Needs: a Rust toolchain, python3 and ImageMagick (`magick`).
#
# Writes:
#   docs/media/hero.png   three renders side by side: the whole die, a part of the core, standard cells
# and prints each panel's window and the time its render took. Those times are this machine's at
# the moment of the run, which is why no picture carries one: the README's timings are in its
# measured table, taken under stated conditions.
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT"
WORK="$ROOT/target/readme-media"
OUT="$ROOT/docs/media"
mkdir -p "$WORK" "$OUT"

cargo build --release --quiet -p rectilis-cli -p rectilis-fixtures --bin rectilis --bin gen-soc
TARGET="$(cargo metadata --format-version 1 --no-deps |
    python3 -c 'import json,sys; print(json.load(sys.stdin)["target_directory"])')"
BIN="$TARGET/release"

SOC="${1:-${RECTILIS_SOC:-$HOME/.cache/cae/fixtures/soc/soc-1g.oas}}"
if [[ ! -f "$SOC" ]]; then
    SOC="$WORK/soc-1g.oas"
    [[ -f "$SOC" ]] || "$BIN/gen-soc" --out "$SOC" --target-bytes 1G --seed 1
fi
"$BIN/rectilis" --quiet index "$SOC" >/dev/null

python3 -u - "$BIN/rectilis" "$SOC" "$WORK" "$OUT" <<'PY'
import json, subprocess, sys
from pathlib import Path

rectilis, soc = sys.argv[1], sys.argv[2]
work, out = Path(sys.argv[3]).resolve(), Path(sys.argv[4]).resolve()
BG = "0d1117"  # GitHub's dark page; on its light page the picture reads as a framed panel.


def render(box, png, width):
    """One run of `rectilis render`; returns the time the run reported, in ms."""
    box = ",".join(str(round(v)) for v in box)
    run = subprocess.run(
        [rectilis, "--quiet", "--json", "render", soc, "--box", box,
         "--png", str(png), "--width", str(width), "--background", BG],
        check=True, capture_output=True, text=True)
    return json.loads(run.stdout)["elapsed_ms"]


top = json.loads(subprocess.run([rectilis, "view", soc], check=True, capture_output=True,
                                text=True).stdout)["box"]
x1, y1, x2, y2 = top
die = x2 - x1
# A point inside a logic block of the core, where the zoom ends: found by looking, and kept fixed
# so that a run draws the same pictures as the last one.
cx, cy = x1 + 0.50308 * die, y1 + 0.50154 * die


def square(w):
    return (cx - w / 2, cy - w / 2, cx + w / 2, cy + w / 2)


# The hero: three scales of the same file, 600 px each.
panels = work / "hero"
panels.mkdir(exist_ok=True)
hero = [(top, "whole die"), (square(1_500_000), "1.5 mm"), (square(20_000), "20 um")]
for i, (box, what) in enumerate(hero):
    ms = render(box, panels / f"{i}.png", 600)
    print(f"hero panel {i}: {what}, {ms} ms")
subprocess.run(["magick", *(str(panels / f"{i}.png") for i in range(3)),
                "-background", f"#{BG}", "-splice", "12x0", "+append", "-chop", "12x0",
                "-strip", str(out / "hero.png")], check=True)
PY

ls -l "$OUT"
