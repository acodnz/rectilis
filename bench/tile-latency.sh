#!/usr/bin/env bash
# Per-tile latency of `rectilis render` on one layout file: the cost of one 256 x 256 viewer tile.
#
# Usage: bench/tile-latency.sh FILE [--top NAME] [--levels N] [--per-level N]
#
# The sweep: level 0 is the whole die (a square window of the die's longer side), and each level
# halves the window's side, down to level 14, 1/16,384 of the die's width. Each level has eight
# windows (--per-level), at fixed pseudo-random positions inside the die's box, so a run is
# repeatable. Every window is one `rectilis render --json` process drawing 256 x 256 pixels, warm
# (the index is built first and the page cache is not dropped), and its wall time is the process's
# from start to exit, index open included (`phase_ms` splits that).
#
# Output on stdout: one tab-separated row per window (level, window, box, wall_ms, open_ms,
# draw_ms, tiles_read, shapes, densities, cell_rasters_built, instances_visited, coverage_grids,
# tiles_from_coverage, tiles_from_fine_coverage, tiles_summarised), then a `# level`
# summary line per level (median and maximum wall time). `instances_visited` is empty when the
# render's JSON does not carry it: it is a `QueryStats` counter that `render --json` does not
# print, so the column is blank. `coverage_grids` counts the `CoverageGrid`s delivered, and the
# three `tiles_*` columns count the tile parts answered from stored coverage grids, from fine
# grids and from their summaries alone (none of them read the part's shapes); they show which
# path a level takes. A render that fails is a row with its wall time
# and `FAILED` in the shapes column, and the sweep goes on.
#
# Environment: RECTILIS_BIN (default target/release/rectilis, a release build). Machine load matters:
# the script prints the one-minute load average before and after, and a run on a busy machine
# should be repeated when it is quiet.
set -euo pipefail

ORIG_PWD="$PWD"
cd "$(dirname "${BASH_SOURCE[0]}")/.."
ROOT="$PWD"

usage() {
  echo 'usage: bench/tile-latency.sh FILE [--top NAME] [--levels N] [--per-level N]' >&2
  exit 2
}

file=""
top=""
levels=14
per_level=8
while [[ $# -gt 0 ]]; do
  case "$1" in
    --top) [[ $# -ge 2 ]] || usage; top="$2"; shift 2 ;;
    --levels) [[ $# -ge 2 ]] || usage; levels="$2"; shift 2 ;;
    --per-level) [[ $# -ge 2 ]] || usage; per_level="$2"; shift 2 ;;
    -*) usage ;;
    *) [[ -z "$file" ]] || usage; file="$1"; shift ;;
  esac
done
[[ "$file" == /* || -z "$file" ]] || file="$ORIG_PWD/$file"
[[ -n "$file" && -f "$file" ]] || { echo "bench/tile-latency.sh: no such file: ${file:-<none>}" >&2; usage; }
[[ "$levels" =~ ^[0-9]+$ && "$per_level" =~ ^[1-9][0-9]*$ ]] || usage

RECTILIS="${RECTILIS_BIN:-$ROOT/target/release/rectilis}"
[[ -x "$RECTILIS" ]] || { echo "bench/tile-latency.sh: build first: cargo build --release -p rectilis-cli (no $RECTILIS)" >&2; exit 1; }

# Confirm the index is fresh (building it if it is not), so no window pays for a build.
"$RECTILIS" index --json --quiet "$file" > /dev/null
echo "# file $file; load before: $(uptime | sed 's/.*load averages*: //')" >&2

python3 -I - "$RECTILIS" "$file" "$top" "$levels" "$per_level" <<'PY'
import atexit, json, os, shutil, statistics, subprocess, sys, tempfile, time

rectilis, path, top, levels, per_level = sys.argv[1], sys.argv[2], sys.argv[3], int(sys.argv[4]), int(sys.argv[5])
base = [rectilis, "--json", "--quiet"]

stats = json.loads(subprocess.run(base + ["stats", path], check=True, capture_output=True, text=True).stdout)
tops = stats["tops"]
if top:
    tops = [t for t in tops if t["name"] == top]
if len(tops) != 1:
    sys.exit("bench/tile-latency.sh: pick one top cell with --top (found %s)" % [t["name"] for t in stats["tops"]])
x1, y1, x2, y2 = tops[0]["bbox"]
side0 = max(x2 - x1, y2 - y1)

# A fixed linear congruential generator, so the same file gives the same windows.
state = 0x2545F4914F6CDD1D
def rnd():
    global state
    state = (state * 6364136223846793005 + 1442695040888963407) & 0xFFFFFFFFFFFFFFFF
    return (state >> 11) / float(1 << 53)

print("level\twindow\tbox\twall_ms\topen_ms\tdraw_ms\ttiles_read\tshapes\tdensities\tcell_rasters_built\tinstances_visited\tcoverage_grids\ttiles_from_coverage\ttiles_from_fine_coverage\ttiles_summarised")
tmpdir = tempfile.mkdtemp(prefix="tile-latency-")
atexit.register(shutil.rmtree, tmpdir, True)
png = os.path.join(tmpdir, "tile.png")
summary = []
for level in range(levels + 1):
    side = max(side0 >> level, 1)
    walls = []
    failed = 0
    for w in range(per_level):
        if level == 0:
            bx, by = x1, y1
        else:
            bx = x1 + int(rnd() * max((x2 - x1) - side, 0))
            by = y1 + int(rnd() * max((y2 - y1) - side, 0))
        box = "%d,%d,%d,%d" % (bx, by, bx + side, by + side)
        cmd = base + ["render", path, "--box", box, "--png", png, "--width", "256", "--height", "256"]
        if top:
            cmd += ["--top", top]
        t0 = time.perf_counter()
        r = subprocess.run(cmd, capture_output=True, text=True)
        wall = (time.perf_counter() - t0) * 1000.0
        if r.returncode != 0:
            print("%d\t%d\t%s\t%.0f\t\t\t\tFAILED\t\t\t\t\t\t\t" % (level, w, box, wall))
            failed += 1
            continue
        d = json.loads(r.stdout)
        lod = d["lod"]
        walls.append(wall)
        print("%d\t%d\t%s\t%.0f\t%d\t%d\t%d\t%d\t%d\t%d\t%s\t%s\t%s\t%s\t%s" % (
            level, w, box, wall, d["phase_ms"]["open"], d["phase_ms"]["draw"], lod["tiles_read"],
            d["shapes"], d["densities"], lod["cell_rasters_built"], lod.get("instances_visited", ""),
            lod.get("coverage_grids", ""), lod.get("tiles_from_coverage", ""),
            lod.get("tiles_from_fine_coverage", ""), lod.get("tiles_summarised", "")))
        sys.stdout.flush()
    if walls:
        summary.append("# level %d: median %.0f ms, max %.0f ms (side %d dbu), %d failed" % (level, statistics.median(walls), max(walls), side, failed))
    else:
        summary.append("# level %d: all %d windows failed" % (level, failed))
print("\n".join(summary))
PY
echo "# load after: $(uptime | sed 's/.*load averages*: //')" >&2
