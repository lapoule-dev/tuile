// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

// Reading the store, over HTTP, through two things only:
//
//   GET <base>/_list?prefix=<key prefix>   { prefix, prefixes: [...], objects: [{ key, size }] }
//   GET|HEAD <base>/<key>                  the object, with byte ranges
//
// The listing is by prefix with `/` as the delimiter, as the specification says
// (there is no index file). The local development server and the edge worker
// answer both. A run is one file, `session.mcap`, read by ranges: its
// manifest, its summary, its pictures and its topics are all in it.

import { browserFetch, type FetchLike } from './fetch.ts';
import { sessionFinished } from './finished.ts';
import { readManifest, type Manifest } from './manifest.ts';
import { RangeReadable } from './range.ts';
import { openSession, readTimeline, type Session, type Timeline } from './session.ts';
import { readSummary } from './summary.ts';

export { DETECTORS } from './anomalies.ts';
export type { Manifest } from './manifest.ts';
export { validateTimeline } from './session.ts';

/** The one file of a run. */
export const SESSION_FILE = 'session.mcap';

interface Listing {
  prefixes: string[];
}

/** Directories one level under a prefix. */
export async function listChildren(base: string, prefix: string, fetchFn: FetchLike = browserFetch): Promise<string[]> {
  const res = await fetchFn(`${base}/_list?prefix=${encodeURIComponent(prefix)}`);
  if (!res.ok) throw new Error(`listing ${prefix} failed: ${res.status}`);
  const body = (await res.json()) as Listing;
  return body.prefixes.map((p) => p.slice(prefix.length).replace(/\/$/, ''));
}

/** Whether a run is finished (finished.ts): two ranged reads of its `session.mcap`, never the whole file. */
export async function runFinished(base: string, key: string, fetchFn: FetchLike = browserFetch): Promise<boolean> {
  try {
    return await sessionFinished(new RangeReadable(`${base}/${key}/${SESSION_FILE}`, fetchFn));
  } catch {
    return false;
  }
}

/**
 * Finished runs of a scenario digest, by version: `{ [version]: [runId...] }`,
 * runs sorted (run ids sort by start).
 */
export async function listRuns(base: string, scenario: string, digest: string, fetchFn: FetchLike = browserFetch): Promise<Record<string, string[]>> {
  const root = `runs/${scenario}/${digest}/`;
  const out: Record<string, string[]> = {};
  for (const version of await listChildren(base, root, fetchFn)) {
    const runs: string[] = [];
    for (const run of await listChildren(base, `${root}${version}/`, fetchFn)) {
      if (await runFinished(base, `${root}${version}/${run}`, fetchFn)) runs.push(run);
    }
    if (runs.length) out[version] = runs.sort();
  }
  return out;
}

/** Scenario → digests. */
export async function listScenarios(base: string, fetchFn: FetchLike = browserFetch): Promise<Record<string, string[]>> {
  const out: Record<string, string[]> = {};
  for (const scenario of await listChildren(base, 'runs/', fetchFn)) {
    out[scenario] = await listChildren(base, `runs/${scenario}/`, fetchFn);
  }
  return out;
}

export interface Run {
  key: string;
  session: Session;
  manifest: Manifest;
  summary: unknown;
  timeline: Timeline;
}

async function openRun(base: string, key: string, fetchFn: FetchLike): Promise<{ session: Session; manifest: Manifest; summary: unknown }> {
  let session: Session;
  try {
    session = await openSession(`${base}/${key}/${SESSION_FILE}`, fetchFn);
  } catch (e) {
    throw new Error(`${key}: ${(e as Error).message}`);
  }
  const manifest = await readManifest(session.reader);
  if (!manifest) throw new Error(`${key}: its session.mcap has no manifest: the run is unfinished`);
  return { session, manifest, summary: await readSummary(session.reader) };
}

/** Load a run from its session.mcap: manifest, summary, timeline. `key` is `runs/<scenario>/<digest>/<version>/<run>`. */
export async function loadRun(base: string, key: string, fetchFn: FetchLike = browserFetch): Promise<Run> {
  const { session, manifest, summary } = await openRun(base, key, fetchFn);
  let timeline: Timeline;
  try {
    timeline = await readTimeline(session, manifest, summary);
  } catch (e) {
    throw new Error(`${key}: ${(e as Error).message}`);
  }
  return { key, session, manifest, summary, timeline };
}

export interface RunMeta {
  id: string;
  valid: boolean;
  reasons: string[];
  summary: unknown;
  host: { gpu?: string; driver?: string };
}

/**
 * What the repetitions view needs of a run, without its pictures or its
 * topics: `{ id, valid, reasons, summary, host }`. A run whose manifest
 * cannot be read is an error, not a silent omission.
 */
export async function loadRunMeta(base: string, key: string, fetchFn: FetchLike = browserFetch): Promise<RunMeta> {
  const { manifest: m, summary } = await openRun(base, key, fetchFn);
  return {
    id: m.run?.id ?? key.split('/').at(-1) ?? key,
    valid: m.validity?.valid === true,
    reasons: m.validity?.reasons ?? [],
    summary,
    host: m.host,
  };
}

export interface Verdict {
  ok: boolean;
  reason?: string;
  warnings: string[];
}

/** The fields of a manifest `comparable` reads. */
export type Comparable = Pick<Manifest, 'scenario' | 'host' | 'render'>;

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
export function comparable(a: Comparable, b: Comparable): Verdict {
  const sa = a.scenario;
  const sb = b.scenario;
  if (sa.name !== sb.name || sa.digest !== sb.digest) {
    return { ok: false, reason: 'the two runs fly different scenarios: their flights do not compare', warnings: [] };
  }
  const [wa, ha] = a.render.viewport;
  const [wb, hb] = b.render.viewport;
  if (wa !== wb || ha !== hb) return { ok: false, reason: `different picture sizes: ${wa}x${ha} against ${wb}x${hb}`, warnings: [] };
  const warnings: string[] = [];
  if (a.host.gpu !== b.host.gpu || a.host.driver !== b.host.driver) {
    warnings.push(
      `DIFFERENT GPU CLASS: "${a.host.gpu}" (${a.host.driver}) against "${b.host.gpu}" (${b.host.driver}). The difference picture mixes hardware with engine changes, and the anomaly figures of the two runs are not comparable.`,
    );
  }
  return { ok: true, warnings };
}
