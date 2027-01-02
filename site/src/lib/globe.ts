// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

// The planet of the homepage, drawn at build time: a sphere seen from low
// orbit, cut into a quadtree that is split where the camera is near, which is
// how the engine itself picks its tiles. The land is invented.

type V = [number, number, number];

export const WIDTH = 1600;
export const HEIGHT = 620;

const ALTITUDE = 0.32; // in radii
const horizon = Math.acos(1 / (1 + ALTITUDE));
const rad = Math.PI / 180;
const pitch = horizon + 15 * rad; // the view looks this far under the level
const focal = HEIGHT / 2 / Math.tan(23 * rad);
const camera: V = [0, 0, 1 + ALTITUDE];
const ahead: V = [0, Math.cos(pitch), -Math.sin(pitch)];
const up: V = [0, Math.sin(pitch), Math.cos(pitch)];

const dot = (a: V, b: V) => a[0] * b[0] + a[1] * b[1] + a[2] * b[2];

/** A point of the sphere, `u` degrees east and `v` north of under the camera. */
const surface = (u: number, v: number): V => [
  Math.sin(u * rad) * Math.cos(v * rad),
  Math.sin(v * rad),
  Math.cos(u * rad) * Math.cos(v * rad),
];

/** What is past the limb is brought back onto it. */
const onNearSide = (p: V): V => {
  if (p[2] >= Math.cos(horizon)) return p;
  const k = Math.sin(horizon) / Math.hypot(p[0], p[1]);
  return [p[0] * k, p[1] * k, Math.cos(horizon)];
};

const project = (p: V): [number, number] => {
  const d: V = [p[0] - camera[0], p[1] - camera[1], p[2] - camera[2]];
  const depth = dot(d, ahead);
  const x = WIDTH / 2 + (focal * d[0]) / depth;
  const y = HEIGHT / 2 - (focal * dot(d, up)) / depth;
  return [Math.round(x), Math.round(y)];
};

// Three octaves, each bent by the one before, so that the coasts wander.
const noise = (u: number, v: number) => {
  const a = u + 9 * Math.sin(v * 0.09 + u * 0.03);
  const b = v + 8 * Math.sin(u * 0.08 + 2);
  return (
    Math.sin(a * 0.075 + 2.6) * Math.cos(b * 0.085 + 0.3) +
    0.5 * Math.sin((a + b) * 0.16 + 0.4) +
    0.28 * Math.cos((a * 2 - b) * 0.21 + 2.1)
  );
};

const kind = (n: number) =>
  n < 0.08 ? 'ocean' : n < 0.2 ? 'sand' : n < 0.78 ? 'leaf' : 'earth';

export interface Tile {
  d: string;
  fill: string;
  opacity: number;
}

const tile = (u: number, v: number, size: number): Tile | undefined => {
  // A small tile needs fewer points to follow the curve.
  const n = size > 5 ? 4 : size > 2 ? 2 : 1;
  const steps = Array.from({ length: n }, (_, i) => (size * i) / n);
  const edge: [number, number][] = [
    ...steps.map((s): [number, number] => [u + s, v]),
    ...steps.map((s): [number, number] => [u + size, v + s]),
    ...steps.map((s): [number, number] => [u + size - s, v + size]),
    ...steps.map((s): [number, number] => [u, v + size - s]),
  ];
  const points = edge.map(([a, b]) => project(onNearSide(surface(a, b))));
  // Nothing is sent for ground the picture does not reach.
  if (points.every(([x]) => x < 0) || points.every(([x]) => x > WIDTH)) return;
  if (points.every(([, y]) => y > HEIGHT)) return;
  const shade = Math.abs(Math.sin(u * 12.9898 + v * 78.233) * 43758.5453) % 1;
  return {
    d: `M${points.map((p) => p.join(' ')).join('L')}Z`,
    fill: `var(--art-${kind(noise(u + size / 2, v + size / 2))})`,
    opacity: Number((0.72 + 0.28 * shade).toFixed(2)),
  };
};

const walk = (u: number, v: number, size: number, out: Tile[]) => {
  const corners = [[u, v], [u + size, v], [u, v + size], [u + size, v + size]];
  if (!corners.some(([a, b]) => surface(a, b)[2] > Math.cos(horizon))) return;
  const middle = surface(u + size / 2, v + size / 2);
  const distance = Math.hypot(middle[0], middle[1], middle[2] - camera[2]);
  if (size > 1.25 && (size * rad) / distance > 0.065) {
    const half = size / 2;
    for (const [a, b] of [[0, 0], [half, 0], [0, half], [half, half]]) walk(u + a, v + b, half, out);
  } else {
    const drawn = tile(u, v, size);
    if (drawn) out.push(drawn);
  }
};

export const tiles: Tile[] = [];
for (let u = -80; u < 80; u += 20) for (let v = -20; v < 80; v += 20) walk(u, v, 20, tiles);

/** The limb: the edge of the sphere against the sky. */
export const limb = `M${Array.from({ length: 121 }, (_, i) => (i - 60) * 1.5 * rad)
  .map((t): V => [Math.sin(horizon) * Math.sin(t), Math.sin(horizon) * Math.cos(t), Math.cos(horizon)])
  .map((p) => project(p).join(' '))
  .join('L')}`;
