// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

// The crates of the workspace, read from their manifests at build time: a new
// crate appears on the architecture page without anyone writing it there.
import workspace from '../../../Cargo.toml?raw';

const manifests = import.meta.glob<string>('../../../crates/**/Cargo.toml', {
  query: '?raw',
  import: 'default',
  eager: true,
});

export interface Crate {
  name: string;
  what: string;
}

const list = workspace.match(/^members\s*=\s*\[([^\]]*)\]/m);
if (!list) throw new Error('no workspace members in Cargo.toml');

/** Every member under `crates/`, with its manifest's description. */
export const crates: Crate[] = [...list[1].matchAll(/"(crates\/[^"]+)"/g)].map(([, path]) => {
  const manifest = manifests[`../../../${path}/Cargo.toml`];
  const name = manifest?.match(/^name\s*=\s*"([^"]+)"/m)?.[1];
  const what = manifest?.match(/^description\s*=\s*"([^"]+)"/m)?.[1];
  if (!name || !what) throw new Error(`${path}: no name or description in its manifest`);
  return { name, what };
});
