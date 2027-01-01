// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

// The coarse picture of the Earth that ships with the front page: the source's
// own tiles, fetched at build time and served as files. Nothing is drawn or
// recompressed here, and a build that cannot get them all fails.

import { mkdir, readFile, writeFile } from 'node:fs/promises';
import { dirname, join } from 'node:path';
import { SHIPPED_IMAGERY, mercatorTiles, upstream } from '../src/lib/coarse.mjs';

async function fetched(address, tries = 4) {
  for (let attempt = 1; ; attempt++) {
    try {
      const answer = await fetch(address);
      if (!answer.ok || answer.headers.get('content-type') !== 'image/jpeg') {
        throw new Error(`${answer.status} ${answer.headers.get('content-type')}`);
      }
      return Buffer.from(await answer.arrayBuffer());
    } catch (error) {
      if (attempt === tries) throw new Error(`${address}: ${error.message}`);
      await new Promise((resume) => setTimeout(resume, 1000 * attempt));
    }
  }
}

/** Writes `z/x/y.jpg` under `dir`, keeping under `cache` what was fetched. */
export async function writeImagery(dir, cache) {
  const tiles = mercatorTiles(SHIPPED_IMAGERY);
  let bytes = 0;
  for (let from = 0; from < tiles.length; from += 8) {
    await Promise.all(
      tiles.slice(from, from + 8).map(async ([z, x, y]) => {
        const kept = join(cache, `${z}-${x}-${y}.jpg`);
        let tile = await readFile(kept).catch(() => undefined);
        if (!tile) {
          tile = await fetched(upstream(z, x, y));
          await mkdir(cache, { recursive: true });
          await writeFile(kept, tile);
        }
        const file = join(dir, `${z}`, `${x}`, `${y}.jpg`);
        await mkdir(dirname(file), { recursive: true });
        await writeFile(file, tile);
        bytes += tile.length;
      }),
    );
  }
  return { tiles: tiles.length, bytes };
}
