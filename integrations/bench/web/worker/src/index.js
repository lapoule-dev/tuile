// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

// The bench's edge worker: serves the comparison page and exposes the object
// store read-only (listing by prefix, objects with byte ranges). It sits behind
// an access policy and verifies the token the policy hands it on EVERY request,
// the page's own files included. No access key is in it: the bucket is a
// binding.
//
//   GET|HEAD /store/_list?prefix=<dir>   { prefix, prefixes, objects: [{ key, size }] }
//   GET|HEAD /store/<key>                the object; Range supported
//   anything else                        the page's static files
//
// Bindings: BUCKET (the object store), ASSETS (the page), vars ACCESS_TEAM
// (`<name>.cloudflareaccess.com`) and ACCESS_AUD (the application's audience tag).

import { signingKeys, tokenKid, verifyAccessToken } from './access.js';
import { servedKey, validPrefix } from './keys.js';
import { parseRange } from './range.js';

const text = (status, body, extra = {}) =>
  new Response(body, { status, headers: { 'content-type': 'text/plain; charset=utf-8', 'cache-control': 'no-store', ...extra } });

async function authorize(request, env, fetchFn) {
  if (!env.ACCESS_TEAM || !env.ACCESS_AUD) return text(500, 'access policy is not configured');
  const token = request.headers.get('cf-access-jwt-assertion');
  if (!token) return text(401, 'an access token is required');
  const now = Math.floor(Date.now() / 1000);
  try {
    const keys = await signingKeys(env.ACCESS_TEAM, tokenKid(token), now, fetchFn);
    await verifyAccessToken(token, { keys, team: env.ACCESS_TEAM, aud: env.ACCESS_AUD, now });
    return null;
  } catch (e) {
    return text(403, `access token refused: ${e.message}`);
  }
}

async function list(url, env) {
  const prefix = url.searchParams.get('prefix') ?? '';
  if (!validPrefix(prefix)) return text(400, 'prefix must be a directory under runs/ or scenarios/');
  const prefixes = [];
  const objects = [];
  let cursor;
  do {
    const page = await env.BUCKET.list({ prefix, delimiter: '/', cursor, limit: 1000 });
    prefixes.push(...page.delimitedPrefixes);
    for (const o of page.objects) if (servedKey(o.key)) objects.push({ key: o.key, size: o.size });
    cursor = page.truncated ? page.cursor : undefined;
  } while (cursor);
  return new Response(JSON.stringify({ prefix, prefixes, objects }), {
    headers: { 'content-type': 'application/json', 'cache-control': 'no-store' },
  });
}

async function object(request, key, env) {
  if (!servedKey(key)) return text(404, 'not found');
  const head = request.method === 'HEAD';
  const meta = await env.BUCKET.head(key);
  if (!meta) return text(404, 'not found');
  const wanted = head ? null : parseRange(request.headers.get('range'), meta.size);
  // The range is checked here, against the size, not left to the store: a
  // store may answer an out-of-range request with the whole object.
  if (wanted === 'bad') return text(416, 'range not satisfiable', { 'content-range': `bytes */${meta.size}` });
  const obj = head ? meta : await env.BUCKET.get(key, wanted ? { range: { offset: wanted.start, length: wanted.end - wanted.start + 1 } } : {});
  if (!obj) return text(404, 'not found');
  const headers = new Headers();
  obj.writeHttpMetadata(headers);
  headers.set('etag', obj.httpEtag);
  headers.set('accept-ranges', 'bytes');
  // A run's directory is written once and never overwritten.
  headers.set('cache-control', 'private, max-age=3600');
  headers.set('x-content-type-options', 'nosniff');
  if (head) {
    headers.set('content-length', String(meta.size));
    return new Response(null, { status: 200, headers });
  }
  if (wanted) headers.set('content-range', `bytes ${wanted.start}-${wanted.end}/${meta.size}`);
  return new Response(obj.body, { status: wanted ? 206 : 200, headers });
}

export async function handle(request, env, fetchFn = fetch) {
  const denied = await authorize(request, env, fetchFn);
  if (denied) return denied;
  if (request.method !== 'GET' && request.method !== 'HEAD') return text(405, 'read-only', { allow: 'GET, HEAD' });
  const url = new URL(request.url);
  if (url.pathname === '/store/_list') return list(url, env);
  if (url.pathname.startsWith('/store/')) {
    let key;
    try {
      key = decodeURIComponent(url.pathname.slice('/store/'.length));
    } catch {
      return text(400, 'bad key');
    }
    return object(request, key, env);
  }
  return env.ASSETS.fetch(request);
}

export default {
  fetch: (request, env) => handle(request, env),
};
