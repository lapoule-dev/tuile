#!/usr/bin/env python3
# SPDX-License-Identifier: MIT OR Apache-2.0
# Copyright (c) lapoule.dev
"""Prints, in the job's log, where a build's time went.

Reads the report `cargo build --timings` leaves (`cargo-timing.html`), and,
when a sample file of the running linkers is given, what share of the build
had a linker running. Only prints: it fails no job.
"""

import json
import pathlib
import re
import sys

SHOWN = 30


def units(report):
    found = re.search(r"const UNIT_DATA = (\[.*?\n\]);", report, re.S)
    return json.loads(found.group(1)) if found else []


def table(found):
    total = sum(unit["duration"] for unit in found)
    end = max(unit["start"] + unit["duration"] for unit in found)
    yield f"{len(found)} units, {total:.0f} unit-seconds in {end:.0f} s of build"
    yield f"{'seconds':>8} {'start':>6}  unit"
    for unit in sorted(found, key=lambda u: -u["duration"])[:SHOWN]:
        yield (
            f"{unit['duration']:8.1f} {unit['start']:6.0f}  "
            f"{unit['name']} {unit['version']}{unit['target']}"
        )


def linking(samples):
    # One line a second: how many linkers were running at that second.
    counts = [int(line) for line in samples.split()]
    busy = sum(1 for n in counts if n)
    return (
        f"linking: a linker ran during {busy} of {len(counts)} sampled seconds, "
        f"{sum(counts)} linker-seconds in all"
    )


def main(argv):
    report = pathlib.Path(argv[1])
    if not report.is_file():
        print(f"no timing report at {report}")
        return
    found = units(report.read_text())
    if not found:
        print(f"no unit data in {report}")
        return
    print("\n".join(table(found)))
    if len(argv) > 2 and pathlib.Path(argv[2]).is_file():
        print(linking(pathlib.Path(argv[2]).read_text()))


if __name__ == "__main__":
    main(sys.argv)
