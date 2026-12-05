// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

// Development server: the page, and a store root read-only with byte ranges
// and prefix listing, on localhost.
//
//   node serve.mjs [store-root] [--port 8099]
//
// The store root defaults to ./sample-store (see `npm run samples`).

import { createServer } from 'node:http';
import { dirname, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { listPrefix, resolveUnder, serveFile } from './lib-files.mjs';

const here = dirname(fileURLToPath(import.meta.url));
const args = process.argv.slice(2);
const portAt = args.indexOf('--port');
const port = portAt >= 0 ? Number(args[portAt + 1]) : 8099;
const positional = args.filter((a, i) => !a.startsWith('--') && (portAt < 0 || i !== portAt + 1));
const store = resolve(positional[0] ?? resolve(here, 'sample-store'));
const pub = resolve(here, 'public');
const vendor = resolve(here, 'node_modules/mp4box/dist');

const server = createServer(async (req, res) => {
  const url = new URL(req.url, 'http://localhost');
  const path = decodeURIComponent(url.pathname);
  if (req.method !== 'GET' && req.method !== 'HEAD') return void res.writeHead(405).end();
  if (path === '/store/_list') {
    const listing = await listPrefix(store, url.searchParams.get('prefix') ?? '');
    if (listing === null) return void res.writeHead(400).end('bad prefix');
    return void res.writeHead(200, { 'content-type': 'application/json' }).end(JSON.stringify(listing));
  }
  let full;
  if (path.startsWith('/store/')) full = resolveUnder(store, path.slice('/store/'.length));
  else if (path.startsWith('/vendor/mp4box/')) full = resolveUnder(vendor, path.slice('/vendor/mp4box/'.length));
  else full = resolveUnder(pub, path === '/' ? 'index.html' : path.slice(1));
  if (full === null) return void res.writeHead(400).end('bad path');
  await serveFile(req, res, full);
});

server.listen(port, '127.0.0.1', () => {
  console.log(`bench page on http://127.0.0.1:${port}/  (store: ${store})`);
});
