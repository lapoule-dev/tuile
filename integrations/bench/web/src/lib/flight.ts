// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

// The flight as composed, copied from the tape into the run's `session.mcap`
// (docs/23-flight-bench.md, section 3.4), keyed by tape frame:
//
//   /flight/segments  tuile.FlightSegments, one message: version (1), period
//                     ("1/60"), frames, segments: [{ index, kind, first_frame,
//                     frames, start_s, end_s }]
//   /flight/frame     tuile.FlightFrame, one message per tape frame: version,
//                     tape_frame, tape_s (s), segment, segment_kind,
//                     ground_speed_mps (m/s), agl_m (m), and more the page
//                     does not read
//
// Joined to the drawn frames through `/viewer/pace` `tape_s`, interpolating
// between the two tape frames around it. A kind the page does not know is
// shown by its name. A session without them is shown without the segments
// and the two tracks, under a notice.

import { fail, int, num, str, type Topics } from './decode.ts';

export const SEGMENTS_TOPIC = '/flight/segments';
export const FLIGHT_FRAME_TOPIC = '/flight/frame';
export const FLIGHT_TOPICS = [SEGMENTS_TOPIC, FLIGHT_FRAME_TOPIC] as const;

export interface Segment {
  kind: string;
  start_s: number;
  end_s: number;
}

/** The motion at each drawn frame's tape instant. */
export interface FlightAlong {
  segments: Segment[];
  ground_speed_mps: number[];
  agl_m: number[];
}

/** Value of a per-tape-frame series at instant `t`, linear between the two tape frames around it, held at the ends. */
export function interpolate(ts: number[], vs: number[], t: number): number {
  if (t <= ts[0]) return vs[0];
  const last = ts.length - 1;
  if (t >= ts[last]) return vs[last];
  let lo = 0;
  let hi = last;
  while (hi - lo > 1) {
    const mid = (lo + hi) >> 1;
    if (ts[mid] <= t) lo = mid;
    else hi = mid;
  }
  const span = ts[hi] - ts[lo];
  return span > 0 ? vs[lo] + ((vs[hi] - vs[lo]) * (t - ts[lo])) / span : vs[lo];
}

function decodeSegments(value: Record<string, unknown>): Segment[] {
  const list = value.segments;
  if (!Array.isArray(list) || !list.length) return fail(`${SEGMENTS_TOPIC} needs a non-empty segments array`);
  return list.map((s: unknown, i) => {
    if (typeof s !== 'object' || s === null) return fail(`${SEGMENTS_TOPIC} segment ${i} is not an object`);
    const v = s as Record<string, unknown>;
    return { kind: str(v, 'kind', SEGMENTS_TOPIC), start_s: num(v, 'start_s', SEGMENTS_TOPIC), end_s: num(v, 'end_s', SEGMENTS_TOPIC) };
  });
}

/**
 * The segments and the two tracks at each drawn frame's tape instant
 * (`tapeS`), or null when the session has no flight (neither topic). A
 * session with one and not the other is refused.
 */
export function decodeFlight(topics: Topics, tapeS: number[]): FlightAlong | null {
  const seg = topics.get(SEGMENTS_TOPIC);
  const frames = topics.get(FLIGHT_FRAME_TOPIC);
  if (!seg?.length && !frames?.length) return null;
  if (!seg?.length || !frames?.length) return fail(`the session has ${seg?.length ? SEGMENTS_TOPIC : FLIGHT_FRAME_TOPIC} without ${seg?.length ? FLIGHT_FRAME_TOPIC : SEGMENTS_TOPIC}`);
  if (seg.length !== 1) fail(`${SEGMENTS_TOPIC} has ${seg.length} messages: it is written once`);
  const rows = frames
    .map(({ value }) => ({
      tape_frame: int(value, 'tape_frame', FLIGHT_FRAME_TOPIC),
      tape_s: num(value, 'tape_s', FLIGHT_FRAME_TOPIC),
      ground_speed_mps: num(value, 'ground_speed_mps', FLIGHT_FRAME_TOPIC),
      agl_m: num(value, 'agl_m', FLIGHT_FRAME_TOPIC),
    }))
    .sort((a, b) => a.tape_frame - b.tape_frame);
  const ts = rows.map((r) => r.tape_s);
  const speed = rows.map((r) => r.ground_speed_mps);
  const agl = rows.map((r) => r.agl_m);
  return {
    segments: decodeSegments(seg[0].value),
    ground_speed_mps: tapeS.map((t) => interpolate(ts, speed, t)),
    agl_m: tapeS.map((t) => interpolate(ts, agl, t)),
  };
}
