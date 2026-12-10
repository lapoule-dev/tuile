// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

// The checker's per-frame anomalies: the `/anomalies` topic of the run's
// `session.mcap` (docs/23-flight-bench.md, sections 3.4 and 3.7), schema
// `tuile.Anomaly`, JSON, one message per drawn frame per detector, rows of
// zero included. The fields this page reads:
//
//   version (1), frame (drawn frame from 0), detector, pixels, fraction (of
//   the screen), magnitude (number or null), events
//
// The strips: holes from the `holes` rows (the three hole detectors
// together, a pixel counted once), download delay from the `download_delay`
// rows (magnitude in s, events = tiles waiting), the others by name.
// Detectors and fields the page does not know are ignored. A session without
// `/anomalies` has not been checked: the page shows it without strips, under
// a notice.

import { fail, int, nullableNum, num, type Topics } from './decode.ts';

export const ANOMALY_TOPIC = '/anomalies';

/** The detectors whose rows the page keeps. */
export const DETECTORS = ['hole_missing', 'hole_coarse', 'hole_texture_late', 'holes', 'flicker', 'texture_change', 'vertex_change', 'download_delay'] as const;
export type Detector = (typeof DETECTORS)[number];

/** The detectors the strips are drawn from: every drawn frame must have a row of each. */
export const STRIP_DETECTORS = ['holes', 'download_delay', 'flicker', 'texture_change', 'vertex_change'] as const;

export interface DetectorSeries {
  pixels: number[];
  fraction: number[];
  magnitude: (number | null)[];
  events: number[];
}

/** What the checker found, one entry per drawn frame in every array. A detector the session has no rows of is absent. */
export interface Checked {
  detectors: Partial<Record<Detector, DetectorSeries>>;
  /** `holes` fraction of the screen. */
  holes_fraction: number[];
  /** `download_delay` magnitude, s (a null magnitude, nothing waiting, is 0). */
  download_delay_s: number[];
  /** `download_delay` events: tiles waiting. */
  download_waiting: number[];
}

const isDetector = (d: unknown): d is Detector => (DETECTORS as readonly unknown[]).includes(d);

function emptySeries(frames: number): DetectorSeries {
  return {
    pixels: new Array<number>(frames).fill(Number.NaN),
    fraction: new Array<number>(frames).fill(Number.NaN),
    magnitude: new Array<number | null>(frames).fill(null),
    events: new Array<number>(frames).fill(Number.NaN),
  };
}

/** The anomalies of a run of `frames` drawn frames, or null when the session has not been checked. Throws on a malformed or incomplete one. */
export function decodeAnomalies(topics: Topics, frames: number): Checked | null {
  const rows = topics.get(ANOMALY_TOPIC);
  if (!rows?.length) return null;
  const detectors: Partial<Record<Detector, DetectorSeries>> = {};
  for (const { value } of rows) {
    if (!isDetector(value.detector)) continue; // a detector this page does not know
    const s = (detectors[value.detector] ??= emptySeries(frames));
    const n = int(value, 'frame', ANOMALY_TOPIC);
    if (n >= frames) fail(`${ANOMALY_TOPIC} has a row for frame ${n}, but the run drew ${frames} frames`);
    if (!Number.isNaN(s.pixels[n])) fail(`${ANOMALY_TOPIC} has ${value.detector} twice for frame ${n}`);
    s.pixels[n] = int(value, 'pixels', ANOMALY_TOPIC);
    s.fraction[n] = num(value, 'fraction', ANOMALY_TOPIC);
    s.magnitude[n] = nullableNum(value, 'magnitude', ANOMALY_TOPIC);
    s.events[n] = int(value, 'events', ANOMALY_TOPIC);
  }
  for (const d of STRIP_DETECTORS) if (!detectors[d]) fail(`${ANOMALY_TOPIC} has no ${d} rows: every drawn frame has one row per detector`);
  for (const d of DETECTORS) {
    const missing = detectors[d]?.pixels.findIndex((x) => Number.isNaN(x)) ?? -1;
    if (missing >= 0) fail(`${ANOMALY_TOPIC} has no ${d} row for frame ${missing}: every drawn frame has one row per detector`);
  }
  const holes = detectors.holes as DetectorSeries;
  const delay = detectors.download_delay as DetectorSeries;
  return {
    detectors,
    holes_fraction: holes.fraction,
    download_delay_s: delay.magnitude.map((m) => m ?? 0),
    download_waiting: delay.events,
  };
}
