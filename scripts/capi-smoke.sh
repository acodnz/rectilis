#!/usr/bin/env bash
# Builds and runs the C and C++ smoke programs against the static library, and checks that the
# committed header is what the Rust source generates.
#
# The header is generated documentation: a C caller reads it instead of the Rust source, so it
# must never lag behind. If cbindgen is not installed the freshness check is skipped and said to
# be, rather than passing quietly.
set -euo pipefail
cd "$(dirname "$0")/.."
root="$PWD"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

header="crates/rectilis-capi/include/rectilis.h"
if command -v cbindgen >/dev/null 2>&1; then
  scripts/gen-capi-header.sh "$work/rectilis.h" >/dev/null
  if ! diff -u "$header" "$work/rectilis.h"; then
    echo "$header is not what the source generates; run scripts/gen-capi-header.sh" >&2
    exit 1
  fi
  echo "header is current"
else
  echo "cbindgen is not installed: the header's freshness was NOT checked" >&2
fi

# Every C entry point has to reach the C++ header, because that header is what a C++ caller is
# told to use: a function only C can reach is a hole in the wrapper rather than a choice. Three
# of them went unnoticed this way (a region's rectangles, its difference and its clip, all of
# which the octilinear class beside it already had), so the gap is checked rather than audited.
#
# The Rust source is the list, since the check above proves the header is what it generates. A
# name is looked for anywhere in the C++ header, not in a call: ten of the operations are passed
# as function pointers and never appear with a bracket. The cost of that is a name mentioned
# only in a comment would pass, which is why the smoke program below calls what it wraps.
missing="$(comm -23 \
  <(grep -oE 'pub (unsafe )?extern "C" fn [a-z_0-9]+' crates/rectilis-capi/src/lib.rs |
    awk '{print $NF}' | sort -u) \
  <(grep -oE 'rectilis_[a-z_0-9]+' crates/rectilis-capi/include/rectilis.hpp | sort -u))"
if [[ -n "$missing" ]]; then
  echo "these C entry points are nowhere in crates/rectilis-capi/include/rectilis.hpp:" >&2
  echo "$missing" >&2
  exit 1
fi
echo "the C++ header covers every C entry point"

cargo build --release -p rectilis-capi
lib="target/release/librectilis.a"
[[ -f "$lib" ]] || { echo "no static library at $lib" >&2; exit 1; }

# A GDSII fixture generated in this repository, into the scratch directory, so the index built
# beside it leaves the tree alone.
cargo build --release -p rectilis-fixtures -p rectilis-cli
target/release/gen-fixtures "$work/fixtures" --random 0 >/dev/null
fixture="$work/fixtures/sref_orthogonal.gds"
# The top's view as the command line writes it, which the C program writes too and compares, and
# the list it builds, which is committed so the Python tests can read the same bytes back. The
# list it adds to on disk is drawn by `render --views` after it, so the command line reads what C
# wrote.
mkdir "$work/views"
target/release/rectilis view "$fixture" --out "$work/views/top.view.json" >/dev/null
golden="crates/rectilis-capi/tests/c/views.json"
added="$work/views/added.views.json"
# A second fixture, because one top cell cannot show what a file with several does: the
# generated `multi_top_unused` has two, neither placing the other.
tops="$work/fixtures/multi_top_unused.gds"
[[ -f "$tops" ]] || { echo "no multi-top fixture at $tops" >&2; exit 1; }
# A third, whose cell tables the least budget, 64 MiB, cannot hold, so a limit reaches C and C++
# with its numbers: 100,000 empty cells, written here because no fixture needs that many.
many="$work/many-cells.gds"
python3 - "$many" <<'PY'
import struct, sys

def record(kind, data_type, payload=b""):
    return struct.pack(">HBB", 4 + len(payload), kind, data_type) + payload

def name(text):
    raw = text.encode()
    return raw + b"\0" * (len(raw) % 2)

def real8(x):
    exponent = 64
    while x >= 1:
        x, exponent = x / 16, exponent + 1
    while x < 1 / 16:
        x, exponent = x * 16, exponent - 1
    return bytes([exponent]) + round(x * 2**56).to_bytes(7, "big")

dates = struct.pack(">12h", 2026, 1, 1, 0, 0, 0, 2026, 1, 1, 0, 0, 0)
out = [record(0x00, 0x02, struct.pack(">h", 600)), record(0x01, 0x02, dates),
       record(0x02, 0x06, name("LIB")), record(0x03, 0x05, real8(1e-3) + real8(1e-9))]
for i in range(100_000):
    out += [record(0x05, 0x02, dates), record(0x06, 0x06, name(f"C{i:06}")), record(0x07, 0x00)]
out.append(record(0x04, 0x00))
with open(sys.argv[1], "wb") as f:
    f.write(b"".join(out))
PY

system_libs=()
case "$(uname -s)" in
  Darwin) system_libs=(-framework CoreFoundation -framework Security) ;;
  Linux) system_libs=(-lpthread -ldl -lm) ;;
esac

cc -std=c11 -Wall -Wextra -Werror -I crates/rectilis-capi/include \
  crates/rectilis-capi/tests/c/smoke.c "$lib" "${system_libs[@]}" -o "$work/smoke-c"
"$work/smoke-c" "$fixture" "$tops" "$many" "$work/views/top.view.json" "$golden" "$added"
target/release/rectilis render --views "$added" --out "$work/views/drawn" >/dev/null
[[ -f "$work/views/drawn/01-view-1.png" && -f "$work/views/drawn/02-a-placement.png" ]] ||
  { echo "render --views did not draw the list C added to" >&2; exit 1; }

c++ -std=c++17 -Wall -Wextra -Werror -I crates/rectilis-capi/include \
  crates/rectilis-capi/tests/c/smoke.cpp "$lib" "${system_libs[@]}" -o "$work/smoke-cpp"
"$work/smoke-cpp" "$fixture" "$tops" "$many"

echo "capi smoke: ok"
cd "$root"
