// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

// The run's summary: the MCAP metadata record `tuile.bench.summary` of its
// `session.mcap` (docs/23-flight-bench.md, section 3.7), of the same form as
// the manifest's (manifest.ts). Its figures are read field by field
// (figures.ts); its `detector_order` orders the strips.

import type { McapIndexedReader } from '@mcap/core';
import { readRecord } from './manifest.ts';

export const SUMMARY_RECORD = 'tuile.bench.summary';

/** The strips' order when the summary states none. */
export const DEFAULT_DETECTOR_ORDER = ['holes', 'download_delay', 'flicker', 'texture_change', 'vertex_change'];

/** The run's summary, or null when the checker has not written one. */
export async function readSummary(reader: McapIndexedReader): Promise<unknown> {
  return readRecord(reader, SUMMARY_RECORD);
}

/** The summary's `detector_order`, or the default. */
export function detectorOrder(summary: unknown): string[] {
  const order = (summary as { detector_order?: unknown } | null)?.detector_order;
  return Array.isArray(order) && order.length && order.every((d) => typeof d === 'string') ? order : DEFAULT_DETECTOR_ORDER;
}
