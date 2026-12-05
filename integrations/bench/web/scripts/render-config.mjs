// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

// Render the deploy configuration from values given at deploy time: nothing of
// the account, the bucket or the domain is in the repository.
//
//   BENCH_BUCKET        name of the bucket holding the bench's store
//   BENCH_DOMAIN        the custom domain the page is served on
//   ACCESS_TEAM         the access policy's team domain (<name>.cloudflareaccess.com)
//   ACCESS_AUD          the access application's audience tag
//
// Writes wrangler.generated.toml (ignored by git). The account is chosen by
// the wrangler session / CLOUDFLARE_ACCOUNT_ID, as for the site.

import { readFile, writeFile } from 'node:fs/promises';
import { dirname, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

const root = resolve(dirname(fileURLToPath(import.meta.url)), '..');
const names = ['BENCH_BUCKET', 'BENCH_DOMAIN', 'ACCESS_TEAM', 'ACCESS_AUD'];
const missing = names.filter((n) => !process.env[n]);
if (missing.length) {
  console.error(`missing: ${missing.join(', ')} (see worker/README.md)`);
  process.exit(1);
}
const shape = { BENCH_BUCKET: /^[a-z0-9][a-z0-9-]{1,61}$/, BENCH_DOMAIN: /^[a-z0-9.-]+$/, ACCESS_TEAM: /^[a-z0-9.-]+\.cloudflareaccess\.com$/, ACCESS_AUD: /^[a-f0-9]{32,}$/ };
for (const n of names) {
  if (!shape[n].test(process.env[n])) {
    console.error(`${n} does not look right`);
    process.exit(1);
  }
}
let toml = await readFile(resolve(root, 'wrangler.toml'), 'utf8');
for (const n of names) toml = toml.replaceAll(`__${n}__`, process.env[n]);
await writeFile(resolve(root, 'wrangler.generated.toml'), toml);
console.log('wrote wrangler.generated.toml');
