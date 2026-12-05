# SPDX-License-Identifier: MIT OR Apache-2.0
# Copyright (c) lapoule.dev
from __future__ import annotations

import json
import shutil
from pathlib import Path

import pandas as pd
import pyarrow.parquet as pq
import pytest

from bench.devserver import serve
from bench.schema import ColumnError, FieldError, UnknownSchema
from bench.store import Store
from bench.synth import BASELINE, DIGEST, HOLEY, SCENARIO, SLOW_FINE
from bench.tables import ANOMALIES, DETECTORS, LIFECYCLE, read_anomalies, read_lifecycle


def first_run_dir(root: Path, version: str = BASELINE.version) -> Path:
    return min((root / "runs" / SCENARIO / DIGEST / version).iterdir())


def test_lifecycle_parquet_is_read_with_the_specifications_columns(store_dir: Path) -> None:
    df = read_lifecycle(first_run_dir(store_dir) / "lifecycle.parquet")
    assert list(df.columns) == [c.name for c in LIFECYCLE]
    assert len(df) > 1000
    assert str(df["wanted_us"].dtype) == "Int64"
    assert df["resource"].iloc[0].startswith(("mesh/", "drape/"))
    # a cancelled attempt has a cancel time and nothing after it: nullable, not NaN
    cancelled = df[df["outcome"] == "cancelled"]
    assert len(cancelled) > 0
    assert cancelled["cancelled_us"].notna().all()
    assert cancelled["first_exact_us"].isna().all()
    assert set(df["outcome"]) <= {"drawn", "cancelled", "failed", "evicted_undrawn", "pending_at_end"}


def test_anomalies_parquet_has_one_row_per_frame_per_detector(store_dir: Path) -> None:
    df = read_anomalies(first_run_dir(store_dir) / "anomalies.parquet")
    assert list(df.columns) == [c.name for c in ANOMALIES]
    assert len(df) == df["frame"].nunique() * len(DETECTORS)
    assert (df.groupby("frame")["detector"].apply(list) == [list(DETECTORS)] * df["frame"].nunique()).all()


def rewrite(src: Path, dst: Path, drop: str | None = None, cast: tuple[str, str] | None = None) -> Path:
    t = pq.read_table(src)
    if drop:
        t = t.drop_columns([drop])
    if cast:
        t = t.set_column(t.schema.get_field_index(cast[0]), cast[0], t.column(cast[0]).cast(cast[1]))
    pq.write_table(t, dst)
    return dst


def test_a_missing_column_is_an_error_that_names_it(store_dir: Path, tmp_path: Path) -> None:
    src = first_run_dir(store_dir) / "lifecycle.parquet"
    with pytest.raises(ColumnError, match="first_exact_us"):
        read_lifecycle(rewrite(src, tmp_path / "l.parquet", drop="first_exact_us"))


def test_a_column_of_the_wrong_type_is_an_error_that_names_it(store_dir: Path, tmp_path: Path) -> None:
    src = first_run_dir(store_dir) / "lifecycle.parquet"
    with pytest.raises(ColumnError, match="tile_level.*int64"):
        read_lifecycle(rewrite(src, tmp_path / "l.parquet", cast=("tile_level", "int64")))


def test_asked_columns_are_required_only_when_asked_for(store_dir: Path, tmp_path: Path) -> None:
    src = first_run_dir(store_dir) / "anomalies.parquet"
    stripped = rewrite(src, tmp_path / "a.parquet", drop="cause")
    assert len(read_anomalies(stripped)) > 0
    with pytest.raises(ColumnError, match="cause"):
        read_anomalies(stripped, asked=True)


def copy_store(store_dir: Path, tmp_path: Path) -> Path:
    dst = tmp_path / "copy"
    shutil.copytree(store_dir, dst)
    return dst


def test_a_manifest_of_an_unknown_schema_is_refused(store_dir: Path, tmp_path: Path) -> None:
    root = copy_store(store_dir, tmp_path)
    m = first_run_dir(root) / "manifest.json"
    doc = json.loads(m.read_text())
    doc["schema"] = 2
    m.write_text(json.dumps(doc))
    with pytest.raises(UnknownSchema, match="schema 2"):
        Store(root).runs(SCENARIO, DIGEST, BASELINE.version)


def test_a_manifest_missing_a_field_names_it(store_dir: Path, tmp_path: Path) -> None:
    root = copy_store(store_dir, tmp_path)
    m = first_run_dir(root) / "manifest.json"
    doc = json.loads(m.read_text())
    del doc["host"]["gpu"]
    m.write_text(json.dumps(doc))
    with pytest.raises(FieldError, match="host.gpu"):
        Store(root).runs(SCENARIO, DIGEST, BASELINE.version)


def test_the_store_lists_scenarios_digests_versions_and_runs(store: Store) -> None:
    assert store.scenarios() == [SCENARIO]
    assert store.digests(SCENARIO) == [DIGEST]
    assert store.versions(SCENARIO, DIGEST) == sorted([BASELINE.version, SLOW_FINE.version, HOLEY.version])
    assert [r.manifest.repetition for r in store.runs(SCENARIO, DIGEST, BASELINE.version)] == [1, 2, 3]


def test_a_run_directory_without_a_manifest_is_ignored(store: Store, store_dir: Path) -> None:
    on_disk = [p for p in (store_dir / "runs" / SCENARIO / DIGEST / SLOW_FINE.version).iterdir()]
    assert len(on_disk) == 4  # three finished runs and the unfinished one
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
        assert remote.backend.get(f"{a[0].ref.prefix}summary.json", (0, 9)) == a[0].file("summary.json")[:10]
        pd.testing.assert_frame_equal(read_lifecycle(b[0].file("lifecycle.parquet")),
                                      read_lifecycle(a[0].file("lifecycle.parquet")))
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

    a, b, c = (generate_store(tmp_path / n, seed=s) for n, s in (("a", 1), ("b", 1), ("c", 2)))
    sa, sb, sc = (first_run_dir(x) / "summary.json" for x in (a, b, c))
    assert sa.read_text() == sb.read_text()
    assert sa.read_text() != sc.read_text()
