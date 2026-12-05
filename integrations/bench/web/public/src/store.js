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

const REQUIRED_SERIES = ['tape_s', 'wall_s', 'frame_s', 'holes_fraction', 'download_delay_s'];
export const DETECTORS = ['hole_missing', 'hole_coarse', 'hole_texture_late', 'flicker', 'texture_change', 'vertex_change'];

/** Check a `timeline.json` against its schema; throws a readable error. Returns it. */
export function validateTimeline(t) {
  const fail = (m) => { throw new Error(`timeline.json: ${m}`); };
  if (!t || t.schema !== 1) fail('schema must be 1');
  if (typeof t.valid !== 'boolean' || !Array.isArray(t.reasons)) fail('valid and reasons are required');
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
 * Whether two runs may be set against each other: same scenario digest, same
 * GPU and driver (specification, section 6), same picture size for a diff.
 * Returns `{ ok: true }` or `{ ok: false, reason }`.
 */
export function comparable(a, b) {
  const sa = a.scenario;
  const sb = b.scenario;
  if (sa.name !== sb.name || sa.digest !== sb.digest) {
    return { ok: false, reason: 'the two runs fly different scenarios: their flights do not compare' };
  }
  if (a.host.gpu !== b.host.gpu || a.host.driver !== b.host.driver) {
    return {
      ok: false,
      reason: `different GPU class: "${a.host.gpu}" (${a.host.driver}) against "${b.host.gpu}" (${b.host.driver}); runs compare only on the same GPU class`,
    };
  }
  const [wa, ha] = a.render.viewport;
  const [wb, hb] = b.render.viewport;
  if (wa !== wb || ha !== hb) return { ok: false, reason: `different picture sizes: ${wa}x${ha} against ${wb}x${hb}` };
  return { ok: true };
}
