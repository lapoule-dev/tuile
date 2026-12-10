// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

// The comparison page: before (top), difference (middle), new (bottom), with
// each run's anomaly strips along tape time. Every run is one file,
// `session.mcap`, read by ranges.

import { frameAt, neighbourEpisode, stallThreshold, tapeRange, type FrameAt } from './align.ts';
import { differenceLabel, gainFromSlider, pixelDifference, Renderer, scaleLabel, sliderFromGain } from './diff.ts';
import { FIGURES, repetitionsReport, type RepetitionsReport } from './figures.ts';
import { formatSelection, parseSelection, type Selection } from './state.ts';
import { comparable, listRuns, listScenarios, loadRun, loadRunMeta, type Run, type RunMeta } from './store.ts';
import { anomalyStarts, describe, drawSegmentBar, drawStrip, drawTrack, orderedStrips, sharedMax } from './timeline.ts';
import { arrangementForKey, arrangementPanes, blinkArrangement, rangeLabel, segmentAt, TRACKS, trackRange, trackValues, type Arrangement } from './tracks.ts';
import { VideoSource } from './video.ts';
import { panBy, paneToSource, resolve, sourcePixel, viewFromQuery, viewToQuery, zoomAt, zoomLabel, type View } from './view.ts';

type Side = 'before' | 'next';

function $<T extends HTMLElement = HTMLElement>(id: string): T {
  const e = document.getElementById(id);
  if (!e) throw new Error(`the page has no #${id}`);
  return e as T;
}
const input = (id: string) => $<HTMLInputElement>(id);
const select = (id: string) => $<HTMLSelectElement>(id);

const SIDES: Side[] = ['before', 'next'];
const SIDE_ID: Record<Side, string> = { before: 'b', next: 'n' };
const SIDE_INDEX: Record<Side, 0 | 1> = { before: 0, next: 1 };

const query = new URLSearchParams(location.search);
const storeParam = query.get('store');
// The store is read through this origin only: a path, never another site.
const BASE = storeParam && /^\/[A-Za-z0-9._/-]*$/.test(storeParam) ? storeParam.replace(/\/$/, '') : '/store';

interface App {
  scenarios: Record<string, string[]>;
  runs: Record<string, string[]>;
  sel: Selection;
  run: Record<Side, Run | null>;
  source: Record<Side, VideoSource | null>;
  shown: Record<Side, number>;
  starts: number[][];
  stall: Record<Side, number>;
  tMax: number;
  t: number;
  playing: boolean;
  gain: number;
  markAny: boolean;
  split: number;
  view: View;
  pane: { w: number; h: number };
  src: { w: number; h: number };
  topNext: boolean;
  arr: Arrangement;
  statsAt: number;
  thresh: number;
  hover: { clientX: number; clientY: number } | null;
  renderer: Renderer | null;
  dirty: boolean;
  busy: boolean;
  refused: boolean;
  generation: number;
}

const app: App = {
  scenarios: {},
  runs: {},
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

/** Both runs, once loaded. */
function loaded(): { before: Run; next: Run } | null {
  return app.run.before && app.run.next ? { before: app.run.before, next: app.run.next } : null;
}

function renderer(): Renderer {
  if (!app.renderer) throw new Error('no renderer');
  return app.renderer;
}

function banner(message: string | null) {
  const b = $('banner');
  b.hidden = !message;
  b.textContent = message ?? '';
}

function fill(sel: HTMLSelectElement, values: string[], chosen: string | undefined, label: (v: string) => string = (v) => v) {
  sel.replaceChildren(...values.map((v) => {
    const o = document.createElement('option');
    o.value = v;
    o.textContent = label(v);
    return o;
  }));
  if (chosen !== undefined && values.includes(chosen)) sel.value = chosen;
}

function updateUrl() {
  const sel: Selection = {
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
  urlTimer = window.setTimeout(updateUrl, 250);
}

// ---- selection ------------------------------------------------------------

async function init() {
  try {
    app.renderer = new Renderer($<HTMLCanvasElement>('gl'));
  } catch (e) {
    banner((e as Error).message);
    return;
  }
  try {
    app.scenarios = await listScenarios(BASE);
  } catch (e) {
    banner(`The store cannot be listed: ${(e as Error).message}`);
    return;
  }
  const names = Object.keys(app.scenarios);
  if (!names.length) {
    banner('The store has no runs.');
    return;
  }
  const entries = names.flatMap((n) => app.scenarios[n].map((d) => `${n}/${d}`));
  const want = app.sel.scenario && app.sel.digest ? `${app.sel.scenario}/${app.sel.digest}` : undefined;
  fill(select('scenario'), entries, want, (e) => e.replace('/', ' · '));
  await chooseScenario(true);
}

async function chooseScenario(fromUrl: boolean) {
  const [scenario, digest] = select('scenario').value.split('/');
  app.sel.scenario = scenario;
  app.sel.digest = digest;
  try {
    app.runs = await listRuns(BASE, scenario, digest);
  } catch (e) {
    banner(`Runs cannot be listed: ${(e as Error).message}`);
    return;
  }
  const versions = Object.keys(app.runs).sort();
  if (!versions.length) {
    banner('No finished run for this scenario.');
    return;
  }
  const pick = (ref: string | undefined): [string, string] | null => {
    const [v, r] = (ref ?? '').split('/');
    return app.runs[v] && app.runs[v].includes(r) ? [v, r] : null;
  };
  const beforeVersion = versions.at(-2) ?? versions[0];
  const [bv, br] = (fromUrl && pick(app.sel.before)) || [beforeVersion, app.runs[beforeVersion].at(-1) ?? ''];
  const last = versions[versions.length - 1];
  const [nv, nr] = (fromUrl && pick(app.sel.next)) || [last, app.runs[last].at(-1) ?? ''];
  fill(select('b-version'), versions, bv);
  fill(select('b-run'), app.runs[bv], br);
  fill(select('n-version'), versions, nv);
  fill(select('n-run'), app.runs[nv], nr);
  await apply(fromUrl ? app.sel.t : 0);
}

function onVersion(side: Side) {
  const id = SIDE_ID[side];
  const runs = app.runs[select(`${id}-version`).value];
  fill(select(`${id}-run`), runs, undefined);
  select(`${id}-run`).value = runs.at(-1) ?? '';
  return apply(app.t);
}

async function apply(t0: number | undefined) {
  const gen = ++app.generation;
  setPlaying(false);
  banner(null);
  const refs: Record<Side, string> = {
    before: `${select('b-version').value}/${select('b-run').value}`,
    next: `${select('n-version').value}/${select('n-run').value}`,
  };
  app.sel.before = refs.before;
  app.sel.next = refs.next;
  const { scenario, digest } = app.sel;
  let runs: { before: Run; next: Run };
  try {
    const [before, next] = await Promise.all(SIDES.map((s) => loadRun(BASE, `runs/${scenario}/${digest}/${refs[s]}`)));
    if (gen !== app.generation) return;
    runs = { before, next };
    app.run = runs;
  } catch (e) {
    banner((e as Error).message);
    return;
  }
  for (const s of SIDES) {
    app.source[s]?.close();
    app.source[s] = null;
    app.shown[s] = -2;
  }
  const verdict = comparable(runs.before.manifest, runs.next.manifest);
  app.refused = !verdict.ok;
  const messages: string[] = [];
  if (!verdict.ok) messages.push(`These two runs are not shown against each other: ${verdict.reason}.`);
  messages.push(...verdict.warnings);
  for (const s of SIDES) {
    const tl = runs[s].timeline;
    const name = s === 'before' ? 'Before' : 'New';
    if (!tl.valid) messages.push(`${name} run is INVALID (${tl.reasons.join(', ') || 'no reason given'}): it is kept and shown, never counted in a comparison.`);
    if (!tl.checked) messages.push(`${name} run has not been checked: its session carries no anomalies, so it has no strips.`);
    if (!tl.segments) messages.push(`${name} run's session carries no flight: no segments, ground speed or height above ground.`);
  }
  banner(messages.join(' '));
  const ranges = SIDES.map((s) => tapeRange(runs[s].timeline.tape_s, runs[s].timeline.frame_s));
  app.tMax = Math.max(...ranges.map((r) => r[1]));
  for (const s of SIDES) app.stall[s] = stallThreshold(runs[s].timeline.frame_s);
  app.starts = SIDES.map((s) => anomalyStarts(runs[s].timeline));
  app.t = t0 !== undefined && Number.isFinite(t0) ? Math.min(Math.max(0, t0), app.tMax) : 0;
  input('scrub').max = String(app.tMax);
  buildStrips();
  layout();
  if (verdict.ok) {
    try {
      const sources = await Promise.all(SIDES.map((s) => VideoSource.open(runs[s].session.reader, runs[s].timeline.frames, runs[s].manifest.capture?.gop)));
      if (gen !== app.generation) {
        for (const v of sources) v.close();
        return;
      }
      SIDES.forEach((s, i) => (app.source[s] = sources[i]));
    } catch (e) {
      banner(`${$('banner').textContent} ${(e as Error).message}`.trim());
    }
  }
  updateInfo();
  requestRender();
  updateUrl();
}

// ---- strips ---------------------------------------------------------------

function row(cls: string): HTMLDivElement {
  const r = document.createElement('div');
  r.className = cls;
  r.innerHTML = '<div class="lab"><span class="name"></span><span class="fig"></span></div><canvas></canvas><div class="val"></div>';
  return r;
}

const part = <T extends Element = HTMLElement>(root: ParentNode, sel: string): T => {
  const e = root.querySelector<T>(sel);
  if (!e) throw new Error(`no ${sel}`);
  return e;
};

function buildStrips() {
  const runs = loaded();
  if (!runs) return;
  for (const side of SIDES) {
    const host = $(`strips-${SIDE_ID[side]}`);
    const run = runs[side];
    const tl0 = run.timeline;
    const seek = (canvas: HTMLCanvasElement, ev: PointerEvent) => {
      const r = canvas.getBoundingClientRect();
      setTime(((ev.clientX - r.left) / r.width) * app.tMax);
    };
    const bar = document.createElement('div');
    bar.className = 'segbar';
    bar.innerHTML = '<div class="lab"></div><canvas></canvas><div class="val"></div>';
    part(bar, '.lab').textContent = tl0.segments ? 'Segment' : '';
    const rows = orderedStrips(tl0).map((strip) => {
      const r = row('strow');
      part(r, '.name').textContent = strip.label;
      const figure = FIGURES.find((f) => f.id === strip.id);
      const value = figure ? figure.get(run.summary) : undefined;
      part(r, '.fig').textContent = figure && value !== undefined && Number.isFinite(value) ? `${formatFigure(value)} ${figure.unit}` : 'no figure';
      part(r, '.lab').title = `${strip.label}: per frame, along tape time (${strip.unit}). The figure is the run's summary value${figure ? ` (${figure.unit})` : ''}.`;
      const canvas = part<HTMLCanvasElement>(r, 'canvas');
      canvas.addEventListener('pointerdown', (ev) => {
        canvas.setPointerCapture(ev.pointerId);
        seek(canvas, ev);
        const move = (e2: PointerEvent) => seek(canvas, e2);
        canvas.addEventListener('pointermove', move);
        canvas.addEventListener('pointerup', () => canvas.removeEventListener('pointermove', move), { once: true });
      });
      return r;
    });
    const unchecked: HTMLElement[] = [];
    if (!tl0.checked) {
      const note = document.createElement('div');
      note.className = 'unchecked';
      note.textContent = 'Not checked yet: no anomaly strips for this run.';
      unchecked.push(note);
    }
    const tracks = TRACKS.filter((t) => trackValues(tl0, t)).map((t) => {
      const r = row('strow track');
      r.dataset.track = t.id;
      part(r, '.name').textContent = t.label;
      part(r, '.fig').textContent = rangeLabel(trackRange(trackValues(tl0, t) ?? []), t.unit);
      part(r, '.lab').title = `${t.label} (${t.unit}) along tape time, drawn between its own minimum and maximum.`;
      const canvas = part<HTMLCanvasElement>(r, 'canvas');
      canvas.addEventListener('pointerdown', (ev) => seek(canvas, ev));
      return r;
    });
    host.replaceChildren(...(tl0.segments ? [bar] : []), ...unchecked, ...rows, ...tracks);
  }
}

function drawStrips() {
  const runs = loaded();
  if (!runs) return;
  for (const side of SIDES) {
    const tl = runs[side].timeline;
    const host = $(`strips-${SIDE_ID[side]}`);
    const rows = host.querySelectorAll('.strow:not(.track)');
    const bar = host.querySelector<HTMLCanvasElement>('.segbar canvas');
    if (bar) drawSegmentBar(bar, tl, app.tMax);
    for (const r of host.querySelectorAll<HTMLElement>('.strow.track')) {
      const t = TRACKS.find((x) => x.id === r.dataset.track);
      const values = t && trackValues(tl, t);
      if (values) drawTrack(part<HTMLCanvasElement>(r, 'canvas'), tl, values, trackRange(values), app.tMax);
    }
    const c = tl.checked;
    if (!c) continue;
    orderedStrips(tl).forEach((strip, i) => {
      const max = sharedMax(strip, [runs.before.timeline, runs.next.timeline]);
      drawStrip(part<HTMLCanvasElement>(rows[i], 'canvas'), tl, c, strip, max, app.tMax, !tl.valid);
    });
  }
}

function formatFigure(v: number): string {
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
  renderer().resize(Math.round(paneW * dpr), Math.round(h * dpr), count);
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
  $('cursor').style.left = `${x}px`;
}

// ---- time and rendering ---------------------------------------------------

function setTime(t: number) {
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
      banner(`${$('banner').textContent} ${(e as Error).message}`.trim());
    } finally {
      app.busy = false;
    }
  })();
}

function frames(runs: { before: Run; next: Run }): FrameAt[] {
  return SIDES.map((s) => frameAt(runs[s].timeline.tape_s, app.stall[s], app.t));
}

async function renderOnce() {
  const runs = loaded();
  if (!runs) return;
  const gen = app.generation;
  const at = frames(runs);
  await Promise.all(SIDES.map(async (side, i) => {
    const src = app.source[side];
    const f = at[i];
    if (!src || f.missing || f.index === app.shown[side]) return;
    const index = Math.min(f.index, src.count - 1);
    const frame = await src.frame(index);
    if (gen !== app.generation) {
      frame.close();
      return;
    }
    renderer().upload(SIDE_INDEX[side], frame);
    frame.close();
    app.shown[side] = f.index;
  }));
  if (gen !== app.generation) return;
  const noPictures = !app.source.before || !app.source.next;
  const v = resolve(app.view, app.pane, app.src);
  const panes = arrangementPanes(app.arr, app.topNext);
  renderer().draw({
    gain: app.gain,
    markAny: app.markAny,
    panes,
    missing: at.map((f) => f.missing || noPictures),
    dpr: window.devicePixelRatio || 1,
    centre: [v.cx, v.cy],
    scale: v.scale,
  });
  updateDifference(at, noPictures);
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
  input('scrub').value = String(app.t);
  $('time').textContent = `tape ${app.t.toFixed(3)} s / ${app.tMax.toFixed(2)} s`;
  updateCursor();
  updateInfo(at);
}

function updateInfo(atGiven?: FrameAt[]) {
  const runs = loaded();
  if (!runs) return;
  const at = atGiven ?? frames(runs);
  SIDES.forEach((side, i) => {
    const run = runs[side];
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
    info.append(b, `${run.manifest.engine?.version ?? '?'} · ${run.manifest.run?.id ?? run.key.split('/').at(-1)} · ${frameText}`);
    if (!tl.valid) {
      const bad = document.createElement('span');
      bad.className = 'bad';
      bad.textContent = `INVALID: ${tl.reasons.join(', ')}`;
      info.append(' ', bad);
    }
    const host = $(`strips-${id}`);
    for (const r of host.querySelectorAll<HTMLElement>('.strow.track')) {
      const t = TRACKS.find((x) => x.id === r.dataset.track);
      const values = t && trackValues(tl, t);
      part(r, '.val').textContent = t && values && f.index >= 0 ? `${values[f.index].toFixed(1)} ${t.unit}` : '';
    }
    const seg = segmentAt(tl.segments, app.t);
    host.querySelector('.segbar .val')?.replaceChildren(seg ? seg.kind : '');
    const c = tl.checked;
    if (!c) return;
    const rows = host.querySelectorAll<HTMLElement>('.strow:not(.track)');
    orderedStrips(tl).forEach((strip, k) => {
      const cell = part(rows[k], '.val');
      cell.textContent = f.index >= 0 ? describe(strip, c, f.index) : '';
      cell.title = f.index >= 0 && strip.id === 'download_delay' ? `${c.download_waiting[f.index]} tile(s) waiting at this frame` : '';
    });
  });
  updateChips(runs);
  const none = !app.run.before;
  for (const id of ['b-back', 'b-fwd', 'n-back', 'n-fwd']) $<HTMLButtonElement>(id).disabled = none;
}

/** The chip of each picture drawn: what it shows, from which version, and loudly when that run is invalid. */
function updateChips(runs: { before: Run; next: Run }) {
  arrangementPanes(app.arr, app.topNext).forEach((p, i) => {
    const chip = $(`chip-${i}`);
    if (p.mode === 1) {
      chip.textContent = 'DIFFERENCE';
      chip.style.background = '';
      return;
    }
    const next = p.mode === 2 || p.topNext;
    const run = next ? runs.next : runs.before;
    const name = next ? (p.mode === 0 ? 'NEW (BLINK)' : 'NEW') : 'BEFORE';
    chip.textContent = `${name}${run.timeline.valid ? '' : ' (INVALID)'} · ${run.manifest.engine?.version ?? '?'}`;
    chip.style.background = run.timeline.valid ? '' : 'rgba(190, 20, 20, 0.85)';
  });
}

function setPlaying(on: boolean) {
  app.playing = on;
  $('play').innerHTML = on ? '&#10073;&#10073; Pause' : '&#9654; Play';
  if (!on) {
    updateUrl();
    return;
  }
  if (app.t >= app.tMax - 1e-3) app.t = 0;
  let last = performance.now();
  const tick = (now: number) => {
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

function stepSide(side: Side, dir: 1 | -1) {
  const tl = app.run[side]?.timeline;
  if (!tl) return;
  setPlaying(false);
  const f = frameAt(tl.tape_s, app.stall[side], app.t);
  let target;
  if (f.index < 0) target = 0;
  else if (dir < 0 && app.t - tl.tape_s[f.index] > 1e-6) target = f.index;
  else target = f.index + dir;
  target = Math.min(Math.max(0, target), tl.frames - 1);
  setTime(tl.tape_s[target]);
}

function jumpAnomaly(dir: 1 | -1) {
  const t = neighbourEpisode(app.starts, app.t, dir);
  if (t !== null) {
    setPlaying(false);
    setTime(t);
  }
}

// ---- events ----------------------------------------------------------------

select('scenario').addEventListener('change', () => chooseScenario(false));
select('b-version').addEventListener('change', () => onVersion('before'));
select('n-version').addEventListener('change', () => onVersion('next'));
select('b-run').addEventListener('change', () => apply(app.t));
select('n-run').addEventListener('change', () => apply(app.t));
$('play').addEventListener('click', () => setPlaying(!app.playing));
$('prev-anom').addEventListener('click', () => jumpAnomaly(-1));
$('next-anom').addEventListener('click', () => jumpAnomaly(1));
$('b-back').addEventListener('click', () => stepSide('before', -1));
$('b-fwd').addEventListener('click', () => stepSide('before', 1));
$('n-back').addEventListener('click', () => stepSide('next', -1));
$('n-fwd').addEventListener('click', () => stepSide('next', 1));
input('scrub').addEventListener('input', (e) => {
  setPlaying(false);
  setTime(Number((e.target as HTMLInputElement).value));
});
input('gain').addEventListener('input', (e) => {
  app.gain = gainFromSlider(Number((e.target as HTMLInputElement).value));
  $('gain-out').textContent = `${app.gain}×`;
  $('scale').textContent = scaleLabel(app.gain);
  requestRender();
  updateUrlSoon();
});
input('mark').addEventListener('change', (e) => {
  app.markAny = (e.target as HTMLInputElement).checked;
  requestRender();
});
new ResizeObserver(() => layout()).observe($('stage'));
window.addEventListener('keydown', (e) => {
  if (e.target instanceof HTMLSelectElement || e.metaKey || e.ctrlKey || e.altKey) return;
  const k = e.key;
  const arrangement = arrangementForKey(k);
  if (k === 'Escape') closeOverlay();
  else if (!$('overlay').hidden) return;
  else if (k === ' ') setPlaying(!app.playing);
  else if (k === 'ArrowLeft') stepSide(e.shiftKey ? 'before' : 'next', -1);
  else if (k === 'ArrowRight') stepSide(e.shiftKey ? 'before' : 'next', 1);
  else if (k === 'a' || k === 'A') jumpAnomaly(e.shiftKey ? -1 : 1);
  else if (arrangement) setArrangement(arrangement);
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

function setArrangement(arr: Arrangement) {
  app.arr = arr;
  for (const a of ['stack', 'before', 'diff', 'next']) $(`arr-${a}`).setAttribute('aria-pressed', String(a === arr));
  layout();
  updateInfo();
  updateUrlSoon();
}

/** Pane index and pane-local position (CSS pixels) of a pointer on the canvas. */
function panePoint(ev: { clientX: number; clientY: number }) {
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

let drag: { x: number; y: number } | null = null;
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
$('gl').addEventListener('pointerleave', () => {
  app.hover = null;
  $('pixel').textContent = 'Point at a picture to read a pixel.';
});
$('gl').addEventListener('dblclick', fitView);

let hoverQueued = false;
function showPixel(ev: { clientX: number; clientY: number }) {
  app.hover = { clientX: ev.clientX, clientY: ev.clientY };
  if (hoverQueued) return;
  hoverQueued = true;
  requestAnimationFrame(() => {
    hoverQueued = false;
    if (app.hover) updatePixel(app.hover);
  });
}

/** The pixel under the pointer: its position, its value in Before and New, and the difference in code values. */
function updatePixel(h: { clientX: number; clientY: number }) {
  const out = $('pixel');
  const runs = loaded();
  if (!runs) return;
  const { px, py } = panePoint(h);
  const [sx, sy] = paneToSource(app.view, app.pane, app.src, px, py);
  const pix = sourcePixel(sx, sy, app.src);
  if (!pix) {
    out.textContent = 'outside the picture';
    return;
  }
  const at = frames(runs);
  const [x, y] = pix;
  const read = (i: 0 | 1) => (at[i].missing || !app.source[SIDES[i]] ? null : renderer().readPixel(i, x, y));
  const a = read(0);
  const b = read(1);
  const fmt = (v: number[] | null) => (v ? `rgb(${v.join(', ')})` : 'no frame');
  let line = `pixel (${x}, ${y})\nBefore ${fmt(a)}   New ${fmt(b)}`;
  if (a && b) {
    const d = pixelDifference(a, b);
    line += `\ndifference ${d.d.join(', ')} (largest ${d.max} of 255)`;
  }
  out.textContent = line;
}

/** The count of differing pixels and the largest difference, at this frame; throttled while playing. */
function updateDifference(at: FrameAt[], noPictures: boolean) {
  const out = $('diffcount');
  if (noPictures) {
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
  out.textContent = differenceLabel(renderer().difference(app.thresh));
}

input('thresh').addEventListener('input', (e) => {
  const v = Math.round(Number((e.target as HTMLInputElement).value));
  if (v >= 1 && v <= 255) {
    app.thresh = v;
    app.statsAt = 0;
    requestRender();
  }
});
for (const a of ['stack', 'before', 'diff', 'next'] as const) $(`arr-${a}`).addEventListener('click', () => setArrangement(a));
$('fit').addEventListener('click', fitView);
$('blink').addEventListener('click', toggleBlink);
input('split').addEventListener('input', (e) => {
  app.split = Number((e.target as HTMLInputElement).value);
  layout();
  updateUrlSoon();
});

// ---- legend and repetitions ------------------------------------------------

function openOverlay(which: 'legend' | 'reps') {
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
  const target = ev.target as HTMLElement;
  if (target === $('overlay') || target.classList.contains('close')) closeOverlay();
});

function el<K extends keyof HTMLElementTagNameMap>(tag: K, cls?: string, text?: string): HTMLElementTagNameMap[K] {
  const e = document.createElement(tag);
  if (cls) e.className = cls;
  if (text !== undefined) e.textContent = text;
  return e;
}

async function loadRepetitions() {
  const body = $('reps-body');
  body.replaceChildren(el('p', '', 'Loading the runs of both versions...'));
  const { scenario, digest } = app.sel;
  const versions = [select('b-version').value, select('n-version').value];
  try {
    const sides = await Promise.all(versions.map((v) => Promise.all((app.runs[v] ?? []).map((r) => loadRunMeta(BASE, `runs/${scenario}/${digest}/${v}/${r}`)))));
    const classes = [...new Set(sides.flat().map((r) => `${r.host.gpu} | ${r.host.driver}`))];
    renderRepetitions(body, versions, sides, repetitionsReport(sides[0], sides[1], classes));
  } catch (e) {
    body.replaceChildren(el('p', 'why', (e as Error).message));
  }
}

function range(f: { median: number } | null): string {
  return f ? `${formatFigure(f.median)}` : '-';
}

function renderRepetitions(body: HTMLElement, versions: string[], sides: RunMeta[][], report: RepetitionsReport) {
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
    const r = tb.insertRow();
    r.insertCell().textContent = `${f.label} (${f.unit})`;
    for (const side of [f.before, f.next]) {
      const c = r.insertCell();
      c.append(el('div', '', range(side)));
      c.append(el('div', 'range', side ? `${formatFigure(side.min)} to ${formatFigure(side.max)}, n=${side.n}` : 'no value'));
    }
    const v = r.insertCell();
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
input('split').value = String(app.split);
app.view = viewFromQuery({ z: app.sel.z, x: app.sel.x, y: app.sel.y });
app.arr = app.sel.arrangement ?? 'stack';
for (const a of ['stack', 'before', 'diff', 'next']) $(`arr-${a}`).setAttribute('aria-pressed', String(a === app.arr));

// The gain from the address, else the default.
if (app.sel.gain !== undefined && app.sel.gain >= 1 && app.sel.gain <= 255) app.gain = app.sel.gain;
input('gain').value = String(sliderFromGain(app.gain));
$('gain-out').textContent = `${app.gain}×`;
$('scale').textContent = scaleLabel(app.gain);

// For the browser check scripts: the state, read-only.
(window as unknown as { __bench: App }).__bench = app;
init();
