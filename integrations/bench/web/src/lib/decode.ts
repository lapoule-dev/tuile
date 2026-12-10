// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

// Field checks shared by the session's topic decoders: every message is a JSON
// object, and a field of the wrong shape is a readable error naming its topic.

/** A message of a topic, JSON-decoded, with its log time. */
export interface Decoded {
  logTime: bigint;
  value: Record<string, unknown>;
}

/** A session's decoded topics, by topic name; a topic the file does not have is absent. */
export type Topics = Map<string, Decoded[]>;

/** Throw a readable error about the session. */
export function fail(message: string): never {
  throw new Error(`session.mcap: ${message}`);
}

/** A non-negative integer field. */
export function int(v: Record<string, unknown>, key: string, where: string): number {
  const x = v[key];
  if (typeof x !== 'number' || !Number.isSafeInteger(x) || x < 0) return fail(`${where} needs a non-negative integer ${key}`);
  return x;
}

/** A finite number field. */
export function num(v: Record<string, unknown>, key: string, where: string): number {
  const x = v[key];
  if (typeof x !== 'number' || !Number.isFinite(x)) return fail(`${where} needs a number ${key}`);
  return x;
}

/** A finite number field that may be null or absent. */
export function nullableNum(v: Record<string, unknown>, key: string, where: string): number | null {
  return v[key] === null || v[key] === undefined ? null : num(v, key, where);
}

/** A non-empty string field. */
export function str(v: Record<string, unknown>, key: string, where: string): string {
  const x = v[key];
  if (typeof x !== 'string' || x === '') return fail(`${where} needs a string ${key}`);
  return x;
}
