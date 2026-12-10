// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

// The run's manifest: the MCAP metadata record `tuile.bench.manifest` of its
// `session.mcap` (docs/23-flight-bench.md, section 3.3). The record's map has
// two keys: `schema`, a decimal string ("1"), and `json`, one JSON object.
// A record of a schema the page does not know is refused; unknown keys are
// ignored. A metadata record is reached through the metadata index of the
// file's summary section, by ranges: the data section is not read for it.
// The summary (summary.ts) is a record of the same form.

import type { McapIndexedReader } from '@mcap/core';
import { fail } from './decode.ts';

export const MANIFEST_RECORD = 'tuile.bench.manifest';
/** The record schema this page reads. */
export const RECORD_SCHEMA = '1';

/** The part of the manifest the page reads. */
export interface Manifest {
  scenario: { name: string; digest: string };
  engine?: { version?: string };
  run?: { id?: string };
  host: { gpu?: string; driver?: string };
  render: { viewport: [number, number]; wall_period_s?: number };
  capture?: { codec?: string; gop?: number; b_frames?: number };
  validity?: { valid?: boolean; reasons?: string[]; unevaluated?: string[] };
}

/** The JSON object of a metadata record, or null when the file has no such record. Refuses an unknown schema. */
export async function readRecord(reader: McapIndexedReader, name: string): Promise<unknown> {
  for await (const record of reader.readMetadata({ name })) {
    const schema = record.metadata.get('schema');
    if (schema !== RECORD_SCHEMA) fail(`the record ${name} has schema ${String(schema)}: this page reads schema ${RECORD_SCHEMA}`);
    const text = record.metadata.get('json');
    if (text === undefined) return fail(`the record ${name} has no json key`);
    let value: unknown;
    try {
      value = JSON.parse(text);
    } catch {
      return fail(`the record ${name} is not JSON`);
    }
    if (typeof value !== 'object' || value === null || Array.isArray(value)) return fail(`the record ${name} is not a JSON object`);
    return value;
  }
  return null;
}

/** The run's manifest, or null when the session has none (an unfinished run). Refuses one without the fields the page reads. */
export async function readManifest(reader: McapIndexedReader): Promise<Manifest | null> {
  const m = (await readRecord(reader, MANIFEST_RECORD)) as Partial<Manifest> | null;
  if (m === null) return null;
  if (typeof m.scenario?.name !== 'string' || typeof m.scenario.digest !== 'string') fail('the manifest needs scenario.name and scenario.digest');
  const vp = m.render?.viewport;
  if (!Array.isArray(vp) || vp.length !== 2 || !vp.every((x) => Number.isInteger(x) && x > 0)) fail('the manifest needs render.viewport, two positive integers');
  return { ...m, host: m.host ?? {} } as Manifest;
}
