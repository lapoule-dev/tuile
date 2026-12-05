// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

import assert from 'node:assert/strict';
import { test } from 'node:test';
import { arrangementForKey, arrangementPanes, blinkArrangement, rangeLabel, segmentAt, trackRange, validateSegments } from '../public/src/tracks.js';
import { validateTimeline, DETECTORS } from '../public/src/store.js';

const segs = [
  { kind: 'path', start_s: 0, end_s: 2 },
  { kind: 'hold', start_s: 2, end_s: 3 },
  { kind: 'orbit', start_s: 3, end_s: 5 },
];

test('the segment holding an instant: boundaries belong to the next segment, the end to the last', () => {
  assert.equal(segmentAt(segs, 0).kind, 'path');
  assert.equal(segmentAt(segs, 1.999).kind, 'path');
  assert.equal(segmentAt(segs, 2).kind, 'hold');
  assert.equal(segmentAt(segs, 5).kind, 'orbit');
  assert.equal(segmentAt(segs, 5.01), null);
  assert.equal(segmentAt(segs, -1), null);
  assert.equal(segmentAt(undefined, 1), null);
});

test('segments are checked: kind, order, start before end', () => {
  assert.deepEqual(validateSegments(segs), segs);
  assert.throws(() => validateSegments([{ start_s: 0, end_s: 1 }]), /needs a kind/);
  assert.throws(() => validateSegments([{ kind: '', start_s: 0, end_s: 1 }]), /needs a kind/);
  assert.throws(() => validateSegments([{ kind: 'path', start_s: 0 }]), /start_s <= end_s/);
  // A kind the page does not know is shown by its own name, never refused.
  const grown = [{ kind: 'flyover', start_s: 0, end_s: 1 }];
  assert.deepEqual(validateSegments(grown), grown);
  assert.throws(() => validateSegments([{ kind: 'path', start_s: 2, end_s: 1 }]), /start_s <= end_s/);
  assert.throws(() => validateSegments([segs[1], segs[0]]), /in order/);
  assert.throws(() => validateSegments('x'), /array/);
});

test('a track has a range and a label with its unit', () => {
  assert.deepEqual(trackRange([3, 1, 2, NaN]), { min: 1, max: 3 });
  assert.equal(trackRange([]), null);
  assert.equal(rangeLabel({ min: 0, max: 31.4 }, 'm/s'), '0 to 31.4 m/s');
  assert.equal(rangeLabel({ min: 120, max: 800 }, 'm'), '120 to 800 m');
  assert.equal(rangeLabel(null, 'm'), 'no value');
});

test('a timeline without segments or tracks still loads, one with bad ones does not', () => {
  const n = 3;
  const z = () => Array(n).fill(0);
  const det = () => ({ pixels: z(), fraction: z(), magnitude: Array(n).fill(null), events: z() });
  const base = {
    schema: 1, valid: true, reasons: [], frames: n, tape_s: [0, 1, 2], wall_s: [0, 1, 2], frame_s: [1, 1, 1],
    detectors: Object.fromEntries(DETECTORS.map((d) => [d, det()])), holes_fraction: z(), download_delay_s: z(), download_waiting: z(),
    detector_order: ['holes'],
  };
  assert.doesNotThrow(() => validateTimeline(base));
  assert.doesNotThrow(() => validateTimeline({ ...base, segments: segs, ground_speed_mps: z(), agl_m: z() }));
  assert.throws(() => validateTimeline({ ...base, agl_m: [1] }), /agl_m must have 3 entries/);
  assert.throws(() => validateTimeline({ ...base, segments: [{ start_s: 0, end_s: 1 }] }), /needs a kind/);
});

test('the stack is three panes; one picture alone is one pane at full size', () => {
  assert.deepEqual(arrangementPanes('stack', false).map((p) => p.mode), [0, 1, 2]);
  assert.equal(arrangementPanes('stack', true)[0].topNext, true);
  assert.deepEqual(arrangementPanes('before', true), [{ mode: 0, topNext: false }]);
  assert.deepEqual(arrangementPanes('diff', false), [{ mode: 1, topNext: false }]);
  assert.deepEqual(arrangementPanes('next', false), [{ mode: 2, topNext: false }]);
});

test('blink in a single picture flips Before and New; keys choose the arrangement', () => {
  assert.equal(blinkArrangement('before'), 'next');
  assert.equal(blinkArrangement('next'), 'before');
  assert.equal(blinkArrangement('diff'), 'before');
  assert.deepEqual(['1', '2', '3', '4', 's', 'S', 'x'].map(arrangementForKey), ['before', 'diff', 'next', 'stack', 'stack', 'stack', undefined]);
});
