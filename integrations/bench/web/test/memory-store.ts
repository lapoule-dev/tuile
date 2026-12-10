// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

// A store in memory, answering the page's two requests as the development
// server and the worker do (`_list` by prefix, objects with byte ranges), and
// counting what it served. No network.

import type { FetchLike, RequestLike, ResponseLike } from '../src/lib/fetch.ts';

export interface Served {
  requests: number;
  /** Requests without a Range header for an object: whole downloads. */
  whole: number;
  bytes: number;
  ranges: string[];
}

export interface MemoryStore {
  fetch: FetchLike;
  served: Served;
}

function response(status: number, body: Uint8Array | string | object, headers: Record<string, string> = {}): ResponseLike {
  const lower = Object.fromEntries(Object.entries(headers).map(([k, v]) => [k.toLowerCase(), v]));
  return {
    ok: status >= 200 && status < 300,
    status,
    headers: { get: (h: string) => lower[h.toLowerCase()] ?? null },
    json: async () => (typeof body === 'object' && !(body instanceof Uint8Array) ? body : JSON.parse(String(body))),
    arrayBuffer: async () => {
      const b = body instanceof Uint8Array ? body : new TextEncoder().encode(typeof body === 'string' ? body : JSON.stringify(body));
      return b.buffer.slice(b.byteOffset, b.byteOffset + b.byteLength) as ArrayBuffer;
    },
    body: { cancel: async () => {} },
  };
}

/** A store over `files` (key → bytes) at base `/store`. With `ignoreRanges`, objects always come whole (200), as a server that does not honour Range. */
export function memoryStore(files: Record<string, Uint8Array>, { ignoreRanges = false } = {}): MemoryStore {
  const served: Served = { requests: 0, whole: 0, bytes: 0, ranges: [] };
  const fetch: FetchLike = async (url: string, init: RequestLike = {}) => {
    served.requests += 1;
    const u = new URL(url, 'http://x');
    if (u.pathname === '/store/_list') {
      const prefix = u.searchParams.get('prefix') ?? '';
      const prefixes = new Set<string>();
      const objects: { key: string; size: number }[] = [];
      for (const [k, v] of Object.entries(files)) {
        if (!k.startsWith(prefix)) continue;
        const rest = k.slice(prefix.length);
        if (rest.includes('/')) prefixes.add(`${prefix}${rest.split('/')[0]}/`);
        else objects.push({ key: k, size: v.length });
      }
      return response(200, { prefix, prefixes: [...prefixes].sort(), objects });
    }
    const key = decodeURIComponent(u.pathname.replace(/^\/store\//, ''));
    const bytes = files[key];
    if (!bytes) return response(404, 'not found');
    if (init.method === 'HEAD') return response(200, new Uint8Array(0), { 'content-length': String(bytes.length) });
    const range = init.headers?.range;
    const m = range ? /^bytes=(\d+)-(\d+)$/.exec(range) : null;
    if (!m || ignoreRanges) {
      served.whole += 1;
      served.bytes += bytes.length;
      return response(200, bytes, { 'content-length': String(bytes.length) });
    }
    const start = Number(m[1]);
    const end = Math.min(Number(m[2]), bytes.length - 1);
    served.ranges.push(`${start}-${end}`);
    served.bytes += end - start + 1;
    return response(206, bytes.subarray(start, end + 1), { 'content-range': `bytes ${start}-${end}/${bytes.length}` });
  };
  return { fetch, served };
}
