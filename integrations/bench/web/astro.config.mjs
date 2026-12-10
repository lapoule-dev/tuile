// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

// The comparison page, built as static files into dist/ (what the edge worker
// serves). `astro dev` also answers the store's two requests from a directory
// (BENCH_STORE, default ./sample-store), as the development server and the
// worker do.

import { resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { defineConfig } from 'astro/config';
import { storeMiddleware } from './lib-files.mjs';

const here = fileURLToPath(new URL('.', import.meta.url));

export default defineConfig({
  output: 'static',
  outDir: './dist',
  build: { format: 'file' },
  vite: {
    plugins: [
      {
        name: 'bench-store',
        configureServer(server) {
          server.middlewares.use(storeMiddleware(resolve(process.env.BENCH_STORE ?? resolve(here, 'sample-store'))));
        },
      },
    ],
  },
});
