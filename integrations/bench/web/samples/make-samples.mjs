// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

// Sample store generator: two synthetic runs of one scenario, laid out as
// docs/23-flight-bench.md section 3.2, with known differences and known
// anomalies (see scene.js). No engine and no ffmpeg: the per-frame data comes
// from the scene definition, the pictures are encoded by the browser's own
// H.264 encoder in a headless Chrome (samples/encode.html) and muxed with the
// pinned mp4-muxer; this script only receives the finished mp4 files.
//
//   npm run samples                       writes ./sample-store
//   node samples/make-samples.mjs <dir>   writes <dir>
//   --fixture                             also rewrites test/fixtures/frames-61.mp4
//   CHROME=/path/to/chrome node ...       picks the browser
//
// Needs a Chromium-based browser with a WebCodecs H.264 encoder.

import { spawn } from 'node:child_process';
import { createHash } from 'node:crypto';
import { createServer } from 'node:http';
import { mkdir, mkdtemp, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { resolveUnder, serveFile } from '../lib-files.mjs';
import * as scene from './scene.js';

const here = dirname(fileURLToPath(import.meta.url));
const root = resolve(here, '..');
const out = resolve(process.argv.slice(2).find((a) => !a.startsWith('--')) ?? join(root, 'sample-store'));
const CHROME = process.env.CHROME ?? '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome';

const SCENARIO = 'synthetic-patch';
const SCENARIO_DIGEST = '5a1c0de7b3f94e62';
const CORRIDOR_DIGEST = 'c0ffee00c0ffee00';
const GPU = 'Synthetic GPU A';

const sha256 = (buf) => createHash('sha256').update(buf).digest('hex');

/** Encode both sides in a headless browser; resolves to {before: Buffer, next: Buffer}. */
async function encodeWithBrowser() {
  const files = {};
  let finish;
  const done = new Promise((r) => { finish = r; });
  const server = createServer(async (req, res) => {
    const path = new URL(req.url, 'http://localhost').pathname;
    if (req.method === 'POST') {
      const chunks = [];
      for await (const c of req) chunks.push(c);
      const body = Buffer.concat(chunks);
      if (path.startsWith('/__put/')) files[path.slice('/__put/'.length)] = body;
      else if (path === '/__done') finish(body.toString());
      return void res.writeHead(200).end('ok');
    }
    let full = null;
    if (path === '/') full = resolveUnder(here, 'encode.html');
    else if (path === '/scene.js') full = resolveUnder(here, 'scene.js');
    else if (path.startsWith('/vendor/mp4-muxer/')) {
      full = resolveUnder(resolve(root, 'node_modules/mp4-muxer/build'), path.slice('/vendor/mp4-muxer/'.length));
    }
    if (full === null) return void res.writeHead(404).end();
    await serveFile(req, res, full);
  });
  await new Promise((r) => server.listen(0, '127.0.0.1', r));
  const profile = await mkdtemp(join(tmpdir(), 'bench-samples-'));
  const chrome = spawn(CHROME, [
    '--headless=new', `--user-data-dir=${profile}`, '--no-first-run', '--disable-gpu-sandbox',
    '--autoplay-policy=no-user-gesture-required', `http://127.0.0.1:${server.address().port}/`,
  ], { stdio: 'ignore', detached: true });
  const exited = new Promise((r) => chrome.once('exit', r));
  const timeout = setTimeout(() => finish('failed: timed out after 120 s'), 120_000);
  const verdict = await done;
  clearTimeout(timeout);
  process.kill(-chrome.pid);
  await exited;
  server.close();
  await rm(profile, { recursive: true, force: true, maxRetries: 10, retryDelay: 300 });
  if (verdict !== 'ok') throw new Error(`the browser could not encode the samples: ${verdict}`);
  return files;
}

/** The per-run timeline JSON (see README, "timeline.json"). */
function timelineFor(side, version, run, valid, reasons) {
  const instants = scene.tapeInstants(version);
  const dur = scene.frameDurations(instants, version.fps);
  const names = ['hole_missing', 'hole_coarse', 'hole_texture_late', 'flicker', 'texture_change', 'vertex_change'];
  const detectors = Object.fromEntries(names.map((n) => [n, { pixels: [], fraction: [], magnitude: [], events: [] }]));
  const holes = [];
  const delay = [];
  const waiting = [];
  instants.forEach((t, n) => {
    const d = scene.detectorsAt(side, t, n);
    for (const name of names) {
      detectors[name].pixels.push(d[name].pixels);
      detectors[name].fraction.push(d[name].fraction);
      detectors[name].magnitude.push(d[name].magnitude);
      detectors[name].events.push(d[name].events);
    }
    holes.push(Math.min(1, d.hole_missing.fraction + d.hole_coarse.fraction + d.hole_texture_late.fraction));
    const w = scene.downloadDelayAt(side, t);
    delay.push(w);
    waiting.push(w > 0 ? 1 + (n % 3) : 0);
  });
  return {
    schema: 1,
    run,
    scenario: { name: SCENARIO, digest: SCENARIO_DIGEST },
    engine_version: version.id,
    valid,
    reasons,
    pace: 'wall',
    wall_period_s: 1 / version.fps,
    tape_period: '1/60',
    segments: scene.SEGMENTS,
    ground_speed_mps: instants.map((t) => scene.motionAt(t).speed),
    agl_m: instants.map((t) => scene.motionAt(t).agl),
    detector_order: ['holes', 'download_delay', 'flicker', 'texture_change', 'vertex_change'],
    frames: instants.length,
    tape_s: instants,
    wall_s: instants,
    frame_s: dur,
    detectors,
    holes_fraction: holes,
    download_delay_s: delay,
    download_waiting: waiting,
  };
}

function summaryFor(tl, side, repetition) {
  // Repetition noise: each repetition of a version measures a little differently.
  const j = [0.96, 1.0, 1.05, 1.02][repetition % 4];
  const sum = (a, b) => a.reduce((s, v, i) => s + v * b[i], 0);
  const minutes = tl.tape_s.at(-1) / 60;
  const ev = (n) => tl.detectors[n].events.reduce((s, v) => s + v, 0);
  const sorted = [...tl.download_delay_s].sort((a, b) => a - b);
  const q = (p) => sorted[Math.min(sorted.length - 1, Math.floor(p * sorted.length))];
  const flight = tl.tape_s.at(-1);
  const screen = sum(tl.holes_fraction, tl.frame_s);
  return {
    schema: 1,
    run: tl.run,
    valid: tl.valid,
    holes: {
      screen_seconds: screen * j,
      missing: sum(tl.detectors.hole_missing.fraction, tl.frame_s),
      coarse: sum(tl.detectors.hole_coarse.fraction, tl.frame_s),
      texture_late: sum(tl.detectors.hole_texture_late.fraction, tl.frame_s),
      share: screen / flight,
    },
    // The two versions wait alike: this figure must not differ in the repetitions view.
    download_delay: { p95_s: (side === 'before' ? 0.62 : 0.6) * j, p50_s: q(0.5), max_s: sorted.at(-1), never_drawn: 0 },
    flicker: { per_minute: (ev('flicker') / minutes) * j, id_events: 0, luma_events: ev('flicker') },
    texture_change: { per_minute: (ev('texture_change') / minutes) * j, p95_delta_luma: 21 },
    vertex_change: { per_minute: (ev('vertex_change') / minutes) * j, p95_px: 3.5 },
  };
}

function manifestFor(tl, version, runId, startedUtc, gpu, files) {
  return {
    schema: 1,
    scenario: { name: SCENARIO, digest: SCENARIO_DIGEST },
    corridor: { name: 'synthetic', digest: CORRIDOR_DIGEST },
    engine: { version: version.id, commit: version.id.split('-')[1].padEnd(40, '0'), image: 'sha256:synthetic' },
    run: { id: runId, repetition: 1, started_utc: startedUtc, ended_utc: startedUtc },
    host: { gpu, driver: 'synthetic 1.0', backend: 'synthetic', cpus: 4, memory_bytes: 17179869184 },
    render: {
      viewport: [scene.WIDTH, scene.HEIGHT], refresh_hz: version.fps, pace: 'wall',
      wall_period_s: 1 / version.fps, scene_instant_utc: '2026-06-21T10:00:00Z',
    },
    capture: { codec: 'h264', qp: 20, gop: scene.GOP, b_frames: 0 },
    counts: { frames_drawn: tl.frames, frames_captured: tl.frames, aux_frames: tl.frames },
    validity: { valid: tl.valid, reasons: tl.reasons },
    files,
  };
}

async function put(dir, name, data) {
  await mkdir(dir, { recursive: true });
  await writeFile(join(dir, name), data);
  return { bytes: data.length, sha256: sha256(data) };
}

const mp4 = await encodeWithBrowser();
if (process.argv.includes('--fixture')) {
  // The clip the demuxer test reads (test/fixtures/): rewritten only on request.
  await put(join(root, 'test', 'fixtures'), 'frames-61.mp4', mp4.fixture);
}
await rm(out, { recursive: true, force: true });

// The scenario file, minimal: the page does not read it.
const scenarioDir = join(out, 'scenarios', SCENARIO, SCENARIO_DIGEST);
await put(scenarioDir, 'scenario.toml', Buffer.from(`[scenario]\nname = "${SCENARIO}"\nviewport = [${scene.WIDTH}, ${scene.HEIGHT}]\n`));

// [side, version, run id, valid, reasons, gpu, repetition]
const older = { ...scene.VERSIONS.before, id: 'v0.18.0-77aa11bb22cc' };
const runs = [
  ['before', older, '20261101T100000Z-r1-a1b2c3', true, [], 'Synthetic GPU B', 0],
  ['before', scene.VERSIONS.before, '20261120T100000Z-r1-d4e5f6', true, [], GPU, 0],
  ['before', scene.VERSIONS.before, '20261120T101000Z-r2-a7b8c9', true, [], GPU, 1],
  ['before', scene.VERSIONS.before, '20261120T102000Z-r3-0d1e2f', true, [], GPU, 2],
  ['next', scene.VERSIONS.next, '20261201T100000Z-r1-0a1b2c', false, ['readback_full', 'frame_missed'], GPU, 0],
  ['next', scene.VERSIONS.next, '20261201T101000Z-r2-3d4e5f', true, [], GPU, 0],
  ['next', scene.VERSIONS.next, '20261201T102000Z-r3-6a7b8c', true, [], GPU, 1],
  ['next', scene.VERSIONS.next, '20261201T103000Z-r4-9d0e1f', true, [], GPU, 2],
];
for (const [side, version, runId, valid, reasons, gpu, repetition] of runs) {
  const dir = join(out, 'runs', SCENARIO, SCENARIO_DIGEST, version.id, runId);
  const tl = timelineFor(side, version, runId, valid, reasons);
  const files = {
    'frames.mp4': await put(dir, 'frames.mp4', mp4[side]),
    'summary.json': await put(dir, 'summary.json', Buffer.from(JSON.stringify(summaryFor(tl, side, repetition), null, 2))),
    'timeline.json': await put(dir, 'timeline.json', Buffer.from(JSON.stringify(tl))),
  };
  // The manifest is written last: a directory without one is an unfinished run.
  await put(dir, 'manifest.json', Buffer.from(JSON.stringify(manifestFor(tl, version, runId, '2026-12-01T10:00:00Z', gpu, files), null, 2)));
}
// An unfinished run (no manifest): every reader ignores it.
await put(join(out, 'runs', SCENARIO, SCENARIO_DIGEST, scene.VERSIONS.next.id, '20261202T090000Z-r1-999999'), 'frames.mp4', mp4.next);
console.log(`sample store written to ${out}`);
