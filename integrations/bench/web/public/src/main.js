// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

// The comparison page: before (top), difference (middle), new (bottom), with
// each run's anomaly strips along tape time.

import { frameAt, neighbourEpisode, stallThreshold, tapeRange } from './align.js';
import { gainFromSlider, Renderer, scaleLabel, sliderFromGain } from './diff.js';
import { FrameSource } from './frames.js';
import { formatSelection, parseSelection } from './state.js';
import { comparable, listRuns, listScenarios, loadRun } from './store.js';
import { anomalyStarts, describe, drawStrip, orderedStrips, sharedMax } from './timeline.js';

const $ = (id) => document.getElementById(id);
const SIDES = ['before', 'next'];
const SIDE_ID = { before: 'b', next: 'n' };

const query = new URLSearchParams(location.search);
const storeParam = query.get('store');
// The store is read through this origin only: a path, never another site.
const BASE = storeParam && /^\/[A-Za-z0-9._/-]*$/.test(storeParam) ? storeParam.replace(/\/$/, '') : '/store';

const app = {
  scenarios: {}, // scenario -> [digests]
  runs: {}, // version -> [run]
  sel: parseSelection(location.search),
  run: { before: null, next: null },
  source: { before: null, next: null },
  shown: { before: -2, next: -2 },
  starts: [],
  stall: { before: 0, next: 0 },
  tMax: 1,
  t: 0,
  playing: false,
  gain: 8,
  markAny: true,
  renderer: null,
  dirty: false,
  busy: false,
  refused: false,
  generation: 0,
};

function banner(message) {
  const b = $('banner');
  b.hidden = !message;
  b.textContent = message ?? '';
}

function fill(select, values, chosen, label = (v) => v) {
  select.replaceChildren(...values.map((v) => {
    const o = document.createElement('option');
    o.value = v;
    o.textContent = label(v);
    return o;
  }));
  if (chosen !== undefined && values.includes(chosen)) select.value = chosen;
}

function updateUrl() {
  const sel = {
    scenario: app.sel.scenario,
    digest: app.sel.digest,
    before: app.sel.before,
    next: app.sel.next,
    t: app.t,
    gain: app.gain,
  };
  try {
    history.replaceState(null, '', `?${formatSelection(sel)}${BASE === '/store' ? '' : `&store=${BASE}`}`);
  } catch { /* a sandboxed frame may refuse; the link is then simply not updated */ }
}
let urlTimer = 0;
function updateUrlSoon() {
  clearTimeout(urlTimer);
  urlTimer = setTimeout(updateUrl, 250);
}

// ---- selection ------------------------------------------------------------

async function init() {
  try {
    app.renderer = new Renderer($('gl'));
  } catch (e) {
    banner(e.message);
    return;
  }
  if (typeof VideoDecoder === 'undefined') {
    banner('This browser has no WebCodecs video decoder, so frames cannot be decoded. The anomaly strips still work. Use a current Chromium-based browser or Safari.');
  }
  try {
    app.scenarios = await listScenarios(BASE);
  } catch (e) {
    banner(`The store cannot be listed: ${e.message}`);
    return;
  }
  const names = Object.keys(app.scenarios);
  if (!names.length) {
    banner('The store has no runs.');
    return;
  }
  const entries = names.flatMap((n) => app.scenarios[n].map((d) => `${n}/${d}`));
  const want = app.sel.scenario && app.sel.digest ? `${app.sel.scenario}/${app.sel.digest}` : undefined;
  fill($('scenario'), entries, want, (e) => e.replace('/', ' · '));
  await chooseScenario(true);
}

async function chooseScenario(fromUrl) {
  const [scenario, digest] = $('scenario').value.split('/');
  app.sel.scenario = scenario;
  app.sel.digest = digest;
  try {
    app.runs = await listRuns(BASE, scenario, digest);
  } catch (e) {
    banner(`Runs cannot be listed: ${e.message}`);
    return;
  }
  const versions = Object.keys(app.runs).sort();
  if (!versions.length) {
    banner('No finished run for this scenario.');
    return;
  }
  const pick = (ref, fallback) => {
    const [v, r] = (ref ?? '').split('/');
    return app.runs[v] && app.runs[v].includes(r) ? [v, r] : fallback;
  };
  const [bv, br] = (fromUrl && pick(app.sel.before)) || [versions.at(-2) ?? versions[0], app.runs[versions.at(-2) ?? versions[0]].at(-1)];
  const last = versions.at(-1);
  const [nv, nr] = (fromUrl && pick(app.sel.next)) || [last, app.runs[last].at(-1)];
  fill($('b-version'), versions, bv);
  fill($('b-run'), app.runs[bv], br);
  fill($('n-version'), versions, nv);
  fill($('n-run'), app.runs[nv], nr);
  await apply(fromUrl ? app.sel.t : 0);
}

function onVersion(side) {
  const id = SIDE_ID[side];
  fill($(`${id}-run`), app.runs[$(`${id}-version`).value], undefined);
  $(`${id}-run`).value = app.runs[$(`${id}-version`).value].at(-1);
  return apply(app.t);
}

async function apply(t0) {
  const gen = ++app.generation;
  setPlaying(false);
  banner(null);
  const refs = {
    before: `${$('b-version').value}/${$('b-run').value}`,
    next: `${$('n-version').value}/${$('n-run').value}`,
  };
  app.sel.before = refs.before;
  app.sel.next = refs.next;
  const { scenario, digest } = app.sel;
  try {
    const loaded = await Promise.all(SIDES.map((s) => loadRun(BASE, `runs/${scenario}/${digest}/${refs[s]}`)));
    if (gen !== app.generation) return;
    SIDES.forEach((s, i) => { app.run[s] = loaded[i]; });
  } catch (e) {
    banner(e.message);
    return;
  }
  for (const s of SIDES) {
    if (app.source[s]) app.source[s].close();
    app.source[s] = null;
    app.shown[s] = -2;
  }
  const verdict = comparable(app.run.before.manifest, app.run.next.manifest);
  app.refused = !verdict.ok;
  const invalid = SIDES.filter((s) => !app.run[s].timeline.valid);
  const messages = [];
  if (!verdict.ok) messages.push(`These two runs are not shown against each other: ${verdict.reason}.`);
  messages.push(...verdict.warnings);
  for (const s of invalid) {
    messages.push(`${s === 'before' ? 'Before' : 'New'} run is INVALID (${app.run[s].timeline.reasons.join(', ') || 'no reason given'}): it is kept and shown, never counted in a comparison.`);
  }
  banner(messages.join(' '));
  const ranges = SIDES.map((s) => tapeRange(app.run[s].timeline.tape_s, app.run[s].timeline.frame_s));
  app.tMax = Math.max(...ranges.map((r) => r[1]));
  SIDES.forEach((s) => { app.stall[s] = stallThreshold(app.run[s].timeline.frame_s); });
  app.starts = SIDES.map((s) => anomalyStarts(app.run[s].timeline));
  app.t = Number.isFinite(t0) ? Math.min(Math.max(0, t0), app.tMax) : 0;
  $('scrub').max = String(app.tMax);
  buildStrips();
  layout();
  if (verdict.ok && typeof VideoDecoder !== 'undefined') {
    try {
      const sources = await Promise.all(SIDES.map((s) => FrameSource.open(app.run[s].videoUrl)));
      if (gen !== app.generation) { sources.forEach((x) => x.close()); return; }
      SIDES.forEach((s, i) => { app.source[s] = sources[i]; });
    } catch (e) {
      banner(`${$('banner').textContent} ${e.message}`.trim());
    }
  }
  updateInfo();
  requestRender();
  updateUrl();
}

// ---- strips ---------------------------------------------------------------

function buildStrips() {
  for (const side of SIDES) {
    const host = $(`strips-${SIDE_ID[side]}`);
    host.replaceChildren(...orderedStrips(app.run[side].timeline).map((strip) => {
      const row = document.createElement('div');
      row.className = 'strow';
      row.innerHTML = '<div class="lab"></div><canvas></canvas><div class="val"></div>';
      row.querySelector('.lab').textContent = strip.label;
      row.querySelector('.lab').title = `${strip.label}: per frame, along tape time (${strip.unit})`;
      const canvas = row.querySelector('canvas');
      const seek = (ev) => {
        const r = canvas.getBoundingClientRect();
        setTime(((ev.clientX - r.left) / r.width) * app.tMax);
      };
      canvas.addEventListener('pointerdown', (ev) => {
        canvas.setPointerCapture(ev.pointerId);
        seek(ev);
        const move = (e2) => seek(e2);
        canvas.addEventListener('pointermove', move);
        canvas.addEventListener('pointerup', () => canvas.removeEventListener('pointermove', move), { once: true });
      });
      return row;
    }));
  }
}

function drawStrips() {
  for (const side of SIDES) {
    const tl = app.run[side]?.timeline;
    if (!tl) continue;
    const rows = $(`strips-${SIDE_ID[side]}`).querySelectorAll('.strow');
    orderedStrips(tl).forEach((strip, i) => {
      const max = sharedMax(strip, SIDES.map((s) => app.run[s].timeline));
      drawStrip(rows[i].querySelector('canvas'), tl, strip, max, app.tMax, !tl.valid);
    });
  }
}

// ---- layout ---------------------------------------------------------------

function layout() {
  const run = app.run.before;
  if (!run) return;
  const [vw, vh] = run.manifest.render.viewport;
  const aspect = vw / vh;
  const stage = $('stage');
  const narrow = matchMedia('(max-width: 860px)').matches;
  const availH = stage.clientHeight - 16;
  const availW = stage.clientWidth - 24;
  let paneH = Math.floor(availH / 3);
  let paneW = Math.floor(paneH * aspect);
  const maxW = narrow ? availW : Math.floor(availW * 0.46);
  if (paneW > maxW) {
    paneW = maxW;
    paneH = Math.floor(paneW / aspect);
  }
  if (narrow) paneH = Math.max(paneH, 150);
  const dpr = window.devicePixelRatio || 1;
  app.renderer.resize(Math.round(paneW * dpr), Math.round(paneH * dpr));
  const gl = $('gl');
  gl.style.width = `${paneW}px`;
  gl.style.height = `${paneH * 3}px`;
  for (const id of ['b', 'd', 'n']) $(`panel-${id}`).style.height = `${paneH}px`;
  ['b', 'd', 'n'].forEach((id, i) => {
    $(`chip-${id}`).style.top = `${i * paneH + 6}px`;
  });
  $('nofr-b').style.top = `${paneH / 2 - 8}px`;
  $('nofr-n').style.top = `${2 * paneH + paneH / 2 - 8}px`;
  drawStrips();
  updateCursor();
  requestRender();
}

function updateCursor() {
  const canvas = $('strips-b').querySelector('canvas');
  const panels = $('panels');
  if (!canvas) return;
  const r = canvas.getBoundingClientRect();
  const p = panels.getBoundingClientRect();
  const x = r.left - p.left + (app.t / app.tMax) * r.width;
  const c = $('cursor');
  c.style.left = `${x}px`;
}

// ---- time and rendering ---------------------------------------------------

function setTime(t) {
  app.t = Math.min(Math.max(0, t), app.tMax);
  requestRender();
  updateUrlSoon();
}

function requestRender() {
  app.dirty = true;
  if (app.busy) return;
  app.busy = true;
  (async () => {
    try {
      while (app.dirty) {
        app.dirty = false;
        await renderOnce();
      }
    } catch (e) {
      banner(`${$('banner').textContent} ${e.message}`.trim());
    } finally {
      app.busy = false;
    }
  })();
}

function frames() {
  return SIDES.map((s) => {
    const tl = app.run[s].timeline;
    return frameAt(tl.tape_s, app.stall[s], app.t);
  });
}

async function renderOnce() {
  if (!app.run.before || !app.run.next) return;
  const gen = app.generation;
  const at = frames();
  await Promise.all(SIDES.map(async (side, i) => {
    const src = app.source[side];
    const f = at[i];
    if (!src || f.missing || f.index === app.shown[side]) return;
    const index = Math.min(f.index, src.count - 1);
    const frame = await src.frame(index);
    if (gen !== app.generation) { frame.close(); return; }
    app.renderer.upload(i, frame);
    frame.close();
    app.shown[side] = f.index;
  }));
  if (gen !== app.generation) return;
  const noVideo = !app.source.before || !app.source.next;
  app.renderer.draw({
    gain: app.gain,
    markAny: app.markAny,
    missing: at.map((f) => f.missing || noVideo),
  });
  $('nofr-b').hidden = !at[0].missing;
  $('nofr-n').hidden = !at[1].missing;
  $('scrub').value = String(app.t);
  $('time').textContent = `tape ${app.t.toFixed(3)} s / ${app.tMax.toFixed(2)} s`;
  updateCursor();
  updateInfo(at);
}

function updateInfo(at = frames()) {
  SIDES.forEach((side, i) => {
    const run = app.run[side];
    if (!run) return;
    const tl = run.timeline;
    const id = SIDE_ID[side];
    const f = at[i];
    const title = side === 'before' ? 'Before' : 'New';
    const frameText = f.missing
      ? (f.index < 0 ? 'no frame yet' : `no frame (last: ${f.index}, ${(f.gap * 1000).toFixed(0)} ms ago)`)
      : `frame ${f.index} of ${tl.frames} (+${(f.gap * 1000).toFixed(0)} ms)`;
    const info = $(`info-${id}`);
    info.replaceChildren();
    const b = document.createElement('b');
    b.textContent = `${title} `;
    info.append(b, `${run.manifest.engine.version} · ${run.manifest.run.id} · ${frameText}`);
    if (!tl.valid) {
      const bad = document.createElement('span');
      bad.className = 'bad';
      bad.textContent = `INVALID: ${tl.reasons.join(', ')}`;
      info.append(' ', bad);
    }
    const chip = $(`chip-${id}`);
    chip.textContent = `${title.toUpperCase()}${tl.valid ? '' : ' (INVALID)'} · ${run.manifest.engine.version}`;
    chip.style.background = tl.valid ? '' : 'rgba(190, 20, 20, 0.85)';
    const rows = $(`strips-${id}`).querySelectorAll('.strow');
    orderedStrips(tl).forEach((strip, k) => {
      const cell = rows[k].querySelector('.val');
      cell.textContent = f.index >= 0 ? describe(strip, tl, f.index) : '';
      cell.title = f.index >= 0 && strip.id === 'download_delay' ? `${tl.download_waiting[f.index]} tile(s) waiting at this frame` : '';
    });
  });
  $('chip-d').textContent = 'DIFFERENCE';
  $('b-back').disabled = $('b-fwd').disabled = $('n-back').disabled = $('n-fwd').disabled = !app.run.before;
}

function setPlaying(on) {
  app.playing = on;
  $('play').innerHTML = on ? '&#10073;&#10073; Pause' : '&#9654; Play';
  if (!on) {
    updateUrl();
    return;
  }
  if (app.t >= app.tMax - 1e-3) app.t = 0;
  let last = performance.now();
  const tick = (now) => {
    if (!app.playing) return;
    app.t += (now - last) / 1000;
    last = now;
    if (app.t >= app.tMax) {
      app.t = app.tMax;
      setPlaying(false);
      requestRender();
      return;
    }
    requestRender();
    requestAnimationFrame(tick);
  };
  requestAnimationFrame(tick);
}

function stepSide(side, dir) {
  const tl = app.run[side]?.timeline;
  if (!tl) return;
  setPlaying(false);
  const f = frameAt(tl.tape_s, app.stall[side], app.t);
  let target;
  if (f.index < 0) target = dir > 0 ? 0 : 0;
  else if (dir < 0 && app.t - tl.tape_s[f.index] > 1e-6) target = f.index;
  else target = f.index + dir;
  target = Math.min(Math.max(0, target), tl.frames - 1);
  setTime(tl.tape_s[target]);
}

function jumpAnomaly(dir) {
  const t = neighbourEpisode(app.starts, app.t, dir);
  if (t !== null) {
    setPlaying(false);
    setTime(t);
  }
}

// ---- events ----------------------------------------------------------------

$('scenario').addEventListener('change', () => chooseScenario(false));
$('b-version').addEventListener('change', () => onVersion('before'));
$('n-version').addEventListener('change', () => onVersion('next'));
$('b-run').addEventListener('change', () => apply(app.t));
$('n-run').addEventListener('change', () => apply(app.t));
$('play').addEventListener('click', () => setPlaying(!app.playing));
$('prev-anom').addEventListener('click', () => jumpAnomaly(-1));
$('next-anom').addEventListener('click', () => jumpAnomaly(1));
$('b-back').addEventListener('click', () => stepSide('before', -1));
$('b-fwd').addEventListener('click', () => stepSide('before', 1));
$('n-back').addEventListener('click', () => stepSide('next', -1));
$('n-fwd').addEventListener('click', () => stepSide('next', 1));
$('scrub').addEventListener('input', (e) => {
  setPlaying(false);
  setTime(Number(e.target.value));
});
$('gain').addEventListener('input', (e) => {
  app.gain = gainFromSlider(Number(e.target.value));
  $('gain-out').textContent = `${app.gain}×`;
  $('scale').textContent = scaleLabel(app.gain);
  requestRender();
  updateUrlSoon();
});
$('mark').addEventListener('change', (e) => {
  app.markAny = e.target.checked;
  requestRender();
});
new ResizeObserver(() => layout()).observe($('stage'));
window.addEventListener('keydown', (e) => {
  if (e.target instanceof HTMLSelectElement || e.metaKey || e.ctrlKey || e.altKey) return;
  const k = e.key;
  if (k === ' ') setPlaying(!app.playing);
  else if (k === 'ArrowLeft') stepSide(e.shiftKey ? 'before' : 'next', -1);
  else if (k === 'ArrowRight') stepSide(e.shiftKey ? 'before' : 'next', 1);
  else if (k === 'a' || k === 'A') jumpAnomaly(e.shiftKey ? -1 : 1);
  else return;
  e.preventDefault();
});

// The gain from the address, else the default.
if (app.sel.gain !== undefined && app.sel.gain >= 1 && app.sel.gain <= 255) app.gain = app.sel.gain;
$('gain').value = String(sliderFromGain(app.gain));
$('gain-out').textContent = `${app.gain}×`;
$('scale').textContent = scaleLabel(app.gain);

// For the browser check scripts: the state, read-only.
window.__bench = app;
init();
