// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

// Fails when a text pair of the design tokens is under WCAG AA, when a colour
// token belongs to no pair, or when a colour is written outside the tokens.

import { readFile, readdir } from 'node:fs/promises';
import { AA, colours, decorative, figure, measure, pairs } from '../src/lib/tokens.mjs';

const root = new URL('../src/', import.meta.url);
const tokens = colours(await readFile(new URL('styles/tokens.css', root), 'utf8'));
const results = measure(tokens);
const failures = results
  .filter((r) => r.ratio < AA)
  .map((r) => `${r.theme}: --${r.text} on --${r.ground} is ${figure(r.ratio)}:1, under ${AA}:1`);

const used = new Set([...pairs.flat(), ...decorative]);
// A hue read through its role (--ocean as --link) is covered by the role's pairs.
const covered = new Set([...used].map((n) => JSON.stringify(tokens[n])));
failures.push(...Object.keys(tokens).filter((n) => !covered.has(JSON.stringify(tokens[n]))).map((n) => `--${n} is in no pair of src/lib/tokens.mjs`));

const sources = (await readdir(root, { recursive: true })).filter(
  (f) => /\.(css|astro)$/.test(f) && !f.endsWith('tokens.css'),
);
for (const file of sources) {
  const text = await readFile(new URL(file, root), 'utf8');
  const styles = file.endsWith('.css') ? [text] : [...text.matchAll(/<style[^>]*>([\s\S]*?)<\/style>|style="([^"]*)"/g)].map((m) => m[1] ?? m[2]);
  for (const s of styles) {
    const found = s.match(/#[0-9a-f]{3,8}\b|\b(rgb|hsl|oklch)a?\(/i);
    if (found) failures.push(`src/${file} writes a colour (${found[0]}): it belongs in styles/tokens.css`);
  }
}

if (failures.length) {
  console.error(failures.join('\n'));
  process.exit(1);
}
for (const theme of ['light', 'dark']) {
  const w = results.find((r) => r.theme === theme);
  console.log(`${theme}: ${pairs.length} pairs pass; worst is --${w.text} on --${w.ground}, ${figure(w.ratio)}:1`);
}
