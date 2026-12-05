// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

// The flight's motion along tape time: the scenario's segments (path, hold,
// zoom, orbit) and two per-frame tracks, ground speed and height above the
// ground, so an anomaly is read against the motion that caused it. All of it
// is optional in a run's timeline.json (older runs have none). Pure.

export const TRACKS = [
  { id: 'ground_speed', key: 'ground_speed_mps', label: 'Ground speed', unit: 'm/s' },
  { id: 'agl', key: 'agl_m', label: 'Height above ground', unit: 'm' },
];

const KINDS = new Set(['path', 'hold', 'zoom', 'orbit']);

/** Check the optional segments array: ordered, each with a known kind and start <= end. Throws a readable error. */
export function validateSegments(segments) {
  if (!Array.isArray(segments)) throw new Error('timeline.json: segments must be an array');
  let last = -Infinity;
  for (const s of segments) {
    if (!s || !KINDS.has(s.kind)) throw new Error(`timeline.json: unknown segment kind ${JSON.stringify(s && s.kind)}`);
    if (!(Number.isFinite(s.start_s) && Number.isFinite(s.end_s) && s.start_s <= s.end_s)) throw new Error('timeline.json: a segment needs start_s <= end_s');
    if (s.start_s < last - 1e-9) throw new Error('timeline.json: segments must be in order');
    last = s.end_s;
  }
  return segments;
}

/** The segment holding tape instant `t` (its end belongs to the next one, the last segment keeps its end), or null. */
export function segmentAt(segments, t) {
  if (!segments) return null;
  for (let i = 0; i < segments.length; i += 1) {
    const s = segments[i];
    if (t >= s.start_s && (t < s.end_s || (i === segments.length - 1 && t <= s.end_s))) return s;
  }
  return null;
}

/** The range of a track: { min, max }, or null when it has no number. */
export function trackRange(values) {
  const v = values.filter((x) => Number.isFinite(x));
  return v.length ? { min: Math.min(...v), max: Math.max(...v) } : null;
}

/** "0 to 31 m/s", rounded to what a person reads. */
export function rangeLabel(range, unit) {
  if (!range) return `no value`;
  const f = (x) => (Math.abs(x) >= 100 ? x.toFixed(0) : Math.abs(x) >= 10 ? x.toFixed(1) : x.toFixed(2).replace(/\.?0+$/, ''));
  return `${f(range.min)} to ${f(range.max)} ${unit}`;
}

// ---- the arrangement of the pictures ---------------------------------------

/** The panes drawn, top to bottom, for an arrangement: 'stack' (before, difference, new) or one picture alone. */
export function arrangementPanes(arrangement, topNext) {
  if (arrangement === 'before') return [{ mode: 0, topNext: false }];
  if (arrangement === 'diff') return [{ mode: 1, topNext: false }];
  if (arrangement === 'next') return [{ mode: 2, topNext: false }];
  return [{ mode: 0, topNext }, { mode: 1, topNext: false }, { mode: 2, topNext: false }];
}

/** Blink in a single-picture arrangement: before and new flip in place; from the difference, go to before. */
export function blinkArrangement(arrangement) {
  return arrangement === 'before' ? 'next' : 'before';
}

/** The arrangement a key chooses: 1 before, 2 difference, 3 new, S the stack; otherwise undefined. */
export function arrangementForKey(key) {
  return { 1: 'before', 2: 'diff', 3: 'next', 4: 'stack', s: 'stack', S: 'stack' }[key];
}
