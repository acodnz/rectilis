#!/usr/bin/env bash
# Generates the C header of rectilis-capi from its Rust source. The header is committed so a C
# caller needs no Rust tooling; `scripts/check.sh` regenerates it into a temporary file and fails
# if the committed one differs, which is what keeps the two from drifting.
#
# cbindgen is a tool here and not a build dependency, so its own licence (MPL-2.0) stays out of
# the dependency graph and out of anything shipped. `scripts/check-licences.py` says the same
# where that judgement is made.
#
# The version is pinned, and exactly rather than as a minimum, because `check.sh` compares this
# output with the committed header byte for byte: a contributor on another version regenerates a
# differently formatted header and the gate fails on code they never touched. Upgrading is a
# deliberate act - change the line below, regenerate, and commit the new header in the same change.
set -euo pipefail
cd "$(dirname "$0")/.."
want="0.29.4"
out="${1:-crates/rectilis-capi/include/rectilis.h}"
install="cargo install cbindgen --version $want --locked"
if ! command -v cbindgen >/dev/null 2>&1; then
  echo "cbindgen is not installed: $install" >&2
  exit 2
fi
have="$(cbindgen --version | awk '{print $2}')"
if [[ "$have" != "$want" ]]; then
  echo "cbindgen $have is installed and this header is generated with $want." >&2
  echo "The committed header is compared byte for byte, so the version has to match: $install" >&2
  echo "To upgrade on purpose, change \`want\` in $0, regenerate, and commit the header." >&2
  exit 2
fi
cbindgen --config crates/rectilis-capi/cbindgen.toml --crate rectilis-capi --output "$out" --quiet
echo "wrote $out"
