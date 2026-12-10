// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

// The pure parts of frame-exact video reading: key frames in Annex B data,
// the codec string, the join of a message to its drawn frame, the messages to
// feed for a frame, and the reading of them through the session's index. The
// decoder itself (WebCodecs) runs in a browser only.

import assert from 'node:assert/strict';
import { test } from 'vitest';
import { fakeAccessUnit } from '../samples/session-writer.ts';
import { openSession } from '../src/lib/session.ts';
import { cadenceKey, codecOf, decodeVideoMessage, feedPlan, frameOf, isKeyframe, nalUnits, readUpTo, stampOf, type VideoChunk } from '../src/lib/video.ts';
import { memoryStore } from './memory-store.ts';
import { FRAMES, GOP, session, videoFor } from './sessions.ts';

const chunk = (frame: number, keyframe: boolean): VideoChunk => ({ frame, keyframe, data: new Uint8Array(0) });

test('NAL units are split at 3- and 4-byte start codes; a key frame holds an IDR slice', () => {
  const key = fakeAccessUnit([7, 8, 5], 1);
  assert.deepEqual(nalUnits(key).map((n) => n[0] & 0x1f), [7, 8, 5]);
  const three = Uint8Array.from([0, 0, 1, 0x65, 9, 0, 0, 1, 0x41, 9]);
  assert.deepEqual(nalUnits(three).map((n) => n[0] & 0x1f), [5, 1]);
  assert.equal(isKeyframe(key), true);
  assert.equal(isKeyframe(fakeAccessUnit([1], 2)), false);
  // Parameter sets alone do not make a key frame.
  assert.equal(isKeyframe(fakeAccessUnit([7, 8], 3)), false);
});

test('the codec string comes from the key frame\'s sequence parameter set', () => {
  assert.equal(codecOf(fakeAccessUnit([7, 8, 5], 0)), 'avc1.4d0028');
  assert.equal(codecOf(fakeAccessUnit([7, 8, 5], 0, { sps: [0x64, 0x00, 0x1f] })), 'avc1.64001f');
  assert.throws(() => codecOf(fakeAccessUnit([5], 0)), /no sequence parameter set/);
});

test('a video message is H.264 or refused', () => {
  const data = Buffer.from(fakeAccessUnit([1], 1)).toString('base64');
  assert.deepEqual(decodeVideoMessage({ format: 'h264', data }), fakeAccessUnit([1], 1));
  assert.throws(() => decodeVideoMessage({ format: 'h265', data }), /h265, not h264/);
  assert.throws(() => decodeVideoMessage({ format: 'h264' }), /needs a string data/);
});

test('a message is drawn frame `sequence`, which its log time must agree with', () => {
  assert.equal(frameOf(7, stampOf(7)), 7);
  assert.throws(() => frameOf(7, stampOf(8)), /its frame cannot be told/);
  assert.equal(stampOf(3), 3n * 16_666_666n);
});

test('reading for frame n starts at the cadence\'s key frame, gop times floor(n / gop)', () => {
  assert.deepEqual([0, 3, 4, 7, 8].map((n) => cadenceKey(n, 4)), [0, 0, 4, 4, 8]);
  assert.equal(cadenceKey(7, undefined), 7);
  assert.equal(cadenceKey(7, 0), 7);
});

test('the messages to feed for frame n: from the last key frame at or before it; forward from where the decoder is', () => {
  const group = [chunk(4, true), chunk(5, false), chunk(6, false), chunk(7, false)];
  assert.deepEqual(feedPlan(group, -1, 6).feed.map((c) => c.frame), [4, 5, 6]);
  assert.equal(feedPlan(group, -1, 6).reset, true);
  // The decoder holds frame 5 of this group: only 6 and 7, no reset.
  const on = feedPlan(group, 5, 7);
  assert.deepEqual([on.reset, on.feed.map((c) => c.frame)], [false, [6, 7]]);
  // Going back, or the decoder elsewhere, restarts from the key frame.
  assert.equal(feedPlan(group, 7, 5).reset, true);
  assert.equal(feedPlan(group, 2, 5).reset, true);
  // A key frame after a gap: the run starts there.
  const gap = [chunk(4, true), chunk(5, false), chunk(7, true), chunk(8, false)];
  assert.deepEqual(feedPlan(gap, -1, 8).feed.map((c) => c.frame), [7, 8]);
  assert.throws(() => feedPlan(gap, -1, 6), /frame 6 was not captured/);
  assert.throws(() => feedPlan([chunk(5, false), chunk(6, false)], -1, 6), /no \/video key frame at or before frame 6/);
  assert.throws(() => feedPlan([chunk(4, true), chunk(6, false)], -1, 6), /from frame 4 to 6 without a key frame/);
});

test('reading up to frame n through the index: from its key frame, without fetching the whole file', async () => {
  const frames = [...FRAMES, ...FRAMES.map((f) => ({ ...f, step: f.step + 20, tape_s: f.tape_s + 1, wall: f.wall + 1 }))];
  const file = await session({ frames, video: videoFor(frames.length), anomalies: undefined });
  const { fetch, served } = memoryStore({ 'r/session.mcap': file });
  const s = await openSession('/store/r/session.mcap', fetch);
  const before = served.bytes;
  const chunks = await readUpTo(s.reader, 10, GOP);
  assert.deepEqual(chunks.map((c) => [c.frame, c.keyframe]), [[8, true], [9, false], [10, false]]);
  assert.ok(served.bytes - before < file.length / 2, `frame 10 cost ${served.bytes - before} of ${file.length}`);
  assert.equal(served.whole, 0);
  // Without the gop, the key frame is found by looking back.
  assert.deepEqual((await readUpTo(s.reader, 6, undefined)).map((c) => c.frame), [4, 5, 6]);
});

test('after a gap in the capture, the first frame after it is the key frame read from', async () => {
  const frames = [...FRAMES, ...FRAMES.map((f) => ({ ...f, step: f.step + 20, tape_s: f.tape_s + 1, wall: f.wall + 1 }))];
  const file = await session({ frames, video: videoFor(frames.length, { gapAt: 5 }), anomalies: undefined });
  const s = await openSession('/store/r/session.mcap', memoryStore({ 'r/session.mcap': file }).fetch);
  assert.deepEqual((await readUpTo(s.reader, 7, GOP)).map((c) => [c.frame, c.keyframe]), [[4, true], [6, true], [7, false]]);
  assert.deepEqual(feedPlan(await readUpTo(s.reader, 7, GOP), -1, 7).feed.map((c) => c.frame), [6, 7]);
  await assert.rejects(async () => feedPlan(await readUpTo(s.reader, 5, GOP), -1, 5), /frame 5 was not captured/);
});
