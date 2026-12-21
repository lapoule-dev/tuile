# SPDX-License-Identifier: MIT OR Apache-2.0
# Copyright (c) lapoule.dev
from __future__ import annotations

import json
import struct
from pathlib import Path

import numpy as np
import pytest

from seaml import batch, mercator, sources, strata, terrain
from seaml.sites import KINDS, SITES, coverage

# --- sites --------------------------------------------------------------------------------------------------


def test_every_kind_has_reference_sites_and_names_are_unique() -> None:
    cov = coverage()
    assert all(cov[k] >= 5 for k in KINDS), cov
    assert len({s.name for s in SITES}) == len(SITES)


def test_sites_span_the_latitudes() -> None:
    bands = {s.latitude_band for s in SITES}
    assert min(bands) <= -5 and max(bands) >= 5  # both polar regions
    assert {-2, -1, 0, 1} <= bands  # the tropics


def test_every_site_label_is_a_known_trainable_source() -> None:
    for s in SITES:
        sources.assert_trainable(set(s.labels) - {"ibcao"})  # IBCAO awaits its licence being read


# --- sources ------------------------------------------------------------------------------------------------


def test_non_commercial_share_alike_and_unread_sources_are_refused() -> None:
    for bad in ("magicbathynet", "osm", "globathy", "ibcao", "nowhere"):
        with pytest.raises(sources.UntrainableSource):
            sources.assert_trainable({"gebco", bad})
    sources.assert_trainable({"gebco", "emodnet", "jrc-gsw", "osi-saf", "swissbathy3d"})


def test_attributions_are_deduplicated() -> None:
    a = sources.attributions({"gebco", "jrc-gsw"})
    assert len(a) == 2 and "Source: EC JRC/Google" in a


# --- mercator -----------------------------------------------------------------------------------------------


def test_pixel_round_trip() -> None:
    for lon, lat in ((6.70, 46.47), (-151.74, -16.50), (15.6, 78.22), (179.99, -64.8)):
        px, py = mercator.lonlat_to_pixel(lon, lat, 14)
        lo, la = mercator.pixel_to_lonlat(px, py, 14)
        assert abs(lo - lon) < 1e-9 and abs(la - lat) < 1e-9


def test_window_covers_the_footprint_and_its_margin() -> None:
    w = mercator.footprint_of(6.70, 46.47)
    assert w.side == 512 + 2 * mercator.MARGIN_PX
    tiles = w.tiles()
    assert len(tiles) == 16  # 2 x 2 inner tiles plus one ring cut by a 64-pixel margin
    covered = np.zeros((w.side, w.side), bool)
    for _, _, dx, dy in tiles:
        covered[max(0, dy) : max(0, dy + 256), max(0, dx) : max(0, dx + 256)] = True
    assert covered.all()


def test_contiguous_footprints_share_their_margin_pixels() -> None:
    w = mercator.footprint_of(57.31, -20.45)
    e = w.neighbour(1, 0)
    # the east neighbour's window starts `inner` imagery pixels further east
    assert e.origin[0] - w.origin[0] == w.inner and e.origin[1] == w.origin[1]
    # the same ground point maps to window pixels differing by exactly `inner`
    lon, lat = w.lonlat(w.margin + w.inner - 10.5, 300.5)
    px, _ = mercator.lonlat_to_pixel(lon, lat, w.iz)
    assert abs((px - e.origin[0]) - (w.inner - 10.5 + w.margin - w.inner)) < 1e-6


def test_window_wraps_the_antimeridian() -> None:
    w = mercator.Window(13, (1 << 13) - 1, 4000)
    xs = {t[0] for t in w.tiles()}
    assert 0 in xs and (1 << 14) - 1 in xs


# --- terrain ------------------------------------------------------------------------------------------------


def _tile(extensions: list[tuple[int, bytes]], vertices: int = 3) -> bytes:
    out = bytearray(88)
    out += struct.pack("<I", vertices)
    out += b"\0" * (6 * vertices)
    out += struct.pack("<I", 1) + struct.pack("<3H", 0, 0, 0)  # one triangle, high-water-mark codes
    for _ in range(4):
        out += struct.pack("<I", 1) + struct.pack("<H", 0)
    for ext_id, payload in extensions:
        out += bytes([ext_id]) + struct.pack("<I", len(payload)) + payload
    return bytes(out)


def test_uniform_and_grid_water_masks_are_read() -> None:
    m = terrain.watermask_of(_tile([(1, b"\0" * 6), (2, bytes([255]))]))
    assert m is not None and m.shape == (256, 256) and (m == 255).all()
    grid = np.zeros((256, 256), np.uint8)
    grid[0, :128] = 255  # north-west quarter of the first row
    m = terrain.watermask_of(_tile([(2, grid.tobytes())]))
    assert m is not None and m[0, 0] == 255 and m[0, 200] == 0 and m[255, 0] == 0


def test_a_mask_of_another_length_is_ignored_and_none_is_none() -> None:
    assert terrain.watermask_of(_tile([(2, bytes([255] * 7))])) is None
    assert terrain.watermask_of(_tile([])) is None


def test_a_truncated_tile_is_an_error() -> None:
    with pytest.raises(terrain.TerrainError):
        terrain.watermask_of(_tile([(2, bytes([255]))])[:-1])


def test_geographic_tiles_and_mask_lookup() -> None:
    assert terrain.geo_tile_of(-180.0, -90.0, 0) == (0, 0)
    assert terrain.geo_tile_of(10.0, 10.0, 0) == (1, 0)
    w, s, e, n = terrain.geo_tile_bounds(1, 0, 0)
    assert (w, s, e, n) == (0.0, -90.0, 180.0, 90.0)
    mask = np.zeros((256, 256), np.uint8)
    mask[0, 255] = 255  # north-east corner texel
    assert terrain.mask_value(mask, 1, 0, 0, 179.9, 89.9) == 255
    assert terrain.mask_value(mask, 1, 0, 0, 0.1, -89.9) == 0


# --- strata -------------------------------------------------------------------------------------------------


def test_infeasible_cells_are_not_asked_for() -> None:
    cs = strata.cells()
    assert not any(c.kind == "ice" and c.band in (-1, 0) for c in cs)
    assert not any(c.kind == "reef-lagoon" and c.band >= 3 for c in cs)
    assert any(c.kind == "ice" and c.band == 5 and c.season == "jja" for c in cs)  # polar summer ice


def test_reference_sites_are_always_test_and_splits_are_by_block() -> None:
    for s in SITES:
        assert strata.split_of(s.lon, s.lat) == "test"
    shares = {"train": 0, "val": 0, "test": 0}
    for i in range(-80, 80):
        for j in range(-170, 170, 3):
            shares[strata.split_of(j + 0.5, i + 0.5)] += 1
    total = sum(shares.values())
    assert 0.10 < shares["test"] / total < 0.22 and 0.04 < shares["val"] / total < 0.12
    # two points of the same block always share a split
    assert strata.split_of(10.1, 40.1) == strata.split_of(11.9, 41.9)


def test_short_cells_reports_only_cells_the_world_has() -> None:
    c = strata.Cell("lake", 3, 2, "clear", "jja")
    samples = [c] * 10
    assert strata.short_cells(samples, present={c}) == [(c, 10)]
    assert strata.short_cells([c] * strata.MIN_PER_CELL, present={c}) == []


def test_southern_seasons_are_flipped() -> None:
    assert strata.season_of(1, 45.0) == "djf" and strata.season_of(1, -45.0) == "jja"


# --- batch --------------------------------------------------------------------------------------------------


def test_jobs_are_spot_only_with_preemption_retried() -> None:
    spec = batch.JobSpec(
        "sea-ml-pilot",
        "europe-docker.pkg.dev/p/r/seaml:1",
        ["python", "-m", "x"],
        10,
        5,
        machine_type="g2-standard-8",
        gpu="nvidia-l4",
    )
    j = spec.to_json()
    policy = j["allocationPolicy"]["instances"][0]["policy"]  # type: ignore[index]
    assert policy["provisioningModel"] == "SPOT"
    task = j["taskGroups"][0]["taskSpec"]  # type: ignore[index]
    assert task["maxRetryCount"] == 3
    assert task["lifecyclePolicies"][0]["actionCondition"]["exitCodes"] == [50001]
    assert j["labels"]["job"] == "sea-ml-pilot"  # type: ignore[index]
    assert j["allocationPolicy"]["instances"][0]["installGpuDrivers"] is True  # type: ignore[index]
    json.dumps(j)


def test_jobs_are_bounded() -> None:
    with pytest.raises(ValueError):
        batch.JobSpec("x", "i", ["c"], 4, 5)
    with pytest.raises(ValueError):
        batch.JobSpec("x", "i", ["c"], 4, 2, max_run_duration_s=5 * 3600)


def test_shards_are_stable_and_complete() -> None:
    items = [f"t{i}" for i in range(23)]
    parts = [batch.task_shard(i, 4, items) for i in range(4)]
    assert sorted(item for part in parts for item in part) == sorted(items)
    assert batch.task_shard(2, 4, items) == parts[2]
    assert batch.missing(["a", "b", "c"], {"a", "c"}) == ["b"]


# --- jrc ----------------------------------------------------------------------------------------------------


def test_jrc_tiles_are_named_by_west_and_north_edges() -> None:
    from seaml import jrc

    assert jrc.tile_name(6.7, 46.47) == "occurrence_0E_50Nv1_4_2021.tif"
    assert jrc.tile_name(-59.9, -3.13) == "occurrence_60W_0Nv1_4_2021.tif"  # north edge on the equator
    assert jrc.tile_name(57.31, -20.45) == "occurrence_50E_20Sv1_4_2021.tif"
    assert jrc.tile_name(-0.07, 47.26) == "occurrence_10W_50Nv1_4_2021.tif"


def test_a_bucket_volume_is_mounted_in_the_task():
    from seaml.batch import JobSpec

    spec = JobSpec("j", "img", ["true"], 1, 1, gcs_volume=("bucket", "/mnt/disks/lab")).to_json()
    task = spec["taskGroups"][0]["taskSpec"]  # type: ignore[index]
    assert task["volumes"] == [{"gcs": {"remotePath": "bucket"}, "mountPath": "/mnt/disks/lab"}]
    assert spec["allocationPolicy"]["instances"][0]["policy"]["provisioningModel"] == "SPOT"  # type: ignore[index]


def test_gebco_job_cuts_one_box_per_site_and_is_spot():
    from seaml import jobs_gebco
    from seaml.sites import SITES

    assert len(jobs_gebco.boxes()) == len(SITES)
    _name, w, n, e, s = jobs_gebco.boxes()[0].split()
    assert float(w) < float(e) and float(s) < float(n)
    j = jobs_gebco.spec().to_json()
    assert j["allocationPolicy"]["instances"][0]["policy"]["provisioningModel"] == "SPOT"  # type: ignore[index]


def test_grid_sample_is_bilinear_and_nan_outside():
    import numpy as np

    from seaml.labels import Grid, depth_of

    g = Grid(np.array([[0.0, 10.0], [20.0, 30.0]], np.float32), west=0.0, north=2.0, res_x=1.0, res_y=1.0)
    v = g.sample(np.array([1.0, 5.0]), np.array([1.0, 1.0]))
    assert abs(v[0] - 15.0) < 1e-5 and np.isnan(v[1])
    assert np.isnan(depth_of(np.array([3.0]))[0]) and depth_of(np.array([-4.0]))[0] == 4.0


def test_the_depth_ladder_round_trips_within_a_step():
    from seaml import scene

    d = np.array([0.1, 0.5, 3.0, 25.0, 150.0, 200.0])
    back = scene.depth_of_byte(scene.depth_byte(d))
    assert np.all(np.abs(np.log(back / d)) <= 0.016)  # half a step of the ~3 % ladder
    assert scene.depth_of_byte(np.array([0]))[0] == 0.0


def test_the_wave_table_follows_the_crate():
    from seaml import scene

    t = scene.wave_table(1.0, 0.0)
    lengths = 2 * np.pi / t["waves"][:, 2]
    assert 80.0 * 0.78 <= lengths[0] <= 80.0 * 1.22 and 2.4 * 0.78 <= lengths[-1] <= 2.4 * 1.22
    assert np.allclose(np.hypot(t["waves"][:, 0], t["waves"][:, 1]), 1.0)
    assert t["chop"] <= 1.0 and t["foam_th"] == 0.56


def test_the_review_config_is_well_formed():
    import xml.etree.ElementTree as ET

    from seaml.review import CONFIG

    root = ET.fromstring(CONFIG)
    names = {e.get("name") for e in root.iter() if e.get("name")}
    assert {"input", "manual", "dl", "prefer", "score_manual", "score_dl", "input_quality"} <= names


def test_no_marine_depth_for_a_lake_nor_for_dry_ground():
    from seaml.labels import INLAND, dry

    assert {"lake-michigan-sleeping-bear", "lake-baikal-listvyanka"} <= INLAND
    assert "maldives-north-male" not in INLAND
    jrc = np.array([0, 90, 255, 255, 0], np.uint8)
    cwt = np.array([0, 0, 1, 255, 1], np.uint8)
    assert dry(jrc, cwt).tolist() == [True, False, False, False, False]


def test_an_excluded_window_takes_its_neighbours_along():
    from seaml.assemble import ring

    gone = ring([Path("review/a/13_10_20.npz")])
    assert len(gone) == 9 and (13, 11, 19) in gone and (13, 12, 20) not in gone
