// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

// The flight's motion along tape time: the scenario's segments (path, hold,
// zoom, orbit) and two per-frame tracks, ground speed and height above the
// ground, so an anomaly is read against the motion that caused it. They come
// from the session's flight (flight.ts); a session without it has none. Pure.

import type { Segment } from './flight.ts';
import type { Timeline } from './session.ts';

export interface Track {
  id: string;
  key: 'ground_speed_mps' | 'agl_m';
  label: string;
  unit: string;
}

export const TRACKS: Track[] = [
  { id: 'ground_speed', key: 'ground_speed_mps', label: 'Ground speed', unit: 'm/s' },
  { id: 'agl', key: 'agl_m', label: 'Height above ground', unit: 'm' },
];

/** A track's values in a timeline, or undefined when the session has no flight. */
export function trackValues(tl: Timeline, t: Track): number[] | undefined {
  return tl[t.key];
}

/** Check the segments: ordered, each with a kind (any name: the composer grows kinds) and start <= end. Throws a readable error. */
export function validateSegments(segments: unknown): Segment[] {
  if (!Array.isArray(segments)) throw new Error('timeline: segments must be an array');
  let last = -Infinity;
  for (const s of segments as Partial<Segment>[]) {
    if (!s || typeof s.kind !== 'string' || s.kind === '') throw new Error('timeline: a segment needs a kind');
    const { start_s: a, end_s: b } = s;
    if (!(typeof a === 'number' && typeof b === 'number' && Number.isFinite(a) && Number.isFinite(b) && a <= b)) throw new Error('timeline: a segment needs start_s <= end_s');
    if (a < last - 1e-9) throw new Error('timeline: segments must be in order');
    last = b;
  }
  return segments as Segment[];
}

/** The segment holding tape instant `t` (its end belongs to the next one, the last segment keeps its end), or null. */
export function segmentAt(segments: Segment[] | undefined, t: number): Segment | null {
  if (!segments) return null;
  for (let i = 0; i < segments.length; i += 1) {
    const s = segments[i];
    if (t >= s.start_s && (t < s.end_s || (i === segments.length - 1 && t <= s.end_s))) return s;
  }
  return null;
}

export interface Range {
  min: number;
  max: number;
}

/** The range of a track: { min, max }, or null when it has no number. */
export function trackRange(values: number[]): Range | null {
  const v = values.filter((x) => Number.isFinite(x));
  return v.length ? { min: Math.min(...v), max: Math.max(...v) } : null;
}

/** "0 to 31 m/s", rounded to what a person reads. */
export function rangeLabel(range: Range | null, unit: string): string {
  if (!range) return `no value`;
  const f = (x: number) => (Math.abs(x) >= 100 ? x.toFixed(0) : Math.abs(x) >= 10 ? x.toFixed(1) : x.toFixed(2).replace(/\.?0+$/, ''));
  return `${f(range.min)} to ${f(range.max)} ${unit}`;
}

// ---- the arrangement of the pictures ---------------------------------------

export type Arrangement = 'stack' | 'before' | 'diff' | 'next';

export interface Pane {
  mode: 0 | 1 | 2;
  topNext: boolean;
}

/** The panes drawn, top to bottom, for an arrangement: 'stack' (before, difference, new) or one picture alone. */
export function arrangementPanes(arrangement: Arrangement, topNext: boolean): Pane[] {
  if (arrangement === 'before') return [{ mode: 0, topNext: false }];
  if (arrangement === 'diff') return [{ mode: 1, topNext: false }];
  if (arrangement === 'next') return [{ mode: 2, topNext: false }];
  return [{ mode: 0, topNext }, { mode: 1, topNext: false }, { mode: 2, topNext: false }];
}

/** Blink in a single-picture arrangement: before and new flip in place; from the difference, go to before. */
export function blinkArrangement(arrangement: Arrangement): Arrangement {
  return arrangement === 'before' ? 'next' : 'before';
}

const KEYS: Record<string, Arrangement> = { 1: 'before', 2: 'diff', 3: 'next', 4: 'stack', s: 'stack', S: 'stack' };

/** The arrangement a key chooses: 1 before, 2 difference, 3 new, S the stack; otherwise undefined. */
export function arrangementForKey(key: string): Arrangement | undefined {
  return KEYS[key];
}
