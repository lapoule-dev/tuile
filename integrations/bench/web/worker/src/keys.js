// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

// Which keys of the bucket the worker serves and lists: the page's files and
// nothing else (no tapes, no aux planes, no corridor archives).

const SEGMENT = /^[A-Za-z0-9._-]+$/;
const RUN_FILES = new Set(['manifest.json', 'summary.json', 'timeline.json', 'frames.mp4']);

const clean = (segs) => segs.every((s) => SEGMENT.test(s) && s !== '.' && s !== '..');

/** A listing prefix: `runs/`, `scenarios/`, or a directory below either, ending in `/`. */
export function validPrefix(prefix) {
  if (typeof prefix !== 'string' || !prefix.endsWith('/') || prefix.length > 512) return false;
  const segs = prefix.slice(0, -1).split('/');
  return (segs[0] === 'runs' || segs[0] === 'scenarios') && clean(segs);
}

/** An object key the worker serves: a run's page files, or a scenario file. */
export function servedKey(key) {
  if (typeof key !== 'string' || key.length > 1024) return false;
  const segs = key.split('/');
  if (!clean(segs)) return false;
  if (segs[0] === 'runs') return segs.length === 6 && RUN_FILES.has(segs[5]);
  if (segs[0] === 'scenarios') return segs.length === 4 && segs[3] === 'scenario.toml';
  return false;
}
