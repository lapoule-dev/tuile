// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

import assert from 'node:assert/strict';
import { test } from 'node:test';
import { countDifferences, differenceLabel, pixelDifference } from '../public/src/diff.js';

test('the count of differing pixels and the largest difference, from the code-value plane', () => {
  // Four pixels; the max-channel difference is in the first byte of each.
  const rgba = Uint8Array.from([0, 0, 0, 0, 1, 1, 0, 0, 0, 0, 0, 0, 37, 0, 37, 0]);
  assert.deepEqual(countDifferences(rgba, 4), { count: 2, max: 37, pixels: 4, min: 1 });
  assert.deepEqual(countDifferences(new Uint8Array(16), 4), { count: 0, max: 0, pixels: 4, min: 1 });
  // Counting only differences of 2 or more code values leaves the 1 out (the lossy video's own noise).
  assert.deepEqual(countDifferences(rgba, 4, 2), { count: 1, max: 37, pixels: 4, min: 2 });
});

test('"nothing differs" is a number', () => {
  assert.match(differenceLabel({ count: 0, max: 0, pixels: 100, min: 1 }), /^0 pixels differ by 1 or more code value$/);
  assert.match(differenceLabel({ count: 2074, max: 37, pixels: 207360, min: 1 }), /2,074 px differ \(1\.0 %\), largest 37 of 255/);
  assert.match(differenceLabel({ count: 1, max: 1, pixels: 2073600, min: 1 }), /<0\.01 %/);
  assert.equal(differenceLabel(null), 'no frames to compare');
});

test('the difference under the pointer, per channel and the largest', () => {
  assert.deepEqual(pixelDifference([10, 20, 30], [12, 20, 25]), { d: [2, 0, 5], max: 5 });
});
