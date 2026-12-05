// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

// The comparison page: before (top), difference (middle), new (bottom), with
// each run's anomaly strips along tape time.

import { frameAt, neighbourEpisode, stallThreshold, tapeRange } from './align.js';
import { differenceLabel, gainFromSlider, pixelDifference, Renderer, scaleLabel, sliderFromGain } from './diff.js';
import { FIGURES, repetitionsReport } from './figures.js';
import { FrameSource } from './frames.js';
import { formatSelection, parseSelection } from './state.js';
import { comparable, listRuns, listScenarios, loadRun, loadRunMeta } from './store.js';
import { panBy, paneToSource, resolve, sourcePixel, viewFromQuery, viewToQuery, zoomAt, zoomLabel } from './view.js';
import { anomalyStarts, describe, drawSegmentBar, drawStrip, drawTrack, orderedStrips, sharedMax } from './timeline.js';
import { arrangementForKey, arrangementPanes, blinkArrangement, rangeLabel, segmentAt, TRACKS, trackRange } from './tracks.js';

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
  split: 0.5,
  view: { fit: true },
  pane: { w: 400, h: 220 },
  src: { w: 640, h: 360 },
  topNext: false,
  arr: 'stack',
  statsAt: 0,
  thresh: 1,
  hover: null,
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
    split: app.split,
    arrangement: app.arr === 'stack' ? undefined : app.arr,
    ...viewToQuery(app.view),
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
    const tl0 = app.run[side].timeline;
    const seek = (canvas, ev) => setTime(((ev.clientX - canvas.getBoundingClientRect().left) / canvas.getBoundingClientRect().width) * app.tMax);
    const bar = document.createElement('div');
    bar.className = 'segbar';
    bar.innerHTML = '<div class="lab"></div><canvas></canvas><div class="val"></div>';
    bar.querySelector('.lab').textContent = tl0.segments ? 'Segment' : '';
    const rows = orderedStrips(tl0).map((strip) => {
      const row = document.createElement('div');
      row.className = 'strow';
      row.innerHTML = '<div class="lab"><span class="name"></span><span class="fig"></span></div><canvas></canvas><div class="val"></div>';
      row.querySelector('.name').textContent = strip.label;
      const figure = FIGURES.find((f) => f.id === strip.id);
      const value = figure ? figure.get(app.run[side].summary) : undefined;
      row.querySelector('.fig').textContent = Number.isFinite(value) ? `${formatFigure(value)} ${figure.unit}` : 'no figure';
      row.querySelector('.lab').title = `${strip.label}: per frame, along tape time (${strip.unit}). The figure is the run's summary.json value${figure ? ` (${figure.unit})` : ''}.`;
      const canvas = row.querySelector('canvas');
      canvas.addEventListener('pointerdown', (ev) => {
        canvas.setPointerCapture(ev.pointerId);
        seek(canvas, ev);
        const move = (e2) => seek(canvas, e2);
        canvas.addEventListener('pointermove', move);
        canvas.addEventListener('pointerup', () => canvas.removeEventListener('pointermove', move), { once: true });
      });
      return row;
    });
    const tracks = TRACKS.filter((t) => tl0[t.key]).map((t) => {
      const row = document.createElement('div');
      row.className = 'strow track';
      row.dataset.track = t.id;
      row.innerHTML = '<div class="lab"><span class="name"></span><span class="fig"></span></div><canvas></canvas><div class="val"></div>';
      row.querySelector('.name').textContent = t.label;
      row.querySelector('.fig').textContent = rangeLabel(trackRange(tl0[t.key]), t.unit);
      row.querySelector('.lab').title = `${t.label} (${t.unit}) along tape time, drawn between its own minimum and maximum.`;
      const canvas = row.querySelector('canvas');
      canvas.addEventListener('pointerdown', (ev) => seek(canvas, ev));
      return row;
    });
    host.replaceChildren(...(tl0.segments ? [bar] : []), ...rows, ...tracks);
  }
}

function drawStrips() {
  for (const side of SIDES) {
    const tl = app.run[side]?.timeline;
    if (!tl) continue;
    const host = $(`strips-${SIDE_ID[side]}`);
    const rows = host.querySelectorAll('.strow:not(.track)');
    const bar = host.querySelector('.segbar canvas');
    if (bar) drawSegmentBar(bar, tl, app.tMax);
    for (const row of host.querySelectorAll('.strow.track')) {
      const t = TRACKS.find((x) => x.id === row.dataset.track);
      drawTrack(row.querySelector('canvas'), tl, tl[t.key], trackRange(tl[t.key]), app.tMax);
    }
    orderedStrips(tl).forEach((strip, i) => {
      const max = sharedMax(strip, SIDES.map((s) => app.run[s].timeline));
      drawStrip(rows[i].querySelector('canvas'), tl, strip, max, app.tMax, !tl.valid);
    });
  }
}

function formatFigure(v) {
  return v === 0 ? '0' : v >= 100 ? v.toFixed(0) : v >= 10 ? v.toFixed(1) : v.toFixed(2);
}

// ---- layout ---------------------------------------------------------------

function layout() {
  const run = app.run.before;
  if (!run) return;
  const [vw, vh] = run.manifest.render.viewport;
  app.src = { w: vw, h: vh };
  const stage = $('stage');
  const narrow = matchMedia('(max-width: 860px)').matches;
  const availH = stage.clientHeight - 16;
  const availW = stage.clientWidth - 24 - 10;
  // The pictures' share of the width; the strips keep at least 380 px.
  let paneW = Math.floor(availW * app.split);
  if (!narrow) paneW = Math.max(240, Math.min(paneW, availW - 380));
  let paneH = Math.floor(availH / 3);
  if (narrow) {
    paneW = availW;
    paneH = Math.max(150, Math.floor((availW * vh) / vw));
  }
  // The side panels keep a third of the height each, whatever the arrangement.
  const panelH = paneH;
  const count = arrangementPanes(app.arr, app.topNext).length;
  // One picture alone fills the picture area (on a narrow screen it keeps its aspect).
  const h = count === 1 && !narrow ? availH : paneH;
  app.pane = { w: paneW, h };
  const dpr = window.devicePixelRatio || 1;
  app.renderer.resize(Math.round(paneW * dpr), Math.round(h * dpr), count);
  const gl = $('gl');
  gl.style.width = `${paneW}px`;
  gl.style.height = `${h * count}px`;
  for (const id of ['b', 'd', 'n']) $(`panel-${id}`).style.height = `${panelH}px`;
  for (let i = 0; i < 3; i += 1) {
    $(`chip-${i}`).hidden = i >= count;
    $(`chip-${i}`).style.top = `${i * h + 6}px`;
    $(`nofr-${i}`).style.top = `${i * h + h / 2 - 8}px`;
  }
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
  const v = resolve(app.view, app.pane, app.src);
  const panes = arrangementPanes(app.arr, app.topNext);
  app.renderer.draw({
    gain: app.gain,
    markAny: app.markAny,
    panes,
    missing: at.map((f) => f.missing || noVideo),
    dpr: window.devicePixelRatio || 1,
    centre: [v.cx, v.cy],
    scale: v.scale,
  });
  updateDifference(at, noVideo);
  $('zoom').textContent = zoomLabel(app.view, app.pane, app.src, window.devicePixelRatio || 1);
  for (let i = 0; i < 3; i += 1) {
    const p = panes[i];
    const note = $(`nofr-${i}`);
    let text = '';
    if (p) {
      if (p.mode === 1) text = panes.length === 1 && (at[0].missing || at[1].missing) ? 'no frame on one side at this instant' : '';
      else if (at[p.mode === 2 || p.topNext ? 1 : 0].missing) text = 'no frame at this instant';
    }
    note.hidden = !text;
    note.textContent = text;
  }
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
    const rows = $(`strips-${id}`).querySelectorAll('.strow:not(.track)');
    for (const row of $(`strips-${id}`).querySelectorAll('.strow.track')) {
      const t = TRACKS.find((x) => x.id === row.dataset.track);
      row.querySelector('.val').textContent = f.index >= 0 ? `${Number(tl[t.key][f.index]).toFixed(1)} ${t.unit}` : '';
    }
    const seg = segmentAt(tl.segments, app.t);
    $(`strips-${id}`).querySelector('.segbar .val')?.replaceChildren(seg ? seg.kind : '');
    orderedStrips(tl).forEach((strip, k) => {
      const cell = rows[k].querySelector('.val');
      cell.textContent = f.index >= 0 ? describe(strip, tl, f.index) : '';
      cell.title = f.index >= 0 && strip.id === 'download_delay' ? `${tl.download_waiting[f.index]} tile(s) waiting at this frame` : '';
    });
  });
  updateChips();
  $('b-back').disabled = $('b-fwd').disabled = $('n-back').disabled = $('n-fwd').disabled = !app.run.before;
}

/** The chip of each picture drawn: what it shows, from which version, and loudly when that run is invalid. */
function updateChips() {
  if (!app.run.before || !app.run.next) return;
  arrangementPanes(app.arr, app.topNext).forEach((p, i) => {
    const chip = $(`chip-${i}`);
    if (p.mode === 1) {
      chip.textContent = 'DIFFERENCE';
      chip.style.background = '';
      return;
    }
    const next = p.mode === 2 || p.topNext;
    const run = next ? app.run.next : app.run.before;
    const name = next ? (p.mode === 0 ? 'NEW (BLINK)' : 'NEW') : 'BEFORE';
    chip.textContent = `${name}${run.timeline.valid ? '' : ' (INVALID)'} · ${run.manifest.engine.version}`;
    chip.style.background = run.timeline.valid ? '' : 'rgba(190, 20, 20, 0.85)';
  });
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
  if (k === 'Escape') closeOverlay();
  else if (!$('overlay').hidden) return;
  else if (k === ' ') setPlaying(!app.playing);
  else if (k === 'ArrowLeft') stepSide(e.shiftKey ? 'before' : 'next', -1);
  else if (k === 'ArrowRight') stepSide(e.shiftKey ? 'before' : 'next', 1);
  else if (k === 'a' || k === 'A') jumpAnomaly(e.shiftKey ? -1 : 1);
  else if (arrangementForKey(k)) setArrangement(arrangementForKey(k));
  else if (k === 'b' || k === 'B') toggleBlink();
  else if (k === '0' || k === 'Home') fitView();
  else if (k === 'r' || k === 'R') openOverlay('reps');
  else if (k === 'l' || k === 'L') openOverlay('legend');
  else return;
  e.preventDefault();
});

// ---- zoom, pan, pixel readout, blink --------------------------------------

function fitView() {
  app.view = { fit: true };
  requestRender();
  updateUrlSoon();
}

function toggleBlink() {
  if (app.arr === 'stack') {
    app.topNext = !app.topNext;
    $('blink').setAttribute('aria-pressed', String(app.topNext));
  } else {
    // One picture alone: Before and New flip in place, at full size.
    setArrangement(blinkArrangement(app.arr));
    return;
  }
  updateInfo();
  requestRender();
}

function setArrangement(arr) {
  app.arr = arr;
  for (const a of ['stack', 'before', 'diff', 'next']) $(`arr-${a}`).setAttribute('aria-pressed', String(a === arr));
  layout();
  updateInfo();
  updateUrlSoon();
}

/** Pane index and pane-local position (CSS pixels) of a pointer event on the canvas. */
function panePoint(ev) {
  const r = $('gl').getBoundingClientRect();
  const x = ev.clientX - r.left;
  const y = ev.clientY - r.top;
  const count = arrangementPanes(app.arr, app.topNext).length;
  const pane = Math.min(count - 1, Math.max(0, Math.floor(y / app.pane.h)));
  return { pane, px: x, py: y - pane * app.pane.h };
}

$('gl').addEventListener('wheel', (ev) => {
  ev.preventDefault();
  const { px, py } = panePoint(ev);
  const factor = Math.exp(-ev.deltaY * (ev.deltaMode === 1 ? 0.05 : 0.0022) * (ev.ctrlKey ? 4 : 1));
  app.view = zoomAt(app.view, app.pane, app.src, px, py, factor);
  requestRender();
  updateUrlSoon();
  showPixel(ev);
}, { passive: false });

let drag = null;
$('gl').addEventListener('pointerdown', (ev) => {
  $('gl').setPointerCapture(ev.pointerId);
  drag = { x: ev.clientX, y: ev.clientY };
  $('gl').classList.add('dragging');
});
$('gl').addEventListener('pointermove', (ev) => {
  if (drag) {
    app.view = panBy(app.view, app.pane, app.src, ev.clientX - drag.x, ev.clientY - drag.y);
    drag = { x: ev.clientX, y: ev.clientY };
    requestRender();
    updateUrlSoon();
  }
  showPixel(ev);
});
const endDrag = () => {
  drag = null;
  $('gl').classList.remove('dragging');
};
$('gl').addEventListener('pointerup', endDrag);
$('gl').addEventListener('pointercancel', endDrag);
$('gl').addEventListener('pointerleave', () => { app.hover = null; $('pixel').textContent = 'Point at a picture to read a pixel.'; });
$('gl').addEventListener('dblclick', fitView);

let hoverQueued = false;
function showPixel(ev) {
  app.hover = { clientX: ev.clientX, clientY: ev.clientY };
  if (hoverQueued) return;
  hoverQueued = true;
  requestAnimationFrame(() => {
    hoverQueued = false;
    if (app.hover) updatePixel(app.hover);
  });
}

/** The pixel under the pointer: its position, its value in Before and New, and the difference in code values. */
function updatePixel(h) {
  const out = $('pixel');
  const { px, py } = panePoint(h);
  const [sx, sy] = paneToSource(app.view, app.pane, app.src, px, py);
  const pix = sourcePixel(sx, sy, app.src);
  if (!pix) {
    out.textContent = 'outside the picture';
    return;
  }
  const at = frames();
  const [x, y] = pix;
  const read = (i) => (at[i].missing || !app.source[SIDES[i]] ? null : app.renderer.readPixel(i, x, y));
  const a = read(0);
  const b = read(1);
  const fmt = (v) => (v ? `rgb(${v.join(', ')})` : 'no frame');
  let line = `pixel (${x}, ${y})\nBefore ${fmt(a)}   New ${fmt(b)}`;
  if (a && b) {
    const d = pixelDifference(a, b);
    line += `\ndifference ${d.d.join(', ')} (largest ${d.max} of 255)`;
  }
  out.textContent = line;
}

/** The count of differing pixels and the largest difference, at this frame; throttled while playing. */
function updateDifference(at, noVideo) {
  const out = $('diffcount');
  if (noVideo) {
    out.textContent = 'no pictures to compare';
    return;
  }
  if (at.some((f) => f.missing)) {
    out.textContent = 'no frame on one side at this instant: nothing to compare';
    return;
  }
  const now = performance.now();
  if (app.playing && now - app.statsAt < 300) return;
  app.statsAt = now;
  out.textContent = differenceLabel(app.renderer.difference(app.thresh));
}

$('thresh').addEventListener('input', (e) => {
  const v = Math.round(Number(e.target.value));
  if (v >= 1 && v <= 255) {
    app.thresh = v;
    app.statsAt = 0;
    requestRender();
  }
});
for (const a of ['stack', 'before', 'diff', 'next']) $(`arr-${a}`).addEventListener('click', () => setArrangement(a));
$('fit').addEventListener('click', fitView);
$('blink').addEventListener('click', toggleBlink);
$('split').addEventListener('input', (e) => {
  app.split = Number(e.target.value);
  layout();
  updateUrlSoon();
});

// ---- legend and repetitions ------------------------------------------------

function openOverlay(which) {
  $('overlay').hidden = false;
  $('legend').hidden = which !== 'legend';
  $('reps').hidden = which !== 'reps';
  if (which === 'reps') loadRepetitions();
}
function closeOverlay() {
  $('overlay').hidden = true;
}
$('open-legend').addEventListener('click', () => openOverlay('legend'));
$('open-reps').addEventListener('click', () => openOverlay('reps'));
$('overlay').addEventListener('click', (ev) => {
  if (ev.target === $('overlay') || ev.target.classList.contains('close')) closeOverlay();
});

const el = (tag, cls, text) => {
  const e = document.createElement(tag);
  if (cls) e.className = cls;
  if (text !== undefined) e.textContent = text;
  return e;
};

async function loadRepetitions() {
  const body = $('reps-body');
  body.replaceChildren(el('p', '', 'Loading the runs of both versions...'));
  const { scenario, digest } = app.sel;
  const versions = [$('b-version').value, $('n-version').value];
  try {
    const sides = await Promise.all(versions.map((v) => Promise.all((app.runs[v] ?? []).map((r) => loadRunMeta(BASE, `runs/${scenario}/${digest}/${v}/${r}`)))));
    const classes = [...new Set(sides.flat().map((r) => `${r.host.gpu} | ${r.host.driver}`))];
    renderRepetitions(body, versions, sides, repetitionsReport(sides[0], sides[1], classes));
  } catch (e) {
    body.replaceChildren(el('p', 'why', e.message));
  }
}

function range(f) {
  return f ? `${formatFigure(f.median)}` : '-';
}

function renderRepetitions(body, versions, sides, report) {
  const root = el('div', 'reps');
  root.append(el('p', '', `Scenario ${app.sel.scenario}. Before: ${versions[0]}. New: ${versions[1]}. Each figure is the median of a version's valid runs with its spread (min to max); two versions differ on a figure only when their ranges do not overlap. Lower is better.`));
  if (versions[0] === versions[1]) root.append(el('p', 'why', 'The same version is on both sides.'));
  if (!report.compared) {
    const why = el('div', 'why');
    why.append(el('b', '', 'Figures are not compared: '), report.why.join('; '), '.');
    root.append(why);
  }
  const table = el('table', 'reps');
  const head = table.createTHead().insertRow();
  for (const h of ['Figure', `Before (${report.valid.before} valid)`, `New (${report.valid.next} valid)`, 'Verdict']) head.append(el('th', '', h));
  const tb = table.createTBody();
  for (const f of report.figures) {
    const row = tb.insertRow();
    row.insertCell().textContent = `${f.label} (${f.unit})`;
    for (const side of [f.before, f.next]) {
      const c = row.insertCell();
      c.append(el('div', '', range(side)));
      c.append(el('div', 'range', side ? `${formatFigure(side.min)} to ${formatFigure(side.max)}, n=${side.n}` : 'no value'));
    }
    const v = row.insertCell();
    if (!report.compared) v.append(el('span', 'verdict same', 'not compared'));
    else if (f.differs) v.append(el('span', `verdict differs-${f.direction}`, `differs: New is ${f.direction}`));
    else v.append(el('span', 'verdict same', 'does not differ'));
  }
  root.append(table);
  ['Before', 'New'].forEach((title, i) => {
    root.append(el('h3', '', `${title}: ${versions[i]}, ${sides[i].length} run${sides[i].length === 1 ? '' : 's'}`));
    const ul = el('ul');
    for (const r of sides[i]) {
      const li = el('li', '', `${r.id} `);
      if (r.valid) li.append('valid');
      else li.append(el('span', 'bad', `INVALID: ${r.reasons.join(', ') || 'no reason given'}`), ' (listed, not in the figures)');
      ul.append(li);
    }
    root.append(ul);
  });
  body.replaceChildren(root);
}

// The split and the view from the address, else the defaults.
if (app.sel.split !== undefined && app.sel.split >= 0.3 && app.sel.split <= 0.85) app.split = app.sel.split;
$('split').value = String(app.split);
app.view = viewFromQuery({ z: app.sel.z, x: app.sel.x, y: app.sel.y });
app.arr = app.sel.arrangement ?? 'stack';
for (const a of ['stack', 'before', 'diff', 'next']) $(`arr-${a}`).setAttribute('aria-pressed', String(a === app.arr));

// The gain from the address, else the default.
if (app.sel.gain !== undefined && app.sel.gain >= 1 && app.sel.gain <= 255) app.gain = app.sel.gain;
$('gain').value = String(sliderFromGain(app.gain));
$('gain-out').textContent = `${app.gain}×`;
$('scale').textContent = scaleLabel(app.gain);

// For the browser check scripts: the state, read-only.
window.__bench = app;
init();
