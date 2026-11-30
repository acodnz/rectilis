#!/usr/bin/env bash
# Runs every `rectilis` command on one generated fixture and checks the exit codes: 0 for a good run,
# 1 for a usage error, 2 for an input that cannot be read.
set -euo pipefail

cd "$(dirname "${BASH_SOURCE[0]}")/.."

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

cargo build --release -p rectilis-cli -p rectilis-fixtures
target="$(cargo metadata --format-version 1 --no-deps | python3 -c 'import json,sys; print(json.load(sys.stdin)["target_directory"])')"
rectilis="$target/release/rectilis"
"$target/release/gen-fixtures" "$work/fixtures" --random 0 >/dev/null
src="$work/fixtures/sref_orthogonal.gds"

expect() {
  local want="$1"
  shift
  local got=0
  "$@" >"$work/out.txt" 2>"$work/err.txt" || got=$?
  if [[ "$got" -ne "$want" ]]; then
    echo "expected exit $want, got $got: $*" >&2
    cat "$work/err.txt" >&2
    exit 1
  fi
  echo "ok ($want): ${*#"$work"/}"
}

expect 0 "$rectilis" info "$src"
expect 0 "$rectilis" index "$src"
expect 0 "$rectilis" stats "$src"
expect 0 "$rectilis" stats "$src" --json
expect 0 "$rectilis" clip "$src" --box 0,0,1000,1000 -o "$work/clip.oas"
expect 0 "$rectilis" clip "$src" --box 0,0,1000,1000 -o "$work/clip.gds"
expect 0 "$rectilis" filter "$src" --layers 1/0 -o "$work/filter.gds"
expect 0 "$rectilis" rewrite "$src" --strict -o "$work/strict.oas"
expect 0 "$rectilis" stats "$work/strict.oas"
expect 0 "$rectilis" render "$src" --box 0,0,1000,1000 --png "$work/render.png"
[[ -s "$work/render.png" ]] || { echo "render wrote no PNG" >&2; exit 1; }
# A file against itself has no difference (0); against a layer-filtered copy of itself it has (4).
expect 0 "$rectilis" diff "$src" "$src"
expect 4 "$rectilis" diff "$src" "$work/filter.gds"
expect 4 "$rectilis" diff "$src" "$work/filter.gds" -o "$work/difference.oas"
[[ -s "$work/difference.oas" ]] || { echo "diff wrote no difference" >&2; exit 1; }
# The difference is itself a layout: indexing it and asking for its stats must work.
expect 0 "$rectilis" stats "$work/difference.oas"
# A rule the fixture keeps passes; a rule wide enough that nothing can keep it is broken (4), and
# then the findings file has a line in it. A rule that cannot be read is a usage error.
expect 0 "$rectilis" check "$src" --space 1/0:2dbu
expect 4 "$rectilis" check "$src" --space 1/0:100000dbu --findings "$work/findings.jsonl"
[[ -s "$work/findings.jsonl" ]] || { echo "check wrote no findings" >&2; exit 1; }
expect 1 "$rectilis" check "$src" --space 1/0
# A number with no unit: the one mistake a check cannot afford to pass.
expect 1 "$rectilis" check "$src" --space 1/0:50
expect 1 "$rectilis" check "$src" --area 1/0:1000nm
# A layer named through a map, and a name nothing knows.
map="$work/layers.map"
printf 'met1 1/0\n' >"$map"
expect 0 "$rectilis" check "$src" --layer-map "$map" --space met1:2dbu
expect 1 "$rectilis" check "$src" --layer-map "$map" --space nosuch:2dbu
# The other two rule kinds, on the same fixture: a width rule nothing can keep is broken, a
# generous enclosure rule on a layer that is not there is kept, and a check with no rule at all is
# a usage error rather than a clean pass.
expect 4 "$rectilis" check "$src" --width 1/0:100000dbu
expect 0 "$rectilis" check "$src" --enclosure 9/0:1/0:2dbu
expect 1 "$rectilis" check "$src"
expect 1 "$rectilis" check "$src" --enclosure 1:2/0:30dbu
# A run compared with itself introduced nothing (0); a run with findings compared against a run
# with none fixed everything (0, and nothing new); the other way round introduced them (4). An
# empty findings file is what a clean check leaves, and comparing against it is the gate's case.
expect 0 "$rectilis" check "$src" --space 1/0:2dbu --findings "$work/clean.jsonl"
expect 0 "$rectilis" compare "$work/findings.jsonl" "$work/findings.jsonl"
expect 0 "$rectilis" compare "$work/findings.jsonl" "$work/clean.jsonl"
expect 4 "$rectilis" compare "$work/clean.jsonl" "$work/findings.jsonl" --groups "$work/places.jsonl"
[[ -s "$work/places.jsonl" ]] || { echo "compare wrote no places" >&2; exit 1; }
# A zero-area box is a usage error; a file that is not a layout cannot be read.
expect 1 "$rectilis" clip "$src" --box 0,0,0,0 -o "$work/none.oas"
expect 1 "$rectilis" rewrite "$src" -o "$work/not-strict.oas"
printf 'not a layout' >"$work/garbage.gds"
expect 2 "$rectilis" stats "$work/garbage.gds"
echo "cli smoke: ok"
