// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

// The address bar carries the selection and the instant, so a comparison is a
// link. Pure: no DOM here.
//
//   ?s=<scenario>&d=<scenario digest>&b=<version>/<run>&n=<version>/<run>&t=<tape s>&g=<gain>
//    &p=<pictures' share of the width, 0.3 to 0.85>&a=<before|diff|next: one picture alone>&z=<zoom>&x=<centre x>&y=<centre y> (source pixels)

/** @typedef {{scenario?: string, digest?: string, before?: string, next?: string, t?: number, gain?: number}} Selection */

/** The arrangements of the pictures: the stack (the default, not written in the link), or one picture alone. */
export const ARRANGEMENTS = ['before', 'diff', 'next'];

const NAME = /^[A-Za-z0-9._-]+$/;

function runRef(v) {
  if (typeof v !== 'string') return undefined;
  const parts = v.split('/');
  return parts.length === 2 && parts.every((p) => NAME.test(p)) ? v : undefined;
}

/** Selection from a query string. Anything malformed is dropped, never trusted. */
export function parseSelection(search) {
  const q = new URLSearchParams(search);
  const name = (k) => {
    const v = q.get(k);
    return v !== null && NAME.test(v) ? v : undefined;
  };
  const num = (k) => {
    const v = q.get(k);
    const x = v === null || v === '' ? NaN : Number(v);
    return Number.isFinite(x) ? x : undefined;
  };
  return {
    scenario: name('s'),
    digest: name('d'),
    before: runRef(q.get('b')),
    next: runRef(q.get('n')),
    t: num('t'),
    gain: num('g'),
    split: num('p'),
    z: num('z'),
    x: num('x'),
    y: num('y'),
    arrangement: ARRANGEMENTS.includes(q.get('a')) ? q.get('a') : undefined,
  };
}

/** Query string of a selection, without the leading `?`. */
export function formatSelection(sel) {
  const q = new URLSearchParams();
  if (sel.scenario) q.set('s', sel.scenario);
  if (sel.digest) q.set('d', sel.digest);
  if (sel.before) q.set('b', sel.before);
  if (sel.next) q.set('n', sel.next);
  if (sel.t !== undefined && Number.isFinite(sel.t)) q.set('t', sel.t.toFixed(4));
  if (sel.gain !== undefined && Number.isFinite(sel.gain)) q.set('g', String(sel.gain));
  if (sel.split !== undefined && Number.isFinite(sel.split)) q.set('p', sel.split.toFixed(3));
  if (ARRANGEMENTS.includes(sel.arrangement)) q.set('a', sel.arrangement);
  for (const k of ['z', 'x', 'y']) if (sel[k] !== undefined && Number.isFinite(sel[k])) q.set(k, String(Math.round(sel[k] * 1000) / 1000));
  return q.toString().replace(/%2F/g, '/');
}
