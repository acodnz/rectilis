#!/usr/bin/env bash
# Benchmarks the viewer on one layout file and appends a row per finished run to the results
# file (bench/out/RESULTS.md, or RECTILIS_RESULTS).
#
# Usage: bench/view.sh <file> [--machine "text"] [--budget BYTES] [--kind text] [--repeat N]
#                             [--scratch DIR] [--no-cold] [--no-warm] [--window] [--no-close]
#                             [--preview] [--allow-busy]
#
# Runs, each a separate `rectilis-view --bench` process under /usr/bin/time (-l on macOS, -v on Linux),
# with RECTILIS_COUNT_HEAP=1 so that every run reports its peak live heap:
#   1. cold open           bench/view-cold.json, the index built into the scratch directory
#                          (--index), so the file's own index is never touched; the scratch index
#                          is deleted afterwards
#   2. warm headless sweep bench/view-sweep.json against the file's own index, --repeat N times
#                          (default 3). Refused unless that index is fresh: a warm sweep must never
#                          build the file's own index (build it first with `rectilis index FILE`)
#   3. warm windowed sweep only with --window: the same script in a real window (--bench-window),
#                          once. It opens a window on the desktop, so it is off by default. Not run
#                          while the screen is locked (macOS): a window with no surface presents
#                          nothing and its frame intervals mean nothing (see bench/README.md)
#   0. preview (--preview) bench/view-density.json: the first 45 s of a cold open into the scratch
#                          directory, then a close: the preview's timeline without the whole build
#   4. close               a cold open closed when the build reaches its Scan, Tiles and Publish
#                          phases, one run each, into the scratch directory; the leftover files are
#                          checked and deleted
# A run that exits nonzero, is killed or writes no JSON appends no row: the script stops there.
# Before each run the script checks that no cargo, rustc, rectilis or Linux gate process is running
# (--allow-busy records them instead) and that the disk keeps 15 GiB free with room for a build.
# Raw JSON and time reports go to bench/out/ (git-ignored).
#
# Environment: RECTILIS_VIEW_BIN (default target/release/rectilis-view, built with
# `cargo build --release -p rectilis-viewer --features count-heap`), RECTILIS_BIN (default
# target/release/rectilis, for `rectilis info`).
set -euo pipefail

cd "$(dirname "${BASH_SOURCE[0]}")/.."
ROOT="$PWD"

usage() {
  echo 'usage: bench/view.sh <file> [--machine "text"] [--budget BYTES] [--kind text] [--repeat N] [--scratch DIR] [--no-cold] [--no-warm] [--window] [--no-close] [--preview] [--allow-busy]' >&2
  exit 2
}

file=""
machine=""
budget=$((2 << 30))
kind=""
repeat=3
scratch="$ROOT/bench/out/scratch"
do_cold=1
do_warm=1
do_preview=0
do_window=0
do_close=1
allow_busy=0
while [[ $# -gt 0 ]]; do
  case "$1" in
    --machine) [[ $# -ge 2 ]] || usage; machine="$2"; shift 2 ;;
    --budget) [[ $# -ge 2 ]] || usage; budget="$2"; shift 2 ;;
    --kind) [[ $# -ge 2 ]] || usage; kind="$2"; shift 2 ;;
    --repeat) [[ $# -ge 2 ]] || usage; repeat="$2"; shift 2 ;;
    --scratch) [[ $# -ge 2 ]] || usage; scratch="$2"; shift 2 ;;
    --no-cold) do_cold=0; shift ;;
    --no-warm) do_warm=0; shift ;;
    --preview) do_preview=1; shift ;;
    --window) do_window=1; shift ;;
    --no-window) do_window=0; shift ;;
    --no-close) do_close=0; shift ;;
    --allow-busy) allow_busy=1; shift ;;
    -*) usage ;;
    *) [[ -z "$file" ]] || usage; file="$1"; shift ;;
  esac
done
[[ -n "$file" && -f "$file" ]] || { echo "bench/view.sh: no such file: ${file:-<none>}" >&2; usage; }
[[ "$repeat" =~ ^[1-9][0-9]*$ ]] || { echo "bench/view.sh: --repeat needs a positive number" >&2; exit 2; }
[[ "$budget" =~ ^[1-9][0-9]*$ ]] || { echo "bench/view.sh: --budget needs a number of bytes" >&2; exit 2; }

VIEW="${RECTILIS_VIEW_BIN:-$ROOT/target/release/rectilis-view}"
RECTILIS="${RECTILIS_BIN:-$ROOT/target/release/rectilis}"
[[ -x "$VIEW" ]] || { echo "bench/view.sh: build first: cargo build --release -p rectilis-viewer --features count-heap (no $VIEW)" >&2; exit 1; }
[[ -x "$RECTILIS" ]] || { echo "bench/view.sh: build first: cargo build --release -p rectilis-cli (no $RECTILIS)" >&2; exit 1; }

OUT="$ROOT/bench/out"
RESULTS="${RECTILIS_RESULTS:-$OUT/RESULTS.md}"
mkdir -p "$OUT" "$scratch"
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

case "$(uname -s)" in
  Darwin) os=macos; time_flag=-l ;;
  Linux) os=linux; time_flag=-v ;;
  *) echo "bench/view.sh: only macOS and Linux are supported" >&2; exit 1 ;;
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
date_utc="$(date -u +%Y-%m-%d)"

# json_get <file> <python expression over d>: one value out of a JSON file.
json_get() { python3 -I -c 'import json,sys; d=json.load(open(sys.argv[1])); print(eval(sys.argv[2]))' "$1" "$2"; }

info="$OUT/$base.view-info.json"
"$RECTILIS" info --json --quiet "$file" > "$info" || { echo "bench/view.sh: rectilis info failed on $file" >&2; exit 1; }
synthetic="$(json_get "$info" '(("no" if d.get("format") == "gdsii" else "unknown") if d.get("properties") is None else "yes" if any(q["name"] == "RECTILIS_SYNTHETIC" for q in d["properties"]) else "no")')"
fresh="$(json_get "$info" '"yes" if (d.get("index") or {}).get("fresh") else "no"')"
if [[ -z "$kind" ]]; then
  if [[ $synthetic == no ]]; then kind=real
  elif [[ $synthetic == unknown ]]; then kind=unknown
  elif [[ $fresh == yes ]] && (( $(json_get "$info" 'd["index"]["instances"] or 0') > 0 )); then kind=hierarchical
  elif [[ $fresh == yes ]]; then kind=flat
  else kind=unknown
  fi
fi

# busy: what heavy work is running besides this script, and the load average.
busy() {
  local procs
  procs="$( { ps -axo comm= | grep -E '(^|/)(cargo|rustc|rectilis|rectilis-view|gen-large)$' | sed 's|.*/||'; pgrep -f 'linux-gate' >/dev/null && echo linux-gate; } | sort | uniq -c | awk '{printf "%s%s x%s", (NR > 1 ? ", " : ""), $2, $1}' || true)"
  local load
  if [[ $os == macos ]]; then load="$(sysctl -n vm.loadavg | awk '{print $2}')"; else load="$(cut -d' ' -f1 /proc/loadavg)"; fi
  printf '%s|%s' "${procs:-none}" "$load"
}

# load1: the one-minute load average.
load1() {
  if [[ $os == macos ]]; then sysctl -n vm.loadavg | awk '{print $2}'; else cut -d' ' -f1 /proc/loadavg; fi
}
if [[ $os == macos ]]; then cores="$(sysctl -n hw.ncpu)"; else cores="$(nproc)"; fi

# quiet <label>: refuses to time a run while other heavy work runs (unless --allow-busy), waits up
# to 5 minutes for the one-minute load to fall to the number of cores (the run before this one
# leaves its own load behind), and sets quiet_note to what was running and the load.
quiet() {
  local waited=0
  while (( waited < 300 )) && awk -v l="$(load1)" -v c="$cores" 'BEGIN { exit !(l > c) }'; do
    sleep 5; waited=$(( waited + 5 ))
  done
  local b; b="$(busy)"
  local procs="${b%%|*}" load="${b##*|}"
  if [[ "$procs" != none ]]; then
    if (( ! allow_busy )); then
      echo "bench/view.sh: not timing $1 while these run: $procs (--allow-busy to go on)" >&2
      exit 1
    fi
    quiet_note="busy: $procs; load $load"
  else
    quiet_note="nothing else heavy running; load $load"
  fi
  (( waited == 0 )) || quiet_note="$quiet_note after waiting ${waited} s for it to fall"
}

# room <need bytes>: stops unless the disk under the scratch directory and the file keeps 15 GiB
# free after `need` more bytes.
room() {
  local need="$1" dir free
  for dir in "$scratch" "$(dirname "$file")"; do
    free="$(df -Pk "$dir" | awk 'NR == 2 {print $4 * 1024}')"
    if (( free < need + (15 << 30) )); then
      echo "bench/view.sh: $dir has $(( free >> 30 )) GiB free; a run here needs $(( need >> 30 )) GiB and 15 GiB must stay free" >&2
      exit 1
    fi
  done
}

# timed <slug> <command...>: runs the command under /usr/bin/time with the live heap counted, its
# stdout and stderr to $OUT/<base>.<slug>.out and .err, and the time report to .time. Sets t_wall
# (s), t_rss and t_footprint (MiB; footprint is macOS only). Nonzero if the command failed or wrote
# no JSON.
timed() {
  local slug="$1"; shift
  local stem="$OUT/$base.$slug"
  local status=0
  rm -f "$stem.json"
  RECTILIS_COUNT_HEAP=1 /usr/bin/time "$time_flag" -o "$stem.time" "$@" > "$stem.out" 2> "$stem.err" || status=$?
  if (( status != 0 )); then
    echo "bench/view.sh: $slug exited with $status; see $stem.err" >&2
    return 1
  fi
  if [[ ! -s "$stem.json" ]] || ! json_get "$stem.json" 'd["ok"]' | grep -qx True; then
    echo "bench/view.sh: $slug wrote no finished report ($stem.json)" >&2
    return 1
  fi
  if [[ $os == macos ]]; then
    t_wall="$(awk '/ real / {print $1}' "$stem.time")"
    t_rss="$(awk '/maximum resident set size/ {printf "%.0f", $1 / 1048576}' "$stem.time")"
    t_footprint="$(awk '/peak memory footprint/ {printf "%.0f", $1 / 1048576}' "$stem.time")"
  else
    t_wall="$(awk -F': ' '/Elapsed \(wall clock\)/ {n = split($2, p, ":"); s = 0; for (i = 1; i <= n; i++) s = s * 60 + p[i]; print s}' "$stem.time")"
    t_rss="$(awk -F': ' '/Maximum resident set size/ {printf "%.0f", $2 / 1024}' "$stem.time")"
    t_footprint=""
  fi
  if [[ "$(json_get "$stem.json" 'd["peak_live_heap"]')" == None ]]; then
    echo "bench/view.sh: $slug has no peak_live_heap; build rectilis-view with --features count-heap" >&2
    return 1
  fi
}

# row <measurement> <json> <notes>: appends a row for a finished run.
row() {
  local anon=""
  [[ $os == linux ]] && anon="$(json_get "$2" 'round((d["rss_anon_peak_bytes"] or 0) / 1048576)')"
  [[ ! -s "$RESULTS" || -z "$(tail -c 1 "$RESULTS")" ]] || echo >> "$RESULTS"
  printf '| %s | %s | %s | %s | %s | %s | %s | %s | %s | %s | %s | %s |\n' \
    "$date_utc" "$machine" "$base" "$bytes" "$kind" "$synthetic" "$1" "$t_wall" "$t_rss" "$anon" "$t_footprint" "$3" >> "$RESULTS"
}

# The figures of a run, for its note. `f` prints a millisecond figure or "-".
summary_py='
f = lambda v: "-" if v is None else "%.0f" % v
fs = lambda s: "p50 %.1f / p95 %.1f / p99 %.1f / max %.1f ms (%d)" % (s["p50"], s["p95"], s["p99"], s["max"], s["count"])
ss = lambda s: "p50 %.0f / p95 %.0f / max %.0f ms (%d)" % (s["p50"], s["p95"], s["max"], s["count"])
parts = [
  "%s, budget %d MiB, canvas %s px at %sx, %s" % (d["mode"], d["memory_budget"] >> 20, "x".join(map(str, d["canvas"] or [])), d["pixels_per_point"], d["adapter"]),
  "built %s" % ("yes" if d["built"] else "no"),
  "open %s, first outline %s, tops outlined %s (in a complete frame %s), tops decoded %s, first density %s, first complete %s, ready %s, close %s ms" % tuple(f(d.get(k)) for k in ["open_ms", "first_outline_ms", "tops_outlined_ms", "tops_outlined_complete_ms", "tops_decoded_ms", "first_density_ms", "first_complete_ms", "ready_ms", "close_ms"]),
  "frame CPU " + fs(d["frame_ms"]),
]
if d["frame_ms_loading"]["count"]:
  parts.append("frame CPU while loading " + fs(d["frame_ms_loading"]))
if d["intervals"]:
  i = d["intervals"]
  parts.append("frame intervals %s, over 25 ms %d (%.2f %%), excluded %d, surface skipped %s" % (fs(i["ms"]), i["over_25ms"], 100 * i["share_over_25ms"], i["excluded"], d["surface_skipped"]))
parts.append("callback " + fs(d["prepare_ms"]) + ", callbacks %d of %d frames" % (d["callback_frames"], d["frames"]))
if d.get("ui_ms") and d["ui_ms"]["count"]:
  parts.append("UI run " + fs(d["ui_ms"]) + ", frames over 16.7 ms kept %d" % len(d["slow_frames"]))
if d["settle_ms"]["count"]:
  parts.append("settle to the view complete (index in use) " + ss(d["settle_ms"]) + ", worst levels " + ", ".join("%d: %.0f ms" % (l["level"], l["ms"]["max"]) for l in sorted(d["settle_by_level"], key=lambda l: -l["ms"]["max"])[:3]))
  parts.append("to the scheduler idle (margin included) " + ss(d["settle_idle_ms"]) + ", worst levels " + ", ".join("%d: %.0f ms" % (l["level"], l["idle_ms"]["max"]) for l in sorted(d["settle_by_level"], key=lambda l: -l["idle_ms"]["max"])[:3]))
loading = [s for s in d["settles"] if not s["ready"]]
if loading:
  parts.append("settles while loading: " + ", ".join("%s %d %s" % (s["label"], s["level"], "timed out" if s["timed_out"] else "%.0f ms" % s["ms"]) for s in loading))
timed_out = [s for s in d["settles"] if s["timed_out"] and s["ready"]]
if timed_out:
  parts.append("TIMED OUT settles (index in use): %d" % len(timed_out))
if d["stand_ins_loading"]["frames"]:
  parts.append("stand-in draws while loading max %d mean %.1f" % (d["stand_ins_loading"]["max"], d["stand_ins_loading"]["mean"]))
for s in d["snaps"]:
  parts.append("snap at level %d: %s%s" % (s["level"], "%.0f ms" % s["ms"] if s["answered"] else ("timed out" if s["timed_out"] else "failed"), " (truncated)" if s["truncated"] else ""))
parts.append("tiles %d, failed %d, scene polygons failed %d, scenes over the GPU share %d, renderer errors %d%s" % (d["tiles"], d["failed"], d["scene_failed"], d["failed_scenes"], len(d["renderer_errors"]), ", GPU LOST" if d["gpu_lost"] else ""))
parts.append("peak live heap %d MiB" % (d["peak_live_heap"] >> 20))
pp = d["prepass_at_tops_decoded"] or d["prepass"]
if pp:
  parts.append("prepass decoded / total %d / %d (skipped %d)%s" % (pp["decoded"], pp["total"], pp["skipped"], " at tops decoded" if d["prepass_at_tops_decoded"] else ""))
if d["phases"]:
  parts.append("phases from " + ", ".join("%s %.0f s" % (k, v / 1000) for k, v in sorted(d["phases"].items(), key=lambda kv: kv[1])))
t = d["threads"]
parts.append("threads: build %d, prepass %d, scheduler %d" % (t["build"], t["prepass"], t["scheduler"]))
print("; ".join(parts).replace("|", "/"))
'
summary() { python3 -I -c "import json,sys; d=json.load(open(sys.argv[1])); $summary_py" "$1"; }

# leftovers <index path>: the temporary files a build left beside it.
leftovers() {
  local found
  found="$(find "$(dirname "$1")" -maxdepth 1 -name "$(basename "$1").tmp.*" 2>/dev/null | wc -l | tr -d ' ')"
  echo "$found"
}

screen_locked() {
  [[ $os == macos ]] || return 1
  ioreg -n Root -d1 -a 2>/dev/null | grep -A1 -E 'CGSSessionScreenIsLocked|IOConsoleLocked' | grep -q '<true/>'
}

# row_missing <measurement> <why>: a row saying a measurement was asked for and not taken.
row_missing() {
  [[ ! -s "$RESULTS" || -z "$(tail -c 1 "$RESULTS")" ]] || echo >> "$RESULTS"
  printf '| %s | %s | %s | %s | %s | %s | %s | %s | %s | %s | %s | %s |\n' \
    "$date_utc" "$machine" "$base" "$bytes" "$kind" "$synthetic" "$1" "not measured" "" "" "" "$2" >> "$RESULTS"
}

echo "== $base ($bytes bytes, $kind, synthetic: $synthetic, own index fresh: $fresh)" >&2
common=(--memory-budget "$budget")

# 0. The first 45 s of a cold open, into the scratch directory.
if (( do_preview )); then
  idx="$scratch/$base.preview.rctidx"
  rm -rf "$idx" "$idx".*
  room $(( bytes * 5 / 2 ))
  quiet "the preview"
  echo "-- preview, the first 45 s of a cold open ($quiet_note)" >&2
  timed preview "$VIEW" --bench "$ROOT/bench/view-density.json" --bench-trace --json "$OUT/$base.preview.json" "${common[@]}" --index "$idx" "$file"
  left="$(leftovers "$idx")"
  note="$(summary "$OUT/$base.preview.json")"
  row "rectilis-view cold open, first 45 s, then a close (headless)" "$OUT/$base.preview.json" "$quiet_note; index built into a scratch path (--index) and the build closed after 45 s; $note; temporary files left: $left; raw: bench/out/$base.preview.json"
  rm -rf "$idx" "$idx".*
fi

# 1. Cold open, into the scratch directory.
if (( do_cold )); then
  idx="$scratch/$base.cold.rctidx"
  rm -rf "$idx" "$idx".*
  room $(( bytes * 5 / 2 ))
  quiet "the cold open"
  echo "-- cold open ($quiet_note)" >&2
  timed cold "$VIEW" --bench "$ROOT/bench/view-cold.json" --bench-trace --json "$OUT/$base.cold.json" "${common[@]}" --index "$idx" "$file"
  left="$(leftovers "$idx")"
  note="$(summary "$OUT/$base.cold.json")"
  row "rectilis-view cold open (headless)" "$OUT/$base.cold.json" "$quiet_note; index built into a scratch path (--index), the file's own index untouched; $note; temporary files left: $left; raw: bench/out/$base.cold.json"
  rm -rf "$idx" "$idx".*
fi

# fresh_now: whether the file's own index is fresh, asked again (a cold run never touches it).
fresh_now() {
  "$RECTILIS" info --json --quiet "$file" > "$info" || { echo "bench/view.sh: rectilis info failed on $file" >&2; exit 1; }
  [[ "$(json_get "$info" '"yes" if (d.get("index") or {}).get("fresh") else "no"')" == yes ]]
}

# 2. Warm headless sweeps, against the file's own index, which must be fresh already.
(( do_warm )) || repeat=0
if (( repeat > 0 || do_window )) && ! fresh_now; then
  echo "bench/view.sh: the index of $file is not fresh, and a warm sweep must not build it; build it first: $RECTILIS index $file" >&2
  exit 1
fi
for (( i = 1; i <= repeat; i++ )); do
  room 0
  quiet "a warm sweep"
  echo "-- warm headless sweep $i of $repeat ($quiet_note)" >&2
  timed "warm$i" "$VIEW" --bench "$ROOT/bench/view-sweep.json" --json "$OUT/$base.warm$i.json" "${common[@]}" "$file"
  if [[ "$(json_get "$OUT/$base.warm$i.json" 'd["built"]')" == True ]]; then
    echo "bench/view.sh: warm sweep $i built the index after all (it went stale meanwhile); no row" >&2
    exit 1
  fi
  # At least one settled view must have drawn something (a pan can end over an empty area).
  if [[ "$(json_get "$OUT/$base.warm$i.json" '"yes" if d["nonblank_px"] and max(d["nonblank_px"]) > 0 else "no"')" != yes ]]; then
    echo "bench/view.sh: every settled view of warm sweep $i read back blank; no row" >&2
    exit 1
  fi
  note="$(summary "$OUT/$base.warm$i.json")"
  row "rectilis-view warm sweep (headless)" "$OUT/$base.warm$i.json" "$quiet_note; run $i of $repeat; $note; raw: bench/out/$base.warm$i.json"
done

# 3. A warm windowed sweep, when the screen can show it.
if (( do_window )); then
  if screen_locked; then
    echo "-- warm windowed sweep: NOT RUN, the screen is locked (no window can present a frame)" >&2
  else
    quiet "the windowed sweep"
    echo "-- warm windowed sweep ($quiet_note); a window opens at $(date '+%H:%M:%S')" >&2
    # The run's own report says ok only if every frame after the window opened was presented and
    # some frame intervals were counted; a run that was not is reported and gets no row.
    if timed window "$VIEW" --bench "$ROOT/bench/view-sweep.json" --bench-window --bench-timeout 900 --json "$OUT/$base.window.json" "${common[@]}" "$file"; then
      echo "   the window closed at $(date '+%H:%M:%S')" >&2
      valid="$(json_get "$OUT/$base.window.json" '"yes" if d["intervals"]["ms"]["count"] > 0 and d["nonblank_px"] and d["nonblank_px"][0] > 0 and max(d["nonblank_px"]) > 0 else "no"')"
      if [[ "$valid" != yes ]]; then
        echo "bench/view.sh: the window counted no frame interval or its fitted view read back blank; no row" >&2
      else
        note="$(summary "$OUT/$base.window.json")"
        row "rectilis-view warm sweep (window)" "$OUT/$base.window.json" "$quiet_note; $note; raw: bench/out/$base.window.json"
      fi
    else
      echo "   the window closed at $(date '+%H:%M:%S'); not a measurement: $(json_get "$OUT/$base.window.json" 'd["error"]' 2>/dev/null || echo 'no report')" >&2
    fi
  fi
fi

# 4. A close in each phase of a cold build, into the scratch directory.
if (( do_close )); then
  for phase in scan tiles publish; do
    idx="$scratch/$base.close.rctidx"
    rm -rf "$idx" "$idx".*
    printf '{"steps": [{"close": {"phase": "%s"}}]}\n' "$phase" > "$OUT/close-$phase.json"
    room $(( bytes * 5 / 2 ))
    quiet "a close in $phase"
    echo "-- close during $phase ($quiet_note)" >&2
    if ! timed "close-$phase" "$VIEW" --bench "$OUT/close-$phase.json" --bench-trace --json "$OUT/$base.close-$phase.json" "${common[@]}" --index "$idx" "$file"; then
      # A phase shorter than a frame on a small file cannot be closed in; that is not a failure
      # of the close, and it gets no row. Anything else stops the script.
      why="$(json_get "$OUT/$base.close-$phase.json" 'd["error"] or ""' 2>/dev/null || true)"
      rm -rf "$idx" "$idx".*
      if [[ "$why" == *"before a frame saw it"* || "$why" == *"ended before"* ]]; then
        echo "   not measured: $why" >&2
        row_missing "rectilis-view close during $phase (headless)" "not measured: $why (the phase is shorter than a frame on this file)"
        continue
      fi
      exit 1
    fi
    left="$(leftovers "$idx")"
    note="$(summary "$OUT/$base.close-$phase.json")"
    row "rectilis-view close during $phase (headless)" "$OUT/$base.close-$phase.json" "$quiet_note; cold build into a scratch path, closed when the $phase phase was first seen; close $(json_get "$OUT/$base.close-$phase.json" '"%.0f" % d["close_ms"]') ms; temporary files at the close $(json_get "$OUT/$base.close-$phase.json" 'd["temp_files_at_close"]'), all gone after $(json_get "$OUT/$base.close-$phase.json" '"-" if d["temp_files_gone_ms"] is None else "%.0f ms" % d["temp_files_gone_ms"]') (waited up to 10 s), left after the process ended: $left; $note; raw: bench/out/$base.close-$phase.json"
    rm -rf "$idx" "$idx".*
  done
fi
echo "done; rows appended to $RESULTS" >&2
