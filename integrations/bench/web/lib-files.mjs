// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

// File serving with byte ranges and prefix listing over a directory, using
// node's own modules only. Used by the development server and the sample
// generator.

import { createReadStream } from 'node:fs';
import { readdir, stat } from 'node:fs/promises';
import { extname, join, normalize, sep } from 'node:path';

const TYPES = {
  '.html': 'text/html; charset=utf-8',
  '.js': 'text/javascript; charset=utf-8',
  '.mjs': 'text/javascript; charset=utf-8',
  '.css': 'text/css; charset=utf-8',
  '.json': 'application/json',
  '.mp4': 'video/mp4',
  '.toml': 'text/plain; charset=utf-8',
};

/** Resolve `rel` under `root`, or null when it escapes it. */
export function resolveUnder(root, rel) {
  const full = normalize(join(root, rel));
  return full === root || full.startsWith(root + sep) ? full : null;
}

/** Parse a single-range `Range` header against a size: {start, end} inclusive, null (none), or 'bad'. */
export function parseRange(header, size) {
  if (!header) return null;
  const m = /^bytes=(\d*)-(\d*)$/.exec(header.trim());
  if (!m || (m[1] === '' && m[2] === '')) return 'bad';
  let start;
  let end;
  if (m[1] === '') {
    const n = Number(m[2]);
    start = Math.max(0, size - n);
    end = size - 1;
  } else {
    start = Number(m[1]);
    end = m[2] === '' ? size - 1 : Math.min(Number(m[2]), size - 1);
  }
  return start > end || start >= size ? 'bad' : { start, end };
}

/** Serve one file, honouring a byte range. */
export async function serveFile(req, res, full) {
  let info;
  try {
    info = await stat(full);
  } catch {
    res.writeHead(404).end('not found');
    return;
  }
  if (!info.isFile()) {
    res.writeHead(404).end('not found');
    return;
  }
  const headers = {
    'content-type': TYPES[extname(full)] ?? 'application/octet-stream',
    'accept-ranges': 'bytes',
    'cache-control': 'no-store',
  };
  const range = parseRange(req.headers.range, info.size);
  if (range === 'bad') {
    res.writeHead(416, { 'content-range': `bytes */${info.size}` }).end();
    return;
  }
  if (range) {
    res.writeHead(206, {
      ...headers,
      'content-range': `bytes ${range.start}-${range.end}/${info.size}`,
      'content-length': range.end - range.start + 1,
    });
    if (req.method === 'HEAD') return void res.end();
    createReadStream(full, { start: range.start, end: range.end }).pipe(res);
    return;
  }
  res.writeHead(200, { ...headers, 'content-length': info.size });
  if (req.method === 'HEAD') return void res.end();
  createReadStream(full).pipe(res);
}

/**
 * List by prefix with `/` as the delimiter, as an object store does. The
 * prefix is a directory key ending in `/` (or empty). Answers
 * `{ prefix, prefixes: [...], objects: [{ key, size }] }`.
 */
export async function listPrefix(root, prefix) {
  const dir = resolveUnder(root, prefix);
  if (dir === null) return null;
  let entries;
  try {
    entries = await readdir(dir, { withFileTypes: true });
  } catch {
    return { prefix, prefixes: [], objects: [] };
  }
  const prefixes = [];
  const objects = [];
  for (const e of entries.sort((a, b) => (a.name < b.name ? -1 : 1))) {
    if (e.isDirectory()) prefixes.push(`${prefix}${e.name}/`);
    else if (e.isFile()) objects.push({ key: `${prefix}${e.name}`, size: (await stat(join(dir, e.name))).size });
  }
  return { prefix, prefixes, objects };
}
