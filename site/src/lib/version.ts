// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

// The workspace version, read from the manifest at build time, so no page
// states a version by hand.
import manifest from '../../../Cargo.toml?raw';

const found = manifest.match(/^\[workspace\.package\][^[]*?^version\s*=\s*"([^"]+)"/ms);
if (!found) throw new Error('no [workspace.package] version in Cargo.toml');

export const version = `v${found[1]}`;
