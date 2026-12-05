// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

// The shared view of the three pictures: one zoom and one pan for all of them.
// A view is { fit: true } (the whole picture, as large as the pane allows) or
// { fit: false, cx, cy, scale }: the source pixel at the centre of the pane
// and the screen pixels per source pixel. Pure: no DOM, no GL.

export const MAX_SCALE = 64;

/** Screen pixels per source pixel that make the whole picture just fit the pane. */
export function fitScale(pane, src) {
  return Math.min(pane.w / src.w, pane.h / src.h);
}

/** The view with its numbers filled in. */
export function resolve(view, pane, src) {
  if (view.fit) return { cx: src.w / 2, cy: src.h / 2, scale: fitScale(pane, src) };
  return { cx: view.cx, cy: view.cy, scale: view.scale };
}

/** The source position (fractional pixels, origin top left) under a pane position. */
export function paneToSource(view, pane, src, px, py) {
  const v = resolve(view, pane, src);
  return [v.cx + (px - pane.w / 2) / v.scale, v.cy + (py - pane.h / 2) / v.scale];
}

/** Keep the picture from being lost: its centre stays inside the picture. */
function clampCentre(v, src) {
  return { ...v, cx: Math.min(Math.max(v.cx, 0), src.w), cy: Math.min(Math.max(v.cy, 0), src.h) };
}

/**
 * Zoom by `factor` about the pane position (px, py): the source point under it
 * stays under it. At or below the fit scale the view is the whole picture
 * again; the scale never passes MAX_SCALE.
 */
export function zoomAt(view, pane, src, px, py, factor) {
  const v = resolve(view, pane, src);
  const fit = fitScale(pane, src);
  const scale = Math.min(MAX_SCALE, v.scale * factor);
  if (scale <= fit * (1 + 1e-9)) return { fit: true };
  const [sx, sy] = paneToSource(view, pane, src, px, py);
  return clampCentre({ fit: false, cx: sx - (px - pane.w / 2) / scale, cy: sy - (py - pane.h / 2) / scale, scale }, src);
}

/** Move the picture by a drag of (dx, dy) screen pixels. */
export function panBy(view, pane, src, dx, dy) {
  if (view.fit) return view;
  return clampCentre({ ...view, cx: view.cx - dx / view.scale, cy: view.cy - dy / view.scale }, src);
}

/** The source pixel (integer indices) at a source position, or null outside the picture. */
export function sourcePixel(sx, sy, src) {
  const ix = Math.floor(sx);
  const iy = Math.floor(sy);
  return ix >= 0 && iy >= 0 && ix < src.w && iy < src.h ? [ix, iy] : null;
}

/** The zoom readout: "fit 0.58x" for the whole picture, "2.40x" otherwise ("1:1" at one source pixel per screen pixel). */
export function zoomLabel(view, pane, src, dpr = 1) {
  const v = resolve(view, pane, src);
  const perDevice = v.scale * dpr;
  const text = Math.abs(perDevice - 1) < 1e-6 ? '1:1' : `${perDevice < 10 ? perDevice.toFixed(2) : perDevice.toFixed(1)}×`;
  return view.fit ? `fit ${text}` : text;
}

/** The view as URL numbers and back. */
export function viewToQuery(view) {
  return view.fit ? {} : { z: view.scale, x: view.cx, y: view.cy };
}
export function viewFromQuery(q) {
  return [q.z, q.x, q.y].every((n) => Number.isFinite(n)) && q.z > 0 && q.z <= MAX_SCALE
    ? { fit: false, scale: q.z, cx: q.x, cy: q.y }
    : { fit: true };
}
