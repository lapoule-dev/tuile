// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

// The synthetic scenario the sample store is made of: two engine versions fly
// the same tape. Shared by the generator (node, which writes the per-frame
// anomaly data) and by the encoder page (browser, which draws the frames), so
// the anomalies written are the ones drawn.
//
// The scene is a ground patch seen from above: a grid of 4 x 3 tiles over a
// gradient, a circle of markers that orbits with the tape instant, and a probe
// that crosses the picture. Known differences between the two versions:
//
//   - "before" draws tile (1,1) as a hole (black) for tape 3.0 to 4.2 s;
//   - "new" flickers tile (2,0) (brightness toggles every frame) for 6.0 to
//     6.5 s, and draws the probe 6 px lower and in another colour throughout;
//   - the two runs draw different numbers of frames: before 30 fps, new about
//     24 fps, with a 0.5 s stall at tape 8.0 s where "new" draws nothing.

export const WIDTH = 640;
export const HEIGHT = 360;
export const TAPE_SECONDS = 10;
export const GOP = 30;
export const COLS = 4;
export const ROWS = 3;

export const VERSIONS = {
  before: { id: 'v0.19.0-3615d44c0a1b', fps: 30, stall: null },
  next: { id: 'v0.20.0-9be1f07a52c4', fps: 24, stall: [8.0, 8.5] },
};

/** The tape instants (s) at which a run draws its frames. */
export function tapeInstants(version) {
  const { fps, stall } = version;
  const out = [];
  for (let i = 0; ; i += 1) {
    const t = i / fps;
    if (t >= TAPE_SECONDS) break;
    if (stall && t >= stall[0] && t < stall[1]) continue;
    out.push(t);
  }
  return out;
}

/** Frame wall durations: until the next drawn frame (the last gets its period). */
export function frameDurations(instants, fps) {
  return instants.map((t, i) => (i + 1 < instants.length ? instants[i + 1] - t : 1 / fps));
}

/** What a version's frame at tape instant `t` (frame index `n`) holds. */
export function frameState(side, t, n) {
  const holeTile = side === 'before' && t >= 3.0 && t < 4.2 ? [1, 1] : null;
  const flickerTile = side === 'next' && t >= 6.0 && t < 6.5 ? [2, 0] : null;
  const dim = flickerTile && n % 2 === 0;
  return { holeTile, flickerTile, dim };
}

/** Draw one frame onto a 2D context of WIDTH x HEIGHT. */
export function drawFrame(ctx, side, t, n) {
  const st = frameState(side, t, n);
  const g = ctx.createLinearGradient(0, 0, WIDTH, HEIGHT);
  g.addColorStop(0, '#2d5a3d');
  g.addColorStop(1, '#8a7a4a');
  ctx.fillStyle = g;
  ctx.fillRect(0, 0, WIDTH, HEIGHT);
  const tw = WIDTH / COLS;
  const th = HEIGHT / ROWS;
  for (let r = 0; r < ROWS; r += 1) {
    for (let c = 0; c < COLS; c += 1) {
      ctx.fillStyle = (r + c) % 2 ? 'rgba(255,255,255,0.10)' : 'rgba(0,0,0,0.10)';
      ctx.fillRect(c * tw, r * th, tw, th);
    }
  }
  // Markers on a circle, turning with the tape.
  for (let k = 0; k < 8; k += 1) {
    const a = t * 0.6 + (k * Math.PI) / 4;
    ctx.fillStyle = '#e8e8f0';
    ctx.beginPath();
    ctx.arc(WIDTH / 2 + Math.cos(a) * 200, HEIGHT / 2 + Math.sin(a) * 110, 9, 0, Math.PI * 2);
    ctx.fill();
  }
  // The probe crosses left to right; "next" draws it lower and orange.
  const px = ((t / TAPE_SECONDS) * (WIDTH + 80)) - 40;
  const dy = side === 'next' ? 6 : 0;
  ctx.fillStyle = side === 'next' ? '#e0641e' : '#d8312b';
  ctx.fillRect(px - 22, HEIGHT / 2 - 14 + dy, 44, 28);
  drawCounter(ctx, n);
  if (st.dim) {
    ctx.fillStyle = 'rgba(0,0,0,0.5)';
    ctx.fillRect(st.flickerTile[0] * tw, st.flickerTile[1] * th, tw, th);
  }
  if (st.holeTile) {
    ctx.fillStyle = '#000';
    ctx.fillRect(st.holeTile[0] * tw, st.holeTile[1] * th, tw, th);
  }
}

export const COUNTER_BITS = 10;
const BIT = 6;

/** The frame index as a row of black and white squares at the top left: a decoded frame can be checked against its index. */
export function drawCounter(ctx, n) {
  for (let b = 0; b < COUNTER_BITS; b += 1) {
    ctx.fillStyle = (n >> b) & 1 ? '#fff' : '#000';
    ctx.fillRect(2 + b * BIT, 2, BIT, BIT);
  }
}

/** Read the index back from RGBA pixel data of a WIDTH-wide picture. */
export function readCounter(rgba) {
  let n = 0;
  for (let b = 0; b < COUNTER_BITS; b += 1) {
    const x = 2 + b * BIT + BIT / 2;
    const y = 2 + BIT / 2;
    const v = rgba[(y * WIDTH + x) * 4];
    if (v > 127) n |= 1 << b;
  }
  return n;
}

const TILE_FRACTION = 1 / (COLS * ROWS);

/** The six detectors' per-frame values for a frame, as the checker would write them. */
export function detectorsAt(side, t, n) {
  const zero = () => ({ pixels: 0, fraction: 0, magnitude: null, events: 0 });
  const aux = (WIDTH / 4) * (HEIGHT / 4);
  const d = {
    hole_missing: zero(),
    hole_coarse: zero(),
    hole_texture_late: zero(),
    flicker: zero(),
    texture_change: zero(),
    vertex_change: zero(),
  };
  const st = frameState(side, t, n);
  if (st.holeTile) {
    d.hole_missing = { pixels: Math.round(aux * TILE_FRACTION), fraction: TILE_FRACTION, magnitude: null, events: 1 };
  }
  if (st.flickerTile) {
    d.flicker = { pixels: Math.round(aux * TILE_FRACTION), fraction: TILE_FRACTION, magnitude: 38, events: 1 };
  }
  // A short coarse patch on "next" at 1.0 to 1.4 s and a late texture on
  // "before" at 7.0 to 7.6 s, small (2 % of the screen): the small ones must stay visible.
  if (side === 'next' && t >= 1.0 && t < 1.4) {
    d.hole_coarse = { pixels: Math.round(aux * 0.02), fraction: 0.02, magnitude: 2, events: 1 };
  }
  if (side === 'before' && t >= 7.0 && t < 7.6) {
    d.hole_texture_late = { pixels: Math.round(aux * 0.02), fraction: 0.02, magnitude: 1, events: 1 };
  }
  if (side === 'before' && t >= 5.0 && t < 5.2) {
    d.texture_change = { pixels: Math.round(aux * 0.05), fraction: 0.05, magnitude: 21, events: 2 };
  }
  if (side === 'next' && t >= 9.0 && t < 9.3) {
    d.vertex_change = { pixels: Math.round(aux * 0.01), fraction: 0.01, magnitude: 3.5, events: 1 };
  }
  return d;
}

/** The longest wait (s), at this frame, of a wanted tile not yet drawn exactly. */
export function downloadDelayAt(side, t) {
  if (side === 'before' && t >= 2.0 && t < 3.0) return t - 2.0 + 0.1;
  if (side === 'next' && t >= 5.5 && t < 6.0) return 0.5;
  return 0;
}

// The scenario's segments and the motion along them (what the run's
// timeline.json carries as `segments`, `ground_speed_mps` and `agl_m`).
export const SEGMENTS = [
  { kind: 'path', start_s: 0.0, end_s: 2.5 },
  { kind: 'hold', start_s: 2.5, end_s: 4.5 },
  { kind: 'zoom', start_s: 4.5, end_s: 7.0 },
  { kind: 'orbit', start_s: 7.0, end_s: 10.0 },
];

/** Ground speed (m/s) and height above the ground (m) at tape instant `t`. */
export function motionAt(t) {
  if (t < 2.5) return { speed: 8 + 4 * t, agl: 150 - 12 * t };
  if (t < 4.5) return { speed: 0, agl: 120 };
  if (t < 7.0) return { speed: 0, agl: 120 + ((t - 4.5) / 2.5) * 480 };
  return { speed: 15, agl: 600 + ((t - 7.0) / 3.0) * 200 };
}
