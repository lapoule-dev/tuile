// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

// The sample table of `frames.mp4`, read without downloading the file: the
// top-level boxes are walked with small range requests, only `moov` is
// fetched and handed to the demuxer, and the samples are located by offset
// and size so a group of pictures can be fetched alone.
//
// The file the bench writes has no B-frames, so sample n in decode order is
// drawn frame n.

import { createFile } from 'mp4box';

const u32 = (b, o) => new DataView(b.buffer, b.byteOffset, b.byteLength).getUint32(o);

/** Fetch bytes [start, end) of a URL with a range request. Returns { bytes, total }. */
export async function fetchRange(url, start, end, fetchFn = fetch) {
  const res = await fetchFn(url, { headers: { range: `bytes=${start}-${end - 1}` } });
  if (res.status !== 206 && res.status !== 200) throw new Error(`${url}: range ${start}-${end - 1} answered ${res.status}`);
  const buf = new Uint8Array(await res.arrayBuffer());
  if (res.status === 200) {
    // The server ignored the range: it sent the whole file. Slice what was asked.
    return { bytes: buf.subarray(start, end), total: buf.length };
  }
  const m = /\/(\d+)$/.exec(res.headers.get('content-range') ?? '');
  return { bytes: buf, total: m ? Number(m[1]) : null };
}

/** Locate the `moov` box: { offset, size } by walking the top-level boxes. */
export async function findMoov(url, fetchFn = fetch) {
  let offset = 0;
  let total = Infinity;
  while (offset < total) {
    const { bytes, total: t } = await fetchRange(url, offset, offset + 16, fetchFn);
    if (t !== null) total = t;
    if (bytes.length < 8) break;
    let size = u32(bytes, 0);
    const type = String.fromCharCode(...bytes.subarray(4, 8));
    if (size === 1) size = Number(new DataView(bytes.buffer, bytes.byteOffset).getBigUint64(8));
    if (size === 0) size = total - offset;
    if (type === 'moov') return { offset, size, total };
    if (size < 8) break;
    offset += size;
  }
  throw new Error(`${url}: no moov box found`);
}

/** The avcC configuration record inside a moov, found by its type, and the codec string it gives. */
export function avcConfig(moov) {
  for (let i = 4; i + 4 <= moov.length; i += 1) {
    if (moov[i] === 0x61 && moov[i + 1] === 0x76 && moov[i + 2] === 0x63 && moov[i + 3] === 0x43) {
      const size = u32(moov, i - 4);
      const body = moov.slice(i + 4, i - 4 + size);
      const hex = (v) => v.toString(16).padStart(2, '0');
      return { description: body, codec: `avc1.${hex(body[1])}${hex(body[2])}${hex(body[3])}` };
    }
  }
  throw new Error('the video is not H.264 (no avcC box): the bench writes H.264');
}

/** Refuse a file where sample n would not be drawn frame n. */
export function checkSamples(samples) {
  if (!samples.length) throw new Error('frames.mp4 has no samples');
  for (let i = 1; i < samples.length; i += 1) {
    if (samples[i].cts < samples[i - 1].cts) {
      throw new Error('frames.mp4 reorders its samples (B-frames): sample n is not drawn frame n');
    }
  }
  if (!samples[0].key) throw new Error('frames.mp4 does not start on a key frame');
}

/**
 * Open `frames.mp4`: its sample table and decoder configuration.
 * Returns { width, height, codec, description, samples: [{ offset, size, key }] }.
 */
export async function openIndex(url, fetchFn = fetch) {
  const { offset, size } = await findMoov(url, fetchFn);
  const { bytes: moov } = await fetchRange(url, offset, offset + size, fetchFn);
  // The demuxer wants the file type box first, then the movie box; it needs
  // nothing else to build its sample table.
  const head = (await fetchRange(url, 0, 8, fetchFn)).bytes;
  const ftypSize = String.fromCharCode(...head.subarray(4, 8)) === 'ftyp' ? u32(head, 0) : 0;
  const ftyp = ftypSize ? (await fetchRange(url, 0, ftypSize, fetchFn)).bytes : new Uint8Array(0);
  const joined = new Uint8Array(ftyp.length + moov.length);
  joined.set(ftyp, 0);
  joined.set(moov, ftyp.length);
  const file = createFile();
  const buf = joined.buffer;
  buf.fileStart = 0;
  file.appendBuffer(buf);
  file.flush();
  const info = file.getInfo();
  const track = info.videoTracks[0];
  if (!track) throw new Error(`${url}: no video track`);
  const raw = file.getTrackSamplesInfo(track.id);
  const samples = raw.map((s) => ({ offset: s.offset, size: s.size, key: !!s.is_sync, cts: s.cts, dts: s.dts }));
  checkSamples(samples);
  return { width: track.video.width, height: track.video.height, ...avcConfig(moov), samples };
}
