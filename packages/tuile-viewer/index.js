// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev
//
// The globe viewer as an ES module: `createViewer(container, options)`.
//
// The viewer itself is Rust compiled to WebAssembly — the same application,
// renderer and controls as the desktop's — drawing with WebGPU, or WebGL2
// where the browser has no WebGPU. Its geometry server runs in a worker this
// module starts. This file only normalises the options, places the canvas and
// the attribution, and turns the wasm module's events into a typed API.

import init, { startViewer } from "./wasm/tuile_viewer.js";

/** No graphics backend this viewer can draw with: neither WebGPU nor WebGL2. */
export class UnsupportedError extends Error {
  constructor(message) {
    super(message);
    this.name = "UnsupportedError";
  }
}

/** The viewer could not start: wrong options, or a session that failed. */
export class StartError extends Error {
  constructor(message) {
    super(message);
    this.name = "StartError";
  }
}

/** The phone's launch colour, the colour of the ground before any arrives. */
const LAUNCH_COLOUR = "rgb(23, 38, 61)";

const EVENTS = [
  "ready",
  "loading",
  "error",
  "viewChanged",
  "attributionChanged",
  "progress",
  "recording",
];

/** The viewer of the moment: one per page, and a new one replaces it. */
let current = null;

let loaded;
/** Loads and instantiates the wasm module once per page. */
function load() {
  loaded ??= init();
  return loaded;
}

/** `auto` becomes `handheld` on a touch-first, small screen. */
function resolveProfile(profile) {
  if (profile === "desktop" || profile === "handheld") return profile;
  const coarse = globalThis.matchMedia?.("(pointer: coarse)").matches ?? false;
  const small = Math.min(screen.width, screen.height) < 900;
  return coarse && small ? "handheld" : "desktop";
}

/**
 * Creates a viewer in `container`: an element the viewer fills with a canvas
 * of its own, or a canvas to draw into.
 *
 * Resolves once the viewer draws; rejects with `UnsupportedError` when the
 * browser cannot, and with `StartError` when the options are wrong.
 */
export async function createViewer(container, options) {
  if (!(container instanceof HTMLElement)) {
    throw new TypeError("createViewer: the container must be an element");
  }
  const o = options ?? {};
  // While the module loads, the container shows the colour the globe opens on,
  // as the phone's launch screen does: never a black frame. A host's own
  // background is left alone.
  const host = container instanceof HTMLCanvasElement ? container.parentElement : container;
  if (host && getComputedStyle(host).backgroundColor === "rgba(0, 0, 0, 0)") {
    host.style.backgroundColor = LAUNCH_COLOUR;
  }
  await load();
  // Before the new canvas exists, so the two never share the page.
  current?.destroy();

  let canvas = container;
  let ownCanvas = false;
  if (!(container instanceof HTMLCanvasElement)) {
    canvas = document.createElement("canvas");
    canvas.style.cssText = "display:block;width:100%;height:100%;touch-action:none;outline:none";
    canvas.tabIndex = 0;
    container.append(canvas);
    ownCanvas = true;
  }

  // The catalog proxy's and the terrain's addresses, resolved against the
  // page: the worker that asks them has a base URL of its own. (Imagery
  // templates are left as given: resolving one would escape its braces.)
  const resolve = (url) => new URL(url, location.href).href;
  let sources = o.sources;
  if (sources?.catalog?.url) {
    sources = { ...sources, catalog: { ...sources.catalog, url: resolve(sources.catalog.url) } };
  }
  if (typeof sources?.terrain?.url === "string") {
    sources = { ...sources, terrain: { ...sources.terrain, url: resolve(sources.terrain.url) } };
  }
  const normalized = {
    name: o.name ?? "Globe",
    sources,
    profile: resolveProfile(o.profile ?? "auto"),
    deviceMemory: navigator.deviceMemory,
    backend: o.backend ?? "auto",
    view: o.view,
    maxAltitude: o.maxAltitude,
    ui: o.ui ?? true,
    refiningIndicator: o.refiningIndicator ?? true,
    attribution: o.attribution ?? "bottom-right",
    showUnsupportedMessage: o.showUnsupportedMessage ?? true,
    rememberView: o.rememberView ?? true,
    decodeWorkers: o.decodeWorkers,
    // Left out, the profile's own; above what a tab and the device allow,
    // held to it (`ready` says).
    gpuMemoryMib: o.gpuMemoryMib,
    pictures: o.pictures ?? false,
    airToggle: o.airToggle ?? true,
    imageryCompression: o.imageryCompression ?? "off",
    imageryEncodeLevel: o.imageryEncodeLevel,
    // Left out, the person's last choice holds, else off: the ground unlit.
    lighting: o.lighting,
    time: o.time,
    timeOffset: o.timeOffset,
    timeRate: o.timeRate,
    tilesets: o.tilesets ?? [],
    // Left out, each number is the law's: the film's filter as it is.
    tilesetFilter: o.tilesetFilter,
    // Left out, the engine's own numbers; `false` reads a cliff as it is.
    steepFaces: o.steepFaces,
    // Off unless the host names a collector: nothing is sent by default.
    telemetry: o.telemetry ?? undefined,
  };

  const listeners = new Map(EVENTS.map((kind) => [kind, new Set()]));
  let settle;
  const drawing = new Promise((resolve, reject) => {
    settle = { resolve, reject };
  });
  const onEvent = (kind, detail) => {
    // A session that cannot start yet is said over the view and tried
    // again, as on a phone: it is an `error` event, not a failed creation.
    if (kind === "ready") {
      settle.resolve();
    } else if (kind === "unsupported") {
      settle.reject(new UnsupportedError(detail.message));
      return;
    }
    for (const listener of listeners.get(kind) ?? []) {
      try {
        listener(detail);
      } catch (e) {
        console.error(e);
      }
    }
  };

  // Written out here, literally, so a bundler sees the worker script and
  // ships it with everything it imports.
  const makeWorker = () => new Worker(new URL("./worker.js", import.meta.url), { type: "module" });

  let handle;
  try {
    handle = startViewer(canvas, normalized, makeWorker, onEvent);
  } catch (e) {
    if (ownCanvas) canvas.remove();
    throw new StartError(e?.message ?? String(e));
  }
  const viewer = new Viewer(handle, listeners, () => {
    if (ownCanvas) canvas.remove();
    if (current === viewer) current = null;
  });
  current = viewer;
  try {
    await drawing;
  } catch (e) {
    viewer.destroy();
    throw e;
  }
  return viewer;
}

/** A viewer on the page. */
class Viewer {
  #handle;
  #listeners;
  #cleanup;

  constructor(handle, listeners, cleanup) {
    this.#handle = handle;
    this.#listeners = listeners;
    this.#cleanup = cleanup;
  }

  /** `"webgpu"` or `"webgl2"`: what the viewer draws through. */
  get backend() {
    const b = this.#handle?.backend;
    return b === "webgpu" ? "webgpu" : b ? "webgl2" : undefined;
  }

  /** Puts the eye there at once. */
  setView(view) {
    this.#live().goTo(view.lon, view.lat, view.altitude, view.heading, view.pitch, undefined);
  }

  /** Glides there, over `duration` seconds (2.5 unless said). */
  flyTo(view, { duration = 2.5 } = {}) {
    this.#live().goTo(view.lon, view.lat, view.altitude, view.heading, view.pitch, duration);
  }

  /** The view the last frame was drawn from. */
  getView() {
    return this.#live().getView();
  }

  /** Calls `listener` on each `event`; returns the function that stops it. */
  on(event, listener) {
    const set = this.#listeners.get(event);
    if (!set) throw new TypeError(`unknown event ${JSON.stringify(event)}`);
    set.add(listener);
    return () => set.delete(listener);
  }

  /**
   * The canvas size is observed, so a layout change needs nothing; call this
   * after changing the container's size in a way no layout sees, and the next
   * frame takes the new size.
   */
  resize() {
    this.#live().redraw();
  }

  /** Stops drawing and holds the loads, as a hidden tab does. */
  pause() {
    this.#live().pause();
  }

  /** Draws and loads again. */
  resume() {
    this.#live().resume();
  }

  /**
   * Draws a diagnostic view until another is asked: `"normal"` (the
   * picture), `"unlit"`, `"coverage"`, `"geometry"`, `"levels"` (each tile
   * coloured by the imagery level it wears), `"lag"` (each tile coloured
   * by how far under the level it asked for it wears) or `"cap"` (each
   * tile coloured by the levels its terrain's level denies its imagery).
   * The `D` key cycles the same views.
   */
  diagnostic(view) {
    this.#live().diagnostic(String(view));
  }

  /**
   * Lights the ground — `"on"`, by the sun and the Moon, seen through the
   * air — or draws the imagery as sampled, `"off"` (the default), from now
   * on and for the next session, as the menu's View › Lighting does.
   */
  lighting(mode) {
    this.#live().lighting(String(mode));
  }

  /**
   * Drapes another of the page's imagery layers (`sources.imagery`), by its
   * key or its name, from now on, as the menu's View › Imagery does. Each
   * tile wears its old picture until the new one can be drawn.
   */
  imagery(layer) {
    this.#live().imagery(String(layer));
  }

  /**
   * How finely the ground is chosen from now on, against the profile's own
   * rule: 1 as it is, 2 each tile as from half as far, within [0.25, 4].
   */
  detail(times) {
    this.#live().detail(Number(times));
  }

  /**
   * Records the session, or closes the recording. Closed, the recording
   * comes as a `recording` event: the bytes of an MCAP file in tuile's
   * session format, for the page to save. It is closed too when it holds
   * its bound: `boundMib` if given, held to what the page's memory allows,
   * else that.
   */
  record(on, boundMib) {
    this.#live().record(
      Boolean(on),
      boundMib === undefined || boundMib === null ? undefined : Number(boundMib),
    );
  }

  /** A few words of the page's onto the recording, on the frame being drawn. */
  note(text) {
    this.#live().note(String(text));
  }

  /**
   * Asks the budget what a `tuile://budget?…` link asks a desktop viewer:
   * `query` is the link's query, read by the same parser with the same
   * bounds — `"in_flight_drape=128"` (the network loads of drapes in
   * flight at once), `"spec=fpv&margin=300"`, `"spec=auto"` to give the
   * choice back to the context. A key or a value the link would refuse
   * throws, and nothing changes.
   */
  budget(query) {
    this.#live().budget(String(query));
  }

  /** Releases the GPU, the worker and every listener. The viewer is unusable after. */
  destroy() {
    if (!this.#handle) return;
    this.#handle.destroy();
    this.#handle.free();
    this.#handle = null;
    for (const set of this.#listeners.values()) set.clear();
    this.#cleanup();
  }

  #live() {
    if (!this.#handle) throw new Error("the viewer has been destroyed");
    return this.#handle;
  }
}
