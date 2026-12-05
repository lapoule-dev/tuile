// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

// Frame-exact access to a run's pictures with the browser's WebCodecs video
// decoder over the demuxed mp4. A `<video>` seek is not frame-exact and is not
// used. A group of pictures is fetched with one range request, fed to the
// decoder from its key frame, and frame n is the n-th sample.

import { fetchRange, openIndex } from './mp4index.js';

const GROUP_CACHE = 3;
const OUTPUT_WAIT_MS = 400;

export class FrameSource {
  /** @param {string} url `frames.mp4`. Use `FrameSource.open`. */
  constructor(url, index) {
    this.url = url;
    this.index = index;
    this.samples = index.samples;
    this.count = index.samples.length;
    this.decoder = null;
    this.pos = -1; // the last sample fed, or -1: the decoder needs a key frame
    this.waiters = new Map(); // sample index -> resolve
    this.groups = new Map(); // key sample index -> Promise<Uint8Array>
    this.chain = Promise.resolve();
    this.error = null;
  }

  static async open(url) {
    if (typeof VideoDecoder === 'undefined') {
      throw new Error('this browser has no WebCodecs video decoder (VideoDecoder): the comparison cannot decode frames');
    }
    const index = await openIndex(url);
    const support = await VideoDecoder.isConfigSupported({ codec: index.codec, description: index.description });
    if (!support.supported) throw new Error(`this browser cannot decode ${index.codec}`);
    return new FrameSource(url, index);
  }

  keyAtOrBefore(n) {
    let k = n;
    while (k > 0 && !this.samples[k].key) k -= 1;
    return k;
  }

  groupEnd(key) {
    let e = key + 1;
    while (e < this.count && !this.samples[e].key) e += 1;
    return e; // exclusive
  }

  group(key) {
    let p = this.groups.get(key);
    if (!p) {
      const end = this.groupEnd(key) - 1;
      const first = this.samples[key];
      const last = this.samples[end];
      p = fetchRange(this.url, first.offset, last.offset + last.size).then((r) => r.bytes);
      this.groups.set(key, p);
      if (this.groups.size > GROUP_CACHE) this.groups.delete(this.groups.keys().next().value);
      p.catch(() => this.groups.delete(key));
    }
    return p;
  }

  configure() {
    if (this.decoder) this.decoder.close();
    this.decoder = new VideoDecoder({
      output: (frame) => {
        const n = Math.round(frame.timestamp / 1000);
        const w = this.waiters.get(n);
        if (w) {
          this.waiters.delete(n);
          w(frame);
        } else {
          frame.close();
        }
      },
      error: (e) => { this.error = e; },
    });
    this.decoder.configure({
      codec: this.index.codec,
      description: this.index.description,
      optimizeForLatency: true,
    });
    this.pos = -1;
  }

  /**
   * Decoded frame n as a `VideoFrame`; the caller closes it. Calls are
   * serialised: the decoder holds the state of one position.
   */
  frame(n) {
    if (!(n >= 0 && n < this.count)) return Promise.reject(new RangeError(`frame ${n} is outside 0..${this.count - 1}`));
    const run = this.chain.then(() => this.decode(n));
    this.chain = run.catch(() => {});
    return run;
  }

  async decode(n) {
    const key = this.keyAtOrBefore(n);
    const needReset = !this.decoder || this.decoder.state !== 'configured' || this.pos < key - 1 || this.pos >= n || (this.pos >= 0 && this.keyAtOrBefore(this.pos) !== key);
    if (needReset) this.configure();
    const group = await this.group(key);
    const base = this.samples[key].offset;
    // Frames before n in the group are decoded and dropped; frame n is awaited.
    const wanted = new Promise((resolve) => this.waiters.set(n, resolve));
    for (let i = this.pos < key ? key : this.pos + 1; i <= n; i += 1) {
      const s = this.samples[i];
      this.decoder.decode(new EncodedVideoChunk({
        type: s.key ? 'key' : 'delta',
        timestamp: i * 1000,
        data: group.subarray(s.offset - base, s.offset - base + s.size),
      }));
    }
    this.pos = n;
    const timeout = new Promise((r) => setTimeout(() => r(null), OUTPUT_WAIT_MS));
    let frame = await Promise.race([wanted, timeout]);
    if (!frame) {
      // The decoder holds frames back for lack of more input: flush, which
      // costs a restart from the key frame next time.
      await this.decoder.flush().catch(() => {});
      this.pos = -1;
      frame = await Promise.race([wanted, new Promise((r) => setTimeout(() => r(null), OUTPUT_WAIT_MS))]);
    }
    this.waiters.delete(n);
    if (this.error) {
      const e = this.error;
      this.error = null;
      this.pos = -1;
      throw new Error(`video decode failed: ${e.message}`);
    }
    if (!frame) throw new Error(`the decoder produced no picture for frame ${n}`);
    return frame;
  }

  close() {
    if (this.decoder && this.decoder.state !== 'closed') this.decoder.close();
  }
}
