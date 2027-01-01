// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

// What the front page runs, put under `public/engine/`: the web viewer built
// from this workspace, as its package ships it, the ground under it and the
// coarse picture of the Earth it starts from.
//
//   npm run engine                 build the viewer, then stage
//   npm run engine -- --staged     stage a viewer already built

import { execFileSync } from 'node:child_process';
import { copyFile, mkdir, rm, stat } from 'node:fs/promises';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { writeImagery } from './coarse-imagery.mjs';
import { writeTerrain } from './globe-terrain.mjs';
import { writePoster } from './poster.mjs';

const siteDir = resolve(dirname(fileURLToPath(import.meta.url)), '..');
const viewer = join(siteDir, '..', 'packages', 'tuile-viewer');
const out = join(siteDir, 'public', 'engine');

if (!process.argv.includes('--staged')) {
  // Built for size: a visitor downloads this, and the static host refuses a
  // file over 25 MiB.
  execFileSync(join(viewer, 'build.sh'), {
    stdio: 'inherit',
    env: {
      ...process.env,
      CARGO_PROFILE_RELEASE_STRIP: 'symbols',
      CARGO_PROFILE_RELEASE_DEBUG: '0',
      CARGO_PROFILE_RELEASE_OPT_LEVEL: 's',
      CARGO_PROFILE_RELEASE_LTO: 'fat',
      CARGO_PROFILE_RELEASE_CODEGEN_UNITS: '1',
    },
  });
}

const files = [
  'index.js',
  'worker.js',
  'decode-worker.js',
  'wasm/tuile_viewer.js',
  'wasm/tuile_viewer_bg.wasm',
];

await rm(out, { recursive: true, force: true });
await mkdir(join(out, 'wasm'), { recursive: true });
for (const file of files) await copyFile(join(viewer, file), join(out, file));
await writeTerrain(join(out, 'relief'));
const imagery = await writeImagery(
  join(out, 'imagery'),
  join(siteDir, 'node_modules', '.cache', 'coarse-imagery'),
);

const poster = await writePoster(join(out, 'imagery'), join(out, 'poster.webp'));

const wasm = await stat(join(out, 'wasm', 'tuile_viewer_bg.wasm'));
// The static host refuses a file over 25 MiB.
if (wasm.size > 25 * 2 ** 20) {
  throw new Error(`the viewer is ${wasm.size} bytes, over what the host serves as one file`);
}
console.log(
  `engine staged in ${out}: ${wasm.size} bytes of wasm, ` +
    `${imagery.tiles} coarse tiles of ${imagery.bytes} bytes, a poster of ${poster} bytes`,
);
