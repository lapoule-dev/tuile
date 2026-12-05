// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

import assert from 'node:assert/strict';
import { test } from 'node:test';
import { formatSelection, parseSelection } from '../public/src/state.js';

const sel = {
  scenario: 'pyrenees-low',
  digest: '5a1c0de7b3f94e62',
  before: 'v0.19.0-3615d44c0a1b/20261120T100000Z-r1-d4e5f6',
  next: 'v0.20.0-9be1f07a52c4/20261201T101000Z-r2-3d4e5f',
  t: 12.3456,
  gain: 24,
};

test('a selection survives the address bar', () => {
  const back = parseSelection('?' + formatSelection(sel));
  assert.deepEqual(back, { ...sel, t: 12.3456, split: undefined, z: undefined, x: undefined, y: undefined, arrangement: undefined });
});

test('the link is readable: a run reference keeps its slash', () => {
  assert.match(formatSelection(sel), /b=v0\.19\.0-3615d44c0a1b\/20261120T100000Z-r1-d4e5f6/);
});

test('anything malformed is dropped rather than trusted', () => {
  const back = parseSelection('?s=../etc&d=ok&b=a/b/c&n=x&t=abc&g=');
  assert.equal(back.scenario, undefined);
  assert.equal(back.digest, 'ok');
  assert.equal(back.before, undefined);
  assert.equal(back.next, undefined);
  assert.equal(back.t, undefined);
  assert.equal(back.gain, undefined);
});

test('an empty selection is an empty query', () => {
  assert.equal(formatSelection({}), '');
});

test('the split and the view are in the link', () => {
  const back = parseSelection('?' + formatSelection({ split: 0.6, z: 4, x: 100.1234, y: 50 }));
  assert.deepEqual([back.split, back.z, back.x, back.y], [0.6, 4, 100.123, 50]);
});

test('one picture alone is in the link; the stack is the default and writes nothing', () => {
  assert.equal(parseSelection('?' + formatSelection({ arrangement: 'diff' })).arrangement, 'diff');
  assert.equal(formatSelection({ arrangement: 'stack' }), '');
  assert.equal(parseSelection('?a=sideways').arrangement, undefined);
});
