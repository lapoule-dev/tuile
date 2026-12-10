// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

// The edge worker against a local emulation of the platform (miniflare): the
// object store binding, the static-assets binding and the signing-key fetch are
// all local. Nothing here talks to a provider.

import assert from 'node:assert/strict';
import { after, before, test } from 'node:test';
import { fileURLToPath } from 'node:url';
import { Miniflare } from 'miniflare';
import { servedKey, validPrefix } from '../worker/src/keys.js';

const TEAM = 'bench-team.cloudflareaccess.com';
const AUD = 'a'.repeat(64);
const b64u = (buf) => Buffer.from(buf).toString('base64url');

async function makeKey(kid) {
  const pair = await crypto.subtle.generateKey(
    { name: 'RSASSA-PKCS1-v1_5', modulusLength: 2048, publicExponent: new Uint8Array([1, 0, 1]), hash: 'SHA-256' }, true, ['sign', 'verify'],
  );
  const jwk = { ...(await crypto.subtle.exportKey('jwk', pair.publicKey)), kid, alg: 'RS256', use: 'sig' };
  return { jwk, priv: pair.privateKey, kid };
}

async function token(key, over = {}, header = {}) {
  const now = Math.floor(Date.now() / 1000);
  const h = b64u(JSON.stringify({ alg: 'RS256', kid: key.kid, typ: 'JWT', ...header }));
  const p = b64u(JSON.stringify({ iss: `https://${TEAM}`, aud: [AUD], exp: now + 600, nbf: now - 10, ...over }));
  const sig = await crypto.subtle.sign('RSASSA-PKCS1-v1_5', key.priv, new TextEncoder().encode(`${h}.${p}`));
  return `${h}.${p}.${b64u(sig)}`;
}

const RUN = 'runs/scen/dig/v1.0-aaaaaaaaaaaa/20261201T100000Z-r1-abcdef';
const mp4 = Uint8Array.from({ length: 1000 }, (_, i) => i % 251);

let mf;
let good;
let other;
let jwksFetches = 0;

before(async () => {
  good = await makeKey('good');
  other = await makeKey('good'); // another key under the same kid: a forgery
  mf = new Miniflare({
    modules: true,
    modulesRules: [{ type: 'ESModule', include: ['**/*.js'] }],
    modulesRoot: fileURLToPath(new URL('../worker/src', import.meta.url)),
    scriptPath: fileURLToPath(new URL('../worker/src/index.js', import.meta.url)),
    compatibilityDate: '2026-04-01',
    r2Buckets: ['BUCKET'],
    bindings: { ACCESS_TEAM: TEAM, ACCESS_AUD: AUD },
    serviceBindings: { ASSETS: async (req) => new Response(`page ${new URL(req.url).pathname}`) },
    outboundService: async (req) => {
      assert.equal(new URL(req.url).hostname, TEAM, 'the only outbound call is the signing-key fetch');
      jwksFetches += 1;
      return new Response(JSON.stringify({ keys: [good.jwk] }), { headers: { 'content-type': 'application/json' } });
    },
  });
  const bucket = await mf.getR2Bucket('BUCKET');
  await bucket.put(`${RUN}/manifest.json`, '{"schema":1}', { httpMetadata: { contentType: 'application/json' } });
  await bucket.put(`${RUN}/timeline.json`, '{}');
  await bucket.put(`${RUN}/frames.mp4`, mp4, { httpMetadata: { contentType: 'video/mp4' } });
  await bucket.put(`${RUN}/aux.mcap`, 'secret-ish');
  await bucket.put('runs/scen/dig/v2.0-bbbbbbbbbbbb/20261202T100000Z-r1-123456/manifest.json', '{}');
  await bucket.put('corridors/c/d/layer.pmtiles', 'x');
  await bucket.put('scenarios/scen/dig/scenario.toml', 'x');
});
after(async () => { await mf.dispose(); });

async function call(path, { key = good, init = {}, claims, header } = {}) {
  const headers = new Headers(init.headers);
  if (key) headers.set('cf-access-jwt-assertion', await token(key, claims, header));
  return mf.dispatchFetch(`http://bench.test${path}`, { ...init, headers });
}

test('no token is refused 401, on the store and on the page alike', async () => {
  for (const path of ['/store/_list?prefix=runs/', `/store/${RUN}/manifest.json`, '/', '/index.html']) {
    const res = await call(path, { key: null });
    assert.equal(res.status, 401, path);
    await res.arrayBuffer();
  }
});

test('a token that is not valid is refused 403, whatever is wrong with it', async () => {
  const now = Math.floor(Date.now() / 1000);
  const cases = {
    'garbage': { raw: 'not.a.jwt' },
    'forged (another key, same kid)': { key: other },
    'unknown kid': { header: { kid: 'nope' } },
    'wrong audience': { claims: { aud: ['b'.repeat(64)] } },
    'wrong issuer': { claims: { iss: 'https://evil.example' } },
    'expired': { claims: { exp: now - 5 } },
    'not yet valid': { claims: { nbf: now + 3600 } },
    'wrong algorithm': { header: { alg: 'none' } },
  };
  for (const [name, c] of Object.entries(cases)) {
    let res;
    if (c.raw) res = await mf.dispatchFetch('http://bench.test/store/_list?prefix=runs/', { headers: { 'cf-access-jwt-assertion': c.raw } });
    else res = await call('/store/_list?prefix=runs/', c);
    assert.equal(res.status, 403, name);
    await res.arrayBuffer();
  }
});

test('the signing keys are fetched once and cached, from the team domain only', async () => {
  const before = jwksFetches;
  for (let i = 0; i < 3; i += 1) await (await call('/store/_list?prefix=runs/')).arrayBuffer();
  assert.equal(jwksFetches, before);
  assert.ok(jwksFetches >= 1);
});

test('listing by prefix, one level at a time, as the page reads it', async () => {
  let body = await (await call('/store/_list?prefix=runs/')).json();
  assert.deepEqual(body.prefixes, ['runs/scen/']);
  body = await (await call('/store/_list?prefix=runs/scen/dig/')).json();
  assert.deepEqual(body.prefixes, ['runs/scen/dig/v1.0-aaaaaaaaaaaa/', 'runs/scen/dig/v2.0-bbbbbbbbbbbb/']);
  body = await (await call(`/store/_list?prefix=${RUN}/`)).json();
  // Only the page's files are listed: the aux tape is not.
  assert.deepEqual(body.objects.map((o) => o.key).sort(), [`${RUN}/frames.mp4`, `${RUN}/manifest.json`, `${RUN}/timeline.json`]);
  assert.equal(body.objects.find((o) => o.key.endsWith('frames.mp4')).size, 1000);
  assert.deepEqual(body.prefixes, []);
});

test('a listing of anything but a directory under runs/ or scenarios/ is refused', async () => {
  for (const p of ['', 'runs', 'corridors/', 'runs/../', 'runs//x/', 'runs/%2e%2e/', 'runs/a b/']) {
    const res = await call(`/store/_list?prefix=${encodeURIComponent(p)}`);
    assert.equal(res.status, 400, JSON.stringify(p));
    await res.arrayBuffer();
  }
});

test('an object comes whole, with its type and a validator', async () => {
  const res = await call(`/store/${RUN}/frames.mp4`);
  assert.equal(res.status, 200);
  assert.equal(res.headers.get('content-type'), 'video/mp4');
  assert.equal(res.headers.get('accept-ranges'), 'bytes');
  assert.ok(res.headers.get('etag'));
  assert.deepEqual(new Uint8Array(await res.arrayBuffer()), mp4);
});

test('byte ranges: closed, open-ended and suffix answer 206 with the right bytes and Content-Range', async () => {
  const get = async (range) => {
    const res = await call(`/store/${RUN}/frames.mp4`, { init: { headers: { range } } });
    return { res, bytes: new Uint8Array(await res.arrayBuffer()) };
  };
  let r = await get('bytes=0-15');
  assert.equal(r.res.status, 206);
  assert.equal(r.res.headers.get('content-range'), 'bytes 0-15/1000');
  assert.deepEqual(r.bytes, mp4.subarray(0, 16));
  r = await get('bytes=990-');
  assert.equal(r.res.headers.get('content-range'), 'bytes 990-999/1000');
  assert.deepEqual(r.bytes, mp4.subarray(990));
  r = await get('bytes=-10');
  assert.equal(r.res.status, 206);
  assert.equal(r.res.headers.get('content-range'), 'bytes 990-999/1000');
  assert.deepEqual(r.bytes, mp4.subarray(990));
  r = await get('bytes=500-2000');
  assert.equal(r.res.headers.get('content-range'), 'bytes 500-999/1000');
  assert.deepEqual(r.bytes, mp4.subarray(500));
});

test('a range past the end is 416 with the size, and HEAD gives the length without a body', async () => {
  const res = await call(`/store/${RUN}/frames.mp4`, { init: { headers: { range: 'bytes=5000-6000' } } });
  assert.equal(res.status, 416);
  assert.equal(res.headers.get('content-range'), 'bytes */1000');
  await res.arrayBuffer();
  const head = await call(`/store/${RUN}/frames.mp4`, { init: { method: 'HEAD' } });
  assert.equal(head.status, 200);
  assert.equal(head.headers.get('content-length'), '1000');
  assert.equal((await head.arrayBuffer()).byteLength, 0);
});

test('only the page\'s files are served: no tape, no corridor, no traversal, no missing object', async () => {
  for (const path of [`/store/${RUN}/aux.mcap`, '/store/corridors/c/d/layer.pmtiles', `/store/${RUN}/../../x.json`, `/store/${RUN}/nothing.json`, '/store/runs/scen/dig/v9/r9/manifest.json']) {
    const res = await call(path);
    assert.equal(res.status, 404, path);
    await res.arrayBuffer();
  }
});

test('the store is read-only: no write method gets through', async () => {
  for (const method of ['PUT', 'POST', 'DELETE', 'PATCH']) {
    const res = await call(`/store/${RUN}/manifest.json`, { init: { method, body: method === 'DELETE' ? undefined : 'x' } });
    assert.equal(res.status, 405, method);
    await res.arrayBuffer();
  }
  const still = await call(`/store/${RUN}/manifest.json`);
  assert.equal(await still.text(), '{"schema":1}');
});

test('the page is served through the worker, with a valid token', async () => {
  const res = await call('/index.html');
  assert.equal(res.status, 200);
  assert.equal(await res.text(), 'page /index.html');
});

test('a worker with no access configuration refuses everything', async () => {
  const bare = new Miniflare({
    modules: true,
    modulesRules: [{ type: 'ESModule', include: ['**/*.js'] }],
    modulesRoot: fileURLToPath(new URL('../worker/src', import.meta.url)),
    scriptPath: fileURLToPath(new URL('../worker/src/index.js', import.meta.url)),
    compatibilityDate: '2026-04-01',
    r2Buckets: ['BUCKET'],
    serviceBindings: { ASSETS: async () => new Response('page') },
  });
  try {
    const res = await bare.dispatchFetch('http://bench.test/', { headers: { 'cf-access-jwt-assertion': await token(good) } });
    assert.equal(res.status, 500);
    await res.arrayBuffer();
  } finally {
    await bare.dispose();
  }
});

test('key rules: listable prefixes and served keys', () => {
  assert.ok(validPrefix('runs/') && validPrefix('runs/a/b/') && validPrefix('scenarios/s/'));
  assert.ok(!validPrefix('runs') && !validPrefix('') && !validPrefix('runs/../') && !validPrefix('runs/./'));
  assert.ok(servedKey(`${RUN}/manifest.json`) && servedKey('scenarios/s/d/scenario.toml'));
  assert.ok(!servedKey(`${RUN}/session.mcap`) && !servedKey('runs/s/d/v/manifest.json') && !servedKey('corridors/a/b/c'));
});
