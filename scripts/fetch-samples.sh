#!/usr/bin/env bash
# SPDX-License-Identifier: MIT OR Apache-2.0
# Copyright (c) lapoule.dev
#
# Fetches public sample data into samples/ (gitignored): each set is another
# repository at one pinned commit, without its history. Nothing fetched here is
# part of this repository, and each set keeps its own licence (samples/README.md).
#
#   scripts/fetch-samples.sh                  # every set, about 2 GB
#   scripts/fetch-samples.sh 3d-tiles-samples # the sets named
#   scripts/fetch-samples.sh --list
#
# A set already at its pinned commit is left alone, so the script can be run
# again at no cost. No test depends on these: a file a test needs is copied into
# fixtures/ with its source and licence.
set -euo pipefail

# name | repository | pinned commit
SETS='
gltf-sample-assets|https://github.com/KhronosGroup/glTF-Sample-Assets.git|6927e3f720516e33929f0361d564a2c075f4b3d2
3d-tiles-samples|https://github.com/CesiumGS/3d-tiles-samples.git|31c760398bd68732372df081cb6a4b0b66bbea93
3d-tiles-spec-data|https://github.com/CesiumGS/cesium.git|b982cf73c94432673bc351dd681e7554687ff6e7
spz|https://github.com/nianticlabs/spz.git|467602e5fb483717f1b83a7cc3b63a11d1f1b6ab
'

root="$(cd "$(dirname "$0")/.." && pwd)"
dest="$root/samples"

names() { printf '%s\n' "$SETS" | awk -F'|' 'NF == 3 { print $1 }'; }

if [ "${1:-}" = "--list" ]; then
  names
  exit 0
fi

wanted="$*"
[ -n "$wanted" ] || wanted="$(names | tr '\n' ' ')"

for name in $wanted; do
  line="$(printf '%s\n' "$SETS" | awk -F'|' -v n="$name" '$1 == n')"
  if [ -z "$line" ]; then
    echo "fetch-samples: no sample set named '$name' (see --list)" >&2
    exit 2
  fi
  url="$(printf '%s' "$line" | cut -d'|' -f2)"
  rev="$(printf '%s' "$line" | cut -d'|' -f3)"
  dir="$dest/$name"

  if [ -d "$dir/.git" ] || [ -f "$dir/.git" ]; then
    if [ "$(git -C "$dir" rev-parse HEAD 2>/dev/null)" = "$rev" ]; then
      echo "fetch-samples: $name is at $rev"
      continue
    fi
  else
    mkdir -p "$dir"
    git -C "$dir" init --quiet
    git -C "$dir" remote add origin "$url"
  fi

  echo "fetch-samples: fetching $name at $rev"
  git -C "$dir" fetch --quiet --depth 1 origin "$rev"
  git -C "$dir" checkout --quiet --detach FETCH_HEAD
done
