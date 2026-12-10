// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

// Writes a run's `session.mcap` as docs/23-flight-bench.md section 3.4 lays it
// out, with the MCAP library's own writer and zstd chunks, as the engine's
// writer does: the sample store's runs and the tests' sessions are made here.
// Only the topics and records the page reads are written.
//
// Log times: `/viewer/*` at the step's stamp (`step × NANOS_PER_FRAME`), as
// the headless log stamps them; `/video` at the drawn frame's stamp with the
// drawn frame as its sequence; `/flight/*` at the first step, as the log
// writes them when the tape is flown; `/anomalies` at its frame's step.

import { McapWriter, TempBuffer } from '@mcap/core';
import { zstdCompressSync } from 'node:zlib';

export const NANOS_PER_FRAME = 16_666_666n;
const stamp = (n: number) => BigInt(n) * NANOS_PER_FRAME;

export interface DrawnFrame {
  /** The step it was drawn on. */
  step: number;
  tape_s: number;
  /** Wall instant, Unix s. */
  wall: number;
}

export interface VideoMessage {
  frame: number;
  /** One H.264 access unit, Annex B. */
  data: Uint8Array;
}

export interface FlightInput {
  segments: Record<string, unknown>;
  frames: Record<string, unknown>[];
}

export interface SessionInput {
  frames: DrawnFrame[];
  pace?: string;
  video?: VideoMessage[];
  /** `/anomalies` rows, without `version`. */
  anomalies?: Record<string, unknown>[];
  flight?: FlightInput;
  summary?: unknown;
  manifest?: unknown;
  /** Leave out a required topic, to test its refusal. */
  without?: string[];
  /** Override a topic's `version` field. */
  version?: number;
  /** The record schema written (default "1"). */
  recordSchema?: string;
  chunkSize?: number;
}

const utf8 = new TextEncoder();
const json = (v: unknown) => utf8.encode(JSON.stringify(v));

function base64(bytes: Uint8Array): string {
  return Buffer.from(bytes.buffer, bytes.byteOffset, bytes.byteLength).toString('base64');
}

/** The bytes of a `session.mcap` holding `input`. */
export async function writeSession(input: SessionInput): Promise<Uint8Array> {
  const buffer = new TempBuffer();
  const writer = new McapWriter({
    writable: buffer,
    chunkSize: input.chunkSize ?? 64 * 1024,
    compressChunk: (data) => ({ compression: 'zstd', compressedData: new Uint8Array(zstdCompressSync(data)) }),
  });
  await writer.start({ profile: '', library: 'tuile-bench-samples' });
  const version = input.version ?? 1;
  const channels = new Map<string, number>();
  const channel = async (topic: string, schema: string) => {
    let id = channels.get(topic);
    if (id === undefined) {
      const schemaId = await writer.registerSchema({ name: schema, encoding: 'jsonschema', data: json({ type: 'object' }) });
      id = await writer.registerChannel({ topic, schemaId, messageEncoding: 'json', metadata: new Map() });
      channels.set(topic, id);
    }
    return id;
  };
  const skip = new Set(input.without ?? []);
  let sequence = 0;
  const put = async (topic: string, schema: string, logTime: bigint, value: unknown, seq?: number) => {
    if (skip.has(topic)) return;
    await writer.addMessage({ channelId: await channel(topic, schema), sequence: seq ?? sequence++, logTime, publishTime: logTime, data: json(value) });
  };

  const first = input.frames[0]?.step ?? 0;
  if (input.flight) {
    await put('/flight/segments', 'tuile.FlightSegments', stamp(first), input.flight.segments);
    for (const f of input.flight.frames) await put('/flight/frame', 'tuile.FlightFrame', stamp(first), f);
  }
  const video = new Map((input.video ?? []).map((v) => [v.frame, v]));
  const rows = new Map<number, Record<string, unknown>[]>();
  for (const r of input.anomalies ?? []) {
    const n = r.frame as number;
    rows.set(n, [...(rows.get(n) ?? []), r]);
  }
  let lastStep = -1;
  for (const [n, f] of input.frames.entries()) {
    const v = video.get(n);
    if (v) {
      const t = stamp(n);
      if (!skip.has('/video')) {
        await writer.addMessage({
          channelId: await channel('/video', 'foxglove.CompressedVideo'),
          sequence: n,
          logTime: t,
          publishTime: t,
          data: json({ timestamp: { sec: Number(t / 1_000_000_000n), nsec: Number(t % 1_000_000_000n) }, frame_id: 'globe', format: 'h264', data: base64(v.data) }),
        });
      }
    }
    if (f.step !== lastStep) {
      await put('/viewer/frame', 'tuile.ViewerFrame', stamp(f.step), { version, wall: f.wall, instant: f.wall, rate: 0, offset: 0, viewport: [640, 360], scale: 1, render_origin: [0, 0, 0] });
      lastStep = f.step;
    }
    await put('/viewer/pace', 'tuile.ViewerPace', stamp(f.step), {
      version,
      frame: n,
      step: f.step,
      drawn: n + 1,
      frame_us: 900,
      pace: input.pace ?? 'wall',
      tape_frame: Math.floor(f.tape_s * 60 + 1e-9),
      tape_s: f.tape_s,
      capture_us: 120,
      captured: video.has(n),
      readback_in_flight: 1,
    });
  }
  // The checker's records, after the run's own.
  for (const [n, f] of input.frames.entries()) {
    for (const r of rows.get(n) ?? []) await put('/anomalies', 'tuile.Anomaly', stamp(f.step), { version, step: f.step, ...r });
  }
  const record = async (name: string, value: unknown) =>
    writer.addMetadata({ name, metadata: new Map([['schema', input.recordSchema ?? '1'], ['json', JSON.stringify(value)]]) });
  if (input.summary !== undefined) await record('tuile.bench.summary', input.summary);
  if (input.manifest !== undefined) await record('tuile.bench.manifest', input.manifest);
  await writer.end();
  return buffer.get();
}

/** A fake H.264 access unit for the tests: Annex B NAL units of the given types (7 SPS, 8 PPS, 5 IDR slice, 1 non-IDR slice), each tagged with `tag`, the last padded with `pad` bytes. */
export function fakeAccessUnit(types: number[], tag: number, { sps = [0x4d, 0x00, 0x28], pad = 0 }: { sps?: number[]; pad?: number } = {}): Uint8Array {
  const parts: number[] = [];
  for (const t of types) {
    parts.push(0, 0, 0, 1, 0x60 | t);
    if (t === 7) parts.push(...sps);
    parts.push(tag & 0xff, (tag >> 8) & 0xff, 0x80);
  }
  const out = new Uint8Array(parts.length + pad);
  out.set(parts);
  // Bytes that never form a start code, varied so that compression keeps them.
  for (let i = 0; i < pad; i += 1) out[parts.length + i] = 0x80 | ((i * 37 + tag * 11) & 0x7f);
  return out;
}
