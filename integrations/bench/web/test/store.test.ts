// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

import assert from 'node:assert/strict';
import { test } from 'vitest';
import { writeSession } from '../samples/session-writer.ts';
import { comparable, listRuns, loadRun, loadRunMeta, runFinished, validateTimeline, type Comparable } from '../src/lib/store.ts';
import { memoryStore } from './memory-store.ts';
import { FRAMES, MANIFEST, session, videoFor } from './sessions.ts';

function timeline(over: Record<string, unknown> = {}) {
  const n = 3;
  const z = () => Array<number>(n).fill(0);
  const det = () => ({ pixels: z(), fraction: z(), magnitude: Array(n).fill(null), events: z() });
  const detectors = Object.fromEntries(['holes', 'download_delay', 'flicker', 'texture_change', 'vertex_change'].map((d) => [d, det()]));
  return {
    valid: true, reasons: [], pace: 'wall', wall_period_s: 0.1, frames: n,
    step: [0, 6, 12], tape_s: [0, 0.1, 0.2], wall_s: [0, 0.1, 0.2], frame_s: [0.1, 0.1, 0.1],
    checked: { detectors, holes_fraction: z(), download_delay_s: z(), download_waiting: z() },
    detector_order: ['holes', 'download_delay', 'flicker', 'texture_change', 'vertex_change'], ...over,
  };
}

const manifest = (over: Partial<Comparable> = {}): Comparable => ({
  scenario: { name: 's', digest: 'd' },
  host: { gpu: 'G', driver: 'D 1' },
  render: { viewport: [640, 360] },
  ...over,
});

test('a run whose session.mcap is not complete, or carries no manifest, is unfinished and ignored', async () => {
  const done = await session();
  const noManifest = await session({ manifest: undefined });
  const { fetch } = memoryStore({
    'runs/s/d/v1/r1/session.mcap': done,
    'runs/s/d/v1/r2/session.mcap': noManifest, // the checker has not written the manifest yet
    'runs/s/d/v1/r3/session.mcap': done.subarray(0, done.length - 10), // cut short: no footer
    'runs/s/d/v1/r4/other.bin': done, // no session.mcap at all
    'runs/s/d/v2/r9/session.mcap': new TextEncoder().encode('not an MCAP file at all, but long enough to have a tail of 37 bytes'),
  });
  assert.deepEqual(await listRuns('/store', 's', 'd', fetch), { v1: ['r1'] });
});

test('a finished run is told with two ranged reads, never a download of the file', async () => {
  const bytes = await session();
  const { fetch, served } = memoryStore({ 'runs/s/d/v/r/session.mcap': bytes });
  assert.equal(await runFinished('/store', 'runs/s/d/v/r', fetch), true);
  assert.equal(served.whole, 0);
  assert.equal(served.ranges.length, 2, served.ranges.join(' '));
  assert.ok(served.bytes < bytes.length / 4, `served ${served.bytes} of ${bytes.length}`);
});

test('loading a run reads its manifest, summary and timeline from its one session.mcap', async () => {
  const { fetch } = memoryStore({ 'runs/s/d/v/r/session.mcap': await session() });
  const run = await loadRun('/store', 'runs/s/d/v/r', fetch);
  assert.equal(run.timeline.frames, 6);
  assert.equal(run.manifest.run?.id, 'r1');
  assert.equal(run.manifest.capture?.gop, 4);
  assert.equal(run.session.url, '/store/runs/s/d/v/r/session.mcap');
  await assert.rejects(loadRun('/store', 'runs/s/d/v/r', memoryStore({}).fetch), /not in the store/);
  const unfinished = memoryStore({ 'runs/s/d/v/r/session.mcap': await session({ manifest: undefined }) });
  await assert.rejects(loadRun('/store', 'runs/s/d/v/r', unfinished.fetch), /unfinished/);
  const noPace = memoryStore({ 'runs/s/d/v/r/session.mcap': await session({ without: ['/viewer/pace'] }) });
  await assert.rejects(loadRun('/store', 'runs/s/d/v/r', noPace.fetch), /the topic \/viewer\/pace is missing/);
});

test('a timeline is checked: lengths, order, detectors', () => {
  assert.doesNotThrow(() => validateTimeline(timeline()));
  assert.throws(() => validateTimeline(timeline({ frame_s: [0.1] })), /frame_s/);
  assert.throws(() => validateTimeline(timeline({ tape_s: [0, 0.2, 0.1] })), /tape_s/);
  const t = timeline();
  delete (t.checked.detectors as Record<string, unknown>).flicker;
  assert.throws(() => validateTimeline(t), /flicker/);
  const u = timeline();
  u.checked.detectors.vertex_change.events = [0];
  assert.throws(() => validateTimeline(u), /vertex_change\.events/);
  assert.throws(() => validateTimeline(timeline({ valid: undefined })), /valid/);
  // A run not checked yet: no anomalies, still a timeline.
  assert.doesNotThrow(() => validateTimeline(timeline({ checked: null })));
  assert.throws(() => validateTimeline(timeline({ checked: undefined })), /checked/);
});

test('unknown keys are ignored; an empty detector order is refused', () => {
  assert.doesNotThrow(() => validateTimeline(timeline({ future_field: { a: 1 } })));
  assert.throws(() => validateTimeline(timeline({ detector_order: [] })), /detector_order/);
});

test('different scenarios or picture sizes cannot be shown; a different GPU is shown with a loud warning', () => {
  assert.deepEqual(comparable(manifest(), manifest()), { ok: true, warnings: [] });
  assert.match(comparable(manifest(), manifest({ scenario: { name: 's', digest: 'other' } })).reason ?? '', /different scenarios/);
  assert.match(comparable(manifest(), manifest({ render: { viewport: [1280, 720] } })).reason ?? '', /picture sizes/);
  for (const host of [{ gpu: 'H', driver: 'D 1' }, { gpu: 'G', driver: 'D 2' }]) {
    const v = comparable(manifest(), manifest({ host }));
    assert.equal(v.ok, true);
    assert.match(v.warnings[0], /DIFFERENT GPU CLASS.*not comparable/);
  }
});

test('run metadata for the repetitions view: validity, reasons, summary, GPU, without reading the run\'s topics', async () => {
  const bytes = await session({ manifest: { ...MANIFEST, validity: { valid: false, reasons: ['readback_full'] } } });
  const { fetch, served } = memoryStore({ 'runs/s/d/v/r1/session.mcap': bytes });
  const m = await loadRunMeta('/store', 'runs/s/d/v/r1', fetch);
  assert.deepEqual([m.id, m.valid, m.reasons, m.host.gpu, (m.summary as { holes: { screen_seconds: number } }).holes.screen_seconds], ['r1', false, ['readback_full'], 'G', 1.5]);
  assert.ok(served.bytes < bytes.length / 4, `served ${served.bytes} of ${bytes.length}`);
  await assert.rejects(loadRunMeta('/store', 'runs/s/d/v/none', fetch), /not in the store/);
  const noSummary = memoryStore({ 'runs/s/d/v/r1/session.mcap': await writeSession({ frames: FRAMES, video: videoFor(FRAMES.length), manifest: MANIFEST }) });
  assert.equal((await loadRunMeta('/store', 'runs/s/d/v/r1', noSummary.fetch)).summary, null);
});
