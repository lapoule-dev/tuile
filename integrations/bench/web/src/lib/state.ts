// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

// The address bar carries the selection and the instant, so a comparison is a
// link. Pure: no DOM here.
//
//   ?s=<scenario>&d=<scenario digest>&b=<version>/<run>&n=<version>/<run>&t=<tape s>&g=<gain>
//    &p=<pictures' share of the width, 0.3 to 0.85>&a=<before|diff|next: one picture alone>&z=<zoom>&x=<centre x>&y=<centre y> (source pixels)

/** The arrangements of the pictures: the stack (the default, not written in the link), or one picture alone. */
export const ARRANGEMENTS = ['before', 'diff', 'next'] as const;
export type Alone = (typeof ARRANGEMENTS)[number];

export interface Selection {
  scenario?: string;
  digest?: string;
  before?: string;
  next?: string;
  t?: number;
  gain?: number;
  split?: number;
  z?: number;
  x?: number;
  y?: number;
  /** One picture alone; the stack (the default) is never written. */
  arrangement?: Alone | 'stack';
}

const NAME = /^[A-Za-z0-9._-]+$/;

function runRef(v: string | null): string | undefined {
  if (typeof v !== 'string') return undefined;
  const parts = v.split('/');
  return parts.length === 2 && parts.every((p) => NAME.test(p)) ? v : undefined;
}

const isAlone = (v: unknown): v is Alone => (ARRANGEMENTS as readonly unknown[]).includes(v);

/** Selection from a query string. Anything malformed is dropped, never trusted. */
export function parseSelection(search: string): Selection {
  const q = new URLSearchParams(search);
  const name = (k: string) => {
    const v = q.get(k);
    return v !== null && NAME.test(v) ? v : undefined;
  };
  const num = (k: string) => {
    const v = q.get(k);
    const x = v === null || v === '' ? NaN : Number(v);
    return Number.isFinite(x) ? x : undefined;
  };
  const a = q.get('a');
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
    arrangement: isAlone(a) ? a : undefined,
  };
}

/** Query string of a selection, without the leading `?`. */
export function formatSelection(sel: Selection): string {
  const q = new URLSearchParams();
  if (sel.scenario) q.set('s', sel.scenario);
  if (sel.digest) q.set('d', sel.digest);
  if (sel.before) q.set('b', sel.before);
  if (sel.next) q.set('n', sel.next);
  if (sel.t !== undefined && Number.isFinite(sel.t)) q.set('t', sel.t.toFixed(4));
  if (sel.gain !== undefined && Number.isFinite(sel.gain)) q.set('g', String(sel.gain));
  if (sel.split !== undefined && Number.isFinite(sel.split)) q.set('p', sel.split.toFixed(3));
  if (isAlone(sel.arrangement)) q.set('a', sel.arrangement);
  for (const k of ['z', 'x', 'y'] as const) {
    const v = sel[k];
    if (v !== undefined && Number.isFinite(v)) q.set(k, String(Math.round(v * 1000) / 1000));
  }
  return q.toString().replace(/%2F/g, '/');
}
