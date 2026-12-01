#!/usr/bin/env bash
# SPDX-License-Identifier: MIT OR Apache-2.0
#
# Regenerates the README's animations, in docs/media/, from runs of the viewer recorded with
# `rectilis-view --bench SCRIPT --record DIR` (bench/README.md, "Recording a run"). Every picture
# is a frame the viewer drew, read back from its offscreen window: nothing is drawn by hand or
# retouched. The pictures are put in sequence at the times the recording's manifest gives them,
# sampled at 20 frames a second, so an animation plays at the speed the run ran, and the only
# thing added is a caption at the foot of each frame: the file's size, read from the file, and
# the time since the open, read from the manifest. Recording costs a little time on the clock
# (bench/README.md says how much), so the times shown are a recorded run's, not a benchmark's.
#
#   scripts/readme-anim.sh [SOC-10G.oas]
#
# The layout is the system on chip `gen-soc` writes from a seeded random generator, at 10 GB
# (FIXTURES.md, "Generated deep hierarchy"). SOC-10G.oas defaults to $RECTILIS_SOC10; when neither
# is given it is generated (seed 1, about 15 minutes). Either way the script writes a copy with
# `S_BOUNDING_BOX` on every cell (`rectilis rewrite --strict --bounding-boxes`, about 18 minutes),
# which is what lets a cold open draw before the index exists, and builds that copy's index.
# $RECTILIS_SOC10_BBOX names such a copy made earlier, and skips both steps.
# Files over 2 GB that the script made are deleted when it ends, however it ends; a file you
# gave it is left as it was, though its index is built if it was not. They go in
# $RECTILIS_ANIM_DIR (default $HOME/.cache/rectilis/readme-anim), which must be on a local
# disk: about 11 GB free for the copy, 22 GB when it generates the source too. A cold open read
# over a network shows the network.
#
# Needs: a Rust toolchain, a GPU, python3, ImageMagick (`magick`) and libwebp's `img2webp`.
#
# Writes:
#   docs/media/open.webp   a cold open of the 10 GB file: no index, the die drawn, then down to
#                          standard cells while the index is built
#   docs/media/zoom.webp   the same file indexed: the whole die down to standard cells
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT"
OUT="$ROOT/docs/media"
BIG="${RECTILIS_ANIM_DIR:-$HOME/.cache/rectilis/readme-anim}"
WORK="$(mktemp -d "${TMPDIR:-/tmp}/readme-anim.XXXXXX")"
mkdir -p "$OUT" "$BIG"

MADE=()
cleanup() {
    for f in "${MADE[@]+"${MADE[@]}"}"; do
        rm -rf "$f" "$f.rctidx" "$f.rctidx.lock" "$f".rctidx.tmp.*
    done
    rm -rf "$WORK"
}
trap cleanup EXIT

cargo build --release --quiet -p rectilis-cli -p rectilis-fixtures -p rectilis-viewer \
    --bin rectilis --bin gen-soc --bin rectilis-view
TARGET="$(cargo metadata --format-version 1 --no-deps |
    python3 -c 'import json,sys; print(json.load(sys.stdin)["target_directory"])')"
BIN="$TARGET/release"

BBOX="${RECTILIS_SOC10_BBOX:-}"
if [[ -z "$BBOX" ]]; then
    SOC="${1:-${RECTILIS_SOC10:-}}"
    if [[ -z "$SOC" ]]; then
        SOC="$BIG/soc-10g.oas"
        MADE+=("$SOC")
        "$BIN/gen-soc" --out "$SOC" --target-bytes 10G --seed 1 >/dev/null
    fi
    BBOX="$BIG/$(basename "${SOC%.oas}")-bbox.oas"
    MADE+=("$BBOX")
    "$BIN/rectilis" --quiet rewrite --strict --bounding-boxes --overwrite "$SOC" -o "$BBOX" \
        >/dev/null
    # The source is not needed again; a generated one goes now, to halve the disk held.
    if [[ "${MADE[0]}" == "$SOC" ]]; then
        rm -f "$SOC" "$SOC.rctidx" "$SOC.rctidx.lock"
    fi
fi

python3 -u - "$BIN/rectilis-view" "$BIN/rectilis" "$BBOX" "$WORK" "$OUT" <<'PY'
import json, os, subprocess, sys
from pathlib import Path

view, rectilis, layout = sys.argv[1], sys.argv[2], sys.argv[3]
work, out = Path(sys.argv[4]), Path(sys.argv[5])
SIZE = (960, 600)  # recorded at the size shown: no scaling, so the window's text stays sharp
FPS = 20
gb = os.path.getsize(layout) / 1e9


def record(name, steps, *extra):
    """Plays `steps` headless with `--record`; returns the report and the manifest."""
    script, rec, report = work / f"{name}.json", work / name, work / f"{name}-report.json"
    script.write_text(json.dumps({"steps": steps}))
    subprocess.run([view, "--bench", str(script), "--json", str(report), "--record", str(rec),
                    "--size", f"{SIZE[0]}x{SIZE[1]}", *extra, layout], check=True)
    r = json.loads(report.read_text())
    m = json.loads((rec / "frames.json").read_text())
    print(f"{name}: {m['frames_drawn']} frames drawn, {len(m['frames'])} written, readback "
          f"p50 {r['record']['readback_ms']['p50']:.1f} ms")
    return r, m, rec


def encode(name, rec, m, caption, t0, t1, hold_ms=1500):
    """The pictures from `t0` to `t1` ms of the run at FPS frames a second, each frame the last
    picture drawn by then, the last one held for `hold_ms`, with `caption(ms)` at the foot."""
    frames = m["frames"]
    seq = []  # (picture, ms of the run shown, duration ms)
    step = 1000 / FPS
    k = 0
    while t0 + k * step <= t1:
        t = t0 + k * step
        i = max((j for j, f in enumerate(frames) if f["ms"] <= t), default=0)
        if seq and seq[-1][0] == i:
            seq[-1][2] += step
        else:
            seq.append([i, t, step])
        k += 1
    seq[-1][2] += hold_ms
    stamped = work / f"{name}-stamped"
    stamped.mkdir(exist_ok=True)
    args = ["img2webp", "-loop", "0"]
    for n, (i, t, d) in enumerate(seq):
        png = stamped / f"{n:05}.png"
        # The run's time at the moment this frame stands for: the picture's own time, which is
        # when it was drawn.
        shown = frames[i]["ms"]
        subprocess.run(["magick", str(rec / frames[i]["file"]), "-gravity", "SouthEast",
                        "-background", "#0d1117", "-splice", "0x28",
                        "-fill", "#e6edf3", "-pointsize", "17", "-annotate", "+12+5",
                        caption(shown), str(png)], check=True)
        args += ["-d", str(round(d)), "-lossy", "-q", "50", "-m", "4", str(png)]
    target = out / f"{name}.webp"
    subprocess.run([*args, "-o", str(target)], check=True, capture_output=True)
    print(f"{target.name}: {len(seq)} frames, {t1 - t0:.0f} ms of the run, "
          f"{target.stat().st_size / 1e6:.2f} MB")


# The file's own index, for the warm run and for the top's box; the cold open is given another.
subprocess.run([rectilis, "--quiet", "index", layout], check=True, stdout=subprocess.DEVNULL)
top = json.loads(subprocess.run([rectilis, "view", layout], check=True, capture_output=True,
                                text=True).stdout)["box"]
x1, y1, x2, y2 = top
die = x2 - x1
# A point inside a logic block of the core, where the zooms end: found by looking at the seed 1,
# 10 GB file, and kept fixed so that a run draws the same pictures as the last one.
cx, cy = x1 + 0.500730 * die, y1 + 0.500698 * die
w = die * 1.15
# The view the fit gives, moved by less than a pixel so that its middle is that point: a zoom
# about the middle then ends there.
centre = {"window": {"rect": [round(cx - w / 2), round(cy - w / 2),
                              round(cx + w / 2), round(cy + w / 2)]}}
zoom = {"zoom": {"factor": w / 8_000, "frames": 360}}  # die to 8 um across, 6 s at 60 Hz


def since_open(state):
    return lambda ms: f"{gb:.1f} GB OASIS, {state}    {ms / 1000:5.2f} s after open"


# A cold open: no index yet (it is built into the work folder and dropped with it). The window
# draws the die from the name tables, then the cells it decodes, and goes down to standard cells
# while the build runs; until the index is published a cell is drawn as its outline.
r, m, rec = record("open", [{"fit": {}}, {"wait": {"seconds": 2.6}}, centre, zoom,
                            {"settle": {"timeout_s": 30}}, {"wait": {"seconds": 1}}, {"close": {}}],
                   "--index", str(work / "cold.rctidx"))
print(f"open: outline at {r['tops_outlined_ms']:.0f} ms, top decoded at "
      f"{r['tops_decoded_ms']:.0f} ms (recorded run)")
encode("open", rec, m, since_open("no index yet"), 0, m["frames"][-1]["ms"], hold_ms=2000)

# Warm: the index built, then the die down to standard cells.
r, m, rec = record("zoom", [
    {"fit": {}}, {"wait_ready": {}}, centre, {"settle": {"timeout_s": 60}},
    {"wait": {"seconds": 0.6}}, zoom, {"settle": {"timeout_s": 60}}, {"wait": {"seconds": 0.5}},
])
print("zoom: settles " + ", ".join(f"{s['label']} {s['ms']:.0f} ms" for s in r["settles"]))
# It starts at the first complete view of the die: the open itself is what open.webp shows, and
# the caption still counts from the open.
encode("zoom", rec, m, since_open("indexed"), r["first_complete_ms"], m["frames"][-1]["ms"],
       hold_ms=1200)
PY

ls -l "$OUT"
