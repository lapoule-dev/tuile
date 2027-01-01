#!/usr/bin/env bash
# SPDX-License-Identifier: MIT OR Apache-2.0
# Copyright (c) lapoule.dev
#
# Builds the comparison page: `tuile-bench-page` for wasm32, as a `cdylib`, and
# its bindings, `index.html` and `page.css` beside them under `dist/`. That
# directory is what the history server is pointed at (`BENCH_PAGE_DIR`).
#
#   crates/tuile-bench-page/build.sh            # release
#   crates/tuile-bench-page/build.sh --dev      # unoptimised, with debug info
#
# The crate's manifest stays `rlib` only, so a native `--workspace` build does
# not link a library it never loads; `cargo rustc --crate-type cdylib` asks for
# the cdylib here, for this one build. The bindings come from `wasm-bindgen` at
# exactly the version in Cargo.lock, which it refuses to work without. This is
# `packages/tuile-viewer/build.sh`'s recipe, for the same reasons.

set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
root="$(cd "$here/../.." && pwd)"
profile=release
if [[ "${1:-}" == "--dev" ]]; then
  profile=dev
fi
dir=$([[ $profile == dev ]] && echo debug || echo release)

wanted="$(awk '/^name = "wasm-bindgen"$/ { getline; gsub(/version = |"/, ""); print; exit }' "$root/Cargo.lock")"
have="$(wasm-bindgen --version 2>/dev/null | awk '{ print $2 }')"
if [[ "$have" != "$wanted" ]]; then
  echo "wasm-bindgen $wanted is needed (found ${have:-none}):" >&2
  echo "  cargo install wasm-bindgen-cli --version $wanted --locked" >&2
  exit 1
fi

cd "$root"
CARGO_BUILD_JOBS="${CARGO_BUILD_JOBS:-4}" cargo rustc -p tuile-bench-page --lib \
  --profile "$profile" --target wasm32-unknown-unknown --crate-type cdylib

rm -rf "$here/dist"
wasm-bindgen --target web --no-typescript --out-dir "$here/dist" \
  --out-name tuile_bench_page \
  "${CARGO_TARGET_DIR:-$root/target}/wasm32-unknown-unknown/$dir/tuile_bench_page.wasm"
cp "$here/index.html" "$here/page.css" "$here/dist/"
echo "built $(du -h "$here/dist/tuile_bench_page_bg.wasm" | cut -f1) into $here/dist"
