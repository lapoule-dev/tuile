// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

import assert from 'node:assert/strict';
import { mkdtemp, mkdir, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { test } from 'vitest';
import { listPrefix, resolveUnder } from '../lib-files.mjs';
import { parseRange } from '../worker/src/range.js';

test('byte ranges: closed, open-ended, suffix, and the unsatisfiable', () => {
  assert.deepEqual(parseRange('bytes=0-15', 100), { start: 0, end: 15 });
  assert.deepEqual(parseRange('bytes=90-', 100), { start: 90, end: 99 });
  assert.deepEqual(parseRange('bytes=-10', 100), { start: 90, end: 99 });
  assert.deepEqual(parseRange('bytes=50-500', 100), { start: 50, end: 99 });
  assert.equal(parseRange('bytes=100-', 100), 'bad');
  assert.equal(parseRange('bytes=5-2', 100), 'bad');
  assert.equal(parseRange('bytes=-', 100), 'bad');
  assert.equal(parseRange(undefined, 100), null);
});

test('a path cannot leave the root', () => {
  assert.equal(resolveUnder('/a/b', '../c'), null);
  assert.equal(resolveUnder('/a/b', 'x/../../c'), null);
  assert.equal(resolveUnder('/a/b', 'x/y'), '/a/b/x/y');
});

test('listing by prefix gives the next level, as an object store does', async () => {
  const root = await mkdtemp(join(tmpdir(), 'bench-list-'));
  await mkdir(join(root, 'runs/s/d/v1/r1'), { recursive: true });
  await mkdir(join(root, 'runs/s/d/v2/r2'), { recursive: true });
  await writeFile(join(root, 'runs/s/d/note.txt'), 'x');
  const l = await listPrefix(root, 'runs/s/d/');
  assert.ok(l);
  assert.deepEqual(l.prefixes, ['runs/s/d/v1/', 'runs/s/d/v2/']);
  assert.deepEqual(l.objects, [{ key: 'runs/s/d/note.txt', size: 1 }]);
  assert.deepEqual((await listPrefix(root, 'nothing/'))?.prefixes, []);
  assert.equal(await listPrefix(root, '../'), null);
});
