// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

import assert from 'node:assert/strict';
import { test } from 'node:test';
import { episodeStarts, flaggedFrames, frameAt, neighbourEpisode, stallThreshold, tapeRange } from '../public/src/align.js';

// Two runs of one flight: 30 frames a second against 24 with a stall.
const before = Array.from({ length: 30 }, (_, i) => i / 30);
const next = [0, 1 / 24, 2 / 24, 3 / 24, 0.5, 0.5 + 1 / 24]; // a stall from 0.125 s to 0.5 s

test('a frame is the last one drawn at or before the instant, never by frame number', () => {
  // Same frame number, different poses: frame 12 is at 0.4 s in one run and 0.5 s in the other.
  assert.equal(frameAt(before, 1, 0.4).index, 12);
  assert.equal(frameAt(next, 1, 0.4).index, 3);
  assert.notEqual(frameAt(before, 1, 0.4).index, frameAt(next, 1, 0.4).index);
});

test('an instant exactly on a frame picks that frame, one just before it picks the previous', () => {
  assert.equal(frameAt(before, 1, 5 / 30).index, 5);
  assert.equal(frameAt(before, 1, 5 / 30 - 1e-9).index, 4);
});

test('before the first frame there is no frame', () => {
  const f = frameAt([0.2, 0.3], 1, 0.1);
  assert.equal(f.index, -1);
  assert.equal(f.missing, true);
});

test('the gap is measured from the frame to the instant', () => {
  const f = frameAt(before, 1, 0.1);
  assert.ok(Math.abs(f.gap) < 1e-9);
  assert.ok(Math.abs(frameAt(before, 1, 0.1 + 0.01).gap - 0.01) < 1e-9);
});

test('a stall longer than the threshold is "no frame at this instant", a normal gap is not', () => {
  const stall = 0.1;
  assert.equal(frameAt(next, stall, 0.12).missing, false);
  const during = frameAt(next, stall, 0.3);
  assert.equal(during.index, 3);
  assert.equal(during.missing, true);
  assert.equal(frameAt(next, stall, 0.5).missing, false);
});

test('the stall threshold follows the run, not a constant', () => {
  const t30 = stallThreshold(before.map(() => 1 / 30));
  const t24 = stallThreshold(next.map(() => 1 / 24));
  assert.ok(t24 > t30);
  assert.ok(Math.abs(t30 - 2.5 / 30) < 1e-12);
});

test('the run covers its first frame to the end of its last', () => {
  assert.deepEqual(tapeRange([1, 2], [0.5, 0.25]), [1, 2.25]);
});

test('episodes start where a flag turns on, and only there', () => {
  const tape = [0, 1, 2, 3, 4, 5];
  const flagged = flaggedFrames([{ values: [0, 0, 1, 1, 0, 2], above: 0 }, { values: [0, 0, 0, 0, 0, 0], above: 0 }]);
  assert.deepEqual(flagged, [false, false, true, true, false, true]);
  assert.deepEqual(episodeStarts(tape, flagged), [2, 5]);
});

test('the threshold is per series: a value at it is not flagged', () => {
  assert.deepEqual(flaggedFrames([{ values: [0.25, 0.26], above: 0.25 }]), [false, true]);
});

test('next and previous anomaly across both runs', () => {
  const starts = [[1, 4], [2.5, 7]];
  assert.equal(neighbourEpisode(starts, 0, 1), 1);
  assert.equal(neighbourEpisode(starts, 1, 1), 2.5);
  assert.equal(neighbourEpisode(starts, 2.5, 1), 4);
  assert.equal(neighbourEpisode(starts, 7, 1), null);
  assert.equal(neighbourEpisode(starts, 7, -1), 4);
  assert.equal(neighbourEpisode(starts, 1, -1), null);
});
