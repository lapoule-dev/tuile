// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

// Development server: the built page (dist/, `astro build`), and a store root
// read-only with byte ranges and prefix listing, on localhost.
//
//   node serve.mjs [store-root] [--port 8099]
//
// The store root defaults to ./sample-store (see `npm run samples`).

import { createServer } from 'node:http';
import { dirname, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { resolveUnder, serveFile, storeMiddleware } from './lib-files.mjs';

const here = dirname(fileURLToPath(import.meta.url));
const args = process.argv.slice(2);
const portAt = args.indexOf('--port');
const port = portAt >= 0 ? Number(args[portAt + 1]) : 8099;
const positional = args.filter((a, i) => !a.startsWith('--') && (portAt < 0 || i !== portAt + 1));
const store = resolve(positional[0] ?? resolve(here, 'sample-store'));
const dist = resolve(here, 'dist');
const fromStore = storeMiddleware(store);

const server = createServer((req, res) =>
  fromStore(req, res, async () => {
    if (req.method !== 'GET' && req.method !== 'HEAD') return void res.writeHead(405).end();
    const path = decodeURIComponent(new URL(req.url, 'http://localhost').pathname);
    const full = resolveUnder(dist, path === '/' ? 'index.html' : path.slice(1));
    if (full === null) return void res.writeHead(400).end('bad path');
    await serveFile(req, res, full);
  }),
);

server.listen(port, '127.0.0.1', () => {
  console.log(`bench page on http://127.0.0.1:${port}/  (store: ${store})`);
});
