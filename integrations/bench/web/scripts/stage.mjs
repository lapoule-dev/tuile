// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

// Stage the page for the worker's static assets: public/ plus the demuxer from
// node_modules, into dist/. Run by `npm run stage` before a deploy.

import { cp, rm } from 'node:fs/promises';
import { dirname, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

const root = resolve(dirname(fileURLToPath(import.meta.url)), '..');
await rm(resolve(root, 'dist'), { recursive: true, force: true });
await cp(resolve(root, 'public'), resolve(root, 'dist'), { recursive: true });
await cp(resolve(root, 'node_modules/mp4box/dist'), resolve(root, 'dist/vendor/mp4box'), { recursive: true });
console.log('staged dist/');
