// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

// The shared view of the three pictures: one zoom and one pan for all of them.
// A view is { fit: true } (the whole picture, as large as the pane allows) or
// { fit: false, cx, cy, scale }: the source pixel at the centre of the pane
// and the screen pixels per source pixel. Pure: no DOM, no GL.

export const MAX_SCALE = 64;

export type View = { fit: true } | { fit: false; cx: number; cy: number; scale: number };
export interface Size {
  w: number;
  h: number;
}
export interface Resolved {
  cx: number;
  cy: number;
  scale: number;
}

/** Screen pixels per source pixel that make the whole picture just fit the pane. */
export function fitScale(pane: Size, src: Size): number {
  return Math.min(pane.w / src.w, pane.h / src.h);
}

/** The view with its numbers filled in. */
export function resolve(view: View, pane: Size, src: Size): Resolved {
  if (view.fit) return { cx: src.w / 2, cy: src.h / 2, scale: fitScale(pane, src) };
  return { cx: view.cx, cy: view.cy, scale: view.scale };
}

/** The source position (fractional pixels, origin top left) under a pane position. */
export function paneToSource(view: View, pane: Size, src: Size, px: number, py: number): [number, number] {
  const v = resolve(view, pane, src);
  return [v.cx + (px - pane.w / 2) / v.scale, v.cy + (py - pane.h / 2) / v.scale];
}

/** Keep the picture from being lost: its centre stays inside the picture. */
function clampCentre(v: Resolved, src: Size): View {
  return { fit: false, scale: v.scale, cx: Math.min(Math.max(v.cx, 0), src.w), cy: Math.min(Math.max(v.cy, 0), src.h) };
}

/**
 * Zoom by `factor` about the pane position (px, py): the source point under it
 * stays under it. At or below the fit scale the view is the whole picture
 * again; the scale never passes MAX_SCALE.
 */
export function zoomAt(view: View, pane: Size, src: Size, px: number, py: number, factor: number): View {
  const v = resolve(view, pane, src);
  const fit = fitScale(pane, src);
  const scale = Math.min(MAX_SCALE, v.scale * factor);
  if (scale <= fit * (1 + 1e-9)) return { fit: true };
  const [sx, sy] = paneToSource(view, pane, src, px, py);
  return clampCentre({ cx: sx - (px - pane.w / 2) / scale, cy: sy - (py - pane.h / 2) / scale, scale }, src);
}

/** Move the picture by a drag of (dx, dy) screen pixels. */
export function panBy(view: View, _pane: Size, src: Size, dx: number, dy: number): View {
  if (view.fit) return view;
  return clampCentre({ scale: view.scale, cx: view.cx - dx / view.scale, cy: view.cy - dy / view.scale }, src);
}

/** The source pixel (integer indices) at a source position, or null outside the picture. */
export function sourcePixel(sx: number, sy: number, src: Size): [number, number] | null {
  const ix = Math.floor(sx);
  const iy = Math.floor(sy);
  return ix >= 0 && iy >= 0 && ix < src.w && iy < src.h ? [ix, iy] : null;
}

/** The zoom readout: "fit 0.58x" for the whole picture, "2.40x" otherwise ("1:1" at one source pixel per screen pixel). */
export function zoomLabel(view: View, pane: Size, src: Size, dpr = 1): string {
  const v = resolve(view, pane, src);
  const perDevice = v.scale * dpr;
  const text = Math.abs(perDevice - 1) < 1e-6 ? '1:1' : `${perDevice < 10 ? perDevice.toFixed(2) : perDevice.toFixed(1)}×`;
  return view.fit ? `fit ${text}` : text;
}

export interface ViewQuery {
  z?: number;
  x?: number;
  y?: number;
}

/** The view as URL numbers and back. */
export function viewToQuery(view: View): ViewQuery {
  return view.fit ? {} : { z: view.scale, x: view.cx, y: view.cy };
}
export function viewFromQuery(q: ViewQuery): View {
  const { z, x, y } = q;
  return typeof z === 'number' && typeof x === 'number' && typeof y === 'number' && [z, x, y].every((n) => Number.isFinite(n)) && z > 0 && z <= MAX_SCALE
    ? { fit: false, scale: z, cx: x, cy: y }
    : { fit: true };
}
