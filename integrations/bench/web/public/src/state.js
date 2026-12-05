// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

// The address bar carries the selection and the instant, so a comparison is a
// link. Pure: no DOM here.
//
//   ?s=<scenario>&d=<scenario digest>&b=<version>/<run>&n=<version>/<run>&t=<tape s>&g=<gain>

/** @typedef {{scenario?: string, digest?: string, before?: string, next?: string, t?: number, gain?: number}} Selection */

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
  return q.toString().replace(/%2F/g, '/');
}
