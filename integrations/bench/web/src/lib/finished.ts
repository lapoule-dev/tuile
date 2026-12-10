// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

// Whether a run's `session.mcap` is finished, without downloading it
// (docs/23-flight-bench.md, section 3.2), with two ranged reads:
//
//   1. the last 37 bytes: the footer record (opcode 0x02, 29 bytes) and the
//      closing magic. Without the magic there, or with a summary_start of 0,
//      the file is unfinished;
//   2. the summary section, from summary_start to the footer: its metadata
//      index records must name `tuile.bench.manifest`, written last. Without
//      it the run is unfinished.
//
// An unfinished run is ignored by every reader.

import type { IReadable } from '@mcap/core';
import { MANIFEST_RECORD } from './manifest.ts';

const MAGIC = [0x89, 0x4d, 0x43, 0x41, 0x50, 0x30, 0x0d, 0x0a]; // "\x89MCAP0\r\n"
const OP_FOOTER = 0x02;
const OP_METADATA_INDEX = 0x0d;
const FOOTER_RECORD = 29; // opcode, length (8), summary_start (8), summary_offset_start (8), summary_crc (4)
const TAIL = FOOTER_RECORD + MAGIC.length;

/** The summary section's start from the file's last 37 bytes, or null when they are not a footer and the closing magic, or the file has no summary section. */
export function footerSummaryStart(tail: Uint8Array): bigint | null {
  if (tail.length !== TAIL) return null;
  if (!MAGIC.every((b, i) => tail[FOOTER_RECORD + i] === b)) return null;
  const view = new DataView(tail.buffer, tail.byteOffset, tail.byteLength);
  if (tail[0] !== OP_FOOTER || view.getBigUint64(1, true) !== 20n) return null;
  const start = view.getBigUint64(9, true);
  return start === 0n ? null : start;
}

/** The names of the metadata index records of a summary section. */
export function metadataNames(summary: Uint8Array): string[] {
  const view = new DataView(summary.buffer, summary.byteOffset, summary.byteLength);
  const utf8 = new TextDecoder();
  const names: string[] = [];
  let at = 0;
  while (at + 9 <= summary.length) {
    const op = summary[at];
    const length = Number(view.getBigUint64(at + 1, true));
    const body = at + 9;
    if (body + length > summary.length) break;
    // Metadata index: offset (8), length (8), name (u32 length + UTF-8).
    if (op === OP_METADATA_INDEX && length >= 20) {
      const n = view.getUint32(body + 16, true);
      if (20 + n <= length) names.push(utf8.decode(summary.subarray(body + 20, body + 20 + n)));
    }
    at = body + length;
  }
  return names;
}

/** Whether the session is stored complete and carries the manifest. */
export async function sessionFinished(readable: IReadable): Promise<boolean> {
  const size = await readable.size();
  if (size < BigInt(TAIL + MAGIC.length)) return false;
  const footerAt = size - BigInt(TAIL);
  const start = footerSummaryStart(await readable.read(footerAt, BigInt(TAIL)));
  if (start === null || start >= footerAt) return false;
  return metadataNames(await readable.read(start, footerAt - start)).includes(MANIFEST_RECORD);
}
