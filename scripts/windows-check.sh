#!/usr/bin/env bash
# Best-effort Windows (DX12) gate: type-check and lint the viewer and the index for
# x86_64-pc-windows-msvc. Needs `rustup target add x86_64-pc-windows-msvc`; nothing is linked or run.
set -euo pipefail

cd "$(dirname "${BASH_SOURCE[0]}")/.."

target=x86_64-pc-windows-msvc
cargo check --target "$target" -p rectilis-viewer -p rectilis-index
cargo clippy --target "$target" -p rectilis-viewer -p rectilis-index -- -D warnings
echo "windows-check: ok"
