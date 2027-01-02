// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

// Where each milestone stands, read from docs/03-roadmap.md at build time.
//
// That document is the roadmap. This file exists so the site cannot hold a
// second one: a status typed into a page drifts from the repository's own
// answer silently, and the only way anybody finds out is by noticing that the
// site is wrong — which is how this file came to be written.
//
// Every parse failure throws. A roadmap page that renders an empty table, or
// yesterday's table, is worse than a build that stops.
import doc from '../../../docs/03-roadmap.md?raw';

export interface Milestone {
  /** The milestone's name, as the document writes it. */
  name: string;
  /** One word for how it is going, for styling only. */
  kind: 'shipping' | 'planned' | 'changed';
  /** Its state in the document's own words, e.g. "Not started". */
  state: string;
  /** What follows that state in the document, unchanged. */
  detail: string;
}

/** The heading the table lives under, and where the stated version comes from. */
const HEADING = /^## Where things stand \(([^)]*)\)\s*$/m;

const heading = doc.match(HEADING);
if (!heading) {
  throw new Error(
    'docs/03-roadmap.md has no "## Where things stand (…)" heading; ' +
      'the roadmap page is generated from it and cannot be built without it',
  );
}

/** What the document says it describes, e.g. "v0.22.0, 2027-01-01". */
export const asOf = heading[1];

const section = doc.slice(heading.index! + heading[0].length).split(/^## /m)[0];

const rows = section
  .split('\n')
  .filter((line) => line.trim().startsWith('|'))
  .map((line) =>
    line
      .split('|')
      .slice(1, -1)
      .map((cell) => cell.trim()),
  )
  // Drop the header row and the `|---|` separator.
  .filter((cells) => cells.length >= 2 && !/^-+$/.test(cells[1]) && cells[0] !== 'Milestone');

if (rows.length === 0) {
  throw new Error('docs/03-roadmap.md: "Where things stand" holds no table rows');
}

// The document writes a status as **Bold state.** followed by the detail —
// sometimes "**Not started**: …", sometimes "**Delivered.** …". Both forms
// are kept as written; only the emphasis marks are dropped.
const SPLIT = /^\*\*(.+?)\*\*[.:]?\s*(.*)$/s;

const kindOf = (state: string): Milestone['kind'] => {
  const s = state.toLowerCase();
  if (s.startsWith('not started')) return 'planned';
  if (s.startsWith('redirected')) return 'changed';
  return 'shipping';
};

/** Markdown emphasis and code marks, which a table cell renders literally. */
const plain = (s: string) => s.replace(/[`*]/g, '').trim();

/** "no server streams…" after "Not started:" starts a sentence once split off. */
const opened = (s: string) => (s ? s[0].toUpperCase() + s.slice(1) : s);

export const milestones: Milestone[] = rows.map(([name, status]) => {
  const m = status.match(SPLIT);
  // A row with no bold state — M4+ is one — is all detail. Giving it a tag
  // would put a whole sentence in a badge, and inventing a state for it would
  // be this file saying something the document does not.
  if (!m) return { name: plain(name), kind: 'shipping', state: '', detail: plain(status) };

  const state = plain(m[1]).replace(/[.:]$/, '');
  // "**Delivered** for terrain (…)" runs the state on into the detail. The
  // state is already shown beside it, so the detail starts after it rather
  // than repeating it: "Delivered" + "For terrain (…)".
  return { name: plain(name), kind: kindOf(state), state, detail: opened(plain(m[2])) };
});

/**
 * The milestone whose name starts with `prefix`, for a section of the page
 * that states a status of its own. Throws rather than rendering a section
 * with no state: a heading that silently loses its badge is how a page starts
 * disagreeing with the document again.
 */
export const stateOf = (prefix: string): Milestone => {
  const found = milestones.find((m) => m.name.startsWith(prefix));
  if (!found) {
    throw new Error(
      `docs/03-roadmap.md names no milestone starting "${prefix}"; ` +
        'the roadmap page has a section for one',
    );
  }
  return found;
};

/** One thing the project built that no milestone asked for. */
export interface Built {
  /** Its name, as the document writes it. */
  name: string;
  /** What it is, in the document's words, with crate names and file paths cut. */
  what: string;
}

/**
 * What was built outside the milestones, read from the same document.
 *
 * This list drifted before it was derived: the document had ten entries and
 * the page showed eight, having quietly lost GPU-compressed imagery. Deriving
 * the table alone was half a fix — prose drifts exactly as a table does, and
 * nothing notices.
 *
 * The document writes each entry for whoever works on it, so it names crates
 * and design files. Those are cut here: a reader of this site has no use for
 * `core::budget`, and the entry says the same thing without it.
 */
const BUILT = /^## Built outside the milestones\s*$/m;

const builtHeading = doc.match(BUILT);
if (!builtHeading) {
  throw new Error('docs/03-roadmap.md has no "## Built outside the milestones" section');
}

const builtSection = doc
  .slice(builtHeading.index! + builtHeading[0].length)
  .split(/^## /m)[0];

export const built: Built[] = builtSection
  .split(/^- /m)
  .slice(1)
  .map((entry) => {
    // The separator must not swallow the opening bracket of the crate list
    // that often follows the name: "**The graphics budget** (`core::budget`):".
    // Eating the "(" leaves the closing one behind and the entry reads
    // "core::budget): one pure…".
    const m = entry.match(/^\*\*(.+?)\*\*\s*([\s\S]*)$/);
    const name = (m ? m[1] : entry.split('—')[0]).replace(/[`*]/g, '').trim();
    let what = (m ? m[2] : entry).replace(/\s+/g, ' ').trim();
    // Drop the parenthesised crate and file lists the document carries, and
    // anything after the first sentence that only points at design documents.
    what = what
      .replace(/^\([^)]*\)\s*[:,]?\s*/, '')
      .replace(/^[:,—-]\s*/, '')
      .replace(/\([^)]*\.(md|rs|toml)[^)]*\)/g, '')
      .replace(/\(`[^`]*`(?:,\s*`[^`]*`)*\)/g, '')
      .replace(/\s*(Design and invariants|Design):[^.]*\.?\s*$/i, '')
      .replace(/[`*]/g, '')
      .replace(/\s{2,}/g, ' ')
      .replace(/\s+([,.;])/g, '$1')
      .trim();
    return { name, what };
  })
  .filter((b) => b.name.length > 0);

if (built.length === 0) {
  throw new Error('docs/03-roadmap.md: "Built outside the milestones" lists nothing');
}
