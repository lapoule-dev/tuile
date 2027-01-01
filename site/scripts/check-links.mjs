// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

/*
 * Proves the built site is whole: every internal link and anchor of its pages
 * resolves in `dist/`, and every crate of `documented.json` has its rustdoc.
 *
 *   npm run build:all && npm run check:links
 *
 * A build without `docs:api` fails here, on the API page's links.
 */

import { readdir, readFile, stat } from 'node:fs/promises';
import { dirname, join, posix, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

const siteDir = resolve(dirname(fileURLToPath(import.meta.url)), '..');
const dist = join(siteDir, 'dist');

const isFile = (path) =>
  stat(path).then(
    (s) => s.isFile(),
    () => false,
  );

// The file a static host answers an address with.
async function served(path) {
  for (const candidate of [path, `${path}.html`, posix.join(path, 'index.html')]) {
    const file = join(dist, candidate);
    if (await isFile(file)) return file;
  }
  return undefined;
}

// The site's own pages; rustdoc's tree answers for itself.
const pages = (await readdir(dist, { recursive: true })).filter(
  (f) => f.endsWith('.html') && !f.startsWith('docs/api'),
);

const read = new Map();
const html = async (file) => {
  if (!read.has(file)) read.set(file, await readFile(file, 'utf8'));
  return read.get(file);
};

const broken = [];
let links = 0;
for (const page of pages) {
  const text = await html(join(dist, page));
  for (const [, href] of text.matchAll(/<a\s[^>]*?href="([^"]*)"/g)) {
    if (/^[a-z][a-z0-9+.-]*:|^\/\//i.test(href)) continue;
    links += 1;
    const [path, anchor] = href.split('#');
    const target = path ? posix.resolve('/', posix.dirname(page), path) : `/${page}`;
    const file = await served(target);
    if (!file) broken.push(`${page}: ${href}`);
    else if (anchor && !(await html(file)).includes(`id="${anchor}"`)) {
      broken.push(`${page}: ${href} (no such anchor)`);
    }
  }
}

const list = JSON.parse(await readFile(join(siteDir, 'scripts', 'documented.json'), 'utf8'));
const crates = [
  ...Object.values(list.libraries).flat(),
  ...list.programs.map(([, bin]) => bin),
].map((n) => n.replaceAll('-', '_'));
for (const crate of crates) {
  if (!(await isFile(join(dist, 'docs', 'api', crate, 'index.html')))) {
    broken.push(`no rustdoc for ${crate}`);
  }
}

if (pages.length === 0) broken.push('no page in dist/');
if (broken.length) {
  console.error(broken.join('\n'));
  console.error(`${broken.length} broken. Was the site built with \`npm run build:all\`?`);
  process.exit(1);
}
console.log(`${links} links on ${pages.length} pages and ${crates.length} crates' rustdoc resolve`);
