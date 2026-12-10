// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

// The run's timeline derived from its session.mcap, read through the range
// reader over a store in memory.

import assert from 'node:assert/strict';
import { test } from 'vitest';
import type { SessionInput } from '../samples/session-writer.ts';
import { readManifest } from '../src/lib/manifest.ts';
import { openSession, readTimeline, type Timeline } from '../src/lib/session.ts';
import { readSummary } from '../src/lib/summary.ts';
import { memoryStore } from './memory-store.ts';
import { anomaliesFor, FRAMES, MANIFEST, session } from './sessions.ts';

async function open(over: Partial<SessionInput> = {}) {
  const { fetch, served } = memoryStore({ 'r/session.mcap': await session(over) });
  return { s: await openSession('/store/r/session.mcap', fetch), served };
}

async function derive(over: Partial<SessionInput> = {}): Promise<Timeline> {
  const { s } = await open(over);
  return readTimeline(s, MANIFEST, await readSummary(s.reader));
}

test('the timeline of a session: drawn frames from /viewer/pace, wall instants from /viewer/frame by step', async () => {
  const tl = await derive();
  assert.equal(tl.frames, 6);
  assert.deepEqual(tl.step, [3, 5, 7, 7, 9, 11]);
  assert.deepEqual(tl.tape_s, FRAMES.map((f) => f.tape_s));
  // Frames 2 and 3 were drawn on one step: they share its wall instant.
  const wall = [0, 0.05, 0.1, 0.1, 0.2, 0.25];
  tl.wall_s.forEach((w, i) => assert.ok(Math.abs(w - wall[i]) < 1e-6, `wall_s[${i}] = ${w}`));
  // A frame lasts until the next one; the last one, the manifest's wall period.
  assert.ok(Math.abs(tl.frame_s[0] - 0.05) < 1e-6);
  assert.equal(tl.frame_s[2], 0);
  assert.equal(tl.frame_s[5], 0.05);
  assert.equal(tl.pace, 'wall');
  assert.equal(tl.valid, true);
});

test('the strips come in the summary\'s detector order, the default without a summary', async () => {
  assert.deepEqual((await derive()).detector_order, ['flicker', 'holes', 'download_delay', 'texture_change', 'vertex_change']);
  const { s } = await open({ summary: undefined });
  assert.deepEqual((await readTimeline(s, MANIFEST, await readSummary(s.reader))).detector_order, ['holes', 'download_delay', 'flicker', 'texture_change', 'vertex_change']);
});

test('the anomalies are read from /anomalies, one row per frame per detector; unknown detectors and fields ignored', async () => {
  const c = (await derive()).checked;
  assert.ok(c);
  assert.deepEqual(c.detectors.flicker?.fraction, [0, 0, 0.25, 0, 0, 0]);
  assert.deepEqual(c.holes_fraction, [0, 0, 0, 0, 0.25, 0]);
  assert.deepEqual(c.download_delay_s, [0, 0.4, 0, 0, 0, 0]);
  assert.deepEqual(c.download_waiting, [0, 2, 0, 0, 0, 0]);
  assert.deepEqual(c.detectors.flicker?.magnitude, [null, null, 3, null, null, null]);
  assert.equal(Object.keys(c.detectors).includes('a_future_detector'), false);
});

test('a session without /anomalies is shown unchecked; one with a missing row is refused', async () => {
  assert.equal((await derive({ anomalies: undefined })).checked, null);
  await assert.rejects(derive({ anomalies: anomaliesFor(6).filter((r) => !(r.frame === 3 && r.detector === 'texture_change')) }), /no texture_change row for frame 3/);
  await assert.rejects(derive({ anomalies: anomaliesFor(6, { skip: 'holes' }) }), /no holes rows/);
});

test('the flight: segments from /flight/segments, tracks from /flight/frame at each drawn frame\'s tape instant', async () => {
  const tl = await derive();
  assert.deepEqual(tl.segments?.map((s) => s.kind), ['path', 'flyover']);
  assert.equal(tl.segments?.[1].start_s, 6 / 60);
  // Frame 1 is at tape frame 2: 20 m/s; frame 3 between tape frames 4 and 5.
  assert.ok(Math.abs((tl.ground_speed_mps?.[1] ?? 0) - 20) < 1e-9);
  assert.ok(Math.abs((tl.agl_m?.[3] ?? 0) - (500 - 4 - 0.06)) < 1e-6);
  const none = await derive({ flight: undefined });
  assert.equal(none.segments, undefined);
  assert.equal(none.ground_speed_mps, undefined);
});

test('a session lacking a required topic is refused with a readable error', async () => {
  await assert.rejects(derive({ without: ['/viewer/pace'] }), /session\.mcap: the topic \/viewer\/pace is missing/);
  await assert.rejects(derive({ without: ['/viewer/frame'] }), /session\.mcap: the topic \/viewer\/frame is missing/);
});

test('a message version the page does not read is refused, naming it', async () => {
  await assert.rejects(derive({ version: 2 }), /\/viewer\/frame version 2 is not one this page reads \(it reads 1\)/);
});

test('the manifest and the summary are metadata records reached through the summary section; an unknown record schema is refused', async () => {
  const { s, served } = await open();
  const before = served.bytes;
  const m = await readManifest(s.reader);
  assert.equal(m?.scenario.name, 's');
  assert.equal((await readSummary(s.reader) as { run: string }).run, 'r1');
  // One small ranged read each, nothing of the data section's chunks.
  assert.equal(served.whole, 0);
  assert.ok(served.bytes - before < 2000, `records cost ${served.bytes - before} bytes`);
  const other = await open({ recordSchema: '2' });
  await assert.rejects(readManifest(other.s.reader), /schema 2: this page reads schema 1/);
});
