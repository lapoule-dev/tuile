# SPDX-License-Identifier: MIT OR Apache-2.0
# Copyright (c) lapoule.dev
"""The manifest (§3.3), typed: the JSON of the session's `tuile.bench.manifest` metadata record. Every field the
specification lists is read; a missing or mistyped one is an error, a field it does not list is ignored."""

from __future__ import annotations

from dataclasses import dataclass

from .schema import check_schema


@dataclass(frozen=True)
class Host:
    gpu: str
    driver: str
    backend: str
    cpus: int
    memory_bytes: int

    @property
    def gpu_class(self) -> tuple[str, str]:
        """Two runs compare only when this matches (§6)."""
        return (self.gpu, self.driver)


@dataclass(frozen=True)
class Validity:
    valid: bool
    reasons: tuple[str, ...]
    unevaluated: tuple[str, ...]


@dataclass(frozen=True)
class Counts:
    frames_drawn: int
    frames_captured: int
    aux_frames: int
    frames_refused: int
    frames_lost: int
    readback_slots_start: int
    readback_slots: int
    readback_high_water: int
    readback_bytes: int
    readback_bytes_max: int
    requests: int
    requests_outside_coverage: int
    capture_render_us_max: int


@dataclass(frozen=True)
class Manifest:
    schema: int
    scenario_name: str
    scenario_digest: str
    corridor_name: str
    corridor_digest: str
    engine_version: str
    engine_commit: str
    engine_image: str
    run_id: str
    repetition: int
    started_utc: str
    ended_utc: str
    host: Host
    viewport: tuple[int, int]
    refresh_hz: float
    pace: str
    wall_period_s: float
    scene_instant_utc: str
    capture: dict[str, int | str]
    network_profile: str
    network_digest: str
    network_seed: int
    sources: tuple[dict[str, str], ...]
    counts: Counts
    validity: Validity
    checker_version: str
    checker_options: dict[str, float | int | str]
    session_sha256: str
    """The session's bytes as the run recorded them, before the checker added its records."""


COUNTS: tuple[str, ...] = tuple(Counts.__dataclass_fields__)


def parse_manifest(raw: object, where: str = "tuile.bench.manifest") -> Manifest:
    o = check_schema(raw, where)
    vp = o._typed("render.viewport", list, "[width, height]")
    if len(vp) != 2 or not all(isinstance(v, int) and not isinstance(v, bool) for v in vp):
        raise ValueError(f"{where}: field 'render.viewport' must be two integers")
    cap = o.obj("capture")
    capture: dict[str, int | str] = {"codec": cap.string("codec")}
    for k in ("qp", "gop", "b_frames", "readback_slots", "aux_divisor", "depth_steps_per_octave"):
        capture[k] = cap.integer(k)
    c = o.obj("counts")
    opts = o.obj("checker.options").data
    return Manifest(
        schema=o.integer("schema"),
        scenario_name=o.string("scenario.name"),
        scenario_digest=o.string("scenario.digest"),
        corridor_name=o.string("corridor.name"),
        corridor_digest=o.string("corridor.digest"),
        engine_version=o.string("engine.version"),
        engine_commit=o.string("engine.commit"),
        engine_image=o.string("engine.image"),
        run_id=o.string("run.id"),
        repetition=o.integer("run.repetition"),
        started_utc=o.string("run.started_utc"),
        ended_utc=o.string("run.ended_utc"),
        host=Host(o.string("host.gpu"), o.string("host.driver"), o.string("host.backend"), o.integer("host.cpus"),
                  o.integer("host.memory_bytes")),
        viewport=(int(vp[0]), int(vp[1])),
        refresh_hz=o.number("render.refresh_hz"),
        pace=o.string("render.pace"),
        wall_period_s=o.number("render.wall_period_s"),
        scene_instant_utc=o.string("render.scene_instant_utc"),
        capture=capture,
        network_profile=o.string("network.profile"),
        network_digest=o.string("network.digest"),
        network_seed=o.integer("network.seed"),
        sources=tuple({k: s.string(k) for k in ("role", "source", "licence", "attribution", "archive", "sha256")}
                      for s in o.objs("sources")),
        counts=Counts(*(c.integer(k) for k in COUNTS)),
        validity=Validity(o.boolean("validity.valid"), o.strs("validity.reasons"), o.strs("validity.unevaluated")),
        checker_version=o.string("checker.version"),
        checker_options={k: v for k, v in opts.items()},
        session_sha256=o.string("session.sha256"),
    )
