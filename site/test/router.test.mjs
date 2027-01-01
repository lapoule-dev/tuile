// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

import assert from 'node:assert/strict';
import { test } from 'node:test';
import { route } from '../worker/router.js';

test('tuile.io is the front page', () => {
  assert.deepEqual(route('https://tuile.io/'), { asset: 'https://tuile.io/front' });
});

test('the front page has its own files there', () => {
  for (const path of ['/engine/index.js', '/engine/relief/layer.json', '/_astro/front.js']) {
    assert.deepEqual(route(`https://tuile.io${path}`), { asset: `https://tuile.io${path}` });
  }
});

test('a documentation address asked of tuile.io is sent to the documentation', () => {
  assert.deepEqual(route('https://tuile.io/roadmap?x=1'), {
    redirect: 'https://docs.tuile.io/roadmap?x=1',
  });
});

test('docs.tuile.io is the documentation', () => {
  assert.deepEqual(route('https://docs.tuile.io/'), { asset: 'https://docs.tuile.io/' });
  assert.deepEqual(route('https://docs.tuile.io/roadmap'), {
    asset: 'https://docs.tuile.io/roadmap',
  });
});

test('the front page has one address', () => {
  assert.deepEqual(route('https://docs.tuile.io/front'), { redirect: 'https://tuile.io/' });
  assert.deepEqual(route('https://www.tuile.io/'), { redirect: 'https://tuile.io/' });
});

test('a coarse tile is a file of the build', () => {
  assert.deepEqual(route('https://tuile.io/imagery/3/7/2.jpg'), {
    asset: 'https://tuile.io/engine/imagery/3/7/2.jpg',
    keep: true,
  });
});

test('a finer tile is passed on from the source, row before column', () => {
  assert.match(route('https://tuile.io/imagery/4/9/5.jpg').pass, /\/4\/5\/9\.jpeg$/);
});

test('a tile outside the grid is absent', () => {
  assert.deepEqual(route('https://tuile.io/imagery/9/0/0.jpg'), { absent: true });
  assert.deepEqual(route('https://tuile.io/imagery/2/4/0.jpg'), { absent: true });
});
