// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

// Reading the store, over HTTP, through two things only:
//
//   GET <base>/_list?prefix=<key prefix>   { prefix, prefixes: [...], objects: [{ key, size }] }
//   GET <base>/<key>                       the object, with byte ranges
//
// The listing is by prefix with `/` as the delimiter, as the specification says
// (there is no index file). The local development server and the edge worker
// answer both.

import { validateSegments } from './tracks.js';

/** Run directories under a prefix. A directory without a manifest is unfinished and ignored. */
export async function listChildren(base, prefix, fetchFn = fetch) {
  const res = await fetchFn(`${base}/_list?prefix=${encodeURIComponent(prefix)}`);
  if (!res.ok) throw new Error(`listing ${prefix} failed: ${res.status}`);
  const body = await res.json();
  return body.prefixes.map((p) => p.slice(prefix.length).replace(/\/$/, ''));
}

async function getJson(base, key, fetchFn) {
  const res = await fetchFn(`${base}/${key}`);
  if (!res.ok) return { status: res.status, value: null };
  return { status: 200, value: await res.json() };
}

/**
 * Finished runs of a scenario digest, by version: `{ [version]: [runId...] }`,
 * runs sorted (run ids sort by start). A run without `manifest.json` is
 * ignored: it is unfinished.
 */
export async function listRuns(base, scenario, digest, fetchFn = fetch) {
  const root = `runs/${scenario}/${digest}/`;
  const out = {};
  for (const version of await listChildren(base, root, fetchFn)) {
    const runs = [];
    for (const run of await listChildren(base, `${root}${version}/`, fetchFn)) {
      const res = await fetchFn(`${base}/${root}${version}/${run}/manifest.json`, { method: 'HEAD' });
      if (res.ok) runs.push(run);
    }
    if (runs.length) out[version] = runs.sort();
  }
  return out;
}

/** Scenario → digests. */
export async function listScenarios(base, fetchFn = fetch) {
  const out = {};
  for (const scenario of await listChildren(base, 'runs/', fetchFn)) {
    out[scenario] = await listChildren(base, `runs/${scenario}/`, fetchFn);
  }
  return out;
}

const REQUIRED_SERIES = ['tape_s', 'wall_s', 'frame_s', 'holes_fraction', 'download_delay_s', 'download_waiting'];
export const DETECTORS = ['hole_missing', 'hole_coarse', 'hole_texture_late', 'flicker', 'texture_change', 'vertex_change'];

/** Check a `timeline.json` against its schema; throws a readable error. Returns it. */
export function validateTimeline(t) {
  const fail = (m) => { throw new Error(`timeline.json: ${m}`); };
  if (!t || t.schema !== 1) fail(`schema ${t && t.schema} is not one this page reads (it reads 1): update the page, or the checker's output`);
  if (typeof t.valid !== 'boolean' || !Array.isArray(t.reasons)) fail('valid and reasons are required');
  if (!Array.isArray(t.detector_order) || !t.detector_order.length) fail('detector_order is required');
  if (!Number.isInteger(t.frames) || t.frames < 1) fail('frames must be a positive integer');
  for (const k of REQUIRED_SERIES) {
    if (!Array.isArray(t[k]) || t[k].length !== t.frames) fail(`${k} must have ${t.frames} entries`);
  }
  for (let i = 1; i < t.frames; i += 1) if (!(t.tape_s[i] >= t.tape_s[i - 1])) fail('tape_s must not decrease');
  for (const d of DETECTORS) {
    const s = t.detectors && t.detectors[d];
    if (!s) fail(`detector ${d} is missing`);
    for (const c of ['pixels', 'fraction', 'magnitude', 'events']) {
      if (!Array.isArray(s[c]) || s[c].length !== t.frames) fail(`${d}.${c} must have ${t.frames} entries`);
    }
  }
  if (t.segments !== undefined) validateSegments(t.segments);
  for (const k of ['ground_speed_mps', 'agl_m']) {
    if (t[k] !== undefined && (!Array.isArray(t[k]) || t[k].length !== t.frames)) fail(`${k} must have ${t.frames} entries`);
  }
  return t;
}

/** Load a run: manifest, summary and timeline. `key` is `runs/<scenario>/<digest>/<version>/<run>`. */
export async function loadRun(base, key, fetchFn = fetch) {
  const manifest = await getJson(base, `${key}/manifest.json`, fetchFn);
  if (!manifest.value) throw new Error(`${key} has no manifest.json: it is unfinished`);
  const timeline = await getJson(base, `${key}/timeline.json`, fetchFn);
  if (!timeline.value) throw new Error(`${key} has no timeline.json (status ${timeline.status})`);
  const summary = await getJson(base, `${key}/summary.json`, fetchFn);
  return {
    key,
    manifest: manifest.value,
    summary: summary.value,
    timeline: validateTimeline(timeline.value),
    videoUrl: `${base}/${key}/frames.mp4`,
  };
}

/**
 * What the repetitions view needs of a run, without its video or its
 * timeline: `{ id, valid, reasons, summary, host }`. A run whose manifest
 * cannot be read is an error, not a silent omission.
 */
export async function loadRunMeta(base, key, fetchFn = fetch) {
  const manifest = await getJson(base, `${key}/manifest.json`, fetchFn);
  if (!manifest.value) throw new Error(`${key} has no manifest.json (status ${manifest.status})`);
  const summary = await getJson(base, `${key}/summary.json`, fetchFn);
  const m = manifest.value;
  return {
    id: m.run?.id ?? key.split('/').at(-1),
    valid: m.validity?.valid === true,
    reasons: m.validity?.reasons ?? [],
    summary: summary.value,
    host: m.host ?? {},
  };
}

/**
 * Whether two runs may be set against each other. Returns
 * `{ ok, reason?, warnings: [] }`:
 *
 * - not ok (nothing to show): different scenario digest (different flights),
 *   different picture size (no difference picture);
 * - ok with a warning: different GPU or driver. The specification (section 6)
 *   says the page refuses; the owner's decision is to show the pair loudly
 *   marked instead, and to keep any comparison of figures off.
 */
export function comparable(a, b) {
  const sa = a.scenario;
  const sb = b.scenario;
  if (sa.name !== sb.name || sa.digest !== sb.digest) {
    return { ok: false, reason: 'the two runs fly different scenarios: their flights do not compare', warnings: [] };
  }
  const [wa, ha] = a.render.viewport;
  const [wb, hb] = b.render.viewport;
  if (wa !== wb || ha !== hb) return { ok: false, reason: `different picture sizes: ${wa}x${ha} against ${wb}x${hb}`, warnings: [] };
  const warnings = [];
  if (a.host.gpu !== b.host.gpu || a.host.driver !== b.host.driver) {
    warnings.push(
      `DIFFERENT GPU CLASS: "${a.host.gpu}" (${a.host.driver}) against "${b.host.gpu}" (${b.host.driver}). The difference picture mixes hardware with engine changes, and the anomaly figures of the two runs are not comparable.`,
    );
  }
  return { ok: true, warnings };
}
