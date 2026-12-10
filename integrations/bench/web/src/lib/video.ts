// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

// The run's pictures: the `/video` topic of its `session.mcap`
// (docs/23-flight-bench.md, section 3.4), decoded frame-exactly with the
// browser's WebCodecs `VideoDecoder`. A `<video>` seek is not frame-exact and
// is not used.
//
// Schema `foxglove.CompressedVideo`, JSON: `{ "timestamp": { "sec", "nsec" },
// "frame_id": "globe", "format": "h264", "data": "<base64>" }`, `data` one
// whole H.264 access unit, Annex B. No B-frames; one message per captured
// drawn frame, in drawn order; SPS and PPS in band on every key frame (the
// codec string `avc1.PPCCLL` comes from the first key frame's SPS). The
// message's MCAP `sequence` is the drawn frame and its log time that frame ×
// `NANOS_PER_FRAME`. Key frames: frame 0, every frame with `frame mod gop ==
// 0` (`gop` = the manifest's `capture.gop`), and the first frame captured
// after a gap.
//
// To show drawn frame n: read `/video` through the file's message index from
// the log time of frame `gop · ⌊n / gop⌋` to n's, start at the last key
// frame in it (a post-gap one may come later than the cadence's), and decode
// forward to n. Only the chunks of the file holding those messages are
// fetched.

import type { McapIndexedReader } from '@mcap/core';
import { fail, str } from './decode.ts';
import { NANOS_PER_FRAME } from './session.ts';

export const VIDEO_TOPIC = '/video';

/** One drawn frame's encoded picture. */
export interface VideoChunk {
  frame: number;
  keyframe: boolean;
  data: Uint8Array;
}

function base64(text: string): Uint8Array {
  const bin = atob(text);
  const out = new Uint8Array(bin.length);
  for (let i = 0; i < bin.length; i += 1) out[i] = bin.charCodeAt(i);
  return out;
}

/** The encoded bytes of one video message; refuses a format other than H.264. */
export function decodeVideoMessage(value: Record<string, unknown>): Uint8Array {
  const format = str(value, 'format', VIDEO_TOPIC);
  if (format !== 'h264') fail(`${VIDEO_TOPIC} is ${format}, not h264: the bench writes H.264`);
  return base64(str(value, 'data', VIDEO_TOPIC));
}

/** The NAL units of an Annex B access unit, without their start codes. */
export function nalUnits(annexB: Uint8Array): Uint8Array[] {
  const starts: { at: number; len: number }[] = [];
  for (let i = 0; i + 2 < annexB.length; i += 1) {
    if (annexB[i] !== 0 || annexB[i + 1] !== 0) continue;
    if (annexB[i + 2] === 1) {
      starts.push({ at: i, len: 3 });
      i += 2;
    } else if (annexB[i + 2] === 0 && annexB[i + 3] === 1) {
      starts.push({ at: i, len: 4 });
      i += 3;
    }
  }
  return starts.map((s, k) => annexB.subarray(s.at + s.len, k + 1 < starts.length ? starts[k + 1].at : annexB.length));
}

const nalType = (nal: Uint8Array) => nal[0] & 0x1f;

/** Whether an access unit decodes alone: it holds an IDR slice (NAL type 5). */
export function isKeyframe(annexB: Uint8Array): boolean {
  return nalUnits(annexB).some((n) => n.length > 0 && nalType(n) === 5);
}

/** The codec string (`avc1.PPCCLL`) a key frame's sequence parameter set gives; refuses a key frame without one. */
export function codecOf(keyframe: Uint8Array): string {
  const sps = nalUnits(keyframe).find((n) => n.length >= 4 && nalType(n) === 7);
  if (!sps) return fail(`a ${VIDEO_TOPIC} key frame carries no sequence parameter set: it cannot start a decoder`);
  const hex = (v: number) => v.toString(16).padStart(2, '0');
  return `avc1.${hex(sps[1])}${hex(sps[2])}${hex(sps[3])}`;
}

/** The log time of drawn frame n's video message. */
export const stampOf = (frame: number): bigint => BigInt(frame) * NANOS_PER_FRAME;

/** Where to start reading for frame n: the cadence's key frame at or before it, `gop · ⌊n / gop⌋`; frame n itself when the gop is not known (then the reader looks back for a key frame). */
export function cadenceKey(n: number, gop: number | undefined): number {
  return gop && Number.isInteger(gop) && gop > 0 ? gop * Math.floor(n / gop) : n;
}

/** The drawn frame a video message shows: its sequence, which its log time must agree with. */
export function frameOf(sequence: number, logTime: bigint): number {
  if (stampOf(sequence) !== logTime) fail(`a ${VIDEO_TOPIC} message of sequence ${sequence} has log time ${logTime}, not ${stampOf(sequence)}: its frame cannot be told`);
  return sequence;
}

/**
 * The messages to feed the decoder for frame `n`, from chunks in frame
 * order: from the last key frame at or before `n` to `n`. When the decoder
 * already holds frame `pos` of that same run of frames, before `n`, only the
 * frames after it, without a reset. Refuses when `n` was not captured or no
 * key frame precedes it.
 */
export function feedPlan(chunks: VideoChunk[], pos: number, n: number): { reset: boolean; feed: VideoChunk[] } {
  const at = chunks.findIndex((c) => c.frame === n);
  if (at < 0) return fail(`frame ${n} was not captured: ${VIDEO_TOPIC} has no message for it`);
  let key = at;
  while (key >= 0 && !chunks[key].keyframe) key -= 1;
  if (key < 0) return fail(`no ${VIDEO_TOPIC} key frame at or before frame ${n}`);
  for (let i = key + 1; i <= at; i += 1) {
    if (chunks[i].frame !== chunks[i - 1].frame + 1) fail(`${VIDEO_TOPIC} goes from frame ${chunks[i - 1].frame} to ${chunks[i].frame} without a key frame`);
  }
  const reset = !(pos >= chunks[key].frame && pos < n);
  return { reset, feed: chunks.slice(reset ? key : at - (n - pos) + 1, at + 1) };
}

async function* messages(reader: McapIndexedReader, args: { endingAt?: bigint; startingAt?: bigint; reverse?: boolean }): AsyncGenerator<VideoChunk> {
  const utf8 = new TextDecoder();
  for await (const m of reader.readMessages({ topics: [VIDEO_TOPIC], ...args })) {
    let value: unknown;
    try {
      value = JSON.parse(utf8.decode(m.data));
    } catch {
      return fail(`a ${VIDEO_TOPIC} message is not JSON`);
    }
    if (typeof value !== 'object' || value === null) return fail(`a ${VIDEO_TOPIC} message is not a JSON object`);
    const data = decodeVideoMessage(value as Record<string, unknown>);
    yield { frame: frameOf(m.sequence, m.logTime), keyframe: isKeyframe(data), data };
  }
}

/** The last key frame at or before frame n, read backwards through the index; null when there is none. */
export async function keyAtOrBefore(reader: McapIndexedReader, n: number): Promise<number | null> {
  for await (const c of messages(reader, { endingAt: stampOf(n), reverse: true })) if (c.keyframe) return c.frame;
  return null;
}

/** The chunks from the key frame at or before frame `n` to `n`, in frame order: from the cadence's key frame, else looking back for one. */
export async function readUpTo(reader: McapIndexedReader, n: number, gop: number | undefined): Promise<VideoChunk[]> {
  const read = async (from: number) => {
    const out: VideoChunk[] = [];
    for await (const c of messages(reader, { startingAt: stampOf(from), endingAt: stampOf(n) })) out.push(c);
    return out;
  };
  const chunks = await read(cadenceKey(n, gop));
  if (chunks.some((c) => c.keyframe)) return chunks;
  const key = await keyAtOrBefore(reader, n);
  if (key === null) return fail(`no ${VIDEO_TOPIC} key frame at or before frame ${n}`);
  return read(key);
}

const OUTPUT_WAIT_MS = 400;

/** Frame-exact pictures of a run from its session's `/video`: frame n is drawn frame n. */
export class VideoSource {
  readonly count: number;
  readonly #reader: McapIndexedReader;
  readonly #gop: number | undefined;
  readonly #codec: string;
  #decoder: VideoDecoder | null = null;
  #pos = -1; // the last frame fed, or -1: the decoder needs a key frame
  #waiters = new Map<number, (f: VideoFrame) => void>();
  #chain: Promise<unknown> = Promise.resolve();
  #error: DOMException | null = null;

  private constructor(reader: McapIndexedReader, frames: number, gop: number | undefined, codec: string) {
    this.#reader = reader;
    this.#gop = gop;
    this.#codec = codec;
    this.count = frames;
  }

  /** Open the video of a session of `frames` drawn frames, key frames every `gop` (the manifest's `capture.gop`). */
  static async open(reader: McapIndexedReader, frames: number, gop: number | undefined): Promise<VideoSource> {
    if (typeof VideoDecoder === 'undefined') {
      throw new Error('this browser has no WebCodecs video decoder (VideoDecoder): the comparison cannot decode frames');
    }
    if (![...reader.channelsById.values()].some((c) => c.topic === VIDEO_TOPIC)) throw new Error(`session.mcap has no ${VIDEO_TOPIC} topic: the run kept no pictures`);
    let first: VideoChunk | null = null;
    for await (const c of messages(reader, {})) {
      first = c;
      break;
    }
    if (!first?.keyframe) return fail(`${VIDEO_TOPIC} does not start on a key frame`);
    const codec = codecOf(first.data);
    const support = await VideoDecoder.isConfigSupported({ codec });
    if (!support.supported) throw new Error(`this browser cannot decode ${codec}`);
    return new VideoSource(reader, frames, gop, codec);
  }

  #configure(): VideoDecoder {
    if (this.#decoder && this.#decoder.state !== 'closed') this.#decoder.close();
    const decoder = new VideoDecoder({
      output: (frame) => {
        const n = Math.round(frame.timestamp / 1000);
        const w = this.#waiters.get(n);
        if (w) {
          this.#waiters.delete(n);
          w(frame);
        } else {
          frame.close();
        }
      },
      error: (e) => {
        this.#error = e;
      },
    });
    decoder.configure({ codec: this.#codec, optimizeForLatency: true });
    this.#decoder = decoder;
    this.#pos = -1;
    return decoder;
  }

  /** Decoded frame n as a `VideoFrame`; the caller closes it. Calls are serialised: the decoder holds the state of one position. */
  frame(n: number): Promise<VideoFrame> {
    if (!(n >= 0 && n < this.count)) return Promise.reject(new RangeError(`frame ${n} is outside 0..${this.count - 1}`));
    const run = this.#chain.then(() => this.#decode(n));
    this.#chain = run.catch(() => {});
    return run;
  }

  async #decode(n: number): Promise<VideoFrame> {
    const chunks = await readUpTo(this.#reader, n, this.#gop);
    const live = this.#decoder !== null && this.#decoder.state === 'configured';
    const plan = feedPlan(chunks, live ? this.#pos : -1, n);
    const decoder = plan.reset || !this.#decoder ? this.#configure() : this.#decoder;
    const wanted = new Promise<VideoFrame>((resolve) => this.#waiters.set(n, resolve));
    for (const c of plan.feed) {
      decoder.decode(new EncodedVideoChunk({ type: c.keyframe ? 'key' : 'delta', timestamp: c.frame * 1000, data: c.data }));
    }
    this.#pos = n;
    const timeout = () => new Promise<null>((r) => setTimeout(() => r(null), OUTPUT_WAIT_MS));
    let frame = await Promise.race([wanted, timeout()]);
    if (!frame) {
      // The decoder holds frames back for lack of more input: flush, which
      // costs a restart from the key frame next time.
      await decoder.flush().catch(() => {});
      this.#pos = -1;
      frame = await Promise.race([wanted, timeout()]);
    }
    this.#waiters.delete(n);
    if (this.#error) {
      const e = this.#error;
      this.#error = null;
      this.#pos = -1;
      throw new Error(`video decode failed: ${e.message}`);
    }
    if (!frame) throw new Error(`the decoder produced no picture for frame ${n}`);
    return frame;
  }

  close(): void {
    if (this.#decoder && this.#decoder.state !== 'closed') this.#decoder.close();
  }
}
