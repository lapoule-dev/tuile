// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

// The three stacked pictures on one WebGL2 canvas: top = before (or new, when
// blinked), middle = the difference, bottom = new. All three show the same
// region of the picture (one shared view: zoom and pan). The difference is
// computed on the GPU, on the two decoded frames, in a fragment shader:
//
//   d = max over the colour channels of |before - new|     (0..1 of full range)
//   shown = ramp(clamp(d * gain, 0, 1))
//
// The gain is a control of the page, never a constant, and the scale is drawn
// beside it (`scaleLabel`): a difference of `1 / gain` of full range, that is
// `255 / gain` code values, is the top of the ramp. With "mark every
// difference" on, any non-zero difference is at least a visible dark red, so
// the smallest differences never vanish whatever the gain.
//
// Magnified (one source pixel or more per screen pixel) the pictures are
// sampled nearest-neighbour: a pixel is a pixel. The count of differing pixels
// and the pixel readout are exact, taken from the source pixels (`texelFetch`),
// never from the filtered display.

const VERT = `#version 300 es
in vec2 p;
void main() { gl_Position = vec4(p, 0.0, 1.0); }`;

const COMMON = `#version 300 es
precision highp float;
uniform sampler2D texBefore;
uniform sampler2D texNext;
out vec4 outColor;
`;

const DISPLAY = `${COMMON}
uniform int mode;          // 0 top (before, or new when blinked), 1 diff, 2 next
uniform bool topNext;
uniform float gain;
uniform bool markAny;
uniform bool missingBefore;
uniform bool missingNext;
uniform vec2 paneSize;     // device pixels
uniform vec2 srcSize;
uniform vec2 centre;       // source pixel at the pane's centre
uniform float scale;       // device pixels per source pixel
uniform float originY;     // the pane's bottom edge on the canvas

vec3 ramp(float v) {
  // black, deep violet, magenta, orange, white
  vec3 c0 = vec3(0.0), c1 = vec3(0.20, 0.03, 0.45), c2 = vec3(0.85, 0.12, 0.45),
       c3 = vec3(1.0, 0.65, 0.10), c4 = vec3(1.0);
  if (v < 0.25) return mix(c0, c1, v / 0.25);
  if (v < 0.5) return mix(c1, c2, (v - 0.25) / 0.25);
  if (v < 0.75) return mix(c2, c3, (v - 0.5) / 0.25);
  return mix(c3, c4, (v - 0.75) / 0.25);
}

vec3 hatch() {
  float s = mod(gl_FragCoord.x + gl_FragCoord.y, 16.0);
  return s < 8.0 ? vec3(0.13) : vec3(0.19);
}

void main() {
  vec2 local = vec2(gl_FragCoord.x, paneSize.y - (gl_FragCoord.y - originY));
  vec2 s = centre + (local - paneSize * 0.5) / scale;
  vec2 uv = s / srcSize;
  if (uv.x < 0.0 || uv.y < 0.0 || uv.x > 1.0 || uv.y > 1.0) { outColor = vec4(0.045, 0.045, 0.05, 1.0); return; }
  bool showNext = (mode == 2) || (mode == 0 && topNext);
  bool miss = (mode == 1) ? (missingBefore || missingNext) : (showNext ? missingNext : missingBefore);
  if (miss) { outColor = vec4(hatch(), 1.0); return; }
  vec3 a = texture(texBefore, uv).rgb;
  vec3 b = texture(texNext, uv).rgb;
  if (mode != 1) { outColor = vec4(showNext ? b : a, 1.0); return; }
  vec3 d = abs(a - b);
  float m = max(d.r, max(d.g, d.b));
  float v = clamp(m * gain, 0.0, 1.0);
  // Half a code value of the 8-bit picture is below the format's own step.
  if (markAny && m > 0.5 / 255.0) v = max(v, 0.2);
  outColor = vec4(ramp(v), 1.0);
}`;

// The difference in whole code values at every source pixel, for the count.
const STATS = `${COMMON}
void main() {
  ivec2 p = ivec2(gl_FragCoord.xy);
  vec3 a = texelFetch(texBefore, p, 0).rgb * 255.0;
  vec3 b = texelFetch(texNext, p, 0).rgb * 255.0;
  vec3 d = abs(round(a) - round(b));
  outColor = vec4(max(d.r, max(d.g, d.b)) / 255.0, d.r / 255.0, d.g / 255.0, d.b / 255.0);
}`;

function compile(gl: WebGL2RenderingContext, vs: string, fs: string): WebGLProgram {
  const sh = (type: number, src: string) => {
    const s = gl.createShader(type);
    if (!s) throw new Error('WebGL2 cannot create a shader');
    gl.shaderSource(s, src);
    gl.compileShader(s);
    if (!gl.getShaderParameter(s, gl.COMPILE_STATUS)) throw new Error(gl.getShaderInfoLog(s) ?? 'shader compilation failed');
    return s;
  };
  const prog = gl.createProgram();
  gl.attachShader(prog, sh(gl.VERTEX_SHADER, vs));
  gl.attachShader(prog, sh(gl.FRAGMENT_SHADER, fs));
  gl.bindAttribLocation(prog, 0, 'p');
  gl.linkProgram(prog);
  if (!gl.getProgramParameter(prog, gl.LINK_STATUS)) throw new Error(gl.getProgramInfoLog(prog) ?? 'shader link failed');
  return prog;
}

const DISPLAY_UNIFORMS = ['texBefore', 'texNext', 'mode', 'topNext', 'gain', 'markAny', 'missingBefore', 'missingNext', 'paneSize', 'srcSize', 'centre', 'scale', 'originY'] as const;
const STATS_UNIFORMS = ['texBefore', 'texNext'] as const;
type Uniforms<N extends string> = Record<N, WebGLUniformLocation | null>;

/** What `Renderer.draw` draws. */
export interface DrawView {
  gain: number;
  markAny: boolean;
  panes: { mode: number; topNext: boolean }[];
  missing: boolean[];
  dpr: number;
  centre: [number, number];
  scale: number;
}

export interface DifferenceStats {
  count: number;
  max: number;
  pixels: number;
  min: number;
}

interface StatsTarget {
  w: number;
  h: number;
  tex: WebGLTexture;
  fbo: WebGLFramebuffer;
  buf: Uint8Array;
}

export class Renderer {
  readonly canvas: HTMLCanvasElement;
  readonly gl: WebGL2RenderingContext;
  readonly display: WebGLProgram;
  readonly stats: WebGLProgram;
  readonly u: Uniforms<(typeof DISPLAY_UNIFORMS)[number]>;
  readonly us: Uniforms<(typeof STATS_UNIFORMS)[number]>;
  readonly tex: [WebGLTexture, WebGLTexture];
  have: [boolean, boolean] = [false, false];
  src: [number, number] = [0, 0];
  statsTarget: StatsTarget | null = null;
  readonly readFbo: WebGLFramebuffer;

  constructor(canvas: HTMLCanvasElement) {
    this.canvas = canvas;
    const gl = canvas.getContext('webgl2', { antialias: false, preserveDrawingBuffer: true });
    if (!gl) throw new Error('this browser has no WebGL2: the difference cannot be computed on the GPU');
    this.gl = gl;
    this.display = compile(gl, VERT, DISPLAY);
    this.stats = compile(gl, VERT, STATS);
    const uni = <N extends string>(prog: WebGLProgram, names: readonly N[]) => Object.fromEntries(names.map((n) => [n, gl.getUniformLocation(prog, n)])) as Uniforms<N>;
    this.u = uni(this.display, DISPLAY_UNIFORMS);
    this.us = uni(this.stats, STATS_UNIFORMS);
    const buf = gl.createBuffer();
    gl.bindBuffer(gl.ARRAY_BUFFER, buf);
    gl.bufferData(gl.ARRAY_BUFFER, new Float32Array([-1, -1, 1, -1, -1, 1, 1, 1]), gl.STATIC_DRAW);
    gl.enableVertexAttribArray(0);
    gl.vertexAttribPointer(0, 2, gl.FLOAT, false, 0, 0);
    this.tex = [this.makeTexture(0), this.makeTexture(1)];
    this.readFbo = gl.createFramebuffer();
  }

  makeTexture(unit: number): WebGLTexture {
    const gl = this.gl;
    const t = gl.createTexture();
    gl.activeTexture(gl.TEXTURE0 + unit);
    gl.bindTexture(gl.TEXTURE_2D, t);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_S, gl.CLAMP_TO_EDGE);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_T, gl.CLAMP_TO_EDGE);
    return t;
  }

  /** Upload a decoded frame into side 0 (before) or 1 (new). The frame stays the caller's to close. */
  upload(side: 0 | 1, frame: VideoFrame): void {
    const gl = this.gl;
    gl.activeTexture(gl.TEXTURE0 + side);
    gl.bindTexture(gl.TEXTURE_2D, this.tex[side]);
    gl.texImage2D(gl.TEXTURE_2D, 0, gl.RGBA, gl.RGBA, gl.UNSIGNED_BYTE, frame);
    this.have[side] = true;
    this.src = [frame.displayWidth, frame.displayHeight];
  }

  /**
   * Draw the panes, top to bottom: `view.panes` is [{ mode, topNext }] (mode 0 before, 1 difference, 2 new; topNext shows New in a mode-0 pane).
   * `view.missing`: per side, no frame at this instant; `centre`: source pixels; `scale`: CSS px per source px.
   * The canvas is `panes.length` panes tall.
   */
  draw(view: DrawView): void {
    const gl = this.gl;
    const dpr = view.dpr;
    const w = this.canvas.width;
    const n = view.panes.length;
    const h = this.canvas.height / n;
    const magnified = view.scale * dpr >= 1;
    for (let unit = 0; unit < 2; unit += 1) {
      gl.activeTexture(gl.TEXTURE0 + unit);
      gl.bindTexture(gl.TEXTURE_2D, this.tex[unit]);
      const f = magnified ? gl.NEAREST : gl.LINEAR;
      gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MIN_FILTER, f);
      gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MAG_FILTER, f);
    }
    gl.useProgram(this.display);
    gl.bindFramebuffer(gl.FRAMEBUFFER, null);
    gl.uniform1i(this.u.texBefore, 0);
    gl.uniform1i(this.u.texNext, 1);
    gl.disable(gl.SCISSOR_TEST);
    gl.clearColor(0.07, 0.07, 0.08, 1);
    gl.clear(gl.COLOR_BUFFER_BIT);
    gl.uniform1f(this.u.gain, view.gain);
    gl.uniform1i(this.u.markAny, view.markAny ? 1 : 0);
    gl.uniform1i(this.u.missingBefore, view.missing[0] || !this.have[0] ? 1 : 0);
    gl.uniform1i(this.u.missingNext, view.missing[1] || !this.have[1] ? 1 : 0);
    gl.uniform2f(this.u.paneSize, w, h);
    gl.uniform2f(this.u.srcSize, this.src[0] || 1, this.src[1] || 1);
    gl.uniform2f(this.u.centre, view.centre[0], view.centre[1]);
    gl.uniform1f(this.u.scale, view.scale * dpr);
    // GL's origin is the bottom: pane 0 (top) is the highest.
    view.panes.forEach((p, i) => {
      const y = (n - 1 - i) * h;
      gl.viewport(0, y, w, h);
      gl.uniform1f(this.u.originY, y);
      gl.uniform1i(this.u.mode, p.mode);
      gl.uniform1i(this.u.topNext, p.topNext ? 1 : 0);
      gl.drawArrays(gl.TRIANGLE_STRIP, 0, 4);
    });
  }

  /**
   * How many source pixels differ between the two frames, and the largest
   * difference in code values (0 to 255, over the colour channels): exact, from
   * the source pixels. Null until both frames are uploaded.
   */
  difference(min = 1): DifferenceStats | null {
    const gl = this.gl;
    if (!this.have[0] || !this.have[1]) return null;
    const [w, h] = this.src;
    if (!this.statsTarget || this.statsTarget.w !== w || this.statsTarget.h !== h) {
      if (this.statsTarget) {
        gl.deleteTexture(this.statsTarget.tex);
        gl.deleteFramebuffer(this.statsTarget.fbo);
      }
      const tex = gl.createTexture();
      gl.activeTexture(gl.TEXTURE2);
      gl.bindTexture(gl.TEXTURE_2D, tex);
      gl.texImage2D(gl.TEXTURE_2D, 0, gl.RGBA8, w, h, 0, gl.RGBA, gl.UNSIGNED_BYTE, null);
      const fbo = gl.createFramebuffer();
      gl.bindFramebuffer(gl.FRAMEBUFFER, fbo);
      gl.framebufferTexture2D(gl.FRAMEBUFFER, gl.COLOR_ATTACHMENT0, gl.TEXTURE_2D, tex, 0);
      this.statsTarget = { w, h, tex, fbo, buf: new Uint8Array(w * h * 4) };
    }
    const t = this.statsTarget;
    gl.bindFramebuffer(gl.FRAMEBUFFER, t.fbo);
    gl.useProgram(this.stats);
    gl.uniform1i(this.us.texBefore, 0);
    gl.uniform1i(this.us.texNext, 1);
    gl.viewport(0, 0, w, h);
    gl.disable(gl.BLEND);
    gl.drawArrays(gl.TRIANGLE_STRIP, 0, 4);
    gl.readPixels(0, 0, w, h, gl.RGBA, gl.UNSIGNED_BYTE, t.buf);
    gl.bindFramebuffer(gl.FRAMEBUFFER, null);
    return countDifferences(t.buf, w * h, min);
  }

  /** The value of one source pixel of a side, [r, g, b] in code values, or null. */
  readPixel(side: 0 | 1, x: number, y: number): [number, number, number] | null {
    const gl = this.gl;
    if (!this.have[side]) return null;
    gl.bindFramebuffer(gl.FRAMEBUFFER, this.readFbo);
    gl.framebufferTexture2D(gl.FRAMEBUFFER, gl.COLOR_ATTACHMENT0, gl.TEXTURE_2D, this.tex[side], 0);
    const out = new Uint8Array(4);
    gl.readPixels(x, y, 1, 1, gl.RGBA, gl.UNSIGNED_BYTE, out);
    gl.bindFramebuffer(gl.FRAMEBUFFER, null);
    return [out[0], out[1], out[2]];
  }

  /** Size the canvas to `count` panes of `paneW` x `paneH` device pixels. */
  resize(paneW: number, paneH: number, count = 3): void {
    if (this.canvas.width !== paneW || this.canvas.height !== paneH * count) {
      this.canvas.width = paneW;
      this.canvas.height = paneH * count;
    }
  }
}

/** From the stats pass's RGBA bytes (the max channel difference is in R): the pixels differing by at least `min` code values, and the largest difference among them. Pure. */
export function countDifferences(rgba: ArrayLike<number>, pixels: number, min = 1): DifferenceStats {
  let count = 0;
  let max = 0;
  for (let i = 0; i < pixels; i += 1) {
    const d = rgba[i * 4];
    if (d >= min) {
      count += 1;
      if (d > max) max = d;
    }
  }
  return { count, max, pixels, min };
}

/** Text of the difference count: "nothing differs" is a number, not an impression. */
export function differenceLabel(stats: DifferenceStats | null): string {
  if (!stats) return 'no frames to compare';
  if (stats.count === 0) return `0 pixels differ by ${stats.min} or more code value${stats.min === 1 ? '' : 's'}`;
  const pct = (100 * stats.count) / stats.pixels;
  return `${stats.count.toLocaleString('en')} px differ (${pct < 0.01 ? '<0.01' : pct.toFixed(pct < 1 ? 2 : 1)} %), largest ${stats.max} of 255 (counting differences of ${stats.min}+)`;
}

/** The difference between two pixel values, per channel and the largest, in code values. */
export function pixelDifference(a: number[], b: number[]): { d: number[]; max: number } {
  const d = a.map((v, i) => Math.abs(v - b[i]));
  return { d, max: Math.max(...d) };
}

/** The scale line shown beside the gain: what the top of the ramp stands for. */
export function scaleLabel(gain: number): string {
  const codes = 255 / gain;
  const text = codes >= 10 ? codes.toFixed(0) : codes.toFixed(1);
  return `full scale = ${text} of 255 code values`;
}

/** Gain from the slider's 0..1 position: logarithmic, 1x to 255x. */
export function gainFromSlider(x: number): number {
  return Math.round(Math.pow(255, x) * 10) / 10;
}
export function sliderFromGain(g: number): number {
  return Math.log(Math.max(1, Math.min(255, g))) / Math.log(255);
}
