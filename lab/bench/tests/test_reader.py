# SPDX-License-Identifier: MIT OR Apache-2.0
# Copyright (c) lapoule.dev
from __future__ import annotations

import io
import json
import shutil
from collections.abc import Callable
from pathlib import Path
from typing import Any

import pandas as pd
import pytest
from mcap.reader import make_reader
from mcap.writer import Writer

from bench.devserver import serve
from bench.lifecycle import read_lifecycle
from bench.schema import ColumnError, FieldError, UnknownSchema
from bench.session import MANIFEST_RECORD, SUMMARY_RECORD, Session, SessionError, read_record
from bench.store import Store
from bench.synth import BASELINE, DIGEST, HOLEY, SCENARIO, SLOW_FINE, Timed, write_session
from bench.tables import ANOMALIES, DETECTORS, FLIGHT, LIFECYCLE, read_anomalies, read_flight

Json = dict[str, Any]


def first_run_dir(root: Path, version: str = BASELINE.version) -> Path:
    return min((root / "runs" / SCENARIO / DIGEST / version).iterdir())


def first_session(root: Path) -> Session:
    path = first_run_dir(root) / "session.mcap"
    return Session(path.read_bytes(), str(path))


def keep(_: str, m: Json) -> Json | None:
    return m


def rewrite(data: bytes, message: Callable[[str, Json], Json | None] = keep,
            record: Callable[[str, Json], Json | None] = keep) -> bytes:
    """The session again, each message and record passed through an edit (None drops it)."""
    reader = make_reader(io.BytesIO(data))
    topics: dict[str, list[Timed]] = {}
    for _, channel, msg in reader.iter_messages(log_time_order=False):
        edited = message(channel.topic, json.loads(msg.data))
        topics.setdefault(channel.topic, [])
        if edited is not None:
            topics[channel.topic].append((msg.log_time, edited))
    records = []
    for r in reader.iter_metadata():
        edited = record(r.name, json.loads(r.metadata["json"]))
        if edited is not None:
            records.append((r.name, edited))
    return write_session(topics, records)


def ranged(data: bytes) -> Callable[[int, int], bytes]:
    return lambda a, b: data[a:b + 1]


def test_the_lifecycle_is_derived_from_the_raw_topics_with_the_specifications_columns(store_dir: Path) -> None:
    df = read_lifecycle(first_session(store_dir))
    assert list(df.columns) == [c.name for c in LIFECYCLE]
    assert len(df) > 1000
    assert str(df["wanted_us"].dtype) == "Int64"
    assert df["resource"].iloc[0].startswith(("mesh/", "drape/"))
    # a cancelled attempt has a cancel time and nothing after it: nullable, not NaN
    cancelled = df[df["outcome"] == "cancelled"]
    assert len(cancelled) > 0
    assert cancelled["cancelled_us"].notna().all()
    assert cancelled["first_exact_us"].isna().all()
    assert cancelled["cancel_reason"].notna().all()
    assert set(df["outcome"]) <= {"drawn", "cancelled", "failed", "evicted_undrawn", "pending_at_end"}
    # the stages come in their order, on one clock
    drawn = df[df["outcome"] == "drawn"]
    for a, b in (("wanted_us", "requested_us"), ("requested_us", "fetched_us"), ("fetched_us", "decoded_us"),
                 ("decoded_us", "drawable_us"), ("drawable_us", "uploaded_us"), ("uploaded_us", "first_drawn_us"),
                 ("first_drawn_us", "first_exact_us")):
        assert (drawn[a] <= drawn[b]).all(), (a, b)
    # wanted and never started: one attempt with no generation
    never = df[df["generation"].isna()]
    assert len(never) > 0 and (never["outcome"] == "pending_at_end").all() and never["requested_us"].isna().all()
    # the tile level is read from the tile handle's bits
    assert list(df["tile_level"]) == [(int(t) & ((1 << 60) - 1)) >> 54 for t in df["tile"]]


def test_anomalies_have_one_row_per_frame_per_detector(store_dir: Path) -> None:
    df = read_anomalies(first_session(store_dir))
    assert list(df.columns) == [c.name for c in ANOMALIES]
    assert len(df) == df["frame"].nunique() * len(DETECTORS)
    assert (df.groupby("frame")["detector"].apply(list) == [list(DETECTORS)] * df["frame"].nunique()).all()
    delay = df[df["detector"] == "download_delay"]
    assert (delay["pixels"] == 0).all() and (delay["fraction"] == 0).all() and delay["events"].max() > 0


def test_a_missing_field_is_an_error_that_names_it(store_dir: Path) -> None:
    data = first_session(store_dir).data
    dropped = rewrite(data, lambda t, m: {k: v for k, v in m.items() if k != "after_cancel"} if t == "/anomalies"
                      else m)
    with pytest.raises(ColumnError, match="after_cancel"):
        read_anomalies(Session(dropped))


def test_a_field_of_the_wrong_type_is_an_error_that_names_it(store_dir: Path) -> None:
    data = first_session(store_dir).data
    cast = rewrite(data, lambda t, m: {**m, "pixels": float(m["pixels"]) + 0.5} if t == "/anomalies" else m)
    with pytest.raises(ColumnError, match="pixels.*int"):
        read_anomalies(Session(cast))


def test_an_anomaly_of_another_version_is_refused_and_an_unknown_detector_is_left_out(store_dir: Path) -> None:
    data = first_session(store_dir).data
    bumped = rewrite(data, lambda t, m: {**m, "version": 2} if t == "/anomalies" else m)
    with pytest.raises(ColumnError, match="version 2"):
        read_anomalies(Session(bumped))
    renamed = rewrite(data, lambda t, m: {**m, "detector": "sparkle"}
                      if t == "/anomalies" and m["detector"] == "flicker" else m)
    df = read_anomalies(Session(renamed))
    assert "sparkle" not in set(df["detector"]) and "flicker" not in set(df["detector"])


def test_anomaly_rows_with_events_carry_the_facts_of_the_change(store_dir: Path) -> None:
    df = read_anomalies(first_session(store_dir))
    assert "cause" not in df.columns
    swaps = df[df["detector"].isin(["flicker", "texture_change", "vertex_change"]) & (df["events"] > 0)]
    assert len(swaps) > 20
    for col in ("level_from", "level_to", "role_to", "after_cancel", "magnitude"):
        assert swaps[col].notna().all(), col
    quiet = df[df["events"] == 0]
    assert quiet["level_from"].isna().all() and quiet["after_cancel"].isna().all()
    assert (df.groupby("frame")["segment"].nunique() == 1).all()  # a frame's motion columns repeat on its rows


def test_the_flight_is_read_from_the_session_with_its_segments(store_dir: Path) -> None:
    f = read_flight(first_session(store_dir))
    assert list(f.frames.columns) == [c.name for c in FLIGHT]
    assert [s.kind for s in f.segments] == ["hold", "path", "zoom", "zoom", "orbit"]
    assert list(f.frames.groupby("segment", sort=True)["segment_kind"].first()) == [s.kind for s in f.segments]
    assert f.frames["tape_s"].is_monotonic_increasing and f.period == "1/30"
    assert ((f.frames["height_m"] - f.frames["ground_m"] - f.frames["agl_m"]).abs() < 1e-6).all()
    assert f.frames[f.frames["segment_kind"] == "orbit"]["turn_rate_dps"].abs().min() > 5


def test_a_segment_kind_the_lab_does_not_know_is_kept_by_its_name(store_dir: Path) -> None:
    data = first_session(store_dir).data

    def spiral(topic: str, m: Json) -> Json:
        if topic == "/flight/segments":
            return {**m, "segments": [{**s, "kind": "spiral" if s["kind"] == "orbit" else s["kind"]}
                                      for s in m["segments"]]}
        if topic == "/flight/frame" and m["segment_kind"] == "orbit":
            return {**m, "segment_kind": "spiral"}
        return m

    f = read_flight(Session(rewrite(data, spiral)))
    assert f.segments[-1].kind == "spiral" and "spiral" in set(f.frames["segment_kind"])


def copy_store(store_dir: Path, tmp_path: Path) -> Path:
    dst = tmp_path / "copy"
    shutil.copytree(store_dir, dst)
    return dst


def edit_manifest(root: Path, edit: Callable[[Json], Json]) -> None:
    path = first_run_dir(root) / "session.mcap"
    path.write_bytes(rewrite(path.read_bytes(), record=lambda n, r: edit(r) if n == MANIFEST_RECORD else r))


def test_a_manifest_of_an_unknown_schema_is_refused(store_dir: Path, tmp_path: Path) -> None:
    root = copy_store(store_dir, tmp_path)
    edit_manifest(root, lambda m: {**m, "schema": 2})
    with pytest.raises(UnknownSchema, match="schema 2"):
        Store(root).runs(SCENARIO, DIGEST, BASELINE.version)


def test_a_manifest_missing_a_field_names_it(store_dir: Path, tmp_path: Path) -> None:
    root = copy_store(store_dir, tmp_path)
    edit_manifest(root, lambda m: {**m, "host": {k: v for k, v in m["host"].items() if k != "gpu"}})
    with pytest.raises(FieldError, match="host.gpu"):
        Store(root).runs(SCENARIO, DIGEST, BASELINE.version)


def test_a_record_whose_schema_key_is_unknown_is_refused() -> None:
    out = io.BytesIO()
    w = Writer(out)
    w.start()
    w.add_metadata(MANIFEST_RECORD, {"schema": "2", "json": "{}"})
    w.finish()
    data = out.getvalue()
    with pytest.raises(UnknownSchema, match="'2'"):
        read_record(ranged(data), len(data), MANIFEST_RECORD, "s")


def test_the_manifest_and_the_summary_are_read_by_ranged_reads_only(store_dir: Path) -> None:
    data = first_session(store_dir).data
    reads: list[tuple[int, int]] = []

    def get(a: int, b: int) -> bytes:
        reads.append((a, b))
        return data[a:b + 1]

    manifest = read_record(get, len(data), MANIFEST_RECORD, "s")
    assert isinstance(manifest, dict) and manifest["run"]["repetition"] == 1
    assert len(reads) == 3 and reads[0] == (len(data) - 37, len(data) - 1)
    assert sum(b - a + 1 for a, b in reads) < len(data) // 20  # the data section is not read
    summary = read_record(get, len(data), SUMMARY_RECORD, "s")
    assert isinstance(summary, dict) and summary["detector_order"][0] == "holes"


def test_a_truncated_session_is_unfinished(store_dir: Path) -> None:
    data = first_session(store_dir).data
    for cut in (data[: len(data) // 2], data[:-1], data[:-37], b""):
        assert read_record(ranged(cut), len(cut), MANIFEST_RECORD, "s") is None
    with pytest.raises(SessionError, match="not a complete"):
        Session(data[:-1])


def test_the_summary_record_carries_the_figures_and_each_detectors_totals(store: Store) -> None:
    run = store.runs(SCENARIO, DIGEST, BASELINE.version)[0]
    s = run.summary()
    assert s is not None and s.valid and s.run == run.manifest.run_id
    assert s.detector_order == ("holes", "download_delay", "flicker", "texture_change", "vertex_change")
    assert set(s.detectors) == set(DETECTORS)
    assert s.detectors["flicker"].events == round(s.flicker_parts["id_events"] + s.flicker_parts["luma_events"])
    assert s.detectors["holes"].magnitude_max is None
    assert sorted(s.download_delay_levels) == list(range(10, 18))
    assert len(run.manifest.session_sha256) == 64 and run.manifest.validity.unevaluated == ()


def test_the_store_lists_scenarios_digests_versions_and_runs(store: Store) -> None:
    assert store.scenarios() == [SCENARIO]
    assert store.digests(SCENARIO) == [DIGEST]
    assert store.versions(SCENARIO, DIGEST) == sorted([BASELINE.version, SLOW_FINE.version, HOLEY.version])
    assert [r.manifest.repetition for r in store.runs(SCENARIO, DIGEST, BASELINE.version)] == [1, 2, 3]


def test_a_run_whose_session_carries_no_manifest_is_ignored(store: Store, store_dir: Path) -> None:
    on_disk = [p for p in (store_dir / "runs" / SCENARIO / DIGEST / SLOW_FINE.version).iterdir()]
    assert len(on_disk) == 4  # three finished runs and the unfinished one
    assert all([q.name for q in p.iterdir()] == ["session.mcap"] for p in on_disk)  # a run is one file
    assert len(store.run_refs(SCENARIO, DIGEST, SLOW_FINE.version)) == 3
    assert len(store.runs(SCENARIO, DIGEST, SLOW_FINE.version)) == 3


def test_the_http_reader_answers_like_the_directory_reader(store_dir: Path) -> None:
    server, url = serve(store_dir)
    try:
        local, remote = Store(store_dir), Store(url)
        assert remote.scenarios() == local.scenarios()
        a = local.runs(SCENARIO, DIGEST, HOLEY.version)
        b = remote.runs(SCENARIO, DIGEST, HOLEY.version)
        assert [r.manifest for r in a] == [r.manifest for r in b]
        assert [r.summary() for r in a] == [r.summary() for r in b]
        assert remote.backend.get(a[0].ref.key, (0, 9)) == a[0].session().data[:10]
        pd.testing.assert_frame_equal(read_lifecycle(b[0].session()), read_lifecycle(a[0].session()))
    finally:
        server.shutdown()


def test_the_http_reader_sends_the_callers_headers(store_dir: Path) -> None:
    server, url = serve(store_dir, required_header=("Authorization", "Bearer t"))
    try:
        with pytest.raises(Exception, match="401"):
            Store(url).scenarios()
        assert Store(url, headers={"Authorization": "Bearer t"}).scenarios() == [SCENARIO]
    finally:
        server.shutdown()


def test_the_generator_is_deterministic_from_its_seed(tmp_path: Path) -> None:
    from bench.synth import generate_store

    a, b, c = (generate_store(tmp_path / n, seed=s, versions=(BASELINE,), repetitions=1)
               for n, s in (("a", 1), ("b", 1), ("c", 2)))
    sa, sb, sc = ((first_run_dir(x) / "session.mcap").read_bytes() for x in (a, b, c))
    assert sa == sb
    assert sa != sc
