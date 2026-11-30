#!/usr/bin/env bash
# Downloads the pinned external fixtures OUTSIDE the repository and verifies every file against
# the committed SHA-256 manifests in fixtures/external-manifest/. Idempotent: a file that is
# already present with the right hash is skipped. Fails loudly on a missing or mismatched file.
#
# Destination: $RECTILIS_FIXTURES_DIR if set, otherwise ${XDG_CACHE_HOME:-$HOME/.cache}/rectilis/fixtures
# (the same rule the Rust tests use). Each source gets its own subdirectory.
#
# Downloaded files are untrusted data: this script never executes or sources them.
set -euo pipefail

cd "$(dirname "${BASH_SOURCE[0]}")/.."

# Relative values are rejected: the script runs from the repo root and the tests from a crate
# directory, so a relative path would mean different places (or a download into the repo).
for var in RECTILIS_FIXTURES_DIR XDG_CACHE_HOME; do
  val="${!var:-}"
  if [[ -n "$val" && "$val" != /* ]]; then
    echo "error: $var must be an absolute path, not '$val'" >&2
    exit 1
  fi
done
if [[ -n "${RECTILIS_FIXTURES_DIR:-}" ]]; then
  ROOT="$RECTILIS_FIXTURES_DIR"
else
  if [[ -z "${XDG_CACHE_HOME:-}" && -z "${HOME:-}" ]]; then
    echo "error: HOME is empty and neither RECTILIS_FIXTURES_DIR nor XDG_CACHE_HOME is set" >&2
    exit 1
  fi
  ROOT="${XDG_CACHE_HOME:-$HOME/.cache}/rectilis/fixtures"
fi

if command -v sha256sum >/dev/null 2>&1; then
  hash_of() { sha256sum "$1" | cut -d' ' -f1; }
else
  hash_of() { shasum -a 256 "$1" | cut -d' ' -f1; }
fi

# fetch_source <name> <github repo> <full commit sha>
# The manifest is fixtures/external-manifest/<name>.sha256; files go to $ROOT/<name>/<path>.
fetch_source() {
  local name="$1" repo="$2" commit="$3"
  local base_url="https://raw.githubusercontent.com/${repo}/${commit}"
  local manifest="fixtures/external-manifest/${name}.sha256"
  local dest="${ROOT}/${name}"
  local want path file tmp got fetched=0 skipped=0 count=0 entries

  [[ -f "$manifest" ]] || { echo "error: missing manifest $manifest" >&2; exit 1; }

  while read -r want path || [[ -n "${want:-}" ]]; do
    [[ -z "$want" || "$want" == \#* ]] && continue
    file="$dest/$path"
    if [[ -f "$file" && "$(hash_of "$file")" == "$want" ]]; then
      skipped=$((skipped + 1))
      continue
    fi
    mkdir -p "$(dirname "$file")"
    tmp="$file.part"
    curl --fail --silent --show-error --location --retry 3 -o "$tmp" "$base_url/$path"
    got="$(hash_of "$tmp")"
    if [[ "$got" != "$want" ]]; then
      rm -f "$tmp"
      echo "error: SHA-256 mismatch for $name/$path" >&2
      echo "  expected $want" >&2
      echo "  got      $got" >&2
      exit 1
    fi
    mv "$tmp" "$file"
    fetched=$((fetched + 1))
  done < "$manifest"

  # Final pass: every manifest entry must be present with the right hash.
  while read -r want path || [[ -n "${want:-}" ]]; do
    [[ -z "$want" || "$want" == \#* ]] && continue
    file="$dest/$path"
    [[ -f "$file" ]] || { echo "error: missing $file" >&2; exit 1; }
    [[ "$(hash_of "$file")" == "$want" ]] || { echo "error: SHA-256 mismatch for $name/$path" >&2; exit 1; }
    count=$((count + 1))
  done < "$manifest"

  entries="$(grep -cvE '^[[:space:]]*(#|$)' "$manifest" || true)"
  if [[ "$count" -ne "$entries" ]]; then
    echo "error: verified $count files but the manifest $manifest has $entries entries" >&2
    exit 1
  fi

  echo "${name} @ ${commit:0:12}: $count files verified ($fetched fetched, $skipped already present)"
}

# fetch_blob <name> <github repo> <git blob sha> <local name>
# One file fetched by its git blob, so the manifest names the file by its content and local name
# rather than by the path it has in the source repository. Goes to $ROOT/<name>/<local name>.
fetch_blob() {
  local name="$1" repo="$2" blob="$3" local_name="$4"
  local manifest="fixtures/external-manifest/${name}.sha256"
  local file="${ROOT}/${name}/${local_name}"
  local want got tmp
  [[ -f "$manifest" ]] || { echo "error: missing manifest $manifest" >&2; exit 1; }
  want="$(awk -v n="$local_name" '$1 !~ /^#/ && $2 == n { print $1 }' "$manifest")"
  [[ -n "$want" ]] || { echo "error: $manifest has no entry for $local_name" >&2; exit 1; }
  if [[ ! -f "$file" || "$(hash_of "$file")" != "$want" ]]; then
    mkdir -p "$(dirname "$file")"
    tmp="$file.part"
    curl --fail --silent --show-error --location --retry 3 \
      -H 'Accept: application/vnd.github.raw' -o "$tmp" \
      "https://api.github.com/repos/${repo}/git/blobs/${blob}"
    got="$(hash_of "$tmp")"
    if [[ "$got" != "$want" ]]; then
      rm -f "$tmp"
      echo "error: SHA-256 mismatch for $name/$local_name" >&2
      echo "  expected $want" >&2
      echo "  got      $got" >&2
      exit 1
    fi
    mv "$tmp" "$file"
  fi
  echo "${name} @ blob ${blob:0:12}: 1 file verified"
}

echo "fixtures directory: $ROOT"
fetch_source sky130_fd_sc_hd google/skywater-pdk-libs-sky130_fd_sc_hd ac7fb61f06e6470b94e8afdf7c25268f62fbd7b1
fetch_source caravel_user_project efabless/caravel_user_project f534826abc72af4f9d467446b8b82c9471df68da
fetch_blob open_pdks_sky130 RTimothyEdwards/open_pdks ad00629a9b5ad86444a33087b885a35828c78faa sky130.lyp
