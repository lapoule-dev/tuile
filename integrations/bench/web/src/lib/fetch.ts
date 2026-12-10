// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

// What the page needs of `fetch`: the browser's own, or a fake in the tests.

/** The part of a `Response` the page reads. */
export interface ResponseLike {
  ok: boolean;
  status: number;
  headers: { get(name: string): string | null };
  json(): Promise<unknown>;
  arrayBuffer(): Promise<ArrayBuffer>;
  body?: { cancel(): Promise<void> } | null;
}

/** The part of a request the page sets. */
export interface RequestLike {
  method?: string;
  headers?: Record<string, string>;
}

export type FetchLike = (url: string, init?: RequestLike) => Promise<ResponseLike>;

/** The browser's fetch, as a `FetchLike`. */
export const browserFetch: FetchLike = (url, init) => fetch(url, init);
