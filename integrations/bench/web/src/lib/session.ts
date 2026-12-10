// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

// A run's `session.mcap`, read over HTTP byte ranges with the MCAP indexed
// reader (only the chunks of the topics asked for are fetched), and the
// run's timeline derived from its topics:
//
//   /viewer/pace    the drawn frames: their step, tape instant and pace (required)
//   /viewer/frame   the wall instant of each step that drew: its log time is the
//                   step's stamp (required)
//   /anomalies      see anomalies.ts (optional: a run not yet checked has none)
//   /flight/*       see flight.ts (optional)
//
// The topics and fields of the first two are the engine's own
// (crates/tuile-tape/src/session.rs, crates/tuile-viewer/src/control/log.rs).
// The pictures (`/video`) are read frame by frame, apart (video.ts); the
// manifest and the summary are metadata records (manifest.ts, summary.ts).

import { McapIndexedReader, type IReadable } from '@mcap/core';
import { decompress } from 'fzstd';
import { ANOMALY_TOPIC, DETECTORS, decodeAnomalies, type Checked } from './anomalies.ts';
import { fail, int, num, type Decoded, type Topics } from './decode.ts';
import { browserFetch, type FetchLike } from './fetch.ts';
import { FLIGHT_TOPICS, decodeFlight, type Segment } from './flight.ts';
import { RangeReadable } from './range.ts';
import { detectorOrder } from './summary.ts';
import { validateSegments } from './tracks.ts';

/** tuile-tape's frame stamp: a step's log time is `step × NANOS_PER_FRAME` (1/60 s, truncated). */
export const NANOS_PER_FRAME = 16_666_666n;

/** The message version this page reads on every topic it reads. */
export const VERSION = 1;

export const PACE_TOPIC = '/viewer/pace';
export const FRAME_TOPIC = '/viewer/frame';
const REQUIRED = [PACE_TOPIC, FRAME_TOPIC];
const OPTIONAL = [ANOMALY_TOPIC, ...FLIGHT_TOPICS];

/** One run along tape time: every array has `frames` entries; index n is drawn frame n, `/video` message of sequence n. */
export interface Timeline {
  valid: boolean;
  reasons: string[];
  pace: string | null;
  wall_period_s: number;
  frames: number;
  /** The step each frame was drawn on: its messages' log time is the step's stamp. */
  step: number[];
  tape_s: number[];
  wall_s: number[];
  frame_s: number[];
  detector_order: string[];
  /** Null when the session carries no anomalies: the run has not been checked. */
  checked: Checked | null;
  /** Absent when the session carries no flight. */
  segments?: Segment[];
  ground_speed_mps?: number[];
  agl_m?: number[];
}

/** The part of the manifest the timeline needs. */
export interface ManifestPart {
  render?: { wall_period_s?: number };
  validity?: { valid?: boolean; reasons?: string[] };
}

/** The decompression the engine's writer uses: zstd chunks (the Rust mcap crate's default). */
export const DECOMPRESS = {
  zstd: (buffer: Uint8Array, decompressedSize: bigint) => decompress(buffer, new Uint8Array(Number(decompressedSize))),
};

/** Open an MCAP file through its index. */
export async function openMcap(readable: IReadable, name: string): Promise<McapIndexedReader> {
  try {
    return await McapIndexedReader.Initialize({ readable, decompressHandlers: DECOMPRESS });
  } catch (e) {
    throw new Error(`${name} cannot be read as an indexed MCAP file: ${(e as Error).message}`);
  }
}

const utf8 = new TextDecoder();

/** Every message of the topics asked for that the file has, JSON-decoded, by topic. Refuses a message that is not JSON or a version the page does not read. */
export async function readTopics(reader: McapIndexedReader, topics: readonly string[]): Promise<Topics> {
  const out: Topics = new Map();
  for (const channel of reader.channelsById.values()) {
    if (!topics.includes(channel.topic)) continue;
    if (channel.messageEncoding !== 'json') fail(`${channel.topic} is encoded as ${channel.messageEncoding}, not json`);
    out.set(channel.topic, []);
  }
  if (!out.size) return out;
  for await (const m of reader.readMessages({ topics: [...out.keys()] })) {
    const topic = reader.channelsById.get(m.channelId)?.topic;
    const list = topic === undefined ? undefined : out.get(topic);
    if (!list) continue;
    let value: unknown;
    try {
      value = JSON.parse(utf8.decode(m.data));
    } catch {
      return fail(`a ${topic} message is not JSON`);
    }
    if (typeof value !== 'object' || value === null || Array.isArray(value)) return fail(`a ${topic} message is not a JSON object`);
    const v = value as Record<string, unknown>;
    if (v.version !== VERSION) fail(`${topic} version ${String(v.version)} is not one this page reads (it reads ${VERSION}): update the page, or the writer`);
    list.push({ logTime: m.logTime, value: v });
  }
  return out;
}

/** A run's `session.mcap`, open for reading by ranges. */
export interface Session {
  url: string;
  readable: RangeReadable;
  reader: McapIndexedReader;
}

/** Open a run's `session.mcap` at `url`: its footer, summary section and indexes, nothing else. Throws when it is not a complete, indexed MCAP file. */
export async function openSession(url: string, fetchFn: FetchLike = browserFetch): Promise<Session> {
  const readable = new RangeReadable(url, fetchFn);
  return { url, readable, reader: await openMcap(readable, 'session.mcap') };
}

/** Read the topics the timeline is made of and derive it. */
export async function readTimeline(session: Session, manifest: ManifestPart, summary: unknown = null): Promise<Timeline> {
  return deriveTimeline(await readTopics(session.reader, [...REQUIRED, ...OPTIONAL]), manifest, summary);
}

interface PaceFrame {
  step: number;
  tape_s: number;
  pace: string | null;
}

/** The drawn frames from `/viewer/pace`, in frame order, 0 to N-1 with none missing. */
function paceFrames(pace: Decoded[]): PaceFrame[] {
  const byFrame = new Map<number, PaceFrame>();
  for (const { value } of pace) {
    const frame = int(value, 'frame', PACE_TOPIC);
    if (byFrame.has(frame)) fail(`${PACE_TOPIC} has frame ${frame} twice`);
    if (value.tape_s === undefined) fail(`${PACE_TOPIC} frame ${frame} has no tape_s: the run did not fly a tape that states its period`);
    byFrame.set(frame, {
      step: int(value, 'step', PACE_TOPIC),
      tape_s: num(value, 'tape_s', PACE_TOPIC),
      pace: typeof value.pace === 'string' ? value.pace : null,
    });
  }
  const out: PaceFrame[] = [];
  for (let n = 0; n < byFrame.size; n += 1) {
    const f = byFrame.get(n);
    if (!f) return fail(`${PACE_TOPIC} has no frame ${n} though it has ${byFrame.size} frames`);
    out.push(f);
  }
  return out;
}

/** The wall instant (Unix s) of each step that drew, from `/viewer/frame`. */
function stepWalls(frames: Decoded[]): Map<number, number> {
  const out = new Map<number, number>();
  for (const { logTime, value } of frames) out.set(Number(logTime / NANOS_PER_FRAME), num(value, 'wall', FRAME_TOPIC));
  return out;
}

/**
 * The timeline from the session's topics and the run's manifest: tape
 * instants from `/viewer/pace`; wall instants from the `/viewer/frame` of
 * each frame's step (frames drawn on one step share it), from the first
 * drawn frame; a frame lasts until the next one, the last one the manifest's
 * `render.wall_period_s`. The strips' order is the summary's `detector_order`.
 */
export function deriveTimeline(topics: Topics, manifest: ManifestPart, summary: unknown = null): Timeline {
  for (const t of REQUIRED) {
    if (!topics.has(t)) fail(`the topic ${t} is missing: it is written for every drawn frame of a bench run, and the page cannot place the frames without it`);
  }
  const frames = paceFrames(topics.get(PACE_TOPIC) ?? []);
  if (!frames.length) fail(`${PACE_TOPIC} has no message: the run drew no frame`);
  const walls = stepWalls(topics.get(FRAME_TOPIC) ?? []);
  const period = manifest.render?.wall_period_s;
  if (typeof period !== 'number' || !(period > 0)) return fail('the manifest has no render.wall_period_s: the last frame has no duration');
  const wall = frames.map((f, n) => walls.get(f.step) ?? fail(`${FRAME_TOPIC} has no message for step ${f.step} (drawn frame ${n})`));
  const wall_s = wall.map((w) => w - wall[0]);
  const frame_s = wall_s.map((w, i) => (i + 1 < wall_s.length ? wall_s[i + 1] - w : period));
  const paces = new Set(frames.map((f) => f.pace));
  if (paces.size !== 1) fail(`${PACE_TOPIC} mixes paces: ${[...paces].join(', ')}`);
  const tape_s = frames.map((f) => f.tape_s);
  const flight = decodeFlight(topics, tape_s);
  return validateTimeline({
    valid: manifest.validity?.valid === true,
    reasons: manifest.validity?.reasons ?? [],
    pace: frames[0].pace,
    wall_period_s: period,
    frames: frames.length,
    step: frames.map((f) => f.step),
    tape_s,
    wall_s,
    frame_s,
    detector_order: detectorOrder(summary),
    checked: decodeAnomalies(topics, frames.length),
    ...(flight ?? {}),
  });
}

/** Check a timeline (lengths, order, detectors, segments); throws a readable error. Returns it. */
export function validateTimeline(t: unknown): Timeline {
  const bad = (m: string): never => {
    throw new Error(`timeline: ${m}`);
  };
  if (typeof t !== 'object' || t === null) return bad('not an object');
  const tl = t as Timeline;
  if (typeof tl.valid !== 'boolean' || !Array.isArray(tl.reasons)) bad('valid and reasons are required');
  if (!Array.isArray(tl.detector_order) || !tl.detector_order.length) bad('detector_order is required');
  if (!Number.isInteger(tl.frames) || tl.frames < 1) bad('frames must be a positive integer');
  const series = (k: string, v: unknown) => {
    if (!Array.isArray(v) || v.length !== tl.frames) bad(`${k} must have ${tl.frames} entries`);
  };
  for (const k of ['step', 'tape_s', 'wall_s', 'frame_s'] as const) series(k, tl[k]);
  for (let i = 1; i < tl.frames; i += 1) if (!(tl.tape_s[i] >= tl.tape_s[i - 1])) bad('tape_s must not decrease');
  if (tl.checked === undefined) bad('checked is required (null when the run has not been checked)');
  if (tl.checked !== null) {
    const c = tl.checked;
    for (const k of ['holes_fraction', 'download_delay_s', 'download_waiting'] as const) series(k, c[k]);
    for (const d of DETECTORS) {
      const s = c.detectors?.[d];
      if (s) for (const col of ['pixels', 'fraction', 'magnitude', 'events'] as const) series(`${d}.${col}`, s[col]);
    }
    for (const d of ['holes', 'download_delay', 'flicker', 'texture_change', 'vertex_change'] as const) if (!c.detectors?.[d]) bad(`detector ${d} is missing`);
  }
  if (tl.segments !== undefined) validateSegments(tl.segments);
  for (const k of ['ground_speed_mps', 'agl_m'] as const) if (tl[k] !== undefined) series(k, tl[k]);
  return tl;
}
