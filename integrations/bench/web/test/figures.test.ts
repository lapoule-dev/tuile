// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

import assert from 'node:assert/strict';
import { test } from 'vitest';
import { compareFigure, FIGURES, median, repetitionsReport, spread, splitRuns, summarise } from '../src/lib/figures.ts';

const run = (id: string, valid: boolean, holes: number, flicker = 0, reasons: string[] = []) => ({
  id, valid, reasons,
  summary: { holes: { screen_seconds: holes }, download_delay: { p95_s: 0.5 }, flicker: { per_minute: flicker }, texture_change: { per_minute: 0 }, vertex_change: { per_minute: 0 } },
});

test('median and spread', () => {
  assert.equal(median([3, 1, 2]), 2);
  assert.equal(median([4, 1, 3, 2]), 2.5);
  assert.equal(median([]), null);
  assert.equal(median([1, NaN, undefined, 5]), 3);
  assert.deepEqual(spread([2, 9, 4]), { min: 2, max: 9 });
  assert.equal(spread([]), null);
  assert.deepEqual(summarise([1, 3, 2]), { median: 2, min: 1, max: 3, n: 3 });
});

test('two sides differ only when their ranges do not overlap', () => {
  const s = (min: number, max: number) => ({ median: (min + max) / 2, min, max, n: 3 });
  assert.deepEqual(compareFigure(s(1, 2), s(3, 4)), { differs: true, direction: 'higher' });
  assert.deepEqual(compareFigure(s(3, 4), s(1, 2)), { differs: true, direction: 'lower' });
  assert.equal(compareFigure(s(1, 3), s(2, 4)).differs, false, 'overlapping ranges');
  assert.equal(compareFigure(s(1, 2), s(2, 3)).differs, false, 'touching ranges overlap');
  assert.equal(compareFigure(s(1, 5), s(2, 3)).differs, false, 'one inside the other');
  assert.equal(compareFigure(null, s(1, 2)).differs, false);
});

test('an invalid run is listed with its reasons, never dropped', () => {
  const { valid, invalid } = splitRuns([run('r1', true, 1), run('r2', false, 9, 0, ['readback_full']), run('r3', true, 1)]);
  assert.deepEqual(valid.map((r) => r.id), ['r1', 'r3']);
  assert.deepEqual(invalid, [{ id: 'r2', reasons: ['readback_full'] }]);
});

test('the report compares medians and spreads of the valid runs only, and names the figures that differ', () => {
  const before = [run('a1', true, 1.0), run('a2', true, 1.2), run('a3', true, 1.1), run('a4', false, 50, 0, ['frame_missed'])];
  const next = [run('b1', true, 0.1), run('b2', true, 0.2), run('b3', true, 0.15)];
  const r = repetitionsReport(before, next, ['G | D']);
  assert.equal(r.compared, true);
  const holes = r.figures.find((f) => f.id === 'holes');
  assert.ok(holes?.before);
  assert.deepEqual([holes.before.min, holes.before.max, holes.before.n], [1.0, 1.2, 3], 'the invalid run is not in the spread');
  assert.equal(holes.differs, true);
  assert.equal(holes.direction, 'lower');
  assert.equal(r.figures.find((f) => f.id === 'download_delay')?.differs, false);
  assert.deepEqual(r.invalid.before, [{ id: 'a4', reasons: ['frame_missed'] }]);
  assert.equal(r.figures.length, FIGURES.length);
});

test('fewer than three valid runs on a side: no comparison, and the report says so', () => {
  const before = [run('a1', true, 1), run('a2', true, 1), run('a3', false, 1, 0, ['readback_full'])];
  const next = [run('b1', true, 0), run('b2', true, 0), run('b3', true, 0)];
  const r = repetitionsReport(before, next, ['G | D']);
  assert.equal(r.compared, false);
  assert.match(r.why[0], /Before has 2 valid runs, 3 are needed/);
  assert.ok(r.figures.every((f) => f.differs === false));
  assert.equal(r.invalid.before.length, 1);
});

test('runs from more than one GPU class are not compared', () => {
  const ok = [run('1', true, 1), run('2', true, 1), run('3', true, 1)];
  const r = repetitionsReport(ok, ok.map((x) => ({ ...x, id: x.id + 'n' })), ['A | 1', 'B | 1']);
  assert.equal(r.compared, false);
  assert.match(r.why[0], /2 GPU classes/);
});
