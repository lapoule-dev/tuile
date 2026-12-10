// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

// Alignment of two runs by tape instant, never by frame number: two versions
// do not draw the same number of frames, so frame n of one run and frame n of
// another show different poses (docs/23-flight-bench.md, section 6).

/** A run is stalled when no frame is drawn for this many times its usual frame duration. */
export const STALL_FACTOR = 2.5;

/** The longest a frame may stay on screen before the run counts as having no frame: STALL_FACTOR x the median frame duration. */
export function stallThreshold(frameS: number[]): number {
  const sorted = [...frameS].sort((x, y) => x - y);
  return STALL_FACTOR * sorted[sorted.length >> 1];
}

export interface FrameAt {
  index: number;
  gap: number;
  missing: boolean;
}

/**
 * The frame a run shows at tape instant `t`: the last frame drawn at or before
 * it. `tapeS` is ascending. Returns `{ index, gap, missing }`:
 *
 * - `index`: the frame, or -1 when `t` is before the run's first frame;
 * - `gap`: seconds from that frame's instant to `t`;
 * - `missing`: true when the run has no frame on screen at `t`: before its
 *   first frame, or `gap` above `stallS` (a stall, or the run's end). A missing
 *   frame is information, not an error.
 */
export function frameAt(tapeS: number[], stallS: number, t: number): FrameAt {
  let lo = 0;
  let hi = tapeS.length - 1;
  let index = -1;
  while (lo <= hi) {
    const mid = (lo + hi) >> 1;
    if (tapeS[mid] <= t) {
      index = mid;
      lo = mid + 1;
    } else {
      hi = mid - 1;
    }
  }
  if (index < 0) return { index: -1, gap: Infinity, missing: true };
  const gap = t - tapeS[index];
  return { index, gap, missing: gap > stallS };
}

/** The tape range a run covers: from its first frame to the end of its last. */
export function tapeRange(tapeS: number[], frameS: number[]): [number, number] {
  const last = tapeS.length - 1;
  return [tapeS[0], tapeS[last] + frameS[last]];
}

/** Per frame, whether any of the given per-frame series is above its threshold. */
export function flaggedFrames(series: { values: number[]; above: number }[]): boolean[] {
  const n = series[0].values.length;
  const out = new Array<boolean>(n).fill(false);
  for (const { values, above } of series) {
    for (let i = 0; i < n; i += 1) if (values[i] > above) out[i] = true;
  }
  return out;
}

/**
 * The start instants (tape s) of anomaly episodes: frames flagged whose
 * predecessor is not. `flagged[i]` is frame i's flag.
 */
export function episodeStarts(tapeS: number[], flagged: boolean[]): number[] {
  const out: number[] = [];
  for (let i = 0; i < flagged.length; i += 1) if (flagged[i] && !(i > 0 && flagged[i - 1])) out.push(tapeS[i]);
  return out;
}

/**
 * The closest episode start strictly after (`dir` = 1) or before (`dir` = -1)
 * `t`, across several runs' start lists (ascending each). `eps` absorbs the
 * float noise of an instant just landed on. Null when none.
 */
export function neighbourEpisode(starts: number[][], t: number, dir: number, eps = 1e-6): number | null {
  let best: number | null = null;
  for (const list of starts) {
    for (const s of list) {
      if (dir > 0 && s > t + eps && (best === null || s < best)) best = s;
      if (dir < 0 && s < t - eps && (best === null || s > best)) best = s;
    }
  }
  return best;
}
