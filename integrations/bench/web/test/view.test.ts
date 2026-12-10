// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

import assert from 'node:assert/strict';
import { test } from 'vitest';
import { type View, fitScale, MAX_SCALE, paneToSource, panBy, resolve, sourcePixel, viewFromQuery, viewToQuery, zoomAt, zoomLabel } from '../src/lib/view.ts';

const pane = { w: 800, h: 300 };
const src = { w: 1920, h: 1080 };
const near = (a: number, b: number, eps = 1e-6) => assert.ok(Math.abs(a - b) < eps, `${a} vs ${b}`);

test('the whole picture is as large as the pane allows, and centred', () => {
  near(fitScale(pane, src), 300 / 1080);
  const [sx, sy] = paneToSource({ fit: true }, pane, src, 400, 150);
  near(sx, 960);
  near(sy, 540);
});

test('zooming about the pointer keeps the source point under the pointer', () => {
  const [bx, by] = paneToSource({ fit: true }, pane, src, 500, 100);
  let v = zoomAt({ fit: true }, pane, src, 500, 100, 8);
  assert.equal(v.fit, false);
  let [ax, ay] = paneToSource(v, pane, src, 500, 100);
  near(ax, bx, 1e-4);
  near(ay, by, 1e-4);
  const before = paneToSource(v, pane, src, 123, 77);
  v = zoomAt(v, pane, src, 123, 77, 2);
  [ax, ay] = paneToSource(v, pane, src, 123, 77);
  near(ax, before[0], 1e-4);
  near(ay, before[1], 1e-4);
});

test('zooming reaches one source pixel per screen pixel and beyond, never past the maximum', () => {
  let v: View = { fit: true };
  for (let i = 0; i < 4; i += 1) v = zoomAt(v, pane, src, 400, 150, 2);
  assert.ok(resolve(v, pane, src).scale > 1, 'beyond 1:1');
  for (let i = 0; i < 20; i += 1) v = zoomAt(v, pane, src, 400, 150, 2);
  assert.equal(resolve(v, pane, src).scale, MAX_SCALE);
});

test('zooming out to the fit scale gives the whole picture again', () => {
  let v = zoomAt({ fit: true }, pane, src, 400, 150, 4);
  v = zoomAt(v, pane, src, 400, 150, 0.1);
  assert.deepEqual(v, { fit: true });
  assert.deepEqual(zoomAt({ fit: true }, pane, src, 10, 10, 0.5), { fit: true });
});

test('a drag moves the picture with the pointer, and the picture cannot be lost', () => {
  let v = zoomAt({ fit: true }, pane, src, 400, 150, 8);
  const [x0] = paneToSource(v, pane, src, 400, 150);
  v = panBy(v, pane, src, 80, 0);
  const [x1] = paneToSource(v, pane, src, 400, 150);
  assert.ok(!v.fit);
  near(x0 - x1, 80 / v.scale, 1e-6);
  v = panBy(v, pane, src, 1e9, 1e9);
  assert.ok(!v.fit);
  assert.ok(v.cx >= 0 && v.cy >= 0 && v.cx <= src.w && v.cy <= src.h);
  assert.deepEqual(panBy({ fit: true }, pane, src, 10, 10), { fit: true });
});

test('the pixel under the pointer: indices inside, null outside', () => {
  assert.deepEqual(sourcePixel(0.2, 0.9, src), [0, 0]);
  assert.deepEqual(sourcePixel(1919.99, 1079.5, src), [1919, 1079]);
  assert.equal(sourcePixel(-0.01, 5, src), null);
  assert.equal(sourcePixel(1920, 5, src), null);
});

test('the zoom readout in device pixels', () => {
  assert.match(zoomLabel({ fit: true }, pane, src, 1), /^fit 0\.28×$/);
  assert.equal(zoomLabel({ fit: false, cx: 1, cy: 1, scale: 1 }, pane, src, 1), '1:1');
  assert.equal(zoomLabel({ fit: false, cx: 1, cy: 1, scale: 2.4 }, pane, src, 1), '2.40×');
  assert.equal(zoomLabel({ fit: false, cx: 1, cy: 1, scale: 1 }, pane, src, 2), '2.00×');
});

test('the view survives the address bar; a bad one is the whole picture', () => {
  const v = { fit: false, cx: 10.5, cy: 20.5, scale: 4 };
  assert.deepEqual(viewFromQuery(viewToQuery(v)), v);
  assert.deepEqual(viewToQuery({ fit: true }), {});
  assert.deepEqual(viewFromQuery({ z: 0, x: 1, y: 1 }), { fit: true });
  assert.deepEqual(viewFromQuery({ z: 4, x: NaN, y: 1 }), { fit: true });
  assert.deepEqual(viewFromQuery({ z: 1000, x: 1, y: 1 }), { fit: true });
});
