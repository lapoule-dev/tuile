#!/usr/bin/env bash
# SPDX-License-Identifier: MIT OR Apache-2.0
# Copyright (c) lapoule.dev
#
# The budget's references (crates/tuile-budget/tests/reference/mod.rs): the
# reference digest (tests/reference/recorded.txt), the simulation's goldens
# (tests/budget_sim/goldens.txt, pattern_goldens.txt) and its allocation
# ratchets (tests/budget_sim/alloc_ratchets.txt), computed by the recorders
# of `budget_sim` and `budget_properties` (each module's `recorders!`), in
# release, outside the tests.
#
#   scripts/budget-reference.sh check    # compare with the files: the CI's `reference` job
#   scripts/budget-reference.sh record   # write the files: the bless-budget-references workflow
#
# Recording again is for a deliberate change of behaviour, committed with its
# reason. On a branch, run the workflow rather than this script (the runners
# are the platform the files hold on):
#
#   gh workflow run bless-budget-references.yml -f ref=<branch>
#
# The recorders run in parallel, a thread per core, one line each as it ends.
# A failing recorder does not stop the others; the script ends on their
# status, after recording what passed.
set -euo pipefail
cd "$(dirname "$0")/.."
mode="${1:?usage: budget-reference.sh check|record}"
case "$mode" in
    check | record) ;;
    *)
        echo "usage: budget-reference.sh check|record" >&2
        exit 2
        ;;
esac

nextest=(cargo nextest run --profile "${NEXTEST_PROFILE:-ci}" --cargo-profile release)
budget=crates/tuile-budget/tests

if [ "$mode" = record ]; then
    # Where each run writes its lines before they are assembled
    # (tests/reference/mod.rs, `parts_dir`): emptied first.
    rm -rf "${TMPDIR:-/tmp}/tuile-budget-reference-parts"
fi

set +e
TUILE_REFERENCE="$mode" "${nextest[@]}" -p tuile-budget \
    --test budget_sim --test budget_properties \
    --run-ignored only -E 'test(=references)' --no-capture
status=$?
set -e

if [ "$mode" = record ]; then
    "${nextest[@]}" -p tuile-budget --test budget_sim \
        --run-ignored only -E 'test(=assemble_the_recorded_reference)' --no-capture
    sha256sum "$budget/reference/recorded.txt" \
        "$budget/budget_sim/goldens.txt" \
        "$budget/budget_sim/pattern_goldens.txt" \
        "$budget/budget_sim/alloc_ratchets.txt"
fi

if [ "$status" != 0 ]; then
    echo "budget-reference: $mode failed. If the change of behaviour is deliberate, record the" >&2
    echo "references again: gh workflow run bless-budget-references.yml -f ref=<branch>," >&2
    echo "then apply the patch its log carries and commit it with the reason." >&2
fi
exit "$status"
