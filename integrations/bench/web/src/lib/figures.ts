// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

// The five figures of the run's summary record (docs/23-flight-bench.md, section 3.7) in
// the owner's order, and the repetitions comparison of section 6: each figure
// as the median and the spread (min to max) of a version's valid runs, and two
// versions differ on a figure only when their ranges do not overlap. All pure.

/** The summary, read field by field: anything may be missing. */
type Doc = Record<string, Record<string, unknown> | undefined> | null | undefined;

const field = (s: unknown, group: string, key: string): number | undefined => {
  const v = (s as Doc)?.[group]?.[key];
  return typeof v === 'number' ? v : undefined;
};

export interface Figure {
  id: string;
  label: string;
  unit: string;
  get: (summary: unknown) => number | undefined;
}

/** Each figure: where it is in the summary, its unit, and that lower is better (they are anomalies). */
export const FIGURES: Figure[] = [
  { id: 'holes', label: 'Holes', unit: 'screen-s', get: (s) => field(s, 'holes', 'screen_seconds') },
  { id: 'download_delay', label: 'Download delay (p95)', unit: 's', get: (s) => field(s, 'download_delay', 'p95_s') },
  { id: 'flicker', label: 'Flicker', unit: '/min', get: (s) => field(s, 'flicker', 'per_minute') },
  { id: 'texture_change', label: 'Textures change', unit: '/min', get: (s) => field(s, 'texture_change', 'per_minute') },
  { id: 'vertex_change', label: 'Vertices change', unit: '/min', get: (s) => field(s, 'vertex_change', 'per_minute') },
];

/** Runs needed on each side before two versions are compared (specification, section 6). */
export const REPETITIONS = 3;

const finite = (xs: (number | null | undefined)[]): number[] => xs.filter((x): x is number => Number.isFinite(x));

/** Median of numbers (mean of the two middle ones for an even count); null when none. */
export function median(xs: (number | null | undefined)[]): number | null {
  const v = finite(xs).sort((a, b) => a - b);
  if (!v.length) return null;
  const m = v.length >> 1;
  return v.length % 2 ? v[m] : (v[m - 1] + v[m]) / 2;
}

/** { min, max } of numbers; null when none. */
export function spread(xs: (number | null | undefined)[]): { min: number; max: number } | null {
  const v = finite(xs);
  return v.length ? { min: Math.min(...v), max: Math.max(...v) } : null;
}

export interface Summarised {
  median: number;
  min: number;
  max: number;
  n: number;
}

/** A figure over a set of values: { median, min, max, n }, or null when there are none. */
export function summarise(xs: (number | null | undefined)[]): Summarised | null {
  const s = spread(xs);
  return s ? { median: median(xs) as number, min: s.min, max: s.max, n: finite(xs).length } : null;
}

export interface Comparison {
  differs: boolean;
  direction: 'lower' | 'higher' | null;
}

/**
 * Compare a figure on two sides, `a` (before) and `b` (new), each from
 * `summarise`. They differ only when their ranges do not overlap (touching
 * ranges overlap). Lower is better: `direction` is "lower" when new is lower.
 */
export function compareFigure(a: Summarised | null, b: Summarised | null): Comparison {
  if (!a || !b) return { differs: false, direction: null };
  if (b.max < a.min) return { differs: true, direction: 'lower' };
  if (a.max < b.min) return { differs: true, direction: 'higher' };
  return { differs: false, direction: null };
}

export interface RunFigures {
  id: string;
  valid: boolean;
  reasons: string[];
  summary?: unknown;
}

/**
 * Split runs into the valid ones and the invalid ones with their reasons: an
 * invalid run is listed, never dropped. `runs`: [{ id, valid, reasons, summary }].
 */
export function splitRuns<R extends RunFigures>(runs: R[]): { valid: R[]; invalid: { id: string; reasons: string[] }[] } {
  return {
    valid: runs.filter((r) => r.valid),
    invalid: runs.filter((r) => !r.valid).map((r) => ({ id: r.id, reasons: r.reasons })),
  };
}

export interface FigureReport extends Figure, Comparison {
  before: Summarised | null;
  next: Summarised | null;
}

export interface RepetitionsReport {
  compared: boolean;
  why: string[];
  figures: FigureReport[];
  invalid: { before: { id: string; reasons: string[] }[]; next: { id: string; reasons: string[] }[] };
  valid: { before: number; next: number };
}

/**
 * The repetitions report of two versions: per figure, both sides' summaries and
 * the verdict; or `{ compared: false, why }` when a side has fewer than
 * REPETITIONS valid runs, or the runs span GPU classes (`classes`: the distinct
 * "gpu | driver" strings over every run listed; one is needed).
 */
export function repetitionsReport(before: RunFigures[], next: RunFigures[], classes: string[]): RepetitionsReport {
  const a = splitRuns(before);
  const b = splitRuns(next);
  const why: string[] = [];
  if (classes.length > 1) why.push(`the runs span ${classes.length} GPU classes (${classes.join('; ')}): figures compare only on one`);
  if (a.valid.length < REPETITIONS) why.push(`Before has ${a.valid.length} valid run${a.valid.length === 1 ? '' : 's'}, ${REPETITIONS} are needed`);
  if (b.valid.length < REPETITIONS) why.push(`New has ${b.valid.length} valid run${b.valid.length === 1 ? '' : 's'}, ${REPETITIONS} are needed`);
  const figures = FIGURES.map((f) => {
    const sa = summarise(a.valid.map((r) => f.get(r.summary)));
    const sb = summarise(b.valid.map((r) => f.get(r.summary)));
    const verdict: Comparison = why.length ? { differs: false, direction: null } : compareFigure(sa, sb);
    return { ...f, before: sa, next: sb, ...verdict };
  });
  return { compared: why.length === 0, why, figures, invalid: { before: a.invalid, next: b.invalid }, valid: { before: a.valid.length, next: b.valid.length } };
}
