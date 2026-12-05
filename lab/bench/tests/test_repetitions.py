# SPDX-License-Identifier: MIT OR Apache-2.0
# Copyright (c) lapoule.dev
from __future__ import annotations

import pytest

from bench.align import NO_FRAME, align, take
from bench.repetitions import REQUIRED_VALID, Spread, compare, differs, load_repetitions, spread
from bench.store import Store
from bench.synth import BASELINE, DIGEST, HOLEY, SCENARIO, SLOW_FINE


def test_spread_is_median_and_min_max() -> None:
    assert spread([9.0, 1.0, 2.0]) == Spread(median=2.0, lo=1.0, hi=9.0, n=3)  # a median, not a mean
    assert spread([5.0]) == Spread(5.0, 5.0, 5.0, 1)
    with pytest.raises(ValueError):
        spread([])


def test_two_ranges_differ_only_when_they_do_not_overlap() -> None:
    a = Spread(2.0, 1.0, 3.0, 3)
    assert differs(a, Spread(5.0, 4.0, 6.0, 3))  # disjoint above
    assert differs(Spread(5.0, 4.0, 6.0, 3), a)  # and symmetric
    assert not differs(a, Spread(3.5, 2.5, 4.5, 3))  # overlapping
    assert not differs(a, Spread(3.0, 3.0, 4.0, 3))  # touching at 3.0 is an overlap
    assert not differs(a, Spread(2.0, 1.5, 2.5, 3))  # contained


def test_the_invalid_run_is_reported_and_never_counted(store: Store) -> None:
    r = load_repetitions(store, SCENARIO, DIGEST, HOLEY.version)
    assert len(r.valid) == REQUIRED_VALID
    assert [(i.repetition, i.reasons) for i in r.invalid] == [(2, ("readback_full",))]
    # the invalid run has its figures inflated tenfold: had it been counted, the maximum would show it
    assert r.figures["holes"].n == 3
    base = load_repetitions(store, SCENARIO, DIGEST, BASELINE.version)
    assert r.figures["flicker"].hi < 10 * base.figures["flicker"].hi
    assert all(m.validity.valid and s.valid for m, s in r.valid)


def test_versions_are_compared_figure_by_figure_on_overlap(store: Store) -> None:
    base, slow, holey = (load_repetitions(store, SCENARIO, DIGEST, v.version) for v in (BASELINE, SLOW_FINE, HOLEY))
    slow_v = compare(base, slow)
    assert slow_v.refused is None
    assert slow_v.verdicts["download_delay"] == "higher"
    assert slow_v.verdicts["vertex_change"] == "overlap"
    holey_v = compare(base, holey)
    assert holey_v.verdicts["holes"] == "higher"
    assert holey_v.verdicts["flicker"] == "higher"
    assert holey_v.verdicts["download_delay"] == "overlap"


def test_a_pair_is_refused_without_enough_valid_runs_or_on_another_gpu_class(store: Store) -> None:
    base = load_repetitions(store, SCENARIO, DIGEST, BASELINE.version)
    short = type(base)(base.scenario, base.digest, base.version, base.valid[:2], base.invalid, base.figures)
    refused = compare(short, base)
    assert refused.verdicts == {} and refused.refused is not None and "valid run" in refused.refused
    m0, s0 = base.valid[0]
    other = type(m0)(**{**m0.__dict__, "host": type(m0.host)(**{**m0.host.__dict__, "driver": "other"})})
    mixed = type(base)(base.scenario, base.digest, base.version, ((other, s0),) + base.valid[1:], base.invalid,
                       base.figures)
    refused = compare(base, mixed)
    assert refused.refused is not None and "GPU class" in refused.refused


def test_alignment_reads_the_nearest_frame_by_tape_instant() -> None:
    new_t = [0.0, 0.1, 0.2, 0.3]
    new_d = [0.1] * 4
    idx = align([0.0, 0.04, 0.06, 0.21, 0.31], new_t, new_d)
    assert list(idx) == [0, 0, 1, 2, 3]


def test_a_gap_wider_than_half_the_new_frame_is_no_frame() -> None:
    new_t = [0.0, 0.1, 0.5]  # the run stalled between 0.1 and 0.5
    new_d = [0.1, 0.4, 0.1]  # frame 1 lasted 0.4 s
    idx = align([0.05, 0.3, 0.45], new_t, new_d)
    # 0.3 is 0.2 from frame 1, whose half duration is 0.2: kept; 0.05 is 0.05 from 0 and 0.05 from 0.1
    assert list(idx) == [0, 1, 2]
    idx = align([0.3], [0.0, 0.1, 0.5], [0.1, 0.1, 0.1])  # now frame 1 lasted 0.1: 0.2 away is too far
    assert list(idx) == [NO_FRAME]
    vals = take([10.0, 20.0, 30.0], idx)
    assert vals[0] != vals[0]  # NaN
