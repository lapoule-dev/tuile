// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

// Sample store generator: synthetic runs of one scenario, laid out as
// docs/23-flight-bench.md section 3.2, each ONE `session.mcap` (section 3.4),
// with known differences and known anomalies (see scene.js). No engine and no
// ffmpeg: the per-frame data comes from the scene definition, the pictures are
// encoded by the browser's own H.264 encoder in a headless Chrome
// (samples/encode.html), Annex B, and written as `/video` messages with the
// MCAP library's writer (session-writer.ts).
//
//   npm run samples                       writes ./sample-store
//   node samples/make-samples.ts <dir>    writes <dir>
//   CHROME=/path/to/chrome node ...       picks the browser
//
// Needs a Chromium-based browser with a WebCodecs H.264 encoder.

import { spawn } from 'node:child_process';
import { createHash } from 'node:crypto';
import { createServer } from 'node:http';
import type { AddressInfo } from 'node:net';
import { mkdir, mkdtemp, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { resolveUnder, serveFile } from '../lib-files.mjs';
import * as scene from './scene.js';
import { writeSession, type DrawnFrame, type SessionInput, type VideoMessage } from './session-writer.ts';

type Side = 'before' | 'next';
interface Version {
  id: string;
  fps: number;
  stall: [number, number] | null;
}
interface SceneSegment {
  kind: string;
  start_s: number;
  end_s: number;
}
interface Row {
  pixels: number;
  fraction: number;
  magnitude: number | null;
  events: number;
}

const here = dirname(fileURLToPath(import.meta.url));
const out = resolve(process.argv.slice(2).find((a) => !a.startsWith('--')) ?? join(here, '..', 'sample-store'));
const CHROME = process.env.CHROME ?? '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome';

const SCENARIO = 'synthetic-patch';
const SCENARIO_DIGEST = '5a1c0de7b3f94e62';
const CORRIDOR_DIGEST = 'c0ffee00c0ffee00';
const GPU = 'Synthetic GPU A';
/** Steps the run takes before its first drawn frame: a step is not a drawn frame. */
const WARMUP_STEPS = 3;
const SEGMENTS = scene.SEGMENTS as SceneSegment[];

const sha256 = (buf: Uint8Array) => createHash('sha256').update(buf).digest('hex');

/** Decode the encoder page's upload: [u32 frame][u8 key][u32 length][bytes]... */
function units(buffer: Buffer): VideoMessage[] {
  const list: VideoMessage[] = [];
  for (let at = 0; at < buffer.length; ) {
    const frame = buffer.readUInt32LE(at);
    const length = buffer.readUInt32LE(at + 5);
    list.push({ frame, data: new Uint8Array(buffer.subarray(at + 9, at + 9 + length)) });
    at += 9 + length;
  }
  return list;
}

/** Encode both sides in a headless browser; resolves to each side's access units. */
async function encodeWithBrowser(): Promise<Record<Side, VideoMessage[]>> {
  const files: Partial<Record<string, Buffer>> = {};
  let finish: (verdict: string) => void = () => {};
  const done = new Promise<string>((r) => (finish = r));
  const server = createServer(async (req, res) => {
    const path = new URL(req.url ?? '/', 'http://localhost').pathname;
    if (req.method === 'POST') {
      const chunks: Buffer[] = [];
      for await (const c of req) chunks.push(c as Buffer);
      const body = Buffer.concat(chunks);
      if (path.startsWith('/__put/')) files[path.slice('/__put/'.length)] = body;
      else if (path === '/__done') finish(body.toString());
      return void res.writeHead(200).end('ok');
    }
    let full: string | null = null;
    if (path === '/') full = resolveUnder(here, 'encode.html');
    else if (path === '/scene.js') full = resolveUnder(here, 'scene.js');
    if (full === null) return void res.writeHead(404).end();
    await serveFile(req, res, full);
  });
  await new Promise<void>((r) => server.listen(0, '127.0.0.1', r));
  const profile = await mkdtemp(join(tmpdir(), 'bench-samples-'));
  const port = (server.address() as AddressInfo).port;
  const chrome = spawn(CHROME, ['--headless=new', `--user-data-dir=${profile}`, '--no-first-run', '--disable-gpu-sandbox', `http://127.0.0.1:${port}/`], {
    stdio: 'ignore',
    detached: true,
  });
  const exited = new Promise((r) => chrome.once('exit', r));
  const timeout = setTimeout(() => finish('failed: timed out after 120 s'), 120_000);
  const verdict = await done;
  clearTimeout(timeout);
  if (chrome.pid) process.kill(-chrome.pid);
  await exited;
  server.close();
  await rm(profile, { recursive: true, force: true, maxRetries: 10, retryDelay: 300 });
  if (verdict !== 'ok' || !files.before || !files.next) throw new Error(`the browser could not encode the samples: ${verdict}`);
  return { before: units(files.before), next: units(files.next) };
}

/** The drawn frames of a version: wall pace, so a frame's wall instant is its tape instant; the step is the 1/60 s tick it fell on. */
function drawnFrames(version: Version): DrawnFrame[] {
  const start = Date.UTC(2026, 11, 1, 10) / 1000;
  return (scene.tapeInstants(version) as number[]).map((t) => ({ step: WARMUP_STEPS + Math.round(t * 60), tape_s: t, wall: start + t }));
}

const segmentAt = (t: number) => Math.max(0, SEGMENTS.findIndex((s) => t >= s.start_s && t < s.end_s));

/** `/anomalies` rows: one per drawn frame per detector, zero rows included. */
function anomalyRows(side: Side, frames: DrawnFrame[], durations: number[]): Record<string, unknown>[] {
  const rows: Record<string, unknown>[] = [];
  frames.forEach((f, n) => {
    const d = scene.detectorsAt(side, f.tape_s, n) as Record<string, Row>;
    const m = scene.motionAt(f.tape_s) as { speed: number; agl: number };
    const base = {
      frame: n, tape_s: f.tape_s, wall_s: f.tape_s, frame_s: durations[n], segment: segmentAt(f.tape_s), ground_speed_mps: m.speed, agl_m: m.agl,
      worst_resource: null, level_from: null, level_to: null, role_to: null, after_cancel: null,
    };
    for (const name of ['hole_missing', 'hole_coarse', 'hole_texture_late', 'flicker', 'texture_change', 'vertex_change']) rows.push({ ...base, detector: name, ...d[name] });
    const holes = ['hole_missing', 'hole_coarse', 'hole_texture_late'].map((k) => d[k]);
    const total = (k: 'pixels' | 'fraction' | 'events') => holes.reduce((s, h) => s + h[k], 0);
    rows.push({ ...base, detector: 'holes', pixels: total('pixels'), fraction: Math.min(1, total('fraction')), magnitude: null, events: total('events') });
    const wait = scene.downloadDelayAt(side, f.tape_s) as number;
    rows.push({ ...base, detector: 'download_delay', pixels: 0, fraction: 0, magnitude: wait > 0 ? wait : null, events: wait > 0 ? 1 + (n % 3) : 0 });
  });
  return rows;
}

/** `/flight/segments` and `/flight/frame`, one message per tape frame at 1/60 s. */
function flight() {
  const tapeFrames = Math.round(scene.TAPE_SECONDS * 60) + 1;
  const frames = Array.from({ length: tapeFrames }, (_, i) => {
    const t = i / 60;
    const segment = segmentAt(t);
    const m = scene.motionAt(t) as { speed: number; agl: number };
    return {
      version: 1, tape_frame: i, tape_s: t, segment, segment_kind: SEGMENTS[segment].kind, lon_deg: 6.1, lat_deg: 45.9, height_m: 1000 + m.agl, ground_m: 1000,
      agl_m: m.agl, ground_speed_mps: m.speed, vertical_speed_mps: 0, heading_deg: 90, pitch_deg: -20, turn_rate_dps: 0,
    };
  });
  const segments = SEGMENTS.map((s, index) => {
    const first = Math.round(s.start_s * 60);
    const last = Math.min(tapeFrames - 1, Math.round(s.end_s * 60) - (index + 1 < SEGMENTS.length ? 1 : 0));
    return { index, kind: s.kind, first_frame: first, frames: last - first + 1, start_s: first / 60, end_s: last / 60 };
  });
  return { segments: { version: 1, period: '1/60', frames: tapeFrames, segments }, frames };
}

function summaryFor(rows: Record<string, unknown>[], frames: DrawnFrame[], durations: number[], side: Side, run: string, valid: boolean, repetition: number) {
  // Repetition noise: each repetition of a version measures a little differently.
  const j = [0.96, 1.0, 1.05, 1.02][repetition % 4];
  const of = (d: string) => rows.filter((r) => r.detector === d);
  const integral = (d: string) => of(d).reduce((s, r) => s + (r.fraction as number) * durations[r.frame as number], 0);
  const events = (d: string) => of(d).reduce((s, r) => s + (r.events as number), 0);
  const flightS = frames.at(-1)?.tape_s ?? 1;
  const minutes = flightS / 60;
  const waits = of('download_delay').map((r) => (r.magnitude as number | null) ?? 0).sort((a, b) => a - b);
  const q = (p: number) => waits[Math.min(waits.length - 1, Math.floor(p * waits.length))];
  const screen = integral('holes');
  const names = ['hole_missing', 'hole_coarse', 'hole_texture_late', 'holes', 'flicker', 'texture_change', 'vertex_change', 'download_delay'];
  const detectors = Object.fromEntries(names.map((d) => [d, {
    frames_flagged: of(d).filter((r) => (r.events as number) > 0 || (r.fraction as number) > 0).length,
    pixels: of(d).reduce((s, r) => s + (r.pixels as number), 0),
    events: events(d),
    magnitude_max: Math.max(0, ...of(d).map((r) => (r.magnitude as number | null) ?? 0)),
  }]));
  return {
    schema: 1,
    run,
    valid,
    detector_order: ['holes', 'download_delay', 'flicker', 'texture_change', 'vertex_change'],
    holes: { screen_seconds: screen * j, missing: integral('hole_missing'), coarse: integral('hole_coarse'), texture_late: integral('hole_texture_late'), share: screen / flightS },
    // The two versions wait alike: this figure must not differ in the repetitions view.
    download_delay: {
      p95_s: (side === 'before' ? 0.62 : 0.6) * j, p50_s: q(0.5), max_s: waits.at(-1) ?? 0, never_drawn: 0,
      per_level: { '14': { p50_s: q(0.5), p95_s: q(0.95), count: waits.filter((w) => w > 0).length } },
    },
    flicker: { per_minute: (events('flicker') / minutes) * j, id_events: 0, luma_events: events('flicker') },
    texture_change: { per_minute: (events('texture_change') / minutes) * j, p95_delta_luma: 21 },
    vertex_change: { per_minute: (events('vertex_change') / minutes) * j, p95_px: 3.5 },
    detectors,
  };
}

interface RunSpec {
  version: Version;
  runId: string;
  repetition: number;
  gpu: string;
  frames: number;
  captured: number;
  valid: boolean;
  reasons: string[];
  recorded: string;
}

function manifestFor(r: RunSpec) {
  return {
    schema: 1,
    scenario: { name: SCENARIO, digest: SCENARIO_DIGEST },
    corridor: { name: 'synthetic', digest: CORRIDOR_DIGEST },
    engine: { version: r.version.id, commit: r.version.id.split('-')[1].padEnd(40, '0'), image: 'sha256:synthetic' },
    run: { id: r.runId, repetition: r.repetition + 1, started_utc: '2026-12-01T10:00:00Z', ended_utc: '2026-12-01T10:00:10Z' },
    host: { gpu: r.gpu, driver: 'synthetic 1.0', backend: 'synthetic', cpus: 4, memory_bytes: 17179869184 },
    render: { viewport: [scene.WIDTH, scene.HEIGHT], refresh_hz: 60, pace: 'wall', wall_period_s: 1 / r.version.fps, scene_instant_utc: '2026-06-21T10:00:00Z' },
    capture: { codec: 'h264', qp: 20, gop: scene.GOP, b_frames: 0, readback_slots: 3, aux_divisor: 4, depth_steps_per_octave: 64 },
    network: { profile: 'none', digest: '0000000000000000', seed: 1 },
    sources: [],
    counts: { frames_drawn: r.frames, frames_captured: r.captured, aux_frames: 0, frames_refused: 0, frames_lost: 0 },
    validity: { valid: r.valid, reasons: r.reasons, unevaluated: [] },
    checker: { version: r.version.id, options: {} },
    session: { sha256: r.recorded },
  };
}

async function put(dir: string, name: string, data: Uint8Array) {
  await mkdir(dir, { recursive: true });
  await writeFile(join(dir, name), data);
}

const video = await encodeWithBrowser();
await rm(out, { recursive: true, force: true });

// The scenario file, minimal: the page does not read it.
await put(join(out, 'scenarios', SCENARIO, SCENARIO_DIGEST), 'scenario.toml', Buffer.from(`[scenario]\nname = "${SCENARIO}"\nviewport = [${scene.WIDTH}, ${scene.HEIGHT}]\n`));

const VERSIONS = scene.VERSIONS as Record<Side, Version>;
const older: Version = { ...VERSIONS.before, id: 'v0.18.0-77aa11bb22cc' };
const runs: [Side, Version, string, boolean, string[], string, number][] = [
  ['before', older, '20261101T100000Z-r1-a1b2c3', true, [], 'Synthetic GPU B', 0],
  ['before', VERSIONS.before, '20261120T100000Z-r1-d4e5f6', true, [], GPU, 0],
  ['before', VERSIONS.before, '20261120T101000Z-r2-a7b8c9', true, [], GPU, 1],
  ['before', VERSIONS.before, '20261120T102000Z-r3-0d1e2f', true, [], GPU, 2],
  ['next', VERSIONS.next, '20261201T100000Z-r1-0a1b2c', false, ['readback_full', 'frame_missed'], GPU, 0],
  ['next', VERSIONS.next, '20261201T101000Z-r2-3d4e5f', true, [], GPU, 0],
  ['next', VERSIONS.next, '20261201T102000Z-r3-6a7b8c', true, [], GPU, 1],
  ['next', VERSIONS.next, '20261201T103000Z-r4-9d0e1f', true, [], GPU, 2],
];
for (const [side, version, runId, valid, reasons, gpu, repetition] of runs) {
  const frames = drawnFrames(version);
  const durations = scene.frameDurations(frames.map((f) => f.tape_s), version.fps) as number[];
  const run: SessionInput = { frames, video: video[side], flight: flight() };
  // What the run itself recorded, before the checker's records: named by the manifest.
  const recorded = sha256(await writeSession(run));
  const anomalies = anomalyRows(side, frames, durations);
  const bytes = await writeSession({
    ...run,
    anomalies,
    summary: summaryFor(anomalies, frames, durations, side, runId, valid, repetition),
    manifest: manifestFor({ version, runId, repetition, gpu, frames: frames.length, captured: video[side].length, valid, reasons, recorded }),
  });
  await put(join(out, 'runs', SCENARIO, SCENARIO_DIGEST, version.id, runId), 'session.mcap', bytes);
}
// Two unfinished runs, which every reader ignores: one without the manifest, one cut short (no footer).
const unfinished = await writeSession({ frames: drawnFrames(VERSIONS.next), video: video.next });
const late = join(out, 'runs', SCENARIO, SCENARIO_DIGEST, VERSIONS.next.id);
await put(join(late, '20261202T090000Z-r1-999999'), 'session.mcap', unfinished);
await put(join(late, '20261202T091000Z-r2-888888'), 'session.mcap', unfinished.subarray(0, unfinished.length >> 1));
console.log(`sample store written to ${out}`);
