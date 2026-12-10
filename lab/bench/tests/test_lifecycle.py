# SPDX-License-Identifier: MIT OR Apache-2.0
# Copyright (c) lapoule.dev
"""The joins of §3.6, each on a few hand-written messages."""

from __future__ import annotations

from typing import Any

import pandas as pd

from bench.lifecycle import (
    CLOCK,
    DECISIONS,
    DRAW,
    EVENTS,
    FETCH_CANCELS,
    FETCH_DONE,
    FRAME,
    NEED,
    derive,
    parse_resource,
)

Json = dict[str, Any]
ORIGIN = 1_000_000
T = 0x0E << 54 | 5 << 27 | 9  # a level-14 terrain tile
TILE = f"{T:016x}"
MESH = f"mesh/{TILE}"
DRAPE = f"drape/{TILE}/0/13"


def head(step: int, **body: Any) -> Json:
    return {"version": 1, "frame": 0, "step": step, "now_us": ORIGIN + 1000 * step, **body}


def need(step: int, present: bool = True, max_level: int = 13, tiles: bool = True) -> Json:
    rows = [{"tile": TILE, "class": "terrain_mesh", "level": 14, "list": "drawn" if present else "candidate",
             "present": present, "drapes": [{"layer": 0, "max_level": max_level}]}] if tiles else []
    return head(step, tiles=rows)


def decisions(step: int, start: list[Json] | None = None, cancel: list[Json] | None = None,
              evict: list[str] | None = None, reasons: dict[str, int] | None = None) -> Json:
    return head(step, start=start or [], cancel=cancel or [], evict=[{"resource": r} for r in evict or []],
                cancels_by_reason=reasons or {})


def event(step: int, kind: str, resource: str, generation: int, size: int | None = None) -> Json:
    e: Json = {"kind": kind, "resource": resource, "generation": generation}
    if size is not None:
        e["bytes"] = size
    return head(step, events=[e])


def frame(n: int, step: int, uploaded: list[str] | None = None) -> Json:
    return {"version": 1, "frame": n, "generation": step, "now_us": ORIGIN + 1000 * step + 1,
            "uploaded": [{"resource": r, "bytes": 1} for r in uploaded or []]}


def draw(step: int, *items: tuple[str, str, list[str]]) -> Json:
    return head(step, items=[{"index": i, "mesh": m, "role": role, "drapes": [{"layer": 0, "resource": d}
                                                                             for d in drapes]}
                             for i, (m, role, drapes) in enumerate(items)])


def start(resource: str, generation: int) -> Json:
    return {"resource": resource, "generation": generation, "class": "terrain_mesh", "source": "network"}


def topics(**by: list[Json]) -> dict[str, list[Json]]:
    names = {"need": NEED, "decisions": DECISIONS, "events": EVENTS, "draw": DRAW, "frame": FRAME,
             "done": FETCH_DONE, "cancels": FETCH_CANCELS}
    out = {CLOCK: [{"version": 1, "budget_us_at_origin": ORIGIN}]}
    out.update({names[k]: v for k, v in by.items()})
    return out


def row(df: pd.DataFrame, resource: str, generation: int | None) -> pd.Series:
    sel = df[(df["resource"] == resource) & (df["generation"].isna() if generation is None
                                             else df["generation"] == generation)]
    assert len(sel) == 1, sel
    return sel.iloc[0]


def test_a_resource_name_gives_its_kind_tile_level_and_layer() -> None:
    m, d = parse_resource(MESH), parse_resource(DRAPE)
    assert m is not None and (m.kind, m.tile, m.tile_level, m.layer) == ("mesh", T, 14, None)
    assert d is not None and (d.kind, d.layer, d.imagery_level, d.tile_level) == ("drape", 0, 13, 14)
    assert parse_resource("Mesh(TileId(3))") is None and parse_resource("mesh/zz") is None


def test_one_attempt_is_stamped_from_each_topic_on_the_runs_clock() -> None:
    df = derive(topics(
        need=[need(10)],
        decisions=[decisions(12, start=[start(MESH, 1)])],
        done=[{"version": 1, "frame": 0, "done": [{"resource": MESH, "generation": 1, "bytes": 900,
                                                    "now_us": ORIGIN + 14_000}]}],
        events=[event(15, "loaded", MESH, 1, 1000), event(16, "drawable", MESH, 1)],
        frame=[frame(0, 15), frame(1, 17, uploaded=[MESH]), frame(2, 18), frame(3, 19)],
        draw=[draw(18, (MESH, "held", [])), draw(19, (MESH, "exact", []))],
    ))
    r = row(df, MESH, 1)
    assert (r["wanted_us"], r["requested_us"], r["fetched_us"], r["decoded_us"], r["drawable_us"]) == (
        10_000, 12_000, 14_000, 15_000, 16_000)
    assert r["uploaded_us"] == 17_001 and r["first_drawn_us"] == 18_001 and r["first_drawn_frame"] == 2
    assert r["first_drawn_role"] == "held" and r["first_exact_us"] == 19_001
    assert r["bytes"] == 1000 and r["outcome"] == "drawn" and r["list_first"] == "drawn" and r["present_first"]
    assert r["class"] == "terrain_mesh" and r["source"] == "network" and r["tile_level"] == 14


def test_a_cancel_and_its_restart_share_one_wait_and_a_higher_generation_is_a_new_attempt() -> None:
    df = derive(topics(
        need=[need(10)],
        decisions=[decisions(11, start=[start(MESH, 1)]),
                   decisions(13, cancel=[{"resource": MESH, "generation": 1}], reasons={"timeout": 1, "grace": 0}),
                   decisions(14, start=[start(MESH, 2)])],
        cancels=[{"version": 1, "frame": 0, "cancels": [{"resource": MESH, "generation": 1,
                                                         "now_us": ORIGIN + 13_500}]}],
        events=[event(16, "drawable", MESH, 2)],
        frame=[frame(0, 17)], draw=[draw(17, (MESH, "exact", []))],
    ))
    first, second = row(df, MESH, 1), row(df, MESH, 2)
    assert first["outcome"] == "cancelled" and first["cancelled_us"] == 13_500  # the loader's time
    assert first["cancel_reason"] == "timeout"
    assert second["outcome"] == "drawn" and first["wanted_us"] == second["wanted_us"] == 10_000
    assert set(df[df["generation"].isna()]["resource"]) == {DRAPE}  # the drape the tile asks for: never started


def test_a_cancel_reason_is_given_only_when_the_step_has_one() -> None:
    df = derive(topics(
        need=[need(10)],
        decisions=[decisions(11, start=[start(MESH, 1)]),
                   decisions(12, cancel=[{"resource": MESH, "generation": 1}], reasons={"timeout": 1, "grace": 1})],
    ))
    r = row(df, MESH, 1)
    assert r["cancelled_us"] == 12_000 and pd.isna(r["cancel_reason"])  # the budget's time; two reasons: none


def test_leaving_the_need_and_coming_back_is_a_second_wait() -> None:
    df = derive(topics(
        need=[need(10), need(20, tiles=False), need(30, present=False)],
        decisions=[decisions(11, start=[start(MESH, 1)]), decisions(31, start=[start(MESH, 2)])],
    ))
    assert row(df, MESH, 1)["wanted_us"] == 10_000 and row(df, MESH, 1)["present_first"]
    assert row(df, MESH, 2)["wanted_us"] == 30_000 and not row(df, MESH, 2)["present_first"]


def test_an_attempt_started_ahead_of_the_need_has_no_wait() -> None:
    df = derive(topics(need=[need(50)], decisions=[decisions(11, start=[start(MESH, 1)])]))
    r = row(df, MESH, 1)
    assert r["wanted_us"] == r["requested_us"] == 11_000 and not r["present_first"] and pd.isna(r["list_first"])


def test_a_drape_is_wanted_only_where_its_tiles_drapes_reach_its_level() -> None:
    df = derive(topics(need=[need(10, max_level=12), need(20, max_level=13)],
                       decisions=[decisions(21, start=[start(DRAPE, 1)])]))
    assert row(df, DRAPE, 1)["wanted_us"] == 20_000
    never = df[df["generation"].isna()]
    assert set(never["resource"]) == {MESH, f"drape/{TILE}/0/12"}  # wanted, never started: one row each
    assert (never["outcome"] == "pending_at_end").all()


def test_an_evict_ends_the_resident_generation_and_a_draw_holds_only_what_is_resident() -> None:
    df = derive(topics(
        need=[need(10)],
        decisions=[decisions(11, start=[start(MESH, 1)]), decisions(13, evict=[MESH]),
                   decisions(14, start=[start(MESH, 2)])],
        events=[event(12, "drawable", MESH, 1), event(16, "drawable", MESH, 2)],
        draw=[draw(14, (MESH, "exact", []))],
        frame=[frame(0, 14), frame(1, 15), frame(2, 16)],
    ))
    first, second = row(df, MESH, 1), row(df, MESH, 2)
    assert first["evicted_us"] == 13_000 and first["outcome"] == "evicted_undrawn"
    assert second["first_drawn_frame"] == 2  # frames 0 and 1 drew the set while no generation was resident


def test_the_draw_set_in_force_is_the_last_at_or_before_the_frames_step_and_a_drape_takes_its_items_role() -> None:
    df = derive(topics(
        need=[need(10)],
        decisions=[decisions(11, start=[start(MESH, 1), start(DRAPE, 1)])],
        events=[event(12, "drawable", MESH, 1), event(12, "drawable", DRAPE, 1)],
        draw=[draw(13, (MESH, "held", [DRAPE])), draw(20, (MESH, "exact", [DRAPE]))],
        frame=[frame(0, 13), frame(1, 19), frame(2, 25)],
    ))
    for res in (MESH, DRAPE):
        r = row(df, res, 1)
        assert r["first_drawn_frame"] == 0 and r["first_drawn_role"] == "held" and r["first_exact_us"] == 25_001


def test_a_drape_replaced_by_another_of_its_tile_and_layer_is_stamped_at_its_last_frame() -> None:
    finer = f"drape/{TILE}/0/14"
    df = derive(topics(
        need=[need(10, max_level=14)],
        decisions=[decisions(11, start=[start(DRAPE, 1), start(finer, 1)])],
        events=[event(12, "drawable", DRAPE, 1), event(12, "drawable", finer, 1)],
        draw=[draw(13, (MESH, "exact", [DRAPE])), draw(15, (MESH, "exact", [finer]))],
        frame=[frame(0, 13), frame(1, 14), frame(2, 15)],
    ))
    assert row(df, DRAPE, 1)["replaced_us"] == 14_001 and pd.isna(row(df, finer, 1)["replaced_us"])


def test_a_failure_and_a_pending_attempt_have_their_outcomes() -> None:
    df = derive(topics(
        need=[need(10)],
        decisions=[decisions(11, start=[start(MESH, 1), start(DRAPE, 1)])],
        events=[event(12, "failed", MESH, 1)],
    ))
    assert row(df, MESH, 1)["outcome"] == "failed" and row(df, DRAPE, 1)["outcome"] == "pending_at_end"
