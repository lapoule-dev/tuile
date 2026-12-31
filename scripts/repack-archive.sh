#!/bin/sh
# SPDX-License-Identifier: MIT OR Apache-2.0
# Copyright (c) lapoule.dev
#
# Packs a nextest archive again, in place, with zstd's 128 MiB window
# (`--long=27`), and prints what that cost and bought.
#
# What the archive holds is eighty executables that link the same crates over
# and over: the gathered integration binary, one unit-test binary per crate
# that has unit tests, and the workspace's own binaries beside them. Three
# quarters of their bytes are debug info — measured on 2026-12-31, on top of
# the single integration binary: 6.50 GB of content, of which 4.85 GB is
# `.debug_*` against 0.70 GB of `.text`. That is what `debug =
# "line-tables-only"` costs at opt-level 3 (a line table, the names it points
# at, and one entry per inlined call), and what it buys is the file and the
# line of every frame of a failing test's backtrace, which is not negotiable.
# The debug info of the dependencies is off already (`[profile.ci-test.package
# ."*"]`), and the eight megabytes of `.debug_abbrev` in the whole archive say
# so: full debug info has a large abbreviation table per compile unit, line
# tables have a handful of shapes.
#
# So the bytes cannot be cut, only packed: what repeats repeats BETWEEN the
# binaries, each carrying the line tables of the same crates again, and a
# window of a megabyte (zstd's default at level 3, which is how nextest packs)
# sees each binary alone. Measured on that same archive:
#
#   nextest, as it packs it          1,343 MB   (10 s)
#   level 9, default window          1,176 MB   (43 s)
#   level 3, 128 MiB window          1,117 MB   (15 s)
#   level 6, 128 MiB window          1,063 MB   (27 s)
#   level 9, 128 MiB window          1,023 MB   (39 s)
#   level 12, 128 MiB window           994 MB   (78 s)
#
# The window is worth more than the level: a quarter of the archive goes, for
# half a minute of a job that takes a quarter of an hour, and the test jobs
# download a quarter less. Level 9 is where the curve bends; level 12 buys
# 3 % more for twice the time.
#
# 2^27 bytes is the widest window a stock zstd decoder accepts unasked
# (ZSTD_WINDOWLOG_LIMIT_DEFAULT), and it is the window nextest's own
# `--zstd-long` uses, so the nextest that reads the archive reads this one:
# every `test` job of every run is the proof. Two threads, because the runner
# has four CPUs and eight gigabytes, and a worker of a 128 MiB window holds a
# few hundred megabytes.
set -eu

archive=${1:?usage: repack-archive.sh <archive.tar.zst>}
before=$(wc -c < "$archive")
start=$(date +%s)
zstd -dc -- "$archive" | zstd -T2 --long=27 -9 -q -o "$archive.again"
mv -- "$archive.again" "$archive"
after=$(wc -c < "$archive")
echo "$archive: $before -> $after bytes in $(($(date +%s) - start))s (zstd -9 --long=27)"
