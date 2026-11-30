#!/usr/bin/env bash
# Benchmarks one layout file and appends a row per measurement to bench/out/RESULTS.md.
#
# Usage: bench/run.sh <file> [--machine "text"] [--kind text] [--repeat N] [--whole-die]
#                            [--window label=x1,y1,x2,y2]...
#
# Measurements, each run under /usr/bin/time (-l on macOS, -v on Linux):
#   1. rectilis index (cold) rectilis index --force --json: the index built from nothing
#   2. rectilis stats, rectilis info
#                          against the index just built (warm, median of N)
#   3. rectilis render       central windows of 9 %, 1 % and 0.01 % of the top's area, and each
#                          --window, 1024 px wide, and each --window again 2048 px wide (warm,
#                          median of N). Each note carries what the window held: shapes,
#                          densities, cell boxes and the level-of-detail counters of the
#                          render's JSON.
#   4. rectilis clip         the 1 % and 0.01 % windows, written to a scratch OASIS file
#   With --whole-die: rectilis render of the whole top at 256, 1024, 2048 and 4096 pixels wide
#   (warm); a render the memory budget refuses is recorded as FAILED, not skipped.
# See bench/README.md for what each one means. Raw JSON goes to bench/out/ (git-ignored).
#
# Environment: RECTILIS_BIN (default target/release/rectilis), RECTILIS_RESULTS (default
# bench/out/RESULTS.md, which is not committed: the file the rows go to, created with its header
# when it is missing). The binary must be a release build.
set -euo pipefail

cd "$(dirname "${BASH_SOURCE[0]}")/.."
ROOT="$PWD"

usage() {
  echo 'usage: bench/run.sh <file> [--machine "text"] [--kind text] [--repeat N] [--whole-die] [--window label=x1,y1,x2,y2]...' >&2
  exit 2
}

file=""
machine=""
kind=""
repeat=3
whole_die=0
windows=()
while [[ $# -gt 0 ]]; do
  case "$1" in
    --machine) [[ $# -ge 2 ]] || usage; machine="$2"; shift 2 ;;
    --kind) [[ $# -ge 2 ]] || usage; kind="$2"; shift 2 ;;
    --repeat) [[ $# -ge 2 ]] || usage; repeat="$2"; shift 2 ;;
    --whole-die) whole_die=1; shift ;;
    --window) [[ $# -ge 2 && "$2" == *=*,*,*,* ]] || usage; windows+=("$2"); shift 2 ;;
    -*) usage ;;
    *) [[ -z "$file" ]] || usage; file="$1"; shift ;;
  esac
done
[[ -n "$file" && -f "$file" ]] || { echo "bench/run.sh: no such file: ${file:-<none>}" >&2; usage; }
[[ "$repeat" =~ ^[1-9][0-9]*$ ]] || { echo "bench/run.sh: --repeat needs a positive number" >&2; exit 2; }

RECTILIS="${RECTILIS_BIN:-$ROOT/target/release/rectilis}"
[[ -x "$RECTILIS" ]] || { echo "bench/run.sh: build first: cargo build --release -p rectilis-cli (no $RECTILIS)" >&2; exit 1; }

OUT="$ROOT/bench/out"
RESULTS="${RECTILIS_RESULTS:-$OUT/RESULTS.md}"
mkdir -p "$OUT"

case "$(uname -s)" in
  Darwin) os=macos; time_flag=-l ;;
  Linux) os=linux; time_flag=-v ;;
  *) echo "bench/run.sh: only macOS and Linux are supported" >&2; exit 1 ;;
esac

if [[ -z "$machine" ]]; then
  if [[ $os == macos ]]; then
    machine="$(sysctl -n machdep.cpu.brand_string), $(( $(sysctl -n hw.memsize) / 1073741824 )) GiB RAM, $(sysctl -n hw.ncpu) threads"
  else
    machine="$(awk -F: '/model name/ {gsub(/^ +/, "", $2); print $2; exit}' /proc/cpuinfo), $(awk '/MemTotal/ {printf "%d", $2 / 1048576}' /proc/meminfo) GiB RAM, $(nproc) threads"
  fi
fi

base="$(basename "$file")"
bytes="$(wc -c < "$file" | tr -d ' ')"
# Synthetic files carry the RECTILIS_SYNTHETIC file property (gen-large); `rectilis info` reads it through
# the file's name tables, so the label comes from the file and not from its name.
info_json="$("$RECTILIS" info --json --quiet "$file")" || { echo "bench/run.sh: rectilis info failed on $file; cannot tell whether it is synthetic" >&2; exit 1; }
# `properties` is null for GDSII (which has no file properties: "no") and when an OASIS file's
# properties cannot be read (a gzip-wrapped file): the label is then "unknown", not "no". The JSON goes in on stdin because it can be large.
synthetic="$(printf '%s' "$info_json" | python3 -I -c 'import json,sys; d=json.load(sys.stdin); p=d.get("properties"); print(("no" if d.get("format") == "gdsii" else "unknown") if p is None else "yes" if any(q["name"] == "RECTILIS_SYNTHETIC" for q in p) else "no")')"
date_utc="$(date -u +%Y-%m-%d)"

# The results file is created with its header when it is missing: the rows it carries are this
# machine's own record, not part of the repository.
if [[ ! -f "$RESULTS" ]]; then
  mkdir -p "$(dirname "$RESULTS")"
  cat > "$RESULTS" <<'RESULTS_HEADER'
# Benchmark results

One row per measurement, appended by `bench/run.sh` and `bench/view.sh`. `bench/README.md` says
how to reproduce each measurement and what it means. Every row is a timing on one machine, named
in its `machine` column, so a row is this run's record and not a figure another machine would
reproduce; `RECTILIS_RESULTS` names another file to append to.

| date | machine | file | bytes | kind | synthetic? | measurement | wall s | peak RSS MiB | RssAnon MiB (Linux) | footprint MiB (macOS) | notes |
| ---- | ------- | ---- | ----- | ---- | ---------- | ----------- | ------ | ------------ | ------------------- | --------------------- | ----- |
RESULTS_HEADER
fi

# json_get <file> <python expression over d>: one value out of a JSON file.
json_get() { python3 -I -c 'import json,sys; d=json.load(open(sys.argv[1])); print(eval(sys.argv[2]))' "$1" "$2"; }

# timed <slug> <command...>: runs the command, stdout to $OUT/<base>.<slug>.json and the time
# report to $OUT/<base>.<slug>.time. Sets t_wall (s), t_rss and t_footprint (MiB; footprint is
# macOS only, empty elsewhere).
timed() {
  local slug="$1"; shift
  local stem="$OUT/$base.$slug"
  local status=0
  /usr/bin/time "$time_flag" -o "$stem.time" "$@" > "$stem.json" 2> "$stem.err" || status=$?
  (( status == 0 )) || return 1
  if [[ $os == macos ]]; then
    t_wall="$(awk '/ real / {print $1}' "$stem.time")"
    t_rss="$(awk '/maximum resident set size/ {printf "%.0f", $1 / 1048576}' "$stem.time")"
    t_footprint="$(awk '/peak memory footprint/ {printf "%.0f", $1 / 1048576}' "$stem.time")"
  else
    t_wall="$(awk -F': ' '/Elapsed \(wall clock\)/ {n = split($2, p, ":"); s = 0; for (i = 1; i <= n; i++) s = s * 60 + p[i]; print s}' "$stem.time")"
    t_rss="$(awk -F': ' '/Maximum resident set size/ {printf "%.0f", $2 / 1024}' "$stem.time")"
    t_footprint=""
  fi
  return "$status"
}

# row <measurement> <wall s> <peak RSS MiB> <RssAnon MiB> <footprint MiB> <notes>
row() {
  # A results file without a final newline would glue this row onto its last line.
  [[ ! -s "$RESULTS" || -z "$(tail -c 1 "$RESULTS")" ]] || echo >> "$RESULTS"
  printf '| %s | %s | %s | %s | %s | %s | %s | %s | %s | %s | %s | %s |\n' \
    "$date_utc" "$machine" "$base" "$bytes" "$kind" "$synthetic" "$1" "$2" "$3" "$4" "$5" "$6" >> "$RESULTS"
}

median() { python3 -I -c 'import sys,statistics; print("%.3f" % statistics.median(float(x) for x in sys.argv[1:]))' "$@"; }

# render_summary <json>: what a render drew, from its JSON.
render_summary() {
  json_get "$1" '", ".join(["shapes %d, densities %d, cell boxes %d" % (d["shapes"], d["densities"], d["cell_boxes"])] + ["%s %d" % (k.replace("_", " "), v) for k, v in sorted(d.get("lod", {}).items())])'
}

# clip_summary <json>: what a clip wrote.
clip_summary() {
  json_get "$1" '"%d shapes, %d texts, %d instances kept, %d flattened, %d bytes out" % (d["shapes"], d["texts"], d["instances_kept"], d["instances_flattened"], d["bytes_out"])'
}

# warm <measurement> <slug> <notes> <command...>: the median wall time over $repeat runs; the
# memory columns are the largest seen. A command that fails (a render the memory budget refuses,
# say) is recorded as such, with the first line of its stderr, and the run goes on.
# Set summary=render_summary or clip_summary to add what the last run produced to the note.
warm() {
  local label="$1" slug="$2" notes="$3"; shift 3
  local walls=() rss=0 foot="" extra=""
  for _ in $(seq "$repeat"); do
    if ! timed "$slug" "$@"; then
      row "$label" "FAILED" "" "" "" "$notes; nonzero exit: $(head -n 1 "$OUT/$base.$slug.err" | tr '|' '/')"
      return 0
    fi
    walls+=("$t_wall")
    (( t_rss > rss )) && rss="$t_rss"
    if [[ -n "$t_footprint" ]] && { [[ -z "$foot" ]] || (( t_footprint > foot )); }; then foot="$t_footprint"; fi
  done
  [[ -z "${summary:-}" ]] || extra="; $($summary "$OUT/$base.$slug.json")"
  row "$label" "$(median "${walls[@]}")" "$rss" "" "$foot" "median of $repeat; $notes$extra"
}

echo "== $base ($bytes bytes, synthetic: $synthetic)" >&2

# 1. cold index build. The index file is removed first so that nothing is reused.
rm -f "$file.rctidx"
echo "-- rectilis index (cold)" >&2
timed index "$RECTILIS" index --force --json --quiet "$file"
idx="$OUT/$base.index.json"
# What the file is: real data, or synthetic with or without instances (--kind overrides).
if [[ -z "$kind" ]]; then
  if [[ $synthetic == unknown ]]; then
    kind=unknown
  elif [[ $synthetic == no ]]; then
    kind=real
  elif (( $(json_get "$idx" 'd["instances"]') > 0 )); then
    kind=hierarchical
  else
    kind=flat
  fi
fi

anon="$(json_get "$idx" 'round(d.get("rss_anon_bytes", 0) / 1048576)')"
[[ $os == linux ]] || anon=""
row "rectilis index (cold)" "$t_wall" "$t_rss" "$anon" "$t_footprint" \
  "$(json_get "$idx" '"index %d bytes (%.3f of source: tiles %.3f, tables %.4f), %d cells, %d instances, strict=%s, tiled cells %d; instance blocks %d bytes%s; amended disk bound (source + 16 per instance + 160 per cell + 64 KiB) %d, index %s it by %d; build disk peak %d bytes (%.2f of source, %.2f of source past the index)" % (d["index_bytes"], d["index_bytes"] / d["source_bytes"], d["tile_ratio"], d["tables_ratio"], d["cells"], d["instances"], d["strict"], d["tiled_cells"], d["instance_bytes"], (" (%.2f per instance)" % (d["instance_bytes"] / d["instances"])) if d["instances"] >= 1000 else "", d["source_bytes"] + 16 * d["instances"] + 160 * d["cells"] + 65536, "over" if d["index_bytes"] > d["source_bytes"] + 16 * d["instances"] + 160 * d["cells"] + 65536 else "within", abs(d["index_bytes"] - (d["source_bytes"] + 16 * d["instances"] + 160 * d["cells"] + 65536)), d["work_peak_bytes"], d["work_peak_bytes"] / d["source_bytes"], (d["work_peak_bytes"] - d["index_bytes"]) / d["source_bytes"])')"

# 2. warm stats and info. The index exists, so every run is warm in that sense; there is no
# cold-cache run (see bench/README.md).
echo "-- rectilis stats, rectilis info (warm)" >&2
summary=""
warm "rectilis stats (warm)" stats "index open and per-layer counts" "$RECTILIS" stats --json --quiet "$file"
warm "rectilis info (warm)" info "index header and source features" "$RECTILIS" info --json --quiet "$file"

# 3 and 4. renders and clips over windows of the first top
stats="$OUT/$base.stats.json"
top="$(json_get "$stats" 'd["tops"][0]["name"]')"
window() { # fraction of the area, as a number between 0 and 1
  json_get "$stats" "(lambda b, s: '%d,%d,%d,%d' % (round((b[0]+b[2])/2 - (b[2]-b[0])*s/2), round((b[1]+b[3])/2 - (b[3]-b[1])*s/2), round((b[0]+b[2])/2 + (b[2]-b[0])*s/2), round((b[1]+b[3])/2 + (b[3]-b[1])*s/2)))(d['tops'][0]['bbox'], $1 ** 0.5)"
}
png="$OUT/$base.png"
clipped="$OUT/$base.clip.oas"
labels=("central 9% window" "central 1% window" "central 0.01% window")
boxes=("$(window 0.09)" "$(window 0.01)" "$(window 0.0001)")
for w in ${windows[@]+"${windows[@]}"}; do labels+=("window ${w%%=*}"); boxes+=("${w#*=}"); done
summary=render_summary
for i in "${!labels[@]}"; do
  echo "-- rectilis render ${labels[$i]} (${boxes[$i]})" >&2
  warm "rectilis render ${labels[$i]} (warm)" "render$i" "top $top, box ${boxes[$i]}, 1024 px wide" \
    "$RECTILIS" render "$file" --top "$top" --box "${boxes[$i]}" --png "$png" --width 1024 --json --quiet
done
# Named windows are also rendered 2048 px wide (the pan/zoom sweep: 1024 and 2048 px).
summary=render_summary
for i in "${!labels[@]}"; do
  [[ "${labels[$i]}" == "window "* ]] || continue
  echo "-- rectilis render ${labels[$i]} (${boxes[$i]}) at 2048 px" >&2
  warm "rectilis render ${labels[$i]} 2048 px (warm)" "render${i}w2048" "top $top, box ${boxes[$i]}, 2048 px wide" \
    "$RECTILIS" render "$file" --top "$top" --box "${boxes[$i]}" --png "$png" --width 2048 --json --quiet
done
summary=clip_summary
for i in 1 2; do
  echo "-- rectilis clip ${labels[$i]} (${boxes[$i]})" >&2
  warm "rectilis clip ${labels[$i]} (warm)" "clip$i" "top $top, box ${boxes[$i]}, scratch OASIS output" \
    "$RECTILIS" clip "$file" --top "$top" --box "${boxes[$i]}" -o "$clipped" --json --quiet
  rm -f "$clipped"
done

# Whole-die renders (the first view), at four sizes
summary=render_summary
if (( whole_die )); then
  full="$(json_get "$stats" "'%d,%d,%d,%d' % tuple(d['tops'][0]['bbox'])")"
  for px in 256 1024 2048 4096; do
    echo "-- rectilis render whole die at $px px" >&2
    warm "rectilis render whole die $px px (warm)" "die$px" "top $top, box $full" \
      "$RECTILIS" render "$file" --top "$top" --box "$full" --png "$png" --width "$px" --json --quiet
  done
fi
rm -f "$png"
echo "done; rows appended to $RESULTS" >&2
