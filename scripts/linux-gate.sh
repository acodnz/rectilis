#!/usr/bin/env bash
# The Linux gate (I10): runs the tests in a container on Vulkan through lavapipe, with a GPU
# required (RECTILIS_REQUIRE_GPU=1), so a missing adapter fails instead of skipping.
#
#   scripts/linux-gate.sh                       whole workspace, all features, no fail-fast
#   scripts/linux-gate.sh -p rectilis-viewer --test gpu     any `cargo test` arguments instead
#
# The full output goes to $LINUX_GATE_LOG (default target/linux-gate.log); the screen shows the
# adapter, the test totals, and the failing tests and targets only.
#
# The generated system on chip (FIXTURES.md) is not committed. When the host has it, its directory
# is mounted read-only where the container's home looks for it, so tests/soc.rs runs on Linux too;
# without it those tests skip here (RECTILIS_SKIP_SOC=1), as in CI, and the host's own test run
# is the one that says the file is missing.
#
# The repository is mounted read-only; the target directory and the cargo registry live in named
# volumes, so a second run only builds what changed. Exits 2 when there is no container runtime:
# that is a blocker for the owner (check.sh records it so), not a pass. Exits 3 when the container
# has no Vulkan adapter, since the GPU tests could then only skip.
#
# What it covers: Linux on the host's architecture. On the owner's machine (OrbStack on Apple
# silicon) that is aarch64; x86-64 Linux is not exercised. The adapter is Mesa's software driver
# (lavapipe), not a GPU, and the script prints it and the Mesa version.
#
# The target volume is per checkout (named from a checksum of its path). Cargo decides what to
# rebuild by file times, so one target shared by several worktrees could test a crate built from
# another worktree's sources and pass old code.
#
# What it leaves on the host: the image `rectilis-linux-gate`, the registry volume and one target
# volume per checkout, as caches. A target volume holds a full debug build (15 to 30 GB), so each
# run first removes the target volumes of checkouts that no longer exist: a volume carries its
# checkout's path in the `rectilis.checkout` label and goes once that path is gone. A volume made
# before the label (no label) goes when its name matches no worktree in `git worktree list`. A
# volume still mounted by a container is left alone. To remove everything:
#   docker rmi rectilis-linux-gate && docker volume rm rectilis-linux-gate-registry \
#     $(docker volume ls --quiet --filter name=rectilis-linux-gate-target-)
set -euo pipefail

cd "$(dirname "${BASH_SOURCE[0]}")/.."
target_volume="rectilis-linux-gate-target-$(printf '%s' "$PWD" | cksum | cut -d ' ' -f 1)"

if ! docker info >/dev/null 2>&1; then
  echo "blocked: no container runtime (docker, podman or colima); the owner must install one" >&2
  exit 2
fi

# Remove the target volumes of checkouts that are gone, before this run adds to the disk.
live_volumes=""
while IFS= read -r wt; do
  live_volumes+=" rectilis-linux-gate-target-$(printf '%s' "$wt" | cksum | cut -d ' ' -f 1)"
done < <(git worktree list --porcelain 2>/dev/null | sed -n 's/^worktree //p')
for vol in $(docker volume ls --quiet --filter name=rectilis-linux-gate-target-); do
  [[ "$vol" == "$target_volume" ]] && continue
  checkout="$(docker volume inspect --format '{{ index .Labels "rectilis.checkout" }}' "$vol" 2>/dev/null || true)"
  if [[ -n "$checkout" ]]; then
    [[ -d "$checkout" ]] && continue
  else
    [[ " $live_volumes " == *" $vol "* ]] && continue
  fi
  if docker volume rm "$vol" >/dev/null 2>&1; then
    echo "removed $vol (checkout ${checkout:-unknown} is gone)"
  fi
done

if ! docker volume inspect "$target_volume" >/dev/null 2>&1; then
  docker volume create --label rectilis.checkout="$PWD" "$target_volume" >/dev/null
fi

image=rectilis-linux-gate
docker build --quiet --tag "$image" --file scripts/Dockerfile.linux-gate scripts >/dev/null

if [[ $# -eq 0 ]]; then
  # No fail-fast: one run lists every failing test, not only the first failing binary's.
  set -- --workspace --all-features --no-fail-fast
fi

# The container's full output goes to the log; the screen gets the adapter, the test totals and
# the failures only.
log="${LINUX_GATE_LOG:-target/linux-gate.log}"
mkdir -p "$(dirname "$log")"
soc_dir="$HOME/.cache/cae/fixtures/soc"
if [[ -f "$soc_dir/soc-1g.oas" ]]; then
  soc_args=(--volume "$soc_dir":/root/.cache/cae/fixtures/soc:ro)
else
  soc_args=(--env RECTILIS_SKIP_SOC=1)
fi
rc=0
docker run --rm \
  --volume "$PWD":/work:ro \
  "${soc_args[@]}" \
  --workdir /work \
  --volume "$target_volume":/target \
  --volume rectilis-linux-gate-registry:/usr/local/cargo/registry \
  --env CARGO_TARGET_DIR=/target \
  --env RECTILIS_REQUIRE_GPU=1 \
  --env WGPU_BACKEND=vulkan \
  "$image" \
  bash -euo pipefail -c '
    echo "gate adapter:"
    summary=$(vulkaninfo --summary 2>/dev/null || true)
    adapter=$(printf "%s\n" "$summary" | grep -E "deviceName|driverName|driverInfo" | sort -u || true)
    if [[ -z "$adapter" ]]; then
      echo "blocked: no Vulkan adapter in the container (is mesa-vulkan-drivers installed?)" >&2
      exit 3
    fi
    printf "%s\n" "$adapter" | sed "s/^ */  /"
    echo "  arch: $(uname -m)"
    echo "  mesa-vulkan-drivers: $(dpkg-query -W -f="\${Version}" mesa-vulkan-drivers)"
    # The viewer compares against the picture of the command line (tests/view_render.rs).
    cargo build --locked -p rectilis-cli
    cargo test --locked "$@"
  ' linux-gate "$@" >"$log" 2>&1 || rc=$?

if [[ "$rc" -eq 3 ]]; then
  tail -n 1 "$log" >&2
  exit 3
fi
adapter="$(grep -m1 'deviceName' "$log" | sed 's/.*= *//' || true)"
arch="$(grep -m1 '  arch:' "$log" | sed 's/.*: *//' || true)"
mesa="$(grep -m1 'mesa-vulkan-drivers:' "$log" | sed 's/.*: *//' || true)"
echo "adapter: ${adapter:-unknown}, ${arch:-?}, Mesa ${mesa:-?}"
awk '/^test result:/ { p += $4; f += $6; i += $8; n++ }
  END { printf "tests: %d passed, %d failed, %d ignored in %d suites\n", p, f, i, n }' "$log"
grep -E '\.\.\. FAILED$|^error(\[|:)|^    `-p ' "$log" || true
echo "log: $log (exit $rc)"
exit "$rc"
