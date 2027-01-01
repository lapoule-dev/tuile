// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

// What each player does with each construct of the scene language, read from
// docs/25-scene-support.md at build time. A test of the workspace writes that
// file from the players and fails when the two disagree, so no cell here is
// written by hand.
import matrix from '../../../docs/25-scene-support.md?raw';

export type State = 'drawn' | 'refused' | 'ignored';

export interface Row {
  construct: string;
  context: string;
  cells: { state: State; at: string }[];
}

const plain = (cell: string) => cell.replace(/[`*]/g, '').trim();

const section = matrix.split(/^## The matrix$/m)[1]?.split(/^## /m)[0];
if (!section) throw new Error('docs/25-scene-support.md has no matrix');

const table = section
  .split('\n')
  .filter((line) => line.startsWith('|'))
  .map((line) => line.split('|').slice(1, -1).map(plain));

const [head, , ...body] = table;
export const players = head.slice(2);

export const rows: Row[] = body.map(([construct, context, ...cells]) => ({
  construct,
  context,
  cells: cells.map((cell) => {
    const [state, at = ''] = cell.split(' ');
    if (state !== 'drawn' && state !== 'refused' && state !== 'ignored') {
      throw new Error(`${construct}: a cell that says "${cell}"`);
    }
    return { state, at };
  }),
}));

if (players.length !== 5 || rows.length === 0) {
  throw new Error('docs/25-scene-support.md is not the matrix this page reads');
}

export const count = (player: number, state: State) =>
  rows.filter((r) => r.cells[player].state === state).length;
