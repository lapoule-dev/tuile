// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

// The three stacked pictures on one WebGL2 canvas: top = before, middle = the
// difference, bottom = new. The difference is computed on the GPU, on the two
// decoded frames, in a fragment shader:
//
//   d = max over the colour channels of |before - new|     (0..1 of full range)
//   shown = ramp(clamp(d * gain, 0, 1))
//
// The gain is a control of the page, never a constant, and the scale is drawn
// beside it (`scaleLabel`): a difference of `1 / gain` of full range, that is
// `255 / gain` code values, is the top of the ramp. With "mark every
// difference" on, any non-zero difference is at least a visible dark red, so
// the smallest differences never vanish whatever the gain.

const VERT = `#version 300 es
in vec2 p;
out vec2 uv;
void main() {
  uv = vec2(p.x * 0.5 + 0.5, 0.5 - p.y * 0.5); // y down: the picture's top row is row 0
  gl_Position = vec4(p, 0.0, 1.0);
}`;

const FRAG = `#version 300 es
precision highp float;
uniform sampler2D texBefore;
uniform sampler2D texNext;
uniform int mode;          // 0 before, 1 diff, 2 next
uniform float gain;
uniform bool markAny;
uniform bool missingBefore;
uniform bool missingNext;
in vec2 uv;
out vec4 outColor;

vec3 ramp(float v) {
  // black, deep violet, magenta, orange, white
  vec3 c0 = vec3(0.0), c1 = vec3(0.20, 0.03, 0.45), c2 = vec3(0.85, 0.12, 0.45),
       c3 = vec3(1.0, 0.65, 0.10), c4 = vec3(1.0);
  if (v < 0.25) return mix(c0, c1, v / 0.25);
  if (v < 0.5) return mix(c1, c2, (v - 0.25) / 0.25);
  if (v < 0.75) return mix(c2, c3, (v - 0.5) / 0.25);
  return mix(c3, c4, (v - 0.75) / 0.25);
}

vec3 hatch(vec3 base) {
  float s = mod(gl_FragCoord.x + gl_FragCoord.y, 16.0);
  return s < 8.0 ? vec3(0.13) : vec3(0.19);
}

void main() {
  bool miss = (mode == 0 && missingBefore) || (mode == 2 && missingNext) || (mode == 1 && (missingBefore || missingNext));
  if (miss) { outColor = vec4(hatch(vec3(0.0)), 1.0); return; }
  vec3 a = texture(texBefore, uv).rgb;
  vec3 b = texture(texNext, uv).rgb;
  if (mode == 0) { outColor = vec4(a, 1.0); return; }
  if (mode == 2) { outColor = vec4(b, 1.0); return; }
  vec3 d = abs(a - b);
  float m = max(d.r, max(d.g, d.b));
  float v = clamp(m * gain, 0.0, 1.0);
  // Half a code value of the 8-bit picture is below the format's own step.
  if (markAny && m > 0.5 / 255.0) v = max(v, 0.2);
  outColor = vec4(ramp(v), 1.0);
}`;

export class Renderer {
  /** @param {HTMLCanvasElement} canvas */
  constructor(canvas) {
    this.canvas = canvas;
    const gl = canvas.getContext('webgl2', { antialias: false, preserveDrawingBuffer: true });
    if (!gl) throw new Error('this browser has no WebGL2: the difference cannot be computed on the GPU');
    this.gl = gl;
    const sh = (type, src) => {
      const s = gl.createShader(type);
      gl.shaderSource(s, src);
      gl.compileShader(s);
      if (!gl.getShaderParameter(s, gl.COMPILE_STATUS)) throw new Error(gl.getShaderInfoLog(s));
      return s;
    };
    const prog = gl.createProgram();
    gl.attachShader(prog, sh(gl.VERTEX_SHADER, VERT));
    gl.attachShader(prog, sh(gl.FRAGMENT_SHADER, FRAG));
    gl.linkProgram(prog);
    if (!gl.getProgramParameter(prog, gl.LINK_STATUS)) throw new Error(gl.getProgramInfoLog(prog));
    gl.useProgram(prog);
    this.u = Object.fromEntries(
      ['texBefore', 'texNext', 'mode', 'gain', 'markAny', 'missingBefore', 'missingNext'].map((n) => [n, gl.getUniformLocation(prog, n)]),
    );
    const buf = gl.createBuffer();
    gl.bindBuffer(gl.ARRAY_BUFFER, buf);
    gl.bufferData(gl.ARRAY_BUFFER, new Float32Array([-1, -1, 1, -1, -1, 1, 1, 1]), gl.STATIC_DRAW);
    const loc = gl.getAttribLocation(prog, 'p');
    gl.enableVertexAttribArray(loc);
    gl.vertexAttribPointer(loc, 2, gl.FLOAT, false, 0, 0);
    this.tex = [this.makeTexture(0), this.makeTexture(1)];
    gl.uniform1i(this.u.texBefore, 0);
    gl.uniform1i(this.u.texNext, 1);
    this.size = [0, 0];
    this.have = [false, false];
  }

  makeTexture(unit) {
    const gl = this.gl;
    const t = gl.createTexture();
    gl.activeTexture(gl.TEXTURE0 + unit);
    gl.bindTexture(gl.TEXTURE_2D, t);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MIN_FILTER, gl.NEAREST);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MAG_FILTER, gl.NEAREST);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_S, gl.CLAMP_TO_EDGE);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_T, gl.CLAMP_TO_EDGE);
    return t;
  }

  /** Upload a decoded frame into side 0 (before) or 1 (new). The frame stays the caller's to close. */
  upload(side, frame) {
    const gl = this.gl;
    gl.activeTexture(gl.TEXTURE0 + side);
    gl.bindTexture(gl.TEXTURE_2D, this.tex[side]);
    gl.texImage2D(gl.TEXTURE_2D, 0, gl.RGBA, gl.RGBA, gl.UNSIGNED_BYTE, frame);
    this.have[side] = true;
  }

  /**
   * Draw the three panes: `view` = { gain, markAny, missing: [bool, bool] }.
   * The canvas is three panes tall.
   */
  draw(view) {
    const gl = this.gl;
    const w = this.canvas.width;
    const h = this.canvas.height / 3;
    gl.disable(gl.SCISSOR_TEST);
    gl.clearColor(0.07, 0.07, 0.08, 1);
    gl.clear(gl.COLOR_BUFFER_BIT);
    gl.uniform1f(this.u.gain, view.gain);
    gl.uniform1i(this.u.markAny, view.markAny ? 1 : 0);
    gl.uniform1i(this.u.missingBefore, view.missing[0] || !this.have[0] ? 1 : 0);
    gl.uniform1i(this.u.missingNext, view.missing[1] || !this.have[1] ? 1 : 0);
    // GL's origin is the bottom: pane 0 (before) is the top.
    for (let pane = 0; pane < 3; pane += 1) {
      gl.viewport(0, Math.round((2 - pane) * h), w, Math.round(h));
      gl.uniform1i(this.u.mode, pane);
      gl.drawArrays(gl.TRIANGLE_STRIP, 0, 4);
    }
  }

  /** Size the canvas to three panes of `paneW` x `paneH` device pixels. */
  resize(paneW, paneH) {
    if (this.canvas.width !== paneW || this.canvas.height !== paneH * 3) {
      this.canvas.width = paneW;
      this.canvas.height = paneH * 3;
    }
  }
}

/** The scale line shown beside the gain: what the top of the ramp stands for. */
export function scaleLabel(gain) {
  const codes = 255 / gain;
  const text = codes >= 10 ? codes.toFixed(0) : codes.toFixed(1);
  return `full scale = ${text} of 255 code values`;
}

/** Gain from the slider's 0..1 position: logarithmic, 1x to 255x. */
export function gainFromSlider(x) {
  return Math.round(Math.pow(255, x) * 10) / 10;
}
export function sliderFromGain(g) {
  return Math.log(Math.max(1, Math.min(255, g))) / Math.log(255);
}
