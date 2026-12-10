// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

// Small sessions for the tests, written with the sample generator's writer
// (the MCAP library's own, zstd chunks).

import { fakeAccessUnit, writeSession, type DrawnFrame, type SessionInput, type VideoMessage } from '../samples/session-writer.ts';

export const GOP = 4;
const DETECTORS = ['hole_missing', 'hole_coarse', 'hole_texture_late', 'holes', 'flicker', 'texture_change', 'vertex_change', 'download_delay'];

/**
 * Six drawn frames: three warm-up steps draw nothing, then frames 0..5 on
 * steps 3, 5, 7, 7, 9, 11 (step 7 draws two frames). Tape instants follow
 * the steps; wall instants are 50 ms apart.
 */
export const FRAMES: DrawnFrame[] = [3, 5, 7, 7, 9, 11].map((step, n) => ({ step, tape_s: (step - 3) / 60 + (n === 3 ? 0.001 : 0), wall: 1_800_000_000 + n * 0.05 }));

/** H.264-shaped access units, `pad` bytes of picture each: key frames (SPS, PPS, IDR) every GOP frames, the rest single non-IDR slices. Frame `gapAt` is left out, and the frame after it is a key frame. */
export function videoFor(frames: number, { gapAt = -1, pad = 6000 } = {}): VideoMessage[] {
  const out: VideoMessage[] = [];
  for (let n = 0; n < frames; n += 1) {
    if (n === gapAt) continue;
    const key = n % GOP === 0 || n === gapAt + 1;
    out.push({ frame: n, data: fakeAccessUnit(key ? [7, 8, 5] : [1], n, { pad }) });
  }
  return out;
}

/** `/anomalies` rows for `frames` drawn frames: one per detector per frame; flicker on frame 2, holes on frame 4, a 0.4 s wait on frame 1. */
export function anomaliesFor(frames: number, { skip }: { skip?: string } = {}): Record<string, unknown>[] {
  const rows: Record<string, unknown>[] = [];
  for (let n = 0; n < frames; n += 1) {
    for (const detector of DETECTORS) {
      if (detector === skip) continue;
      const hit = (detector === 'flicker' && n === 2) || (detector === 'holes' && n === 4);
      const wait = detector === 'download_delay' && n === 1;
      rows.push({
        frame: n, detector, pixels: hit ? 120 : 0, fraction: hit ? 0.25 : 0, magnitude: wait ? 0.4 : hit ? 3 : null, events: hit || wait ? 2 : 0,
        worst_resource: null, a_future_field: 'ignored',
      });
    }
  }
  rows.push({ frame: 0, detector: 'a_future_detector', pixels: 1, fraction: 1, magnitude: null, events: 1 });
  return rows;
}

export const FLIGHT = {
  segments: {
    version: 1, period: '1/60', frames: 13,
    segments: [
      { index: 0, kind: 'path', first_frame: 0, frames: 6, start_s: 0, end_s: 5 / 60 },
      { index: 1, kind: 'flyover', first_frame: 6, frames: 7, start_s: 6 / 60, end_s: 12 / 60 },
    ],
  },
  frames: Array.from({ length: 13 }, (_, i) => ({
    version: 1, tape_frame: i, tape_s: i / 60, segment: i < 6 ? 0 : 1, segment_kind: i < 6 ? 'path' : 'flyover', ground_speed_mps: i * 10, agl_m: 500 - i, heading_deg: 0,
  })),
};

export const MANIFEST = {
  schema: 1,
  scenario: { name: 's', digest: 'd' },
  engine: { version: 'v1' },
  run: { id: 'r1' },
  host: { gpu: 'G', driver: 'D 1' },
  render: { viewport: [640, 360], wall_period_s: 0.05 },
  capture: { codec: 'h264', gop: GOP, b_frames: 0 },
  validity: { valid: true, reasons: [], unevaluated: [] },
  a_future_field: { x: 1 },
};

export const SUMMARY = {
  schema: 1,
  run: 'r1',
  valid: true,
  detector_order: ['flicker', 'holes', 'download_delay', 'texture_change', 'vertex_change'],
  holes: { screen_seconds: 1.5 },
  download_delay: { p95_s: 0.4 },
  flicker: { per_minute: 3 },
  texture_change: { per_minute: 0 },
  vertex_change: { per_minute: 0 },
};

/** A finished, checked session with a flight; `over` replaces parts. */
export function session(over: Partial<SessionInput> = {}): Promise<Uint8Array> {
  return writeSession({
    frames: FRAMES,
    video: videoFor(FRAMES.length),
    anomalies: anomaliesFor(FRAMES.length),
    flight: FLIGHT,
    summary: SUMMARY,
    manifest: MANIFEST,
    chunkSize: 8 * 1024,
    ...over,
  });
}
