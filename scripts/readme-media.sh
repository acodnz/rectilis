#!/usr/bin/env bash
# SPDX-License-Identifier: MIT OR Apache-2.0
#
# Regenerates the pictures the README shows, in docs/media/, from a layout this repository draws
# itself: the system on chip `gen-soc` writes from a seeded random generator, with no seed design
# (FIXTURES.md, "Generated deep hierarchy"). Every picture is `rectilis render` output. Nothing
# is drawn by hand or retouched; the panels of the hero are put side by side, and the frames of
# the zoom are put in sequence, and that is all.
#
#   scripts/readme-media.sh [SOC.oas]
#
# SOC.oas defaults to $RECTILIS_SOC, then to the kept fixture
# $HOME/.cache/cae/fixtures/soc/soc-1g.oas. When neither exists, the 1 GiB file is generated
# (seed 1, about 70 s) into target/readme-media, the work folder. Its index is wherever
# `rectilis` keeps it (beside the file, or $RECTILIS_INDEX_DIR).
#
# Needs: a Rust toolchain, python3, ImageMagick (`magick`) and ffmpeg.
#
# Writes:
#   docs/media/hero.png   three renders side by side: the whole die, a part of the core, standard cells
#   docs/media/zoom.gif   the whole die down to standard cells, one render a frame
# and prints each frame's window and the time its render took. Those times are this machine's at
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
import json, math, shutil, subprocess, sys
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

# The zoom: each window a constant factor smaller than the one before, 16:10, from one that holds
# the whole die to one 8 um across, its middle sliding from the die's middle to the point above.
frames = work / "frames"
shutil.rmtree(frames, ignore_errors=True)
frames.mkdir()
W, H, N = 480, 300, 48
w0, w1 = die * 1.6, 8_000.0
mx, my = (x1 + x2) / 2, (y1 + y2) / 2
times = []
for i in range(N):
    t = i / (N - 1)
    w = w0 * (w1 / w0) ** t
    k = 1 - w / w0  # how far the middle has moved towards the point
    fx, fy = mx + (cx - mx) * k, my + (cy - my) * k
    h = w * H / W
    ms = render((fx - w / 2, fy - h / 2, fx + w / 2, fy + h / 2), frames / f"{i:03}.png", W)
    times.append(ms)
    print(f"frame {i:02}: {w / 1000:12.1f} um across, {ms} ms")
print(f"zoom: {N} frames, render time {min(times)} to {max(times)} ms, median "
      f"{sorted(times)[N // 2]} ms")

# 8 frames a second, the first and last held for three quarters of a second: 7.5 s in all.
seq = [0] * 6 + list(range(N)) + [N - 1] * 6
listing = work / "frames.txt"
listing.write_text("".join(f"file '{frames / f'{i:03}.png'}'\nduration {1 / 8:.6f}\n"
                           for i in seq))
subprocess.run(
    ["ffmpeg", "-loglevel", "error", "-y", "-f", "concat", "-safe", "0", "-i", str(listing),
     "-filter_complex",
     "[0:v]split[a][b];[a]palettegen=max_colors=128:stats_mode=full[p];"
     "[b][p]paletteuse=dither=none:diff_mode=rectangle",
     "-loop", "0", str(out / "zoom.gif")], check=True)
PY

ls -l "$OUT"
