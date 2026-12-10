// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

import assert from 'node:assert/strict';
import { readFile } from 'node:fs/promises';
import { test } from 'node:test';
import { avcConfig, checkSamples, fetchRange, findMoov, openIndex } from '../public/src/mp4index.js';

const file = await readFile(new URL('./fixtures/frames-61.mp4', import.meta.url));

/** A fetch over bytes that honours Range, counting the bytes it served. */
function serve(bytes, served = { n: 0 }) {
  const f = async (_url, init = {}) => {
    const m = /bytes=(\d+)-(\d+)/.exec(init.headers?.range ?? '');
    const start = m ? Number(m[1]) : 0;
    const end = m ? Math.min(Number(m[2]) + 1, bytes.length) : bytes.length;
    const body = bytes.subarray(start, end);
    served.n += body.length;
    return {
      status: m ? 206 : 200,
      headers: { get: (h) => (h.toLowerCase() === 'content-range' ? `bytes ${start}-${end - 1}/${bytes.length}` : null) },
      arrayBuffer: async () => body.buffer.slice(body.byteOffset, body.byteOffset + body.byteLength),
    };
  };
  return f;
}

test('the sample table of a real mp4: 61 samples, key frames at 0, 30 and 60, H.264', async () => {
  const served = { n: 0 };
  const idx = await openIndex('x.mp4', serve(file, served));
  assert.equal(idx.samples.length, 61);
  assert.deepEqual(idx.samples.map((s, i) => (s.key ? i : -1)).filter((i) => i >= 0), [0, 30, 60]);
  assert.equal(idx.width, 640);
  assert.equal(idx.height, 360);
  assert.match(idx.codec, /^avc1\.[0-9a-f]{6}$/);
  assert.ok(idx.description.length > 7);
  // The sample table is read without the pictures: far less than the file.
  assert.ok(served.n < file.length / 2, `served ${served.n} of ${file.length}`);
});

test('samples are contiguous and in file order, so a group of pictures is one range', async () => {
  const { samples } = await openIndex('x.mp4', serve(file));
  for (let i = 1; i < samples.length; i += 1) assert.equal(samples[i].offset, samples[i - 1].offset + samples[i - 1].size);
});

test('the moov is found when it comes after the pictures', async () => {
  // Rebuild the file as ftyp, mdat, moov.
  const box = (o) => ({ o, size: new DataView(file.buffer, file.byteOffset + o).getUint32(0), type: String.fromCharCode(...file.subarray(o + 4, o + 8)) });
  const boxes = [];
  for (let o = 0; o < file.length; o += boxes.at(-1).size) boxes.push(box(o));
  const get = (t) => boxes.find((b) => b.type === t);
  assert.ok(get('moov') && get('mdat') && get('ftyp'));
  const order = ['ftyp', 'mdat', 'moov'].map((t) => file.subarray(get(t).o, get(t).o + get(t).size));
  const moved = Buffer.concat(order);
  const found = await findMoov('x.mp4', serve(moved));
  assert.equal(found.offset, order[0].length + order[1].length);
  assert.equal(found.total, moved.length);
});

test('a file with no moov is refused with a clear error', async () => {
  const junk = Buffer.from([0, 0, 0, 16, 102, 114, 101, 101, 0, 0, 0, 0, 0, 0, 0, 0]); // a free box
  await assert.rejects(findMoov('x.mp4', serve(junk)), /no moov/);
});

test('a server that ignores the range still gives the right bytes', async () => {
  const whole = async () => ({ status: 200, headers: { get: () => null }, arrayBuffer: async () => file.buffer.slice(file.byteOffset, file.byteOffset + file.byteLength) });
  const { bytes } = await fetchRange('x', 4, 8, whole);
  assert.equal(String.fromCharCode(...bytes), 'ftyp');
});

test('a video that is not H.264 is refused', () => {
  assert.throws(() => avcConfig(new Uint8Array(64)), /not H\.264/);
});

test('B-frames are refused: a sample whose picture time goes back means sample n is not frame n', () => {
  const ok = [0, 1, 2, 3].map((c, i) => ({ cts: c, key: i === 0 }));
  assert.doesNotThrow(() => checkSamples(ok));
  const reordered = [0, 2, 1, 3].map((c, i) => ({ cts: c, key: i === 0 }));
  assert.throws(() => checkSamples(reordered), /B-frames/);
  assert.throws(() => checkSamples([{ cts: 0, key: false }]), /key frame/);
  assert.throws(() => checkSamples([]), /no samples/);
});
