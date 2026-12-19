# SPDX-License-Identifier: MIT OR Apache-2.0
# Copyright (c) lapoule.dev
"""The lifecycle of each attempt, read from the session's raw topics (§3.6). There is no lifecycle table nor topic.

The unit is the attempt, `(resource, generation)`; a resource wanted and never started is one attempt without a
generation. Every time is in µs since the run's origin: a budget or fetch `now_us` less `/budget/clock`
`budget_us_at_origin`.

The joins, as §3.6 states them:

- a `start` of `/budget/decisions` opens an attempt, with its `class`, `source` and the message's `now_us`;
- `/fetch/done`, `/fetch/cancels` and `/budget/events` carry `(resource, generation)`;
- an `evict` names the resource only: it ends the attempt resident at that step (the latest generation that was
  `drawable` and not evicted since);
- `/budget/frame` names what it uploaded without generation: the attempt resident at the step the frame drew;
- `/budget/draw` lists the draw set, items of a mesh and its drapes with a `role`; the set in force at a step is the
  last one at or before it, and a frame drew the set in force at its `generation`;
- the wait: a resource enters the need at a step whose `/budget/need` lists it (a mesh: its tile; a drape: its tile,
  whose `drapes` reach its level on its layer) after a step that did not. Attempts that follow one another without
  the resource leaving the need share that entry: one wait.

What this reader adds of its own, where §3.6 is silent:

- a step without a `/budget/need` message keeps the need of the last one (a log written on change reads the same
  as one written every step);
- an attempt started while its resource was not in the need (ahead of it) has no wait: `wanted_us` is its start,
  `present_first` false;
- a resource whose name this lab cannot read (§3.4) is left out, not guessed;
- a frame without `now_us` stamps nothing it drew or uploaded with a time; its frame number is kept.

Not in the session per attempt (§3.6), and therefore not here: the server's first byte and the bytes landed at a
cancel. `first_drawn_*`, `first_exact_us` and `replaced_us` are draw-set times, not pixel times."""

from __future__ import annotations

import bisect
from collections.abc import Iterable, Mapping, Sequence
from dataclasses import dataclass, field
from typing import Any

import pandas as pd

from .session import Json, Session
from .tables import LIFECYCLE, typed_frame

CLOCK = "/budget/clock"
NEED = "/budget/need"
EVENTS = "/budget/events"
DECISIONS = "/budget/decisions"
DRAW = "/budget/draw"
FRAME = "/budget/frame"
FETCH_DONE = "/fetch/done"
FETCH_CANCELS = "/fetch/cancels"
TOPICS: tuple[str, ...] = (CLOCK, NEED, EVENTS, DECISIONS, DRAW, FRAME, FETCH_DONE, FETCH_CANCELS)
"""What the lifecycle is read from."""

_TAG_SHIFT = 60
_PAYLOAD = (1 << _TAG_SHIFT) - 1
_LEVEL_SHIFT = 54


@dataclass(frozen=True)
class Named:
    """What a resource's name (§3.4) says: `mesh/<tile>`, `drape/<tile>/<layer>/<level>`, `sea/<tile>/<layer>/<level>`.
    `tile_level` is read from the tile handle's terrain bits (level at bit 54)."""

    kind: str
    tile: int
    tile_level: int
    layer: int | None
    imagery_level: int | None

    @property
    def slot(self) -> tuple[str, int, int | None]:
        """What one draw holds once: a mesh per tile, a drape or a sea per tile and layer."""
        return (self.kind, self.tile, self.layer)


def parse_resource(name: str) -> Named | None:
    parts = name.split("/")
    try:
        if parts[0] == "mesh" and len(parts) == 2:
            tile = int(parts[1], 16)
            return Named("mesh", tile, (tile & _PAYLOAD) >> _LEVEL_SHIFT, None, None)
        if parts[0] in ("drape", "sea") and len(parts) == 4:
            tile = int(parts[1], 16)
            return Named(parts[0], tile, (tile & _PAYLOAD) >> _LEVEL_SHIFT, int(parts[2]), int(parts[3]))
    except ValueError:
        return None
    return None


Key = tuple[str, int | None]


@dataclass
class Attempt:
    resource: str
    named: Named
    generation: int | None
    first_step: int
    cls: str | None = None
    source: str | None = None
    started_step: int | None = None
    requested_us: int | None = None
    fetched_us: int | None = None
    decoded_us: int | None = None
    bytes: int | None = None
    fetched_bytes: int | None = None
    drawable_us: int | None = None
    drawable_step: int | None = None
    uploaded_us: int | None = None
    first_drawn_us: int | None = None
    first_drawn_frame: int | None = None
    first_drawn_role: str | None = None
    first_exact_us: int | None = None
    replaced_us: int | None = None
    evicted_us: int | None = None
    evicted_step: int | None = None
    cancelled_us: int | None = None
    cancel_reason: str | None = None
    failed: bool = False
    last_drawn_us: int | None = field(default=None, repr=False)


@dataclass(frozen=True)
class Listed:
    """One `/budget/need` message's row for a tile."""

    index: int
    step: int
    at_us: int
    row: Json


def _int(v: Any) -> int | None:
    return v if isinstance(v, int) and not isinstance(v, bool) else None


def _by_step(rows: Iterable[Json]) -> list[Json]:
    return sorted(rows, key=lambda m: (_int(m.get("step")) or 0))


def _wants(named: Named, row: Json) -> bool:
    """Whether a need row of the resource's tile asks for it."""
    if named.kind == "mesh":
        return True
    for d in row.get("drapes") or ():
        if d.get("layer") == named.layer and (_int(d.get("max_level")) or -1) >= (named.imagery_level or 0):
            return True
    return False


class _Need:
    """Each tile's rows in `/budget/need`, and the entries of a resource into it."""

    def __init__(self, messages: Sequence[Json], origin: int) -> None:
        self.by_tile: dict[int, list[Listed]] = {}
        self.wanted: list[tuple[str, Listed]] = []
        for i, m in enumerate(messages):
            step, at = _int(m.get("step")) or 0, (_int(m.get("now_us")) or 0) - origin
            for row in m.get("tiles") or ():
                tile = row.get("tile")
                if isinstance(tile, str):
                    self.by_tile.setdefault(int(tile, 16), []).append(Listed(i, step, at, row))
        self._entries: dict[str, list[Listed]] = {}

    def entries(self, resource: str, named: Named) -> list[Listed]:
        """The rows at which the resource entered the need: listed for it, after a message that did not."""
        got = self._entries.get(resource)
        if got is not None:
            return got
        out: list[Listed] = []
        prev = -2
        for listed in self.by_tile.get(named.tile, ()):
            if not _wants(named, listed.row):
                continue
            if listed.index != prev + 1:
                out.append(listed)
            prev = listed.index
        self._entries[resource] = out
        return out

    def wanted_resources(self) -> Iterable[str]:
        """What a listed tile asks for by name: its mesh, and each layer's drape at its `max_level`."""
        for tile, rows in self.by_tile.items():
            names = {f"mesh/{tile:016x}"}
            for listed in rows:
                for d in listed.row.get("drapes") or ():
                    layer, level = _int(d.get("layer")), _int(d.get("max_level"))
                    if layer is not None and level is not None:
                        names.add(f"drape/{tile:016x}/{layer}/{level}")
            yield from sorted(names)


class _Lifecycles:
    def __init__(self, topics: Mapping[str, Sequence[Json]]) -> None:
        clock = topics.get(CLOCK) or ()
        self.origin = (_int(clock[0].get("budget_us_at_origin")) or 0) if clock else 0
        self.attempts: dict[Key, Attempt] = {}
        self.by_resource: dict[str, list[Attempt]] = {}

    def t(self, now_us: Any) -> int | None:
        v = _int(now_us)
        return None if v is None else v - self.origin

    def attempt(self, resource: Any, generation: Any, step: int) -> Attempt | None:
        if not isinstance(resource, str):
            return None
        named = parse_resource(resource)
        if named is None:
            return None
        key = (resource, _int(generation))
        a = self.attempts.get(key)
        if a is None:
            a = Attempt(resource, named, key[1], step)
            self.attempts[key] = a
            self.by_resource.setdefault(resource, []).append(a)
        a.first_step = min(a.first_step, step)
        return a

    def resident(self, resource: str, step: int) -> Attempt | None:
        """The latest generation of `resource` drawable at or before `step` and not evicted by then."""
        best: Attempt | None = None
        for a in self.by_resource.get(resource, ()):
            if a.drawable_step is None or a.drawable_step > step:
                continue
            if a.evicted_step is not None and a.evicted_step <= step:
                continue
            if best is None or (a.generation or 0) > (best.generation or 0):
                best = a
        return best


def derive(topics: Mapping[str, Sequence[Json]]) -> pd.DataFrame:
    """The lifecycle table (`LIFECYCLE`, one row per attempt) from the raw topics of one session, by topic name."""
    lc = _Lifecycles(topics)
    decisions = _by_step(topics.get(DECISIONS) or ())
    events = _by_step(topics.get(EVENTS) or ())
    for m in decisions:
        step, now = _int(m.get("step")) or 0, lc.t(m.get("now_us"))
        for s in m.get("start") or ():
            a = lc.attempt(s.get("resource"), s.get("generation"), step)
            if a is not None and a.started_step is None:
                a.started_step, a.requested_us = step, now
                a.cls = s.get("class") if isinstance(s.get("class"), str) else None
                a.source = s.get("source") if isinstance(s.get("source"), str) else None
    for m in events:
        step, now = _int(m.get("step")) or 0, lc.t(m.get("now_us"))
        for e in m.get("events") or ():
            a = lc.attempt(e.get("resource"), e.get("generation"), step)
            if a is None:
                continue
            kind = e.get("kind")
            if kind == "loaded" and a.decoded_us is None:
                a.decoded_us, a.bytes = now, _int(e.get("bytes"))
            elif kind == "drawable" and a.drawable_step is None:
                a.drawable_us, a.drawable_step = now, step
            elif kind == "failed":
                a.failed = True
    for topic, key in ((FETCH_DONE, "done"), (FETCH_CANCELS, "cancels")):
        for m in topics.get(topic) or ():
            for d in m.get(key) or ():
                a = lc.attempt(d.get("resource"), d.get("generation"), _int(m.get("frame")) or 0)
                if a is None:
                    continue
                at = lc.t(d.get("now_us"))
                if key == "done" and a.fetched_us is None:
                    a.fetched_us, a.fetched_bytes = at, _int(d.get("bytes"))
                elif key == "cancels" and a.cancelled_us is None:
                    a.cancelled_us = at
    for m in decisions:
        step, now = _int(m.get("step")) or 0, lc.t(m.get("now_us"))
        reasons = [r for r, n in (m.get("cancels_by_reason") or {}).items() if (_int(n) or 0) > 0]
        for c in m.get("cancel") or ():
            a = lc.attempt(c.get("resource"), c.get("generation"), step)
            if a is not None:
                if a.cancelled_us is None:
                    a.cancelled_us = now
                if a.cancel_reason is None and len(reasons) == 1:
                    a.cancel_reason = reasons[0]
        for ev in m.get("evict") or ():
            res = ev.get("resource")
            r = lc.resident(res, step) if isinstance(res, str) else None
            if r is not None:
                r.evicted_us, r.evicted_step = now, step
    _frames(lc, topics)
    rows = _rows(lc, _Need(_by_step(topics.get(NEED) or ()), lc.origin))
    return typed_frame(rows, LIFECYCLE, "lifecycle")


def _frames(lc: _Lifecycles, topics: Mapping[str, Sequence[Json]]) -> None:
    """Uploads and draws, frame by frame: first drawn, first exact, replaced."""
    draws = _by_step(topics.get(DRAW) or ())
    draw_steps = [_int(d.get("step")) or 0 for d in draws]
    prev: dict[tuple[str, int, int | None], set[Key]] = {}
    for f in sorted(topics.get(FRAME) or (), key=lambda m: _int(m.get("frame")) or 0):
        frame, step, at = _int(f.get("frame")) or 0, _int(f.get("generation")) or 0, lc.t(f.get("now_us"))
        for u in f.get("uploaded") or ():
            res = u.get("resource")
            a = lc.resident(res, step) if isinstance(res, str) else None
            if a is not None and a.uploaded_us is None:
                a.uploaded_us = at
        i = bisect.bisect_right(draw_steps, step) - 1
        now: dict[tuple[str, int, int | None], set[Key]] = {}
        for item in (draws[i].get("items") or ()) if i >= 0 else ():
            role = item.get("role") if isinstance(item.get("role"), str) else None
            held = [item.get("mesh")] + [d.get("resource") for d in item.get("drapes") or ()]
            for res in held:
                a = lc.resident(res, step) if isinstance(res, str) else None
                if a is None:
                    continue
                if a.first_drawn_frame is None:
                    a.first_drawn_us, a.first_drawn_frame, a.first_drawn_role = at, frame, role
                if role == "exact" and a.first_exact_us is None:
                    a.first_exact_us = at
                a.last_drawn_us = at
                now.setdefault(a.named.slot, set()).add((a.resource, a.generation))
        for slot, before in prev.items():
            holders = now.get(slot)
            if not holders:
                continue
            for key in before - holders:
                gone = lc.attempts[key]
                if gone.replaced_us is None:
                    gone.replaced_us = gone.last_drawn_us
        prev = now


def _rows(lc: _Lifecycles, need: _Need) -> list[dict[str, Any]]:
    rows: list[dict[str, Any]] = []
    used: set[tuple[str, int]] = set()
    for a in sorted(lc.attempts.values(), key=lambda a: (a.resource, a.generation or 0)):
        anchor = a.started_step if a.started_step is not None else a.first_step
        entries = need.entries(a.resource, a.named)
        j = bisect.bisect_right([e.step for e in entries], anchor) - 1
        entry = entries[j] if j >= 0 else None
        if entry is not None:
            used.add((a.resource, entry.index))
        rows.append(_row(a, entry))
    for resource in need.wanted_resources():
        named = parse_resource(resource)
        if named is None:
            continue
        for entry in need.entries(resource, named):
            if (resource, entry.index) not in used:
                rows.append(_row(Attempt(resource, named, None, entry.step), entry))
    return rows


def _row(a: Attempt, entry: Listed | None) -> dict[str, Any]:
    if a.first_drawn_frame is not None:
        outcome = "drawn"
    elif a.failed:
        outcome = "failed"
    elif a.cancelled_us is not None:
        outcome = "cancelled"
    elif a.evicted_us is not None:
        outcome = "evicted_undrawn"
    else:
        outcome = "pending_at_end"
    wanted = entry.at_us if entry is not None else (a.requested_us if a.requested_us is not None else 0)
    return {
        "resource": a.resource, "kind": a.named.kind, "class": a.cls, "tile": a.named.tile,
        "tile_level": a.named.tile_level, "layer": a.named.layer, "imagery_level": a.named.imagery_level,
        "generation": a.generation,
        "list_first": entry.row.get("list") if entry is not None else None,
        "present_first": bool(entry.row.get("present")) if entry is not None else False,
        "wanted_us": wanted, "requested_us": a.requested_us, "source": a.source,
        "fetched_us": a.fetched_us, "decoded_us": a.decoded_us, "drawable_us": a.drawable_us,
        "uploaded_us": a.uploaded_us, "first_drawn_us": a.first_drawn_us, "first_drawn_frame": a.first_drawn_frame,
        "first_drawn_role": a.first_drawn_role, "first_exact_us": a.first_exact_us, "replaced_us": a.replaced_us,
        "evicted_us": a.evicted_us, "cancelled_us": a.cancelled_us, "cancel_reason": a.cancel_reason,
        "bytes": a.bytes if a.bytes is not None else a.fetched_bytes, "outcome": outcome,
    }


def read_lifecycle(session: Session) -> pd.DataFrame:
    """The lifecycle of one session (§3.6)."""
    return derive(session.messages(TOPICS))
