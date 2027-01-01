// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

/*
 * Builds the rustdoc of the published crates and stages it where the site can
 * serve it.
 *
 *   node ./scripts/rustdoc.mjs            # cargo doc, then stage
 *   node ./scripts/rustdoc.mjs --stage-only   # stage an existing target/doc
 *
 * What is documented is the selection below, not the whole workspace. Rustdoc
 * accumulates in `target/doc` — its search index and crate switcher remember
 * every crate ever documented there — so a build starts by clearing that
 * directory, and staging refuses a tree that holds anything but the selection.
 *
 * The output lands in `site/public/docs/api/`, which Astro copies verbatim into
 * `dist/` at build time, so it is served as plain files at `/docs/api/...` with
 * no route of our own in the way. Its colours are the design tokens'
 * (`rustdoc-theme.mjs`). It is gitignored: twenty-odd megabytes
 * of machine-written HTML has no place in the history, and one command
 * regenerates it.
 *
 * One deliberate omission: `target/doc` has no root `index.html` for a
 * workspace build, and if it ever grows one we skip it, because `/docs/api/`
 * redirects to our own crate-index page at `/docs`. Every other rustdoc artefact — the per-crate
 * trees, `static.files/`, the search index, `crates.js` — is copied as is, so
 * rustdoc's own search and cross-crate links keep working.
 */

import { spawnSync } from 'node:child_process';
import { cp, mkdir, readFile, rm, readdir, stat, writeFile } from 'node:fs/promises';
import { existsSync } from 'node:fs';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { rustdocTheme } from './rustdoc-theme.mjs';

const siteDir = resolve(dirname(fileURLToPath(import.meta.url)), '..');
const repoRoot = resolve(siteDir, '..');
// cargo writes into $CARGO_TARGET_DIR when it is set (relative to the
// workspace root, as cargo reads it), else into the workspace's `target/`.
const targetDir = process.env.CARGO_TARGET_DIR
  ? resolve(repoRoot, process.env.CARGO_TARGET_DIR)
  : join(repoRoot, 'target');
const docDir = join(targetDir, 'doc');
const stageDir = join(siteDir, 'public', 'docs', 'api');

// The published documentation, listed once in `documented.json` (the API page
// and the link check read it too): the libraries under their headings, and
// programs as [package, binary].
const documentedList = JSON.parse(
  await readFile(join(siteDir, 'scripts', 'documented.json'), 'utf8'),
);
const libraries = Object.values(documentedList.libraries).flat();
const programs = documentedList.programs;

// Held back for a later publication: tuile-tape and tuile-farm with all their
// tools, the tool of tuile-usd, and the examples other than the viewer (whose
// library, `tuile-wgpu-viewer`, is documented above: its binary is a few
// lines over it and shares its crate name).

const crateName = (n) => n.replaceAll('-', '_');
const expected = [...libraries, ...programs.map(([, bin]) => bin)].map(crateName).sort();

const packages = [...new Set([...libraries, ...programs.map(([pkg]) => pkg)])];
const cargoArgs = [
  'doc',
  '--no-deps',
  ...packages.flatMap((pkg) => ['-p', pkg]),
  '--lib',
  ...programs.flatMap(([, bin]) => ['--bin', bin]),
];

const stageOnly = process.argv.includes('--stage-only');

if (!stageOnly) {
  await rm(docDir, { recursive: true, force: true });
  console.log(`> cargo ${cargoArgs.join(' ')}`);
  // The site's colours, appended to rustdoc's themes. Encoded flags, so that a
  // path with a space in it stays one argument.
  const theme = join(targetDir, 'tuile-rustdoc.css');
  await mkdir(targetDir, { recursive: true });
  await writeFile(theme, rustdocTheme(await readFile(join(siteDir, 'src', 'styles', 'tokens.css'), 'utf8')));
  const flags = [
    ...(process.env.CARGO_ENCODED_RUSTDOCFLAGS?.split('\x1f') ??
      process.env.RUSTDOCFLAGS?.split(/\s+/) ??
      []),
    '--extend-css',
    theme,
  ].filter(Boolean);
  const r = spawnSync('cargo', cargoArgs, {
    cwd: repoRoot,
    stdio: 'inherit',
    env: { ...process.env, CARGO_ENCODED_RUSTDOCFLAGS: flags.join('\x1f') },
  });
  if (r.error) {
    console.error(`cargo could not be started: ${r.error.message}`);
    process.exit(1);
  }
  if (r.status !== 0) {
    console.error(`cargo doc exited with ${r.status}; nothing staged.`);
    process.exit(r.status ?? 1);
  }
}

if (!existsSync(docDir)) {
  console.error(`no rustdoc at ${docDir} — run without --stage-only first.`);
  process.exit(1);
}

// A crate is a directory with its own index; `src/`, `static.files/` and the
// index directories are rustdoc's shared furniture.
const documented = (await readdir(docDir, { withFileTypes: true }))
  .filter((e) => e.isDirectory() && existsSync(join(docDir, e.name, 'index.html')))
  .map((e) => e.name)
  .sort();
const missing = expected.filter((c) => !documented.includes(c));
const extra = documented.filter((c) => !expected.includes(c));
if (missing.length || extra.length) {
  if (missing.length) console.error(`missing from ${docDir}: ${missing.join(', ')}`);
  if (extra.length) console.error(`not in the selection: ${extra.join(', ')}`);
  console.error('target/doc is not the selection; run without --stage-only to rebuild it.');
  process.exit(1);
}

await rm(stageDir, { recursive: true, force: true });
await mkdir(stageDir, { recursive: true });

const skip = new Set(['.lock', 'index.html']);
let files = 0;
let bytes = 0;

for (const entry of await readdir(docDir, { withFileTypes: true })) {
  if (skip.has(entry.name)) continue;
  await cp(join(docDir, entry.name), join(stageDir, entry.name), {
    recursive: true,
    dereference: true,
  });
  if (entry.isFile()) {
    files += 1;
    bytes += (await stat(join(docDir, entry.name))).size;
  }
}

const crates = (await readdir(stageDir, { withFileTypes: true }))
  .filter((e) => e.isDirectory() && existsSync(join(stageDir, e.name, 'index.html')))
  .map((e) => e.name)
  .sort();

console.log(`staged ${crates.length} crates into public/docs/api (${crates.join(', ')})`);
if (files) console.log(`plus ${files} shared files (${(bytes / 1024).toFixed(0)} KiB)`);
console.log('serve with: npm run build && npm run preview');
