// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

// The first picture of the front page: the coarse tiles seen as the engine
// will first see them, baked into one small image that the page carries inside
// its HTML. It is on screen before any script has run, and it stays where the
// engine cannot draw.

import { join } from 'node:path';
import sharp from 'sharp';
import { OPENING, RADIUS } from '../src/lib/coarse.mjs';

const LEVEL = 3;
const SIZE = 720;
const SAMPLES = 2;
// The height the disc is seen from: a desktop's opening view.
const ALTITUDE = 18e6;

const rad = Math.PI / 180;

export async function writePoster(imagery, file) {
  const across = 256 * 2 ** LEVEL;
  const parts = [];
  for (let x = 0; x < 2 ** LEVEL; x++) {
    for (let y = 0; y < 2 ** LEVEL; y++) {
      parts.push({ input: join(imagery, `${LEVEL}`, `${x}`, `${y}.jpg`), left: x * 256, top: y * 256 });
    }
  }
  const map = await sharp({ create: { width: across, height: across, channels: 3, background: 'black' } })
    .composite(parts)
    .removeAlpha()
    .raw()
    .toBuffer();

  const side = SIZE * SAMPLES;
  const distance = 1 + ALTITUDE / RADIUS;
  const reach = Math.tan(Math.asin(1 / distance));
  const [sinLat, cosLat] = [Math.sin(OPENING.lat * rad), Math.cos(OPENING.lat * rad)];
  const picture = Buffer.alloc(side * side * 4);
  for (let row = 0; row < side; row++) {
    const v = (1 - (2 * (row + 0.5)) / side) * reach;
    for (let column = 0; column < side; column++) {
      const u = ((2 * (column + 0.5)) / side - 1) * reach;
      // The ray from (0, 0, distance) towards (u, v, -1), on the unit sphere.
      const a = u * u + v * v + 1;
      const under = distance * distance - a * (distance * distance - 1);
      if (under < 0) continue;
      const t = (distance - Math.sqrt(under)) / a;
      const [x, y, z] = [u * t, v * t, distance - t];
      const lat = Math.asin(y * cosLat + z * sinLat);
      const lon = OPENING.lon * rad + Math.atan2(x, z * cosLat - y * sinLat);
      const mercator = Math.log(Math.tan(Math.PI / 4 + lat / 2));
      const px = Math.floor(((((lon / (2 * Math.PI) + 0.5) % 1) + 1) % 1) * across);
      const py = Math.floor((0.5 - mercator / (2 * Math.PI)) * across);
      const from = (Math.min(across - 1, Math.max(0, py)) * across + Math.min(across - 1, px)) * 3;
      const to = (row * side + column) * 4;
      picture[to] = map[from];
      picture[to + 1] = map[from + 1];
      picture[to + 2] = map[from + 2];
      picture[to + 3] = 255;
    }
  }
  const { size } = await sharp(picture, { raw: { width: side, height: side, channels: 4 } })
    .resize(SIZE, SIZE)
    .webp({ quality: 60, alphaQuality: 60, effort: 6 })
    .toFile(file);
  return size;
}
