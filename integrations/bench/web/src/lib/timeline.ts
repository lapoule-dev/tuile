// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

// The anomaly strips: one per detector, in the owner's order, drawn along tape
// time for each run that has been checked.

import { episodeStarts, flaggedFrames, stallThreshold } from './align.ts';
import type { Checked } from './anomalies.ts';
import type { Timeline } from './session.ts';
import type { Range } from './tracks.ts';

/** A wait above this many seconds counts as an anomaly episode when jumping (a page choice, not the checker's). */
export const DELAY_FLAG_S = 0.25;

export interface Strip {
  id: string;
  label: string;
  unit: string;
  values: (c: Checked) => number[];
  flagAbove: number;
  scale: 'pct' | 'sec';
}

/** The five strips, in the owner's order. `values(checked)` is the per-frame series; a frame is flagged when it is above `flagAbove`. */
export const STRIPS: Strip[] = [
  { id: 'holes', label: 'Holes', unit: 'of the screen', values: (c) => c.holes_fraction, flagAbove: 0, scale: 'pct' },
  { id: 'download_delay', label: 'Download delay', unit: 's', values: (c) => c.download_delay_s, flagAbove: DELAY_FLAG_S, scale: 'sec' },
  { id: 'flicker', label: 'Flicker', unit: 'of the screen', values: (c) => c.detectors.flicker?.fraction ?? [], flagAbove: 0, scale: 'pct' },
  { id: 'texture_change', label: 'Textures change', unit: 'of the screen', values: (c) => c.detectors.texture_change?.fraction ?? [], flagAbove: 0, scale: 'pct' },
  { id: 'vertex_change', label: 'Vertices change', unit: 'of the screen', values: (c) => c.detectors.vertex_change?.fraction ?? [], flagAbove: 0, scale: 'pct' },
];

/** The strips of a run, in the order of its `detector_order`; ids the page does not know are ignored; none when the run has not been checked. */
export function orderedStrips(tl: Timeline): Strip[] {
  if (!tl.checked) return [];
  return tl.detector_order.map((id) => STRIPS.find((s) => s.id === id)).filter((s): s is Strip => s !== undefined);
}

/** Episode starts of a run, each strip's own (for "next anomaly"), ascending; none when the run has not been checked. */
export function anomalyStarts(tl: Timeline): number[] {
  const c = tl.checked;
  if (!c) return [];
  return STRIPS.flatMap((s) => episodeStarts(tl.tape_s, flaggedFrames([{ values: s.values(c), above: s.flagAbove }]))).sort((a, b) => a - b);
}

/** The largest value of a strip over the given runs: both sides share one scale so they compare. */
export function sharedMax(strip: Strip, timelines: Timeline[]): number {
  let m = 0;
  for (const tl of timelines) {
    if (!tl.checked) continue;
    for (const v of strip.values(tl.checked)) if (v > m) m = v;
  }
  return m;
}

/** Text of a strip's value at a frame of a checked run. */
export function describe(strip: Strip, c: Checked, i: number): string {
  const v = strip.values(c)[i];
  if (strip.scale === 'sec') return `${v.toFixed(2)} s`;
  return `${(v * 100).toFixed(v < 0.1 ? 2 : 1)} %`;
}

const css = (name: string) => getComputedStyle(document.documentElement).getPropertyValue(name).trim();

function sized(canvas: HTMLCanvasElement): { ctx: CanvasRenderingContext2D; w: number; h: number; dpr: number } {
  const dpr = window.devicePixelRatio || 1;
  const w = Math.max(1, Math.round(canvas.clientWidth * dpr));
  const h = Math.max(1, Math.round(canvas.clientHeight * dpr));
  canvas.width = w;
  canvas.height = h;
  const ctx = canvas.getContext('2d');
  if (!ctx) throw new Error('this browser gives no 2D canvas');
  return { ctx, w, h, dpr };
}

/**
 * Draw one strip of a checked run. Each frame covers [tape_s, tape_s +
 * frame_s); a pixel column takes the largest value of the frames it covers,
 * so a short anomaly stays one column wide at least. A non-zero value is
 * never fainter than 35 %.
 */
export function drawStrip(canvas: HTMLCanvasElement, tl: Timeline, c: Checked, strip: Strip, max: number, tMax: number, invalid: boolean): void {
  const { ctx, w, h, dpr } = sized(canvas);
  ctx.fillStyle = css('--strip-bg');
  ctx.fillRect(0, 0, w, h);
  const cols = new Float32Array(w);
  const vals = strip.values(c);
  for (let i = 0; i < tl.frames; i += 1) {
    const v = vals[i];
    if (!(v > strip.flagAbove)) continue;
    const x0 = Math.floor((tl.tape_s[i] / tMax) * w);
    const x1 = Math.max(x0 + 1, Math.ceil(((tl.tape_s[i] + tl.frame_s[i]) / tMax) * w));
    for (let x = Math.max(0, x0); x < Math.min(w, x1); x += 1) if (v > cols[x]) cols[x] = v;
  }
  const accent = css('--accent');
  for (let x = 0; x < w; x += 1) {
    if (cols[x] <= 0) continue;
    const k = max > 0 ? Math.sqrt(Math.min(1, cols[x] / max)) : 1;
    ctx.globalAlpha = 0.35 + 0.65 * k;
    ctx.fillStyle = accent;
    ctx.fillRect(x, 0, 1, h);
  }
  ctx.globalAlpha = 1;
  // Where the run drew nothing (a stall, or the end of the run): a thin grey bar at the strip's foot.
  ctx.fillStyle = css('--no-frame');
  const stall = stallThreshold(tl.frame_s);
  for (let i = 0; i + 1 < tl.frames; i += 1) {
    const gap = tl.tape_s[i + 1] - tl.tape_s[i];
    if (gap > stall) {
      const x0 = Math.floor(((tl.tape_s[i] + stall) / tMax) * w);
      const x1 = Math.ceil((tl.tape_s[i + 1] / tMax) * w);
      ctx.fillRect(x0, h - 2 * dpr, Math.max(1, x1 - x0), 2 * dpr);
    }
  }
  drawBoundaries(ctx, tl, tMax, w, h);
  if (invalid) {
    ctx.strokeStyle = css('--invalid');
    ctx.lineWidth = 1;
    ctx.globalAlpha = 0.5;
    for (let x = -h; x < w; x += 8 * dpr) {
      ctx.beginPath();
      ctx.moveTo(x, h);
      ctx.lineTo(x + h, 0);
      ctx.stroke();
    }
    ctx.globalAlpha = 1;
  }
}

// ---- segments and tracks ------------------------------------------------------

/** Segment boundaries as thin vertical lines across a canvas that already holds a strip or a track. */
export function drawBoundaries(ctx: CanvasRenderingContext2D, tl: Timeline, tMax: number, w: number, h: number): void {
  if (!tl.segments) return;
  ctx.fillStyle = css('--segment-line');
  for (const s of tl.segments) {
    const x = Math.round((s.start_s / tMax) * w);
    if (x > 0) ctx.fillRect(x, 0, 1, h);
  }
}

/** The row naming each segment's kind above the strips; a name that does not fit its segment is left out. */
export function drawSegmentBar(canvas: HTMLCanvasElement, tl: Timeline, tMax: number): void {
  const { ctx, w, h, dpr } = sized(canvas);
  ctx.clearRect(0, 0, w, h);
  if (!tl.segments) return;
  ctx.font = `${10 * dpr}px system-ui, sans-serif`;
  ctx.textBaseline = 'middle';
  tl.segments.forEach((s, i) => {
    const x0 = Math.round((s.start_s / tMax) * w);
    const x1 = Math.round((s.end_s / tMax) * w);
    ctx.fillStyle = css(i % 2 ? '--segment-a' : '--segment-b');
    ctx.fillRect(x0, 0, Math.max(1, x1 - x0), h);
    ctx.fillStyle = css('--segment-line');
    ctx.fillRect(x0, 0, 1, h);
    if (ctx.measureText(s.kind).width + 6 * dpr <= x1 - x0) {
      ctx.fillStyle = css('--muted');
      ctx.fillText(s.kind, x0 + 4 * dpr, h / 2);
    }
  });
}

/** A per-frame track as a filled line between its own minimum and maximum, over the tape axis. */
export function drawTrack(canvas: HTMLCanvasElement, tl: Timeline, values: number[], range: Range | null, tMax: number): void {
  const { ctx, w, h, dpr } = sized(canvas);
  ctx.fillStyle = css('--strip-bg');
  ctx.fillRect(0, 0, w, h);
  if (!range) return;
  const span = range.max - range.min || 1;
  const pad = 2 * dpr;
  const y = (v: number) => h - pad - ((v - range.min) / span) * (h - 2 * pad);
  ctx.beginPath();
  ctx.moveTo((tl.tape_s[0] / tMax) * w, h);
  for (let i = 0; i < tl.frames; i += 1) ctx.lineTo((tl.tape_s[i] / tMax) * w, y(values[i]));
  ctx.lineTo(((tl.tape_s[tl.frames - 1] + tl.frame_s[tl.frames - 1]) / tMax) * w, h);
  ctx.closePath();
  ctx.fillStyle = css('--track');
  ctx.globalAlpha = 0.35;
  ctx.fill();
  ctx.globalAlpha = 1;
  ctx.strokeStyle = css('--track');
  ctx.lineWidth = dpr;
  ctx.beginPath();
  for (let i = 0; i < tl.frames; i += 1) {
    const x = (tl.tape_s[i] / tMax) * w;
    if (i) ctx.lineTo(x, y(values[i]));
    else ctx.moveTo(x, y(values[i]));
  }
  ctx.stroke();
  drawBoundaries(ctx, tl, tMax, w, h);
}
