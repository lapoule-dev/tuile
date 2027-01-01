// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

// One build, two sites, told apart by the name asked for.
//
//   tuile.io        the front page, and nothing else
//   docs.tuile.io   the documentation
//
// The front page is built as `/front`. Every other address asked of tuile.io
// is sent to the documentation: the documentation was served there before, and
// its links keep working.
//
// `/imagery/{z}/{x}/{y}.jpg` is the front page's picture of the Earth: the
// coarse levels are files of the build, the finer ones are passed on from their
// source, so that the page asks nothing of anyone but its own origin.

import { DEEPEST_IMAGERY, SHIPPED_IMAGERY, upstream } from '../src/lib/coarse.mjs';

const FRONT = 'tuile.io';
const DOCS = 'docs.tuile.io';

// What the front page itself is made of.
const OF_THE_FRONT = [/^\/_astro\//, /^\/engine\//];
const IMAGERY = /^\/imagery\/(\d{1,2})\/(\d{1,6})\/(\d{1,6})\.jpg$/;

const KEPT = 'public, max-age=2592000';

/** What to do with a request: serve a file, pass a tile on, or redirect. */
export function route(address) {
  const url = new URL(address);
  const { hostname, pathname } = url;

  if (hostname === `www.${FRONT}`) {
    url.hostname = FRONT;
    return { redirect: url.href };
  }
  const tile = IMAGERY.exec(pathname);
  if (tile) {
    const [z, x, y] = tile.slice(1).map(Number);
    if (z > DEEPEST_IMAGERY || x >= 2 ** z || y >= 2 ** z) return { absent: true };
    if (z <= SHIPPED_IMAGERY) {
      url.pathname = `/engine${pathname}`;
      return { asset: url.href, keep: true };
    }
    return { pass: upstream(z, x, y) };
  }
  if (hostname === FRONT) {
    if (pathname === '/') {
      url.pathname = '/front';
      return { asset: url.href };
    }
    if (OF_THE_FRONT.some((p) => p.test(pathname))) return { asset: url.href };
    if (pathname === '/front') return { redirect: `https://${FRONT}/` };
    url.hostname = DOCS;
    url.protocol = 'https:';
    url.port = '';
    return { redirect: url.href };
  }
  if (hostname === DOCS && pathname === '/front') return { redirect: `https://${FRONT}/` };
  return { asset: url.href };
}

// A tile the source does not give is absent, never an error: the engine then
// stands on the level above it, which it has.
const absent = () => new Response(null, { status: 404, headers: { 'cache-control': 'no-store' } });

async function pass(address) {
  try {
    const answer = await fetch(address, { cf: { cacheEverything: true, cacheTtl: 2592000 } });
    if (!answer.ok || !answer.headers.get('content-type')?.startsWith('image/')) return absent();
    return new Response(answer.body, {
      headers: { 'content-type': answer.headers.get('content-type'), 'cache-control': KEPT },
    });
  } catch {
    return absent();
  }
}

export default {
  async fetch(request, env) {
    const to = route(request.url);
    if (to.redirect) return Response.redirect(to.redirect, 301);
    if (to.absent) return absent();
    if (to.pass) return pass(to.pass);
    const answer = await env.ASSETS.fetch(new Request(to.asset, request));
    if (!to.keep || !answer.ok) return answer;
    const kept = new Response(answer.body, answer);
    kept.headers.set('cache-control', KEPT);
    return kept;
  },
};
