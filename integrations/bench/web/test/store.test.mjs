// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

import assert from 'node:assert/strict';
import { test } from 'node:test';
import { comparable, listRuns, loadRun, loadRunMeta, validateTimeline, DETECTORS } from '../public/src/store.js';

/** A fake store: key -> JSON, with the listing the worker gives. */
function fakeStore(files) {
  return async (url, init = {}) => {
    const u = new URL(url, 'http://x');
    if (u.pathname.endsWith('/_list')) {
      const prefix = u.searchParams.get('prefix');
      const children = new Set();
      for (const k of Object.keys(files)) {
        if (k.startsWith(prefix)) children.add(prefix + k.slice(prefix.length).split('/')[0] + (k.slice(prefix.length).includes('/') ? '/' : ''));
      }
      const prefixes = [...children].filter((c) => c.endsWith('/'));
      return { ok: true, status: 200, json: async () => ({ prefix, prefixes, objects: [] }) };
    }
    const key = u.pathname.replace(/^\/store\//, '');
    if (!(key in files)) return { ok: false, status: 404 };
    return { ok: true, status: 200, json: async () => files[key], method: init.method };
  };
}

function timeline(over = {}) {
  const n = 3;
  const z = () => Array(n).fill(0);
  const det = () => ({ pixels: z(), fraction: z(), magnitude: Array(n).fill(null), events: z() });
  return {
    schema: 1, run: 'r', valid: true, reasons: [], frames: n,
    tape_s: [0, 0.1, 0.2], wall_s: [0, 0.1, 0.2], frame_s: [0.1, 0.1, 0.1],
    detectors: Object.fromEntries(DETECTORS.map((d) => [d, det()])),
    holes_fraction: z(), download_delay_s: z(), download_waiting: z(),
    detector_order: ['holes', 'download_delay', 'flicker', 'texture_change', 'vertex_change'], ...over,
  };
}

const manifest = (over = {}) => ({
  scenario: { name: 's', digest: 'd' },
  host: { gpu: 'G', driver: 'D 1' },
  render: { viewport: [640, 360] },
  ...over,
});

test('a run directory without a manifest is unfinished and ignored', async () => {
  const f = fakeStore({
    'runs/s/d/v1/r1/manifest.json': {}, 'runs/s/d/v1/r1/frames.mp4': {},
    'runs/s/d/v1/r2/frames.mp4': {}, // no manifest: still being written
    'runs/s/d/v2/r9/frames.mp4': {},
  });
  assert.deepEqual(await listRuns('/store', 's', 'd', f), { v1: ['r1'] });
});

test('loading a run needs its manifest and its timeline', async () => {
  const ok = fakeStore({ 'runs/s/d/v/r/manifest.json': manifest(), 'runs/s/d/v/r/timeline.json': timeline(), 'runs/s/d/v/r/summary.json': {} });
  const run = await loadRun('/store', 'runs/s/d/v/r', ok);
  assert.equal(run.timeline.frames, 3);
  assert.equal(run.videoUrl, '/store/runs/s/d/v/r/frames.mp4');
  await assert.rejects(loadRun('/store', 'runs/s/d/v/r', fakeStore({})), /unfinished/);
  await assert.rejects(loadRun('/store', 'runs/s/d/v/r', fakeStore({ 'runs/s/d/v/r/manifest.json': manifest() })), /no timeline\.json/);
});

test('a timeline is checked: lengths, order, detectors, schema', () => {
  assert.doesNotThrow(() => validateTimeline(timeline()));
  assert.throws(() => validateTimeline(timeline({ schema: 2 })), /schema/);
  assert.throws(() => validateTimeline(timeline({ frame_s: [0.1] })), /frame_s/);
  assert.throws(() => validateTimeline(timeline({ tape_s: [0, 0.2, 0.1] })), /tape_s/);
  const t = timeline();
  delete t.detectors.flicker;
  assert.throws(() => validateTimeline(t), /flicker/);
  const u = timeline();
  u.detectors.vertex_change.events = [0];
  assert.throws(() => validateTimeline(u), /vertex_change\.events/);
  assert.throws(() => validateTimeline(timeline({ valid: undefined })), /valid/);
});

test('an unknown schema is refused with a message, unknown keys are ignored', () => {
  assert.throws(() => validateTimeline(timeline({ schema: 2 })), /schema 2 is not one this page reads/);
  assert.doesNotThrow(() => validateTimeline(timeline({ future_field: { a: 1 } })));
  assert.throws(() => validateTimeline(timeline({ detector_order: [] })), /detector_order/);
});

test('different scenarios or picture sizes cannot be shown; a different GPU is shown with a loud warning', () => {
  assert.deepEqual(comparable(manifest(), manifest()), { ok: true, warnings: [] });
  assert.match(comparable(manifest(), manifest({ scenario: { name: 's', digest: 'other' } })).reason, /different scenarios/);
  assert.match(comparable(manifest(), manifest({ render: { viewport: [1280, 720] } })).reason, /picture sizes/);
  for (const host of [{ gpu: 'H', driver: 'D 1' }, { gpu: 'G', driver: 'D 2' }]) {
    const v = comparable(manifest(), manifest({ host }));
    assert.equal(v.ok, true);
    assert.match(v.warnings[0], /DIFFERENT GPU CLASS.*not comparable/);
  }
});

test('run metadata for the repetitions view: validity, reasons, summary, GPU', async () => {
  const f = fakeStore({
    'runs/s/d/v/r1/manifest.json': { run: { id: 'r1' }, validity: { valid: false, reasons: ['readback_full'] }, host: { gpu: 'G', driver: 'D' } },
    'runs/s/d/v/r1/summary.json': { holes: { screen_seconds: 1 } },
  });
  const m = await loadRunMeta('/store', 'runs/s/d/v/r1', f);
  assert.deepEqual([m.id, m.valid, m.reasons, m.host.gpu, m.summary.holes.screen_seconds], ['r1', false, ['readback_full'], 'G', 1]);
  await assert.rejects(loadRunMeta('/store', 'runs/s/d/v/none', f), /no manifest/);
  const noSummary = await loadRunMeta('/store', 'runs/s/d/v/r1', fakeStore({ 'runs/s/d/v/r1/manifest.json': { run: { id: 'r1' }, validity: { valid: true, reasons: [] } } }));
  assert.equal(noSummary.summary, null);
});
