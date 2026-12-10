// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

// An object of the store read by byte ranges, as the MCAP indexed reader
// asks for them: the file is never downloaded whole. The store's development
// server and its edge worker both answer `Range` with 206; any other answer
// to a range request is refused, never sliced, so a server that ignores
// ranges shows up as an error and not as a silent whole-file download.

import type { IReadable } from '@mcap/core';
import { browserFetch, type FetchLike } from './fetch.ts';

export class RangeReadable implements IReadable {
  readonly url: string;
  readonly #fetch: FetchLike;
  #size: Promise<bigint> | null = null;
  /** Range requests made, and the bytes they brought. */
  requests = 0;
  bytes = 0;

  constructor(url: string, fetchFn: FetchLike = browserFetch) {
    this.url = url;
    this.#fetch = fetchFn;
  }

  /** The object's size, from a HEAD request, asked once. */
  size(): Promise<bigint> {
    this.#size ??= (async () => {
      const res = await this.#fetch(this.url, { method: 'HEAD' });
      if (!res.ok) throw new Error(`${this.url}: ${res.status === 404 ? 'not in the store' : `HEAD answered ${res.status}`}`);
      const length = Number(res.headers.get('content-length'));
      if (!Number.isSafeInteger(length) || length < 0) throw new Error(`${this.url}: the store gave no size`);
      return BigInt(length);
    })();
    return this.#size;
  }

  /** Bytes [offset, offset + size) of the object. */
  async read(offset: bigint, size: bigint): Promise<Uint8Array> {
    if (size === 0n) return new Uint8Array(0);
    const start = Number(offset);
    const end = Number(offset + size) - 1;
    const res = await this.#fetch(this.url, { headers: { range: `bytes=${start}-${end}` } });
    if (res.status !== 206) {
      await res.body?.cancel().catch(() => {});
      throw new Error(`${this.url}: a range request was answered ${res.status}, not 206: the store must serve byte ranges`);
    }
    const got = /^bytes (\d+)-(\d+)\/\d+$/.exec(res.headers.get('content-range') ?? '');
    if (!got || Number(got[1]) !== start) throw new Error(`${this.url}: the store answered another range than bytes ${start}-${end}`);
    const bytes = new Uint8Array(await res.arrayBuffer());
    if (bytes.length !== Number(size)) throw new Error(`${this.url}: asked ${size} bytes at ${start}, got ${bytes.length}`);
    this.requests += 1;
    this.bytes += bytes.length;
    return bytes;
  }
}
