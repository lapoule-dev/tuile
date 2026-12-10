// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

import assert from 'node:assert/strict';
import { test } from 'vitest';
import { footerSummaryStart, metadataNames, sessionFinished } from '../src/lib/finished.ts';
import { RangeReadable } from '../src/lib/range.ts';
import { openSession, readTimeline } from '../src/lib/session.ts';
import { memoryStore } from './memory-store.ts';
import { MANIFEST, session } from './sessions.ts';

const bytes = Uint8Array.from({ length: 5000 }, (_, i) => i % 253);

test('a range read asks for exactly the bytes wanted, and counts them', async () => {
  const { fetch, served } = memoryStore({ f: bytes });
  const r = new RangeReadable('/store/f', fetch);
  assert.equal(await r.size(), 5000n);
  assert.deepEqual(await r.read(100n, 16n), bytes.subarray(100, 116));
  assert.deepEqual(await r.read(4990n, 10n), bytes.subarray(4990));
  assert.deepEqual(served.ranges, ['100-115', '4990-4999']);
  assert.equal(served.whole, 0);
  assert.deepEqual([r.requests, r.bytes], [2, 26]);
  // The size is asked once.
  await r.size();
  assert.equal(served.requests, 3);
});

test('a store that ignores ranges is refused, never sliced from a whole download', async () => {
  const r = new RangeReadable('/store/f', memoryStore({ f: bytes }, { ignoreRanges: true }).fetch);
  await assert.rejects(r.read(0n, 16n), /answered 200, not 206: the store must serve byte ranges/);
});

test('a missing object is a readable error', async () => {
  await assert.rejects(new RangeReadable('/store/none', memoryStore({}).fetch).size(), /not in the store/);
});

test('deriving a run\'s timeline reads its topics by ranges, never the whole file', async () => {
  const file = await session();
  const { fetch, served } = memoryStore({ 'r/session.mcap': file });
  const s = await openSession('/store/r/session.mcap', fetch);
  const tl = await readTimeline(s, MANIFEST);
  assert.equal(tl.frames, 6);
  assert.equal(served.whole, 0);
  // Chunk by chunk; the pictures share their chunks with the per-frame topics,
  // so most of the data section comes, but never as one download.
  assert.ok(served.ranges.length > 2);
});

test('a finished session: the footer names the summary section, whose metadata index names the manifest', async () => {
  const file = await session();
  const start = footerSummaryStart(file.subarray(file.length - 37));
  assert.ok(start !== null && start > 0n && start < BigInt(file.length));
  assert.deepEqual(metadataNames(file.subarray(Number(start), file.length - 37)).sort(), ['tuile.bench.manifest', 'tuile.bench.summary']);
  assert.equal(await sessionFinished(new RangeReadable('/store/f', memoryStore({ f: file }).fetch)), true);
  // Without the closing magic, or without a footer, the file is unfinished.
  const cut = file.slice();
  cut[cut.length - 1] = 0;
  assert.equal(footerSummaryStart(cut.subarray(cut.length - 37)), null);
  assert.equal(await sessionFinished(new RangeReadable('/store/f', memoryStore({ f: cut }).fetch)), false);
  // A footer whose summary_start is 0 has no summary section: unfinished.
  const empty = file.slice(file.length - 37);
  empty.fill(0, 9, 17);
  assert.equal(footerSummaryStart(empty), null);
  // A complete file without the manifest record is unfinished.
  const noManifest = await session({ manifest: undefined });
  assert.equal(await sessionFinished(new RangeReadable('/store/f', memoryStore({ f: noManifest }).fetch)), false);
});
