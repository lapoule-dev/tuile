// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

// The ground under the front page's globe: the bare ellipsoid as a
// quantized-mesh terrain set, written as static files so that the page needs no
// terrain service and no credential. It carries no relief: the imagery has its
// shading painted in. Past the deepest level the engine cuts these tiles finer
// itself.

import { mkdir, writeFile } from 'node:fs/promises';
import { join } from 'node:path';
import { geographicTiles } from '../src/lib/coarse.mjs';

const MAX_LEVEL = 4;

// WGS84.
const A = 6378137;
const B = 6356752.314245179;
const E2 = 1 - (B * B) / (A * A);
const rad = Math.PI / 180;

/** Earth-centred coordinates of a point of the ellipsoid, degrees in. */
function ecef(lon, lat) {
  const n = A / Math.sqrt(1 - E2 * Math.sin(lat * rad) ** 2);
  const c = Math.cos(lat * rad);
  return [n * c * Math.cos(lon * rad), n * c * Math.sin(lon * rad), n * (1 - E2) * Math.sin(lat * rad)];
}

/** Vertices a side: dense where a tile spans much of the globe. */
const side = (level) => Math.max(17, (32 >> level) + 1);

const zigzag = (values) => {
  let previous = 0;
  return values.map((v) => {
    const d = v - previous;
    previous = v;
    return ((d << 1) ^ (d >> 31)) & 0xffff;
  });
};

/** The indices as the format packs them: each against the highest seen. */
const highWaterMark = (indices) => {
  let highest = 0;
  return indices.map((index) => {
    const code = highest - index;
    if (code === 0) highest += 1;
    return code;
  });
};

/** The horizon occlusion point, in the ellipsoid's scaled space. */
function occlusionPoint(centre, points) {
  const scaled = (p) => [p[0] / A, p[1] / A, p[2] / B];
  const unit = (p) => p.map((v) => v / Math.hypot(...p));
  const axis = unit(scaled(centre));
  let magnitude = 1;
  for (const p of points.map(scaled)) {
    const m = Math.max(1, Math.hypot(...p));
    const dir = unit(p);
    const cos = dir[0] * axis[0] + dir[1] * axis[1] + dir[2] * axis[2];
    const sin = Math.sqrt(Math.max(0, 1 - cos * cos));
    const denominator = cos / m - (sin * Math.sqrt(m * m - 1)) / m;
    // A tile too wide to be hidden as one gets a point no horizon covers.
    magnitude = Math.max(magnitude, denominator > 0.1 ? 1 / denominator : 10);
  }
  return axis.map((v) => v * magnitude);
}

/** One tile of the geographic TMS grid (row 0 in the south). */
export function tile(level, x, y) {
  const span = 180 / 2 ** level;
  const west = -180 + x * span;
  const south = -90 + y * span;
  const n = side(level);

  // Vertices are numbered in the order the triangles first meet them, which is
  // what the high-water-mark code requires.
  const order = new Map();
  const grid = [];
  const vertex = (i, j) => {
    const key = j * n + i;
    let index = order.get(key);
    if (index === undefined) {
      index = grid.length;
      order.set(key, index);
      grid.push([i, j]);
    }
    return index;
  };
  const indices = [];
  for (let j = 0; j < n - 1; j++) {
    for (let i = 0; i < n - 1; i++) {
      // Counter-clockwise seen from above: u east, v north.
      for (const [a, b] of [[0, 0], [1, 0], [1, 1], [0, 0], [1, 1], [0, 1]]) {
        indices.push(vertex(i + a, j + b));
      }
    }
  }

  const q = (k) => Math.round((k / (n - 1)) * 32767);
  const points = grid.map(([i, j]) => ecef(west + (span * i) / (n - 1), south + (span * j) / (n - 1)));
  const centre = ecef(west + span / 2, south + span / 2);
  const radius = Math.max(...points.map((p) => Math.hypot(...p.map((v, k) => v - centre[k]))));
  const count = grid.length;
  const edge = (keep) => grid.flatMap((g, index) => (keep(g) ? [index] : []));
  // West, south, east, north.
  const edges = [
    edge(([i]) => i === 0),
    edge(([, j]) => j === 0),
    edge(([i]) => i === n - 1),
    edge(([, j]) => j === n - 1),
  ];

  const bytes = 88 + 4 + count * 6 + 4 + indices.length * 2 + edges.reduce((s, e) => s + 4 + e.length * 2, 0);
  const out = Buffer.alloc(bytes);
  let at = 0;
  const f64 = (v) => (at = out.writeDoubleLE(v, at));
  const f32 = (v) => (at = out.writeFloatLE(v, at));
  const u32 = (v) => (at = out.writeUInt32LE(v, at));
  const u16 = (v) => (at = out.writeUInt16LE(v, at));

  centre.forEach(f64);
  f32(0);
  f32(0);
  centre.forEach(f64);
  f64(radius);
  occlusionPoint(centre, points).forEach(f64);
  u32(count);
  zigzag(grid.map(([i]) => q(i))).forEach(u16);
  zigzag(grid.map(([, j]) => q(j))).forEach(u16);
  zigzag(grid.map(() => 0)).forEach(u16);
  u32(indices.length / 3);
  highWaterMark(indices).forEach(u16);
  for (const e of edges) {
    u32(e.length);
    e.forEach(u16);
  }
  return out;
}

export async function writeTerrain(dir) {
  for (const [level, x, y] of geographicTiles(MAX_LEVEL)) {
    await mkdir(join(dir, `${level}`, `${x}`), { recursive: true });
    await writeFile(join(dir, `${level}`, `${x}`, `${y}.terrain`), tile(level, x, y));
  }
  const layer = {
    tilejson: '2.1.0',
    format: 'quantized-mesh-1.0',
    version: '1.0.0',
    scheme: 'tms',
    projection: 'EPSG:4326',
    bounds: [-180, -90, 180, 90],
    tiles: ['{z}/{x}/{y}.terrain'],
    minzoom: 0,
    maxzoom: MAX_LEVEL,
    available: Array.from({ length: MAX_LEVEL + 1 }, (_, level) => [
      { startX: 0, startY: 0, endX: (2 << level) - 1, endY: (1 << level) - 1 },
    ]),
  };
  await writeFile(join(dir, 'layer.json'), JSON.stringify(layer));
}
