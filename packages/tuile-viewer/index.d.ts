// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

/** Where the eye is and how it looks: degrees and metres. */
export interface View {
  /** Longitude of the eye, degrees, east positive. */
  lon: number;
  /** Latitude of the eye, degrees, north positive. */
  lat: number;
  /** Height of the eye above the ellipsoid, metres (1 to 1e8). */
  altitude: number;
  /** Compass heading, degrees clockwise from north. 0 unless said. */
  heading?: number;
  /** Angle below the horizon, degrees; 90 looks straight down, and is the default. */
  pitch?: number;
}

/** One imagery layer: from the catalog by asset number, or from a URL template. */
export interface ImageryLayer {
  /** Lower case, no spaces: what the layer is called in code. */
  key: string;
  /** What a person reads. */
  name: string;
  /** Whose pictures these are; kept on screen while the layer is. */
  attribution: string;
  /** The catalog's asset number. Give this or `template`. */
  asset?: number;
  /**
   * `https://…/{z}/{x}/{y}.png`, addressed XYZ: row 0 in the north. Give this
   * or `asset`. Absolute; the server must answer with
   * `Access-Control-Allow-Origin`.
   */
  template?: string;
  /** The grid a template's tiles are cut on. `webmercator` unless said. */
  scheme?: "webmercator" | "geographic";
  /** The deepest level a template serves. */
  maxLevel?: number;
}

/** Where terrain and imagery come from. */
export interface Sources {
  /**
   * The catalog that resolves asset numbers to tile endpoints: `url` is the
   * address of the catalog proxy, which holds the catalog's token on the server
   * (`tuile-catalog-proxy`). Relative to the page unless absolute. The page
   * never holds a token. Required only when a source is named by `asset`.
   */
  catalog?: { url: string };
  /**
   * The terrain: an asset of the catalog, or quantized-mesh terrain served at
   * the URL of its `layer.json` (relative to the page unless absolute; no
   * token, and the server must answer with `Access-Control-Allow-Origin`).
   * Its tiles are addressed as the `layer.json` says — TMS, row 0 in the south.
   */
  terrain: { asset: number } | { url: string };
  /** The layers, in the order a person should meet them; the first is shown first. */
  imagery: ImageryLayer[];
}

export interface ViewerOptions {
  sources: Sources;
  /** The host application's name, used in messages. */
  name?: string;
  /** The numbers the session runs with. `auto` unless said. */
  profile?: "auto" | "desktop" | "handheld";
  /** The graphics backend. `auto`: WebGPU where there is one, else WebGL2. */
  backend?: "auto" | "webgpu" | "webgl2";
  /**
   * Where the eye opens. Without it, where the last viewer of this `name` on
   * this site was left (see `rememberView`), else straight down on western
   * Europe from 2 000 km.
   */
  view?: View;
  /** Whether the on-screen compass, zoom controls and menu are drawn. `true` unless said. */
  ui?: boolean;
  /**
   * Whether the small indicator in the corner is drawn while the view still
   * shows coarser tiles. `true` unless said; a page that says so itself, from
   * the `loading` event, leaves it out.
   */
  refiningIndicator?: boolean;
  /**
   * The bottom corner the caption keeps to: whose pictures are on screen, and
   * the last thing the viewer said. `bottom-right` unless said.
   */
  attribution?: "bottom-right" | "bottom-left";
  /** Whether a viewer that cannot draw says so in the container. `true` unless said. */
  showUnsupportedMessage?: boolean;
  /**
   * Whether a viewer created without `view` opens where the last one was left,
   * kept in the site's local storage. `true` unless said.
   */
  rememberView?: boolean;
  /**
   * The most Web Workers that decode imagery and terrain beside the geometry
   * server's: one per core the browser reports, less one, up to this. `0`
   * decodes on the geometry server's own worker. `4` unless said.
   */
  decodeWorkers?: number;
  /**
   * The graphics memory the ground may take, MiB, in place of the profile's
   * own: for a page that takes pictures of a view and would rather wait for
   * its detail than draw it coarser. Held to what a tab's heaps and the
   * device allow; `ready` says what the ground got.
   */
  gpuMemoryMib?: number;
  /** Whether the page is told of every frame (`picture`). `false` unless said. */
  pictures?: boolean;
  /** Whether the on-screen controls have their atmosphere checkbox. `true` unless said. */
  airToggle?: boolean;
  /**
   * The highest the eye may go, metres above the ellipsoid: a zoom out slows
   * into it, and a `view` or a `flyTo` above it is held to it. By default
   * twice the distance at which the whole globe fits the view — 36 043 km.
   */
  maxAltitude?: number;
  /**
   * How imagery is held on the GPU. `"off"` unless said: RGBA8, as always.
   * `"auto"` holds it block-compressed — a quarter of the memory — in the
   * best format the page's own device samples: BC7 or ASTC 4×4 encoded on the
   * GPU under WebGPU, ASTC 4×4 (phones) or BC7 (desktops) encoded in the
   * decode workers under WebGL2, which has no compute. `"bc7"` and `"astc"`
   * name the format. A device that can hold none of them stays RGBA8; a tile
   * that cannot be encoded is held as RGBA8, never left out.
   */
  imageryCompression?: "off" | "auto" | "bc7" | "astc";
  /**
   * How hard the GPU encoder searches each block when imagery is encoded on
   * the GPU (WebGPU): 0 (the default, the fastest) to 4, each level more GPU
   * time for sharper blocks. The encodes per frame shrink to keep the frame's
   * GPU time. No effect when nothing is encoded on the GPU.
   */
  imageryEncodeLevel?: 0 | 1 | 2 | 3 | 4;
  /**
   * Whether the ground is lit. `"off"` unless said, or unless the person
   * turned it on (**View › Lighting**, kept in the page's local storage):
   * the imagery as sampled, no sun shading, no air. `"on"` lights it by the
   * sun and the Moon and draws the air between the eye and the ground — the
   * physical picture, and most of the GPU's work at rest (about four times
   * the GPU time a frame). Said here, it wins over the person's last choice.
   */
  lighting?: "off" | "on";
  /**
   * What the tilesets state of the filter on a surface whose material
   * carries its light (`KHR_materials_unlit`, photogrammetry): its
   * brightness, contrast and pivot, each a number above zero, the law's
   * where left out — the same filter a film draws such a surface with.
   */
  tilesetFilter?: { brightness?: number; contrast?: number; pivot?: number };
  /**
   * How the imagery of a steep face is read: an aerial photograph sees a
   * cliff edge on, and is stretched down it into streaks. `false` leaves it
   * as it is; each number left out is the default's.
   */
  steepFaces?:
    | boolean
    | {
        /** The slope the change starts at, degrees from level (65). */
        from?: number;
        /** The slope it is whole at, degrees from level (83). */
        full?: number;
        /** How many mip levels coarser a face is read (3); 0 for none. */
        blur?: number;
        /** The grain given back, a share of the brightness (0.16). */
        grain?: number;
        /** The grain's coarse cells, metres (4). */
        coarse?: number;
        /** The grain's fine cells, metres (1). */
        fine?: number;
      };
  /**
   * The instant the scene is lit for — where the sun, the Moon and the stars
   * stand: `"now"` (the default), `"sunset"` or `"sunrise"` (the next one over
   * the opening view), or an RFC 3339 instant (`"2026-06-21T19:42:00Z"`).
   */
  time?: string;
  /** Added to `time`: a signed duration, `"-3h30m"`, `"+45m"`, `"90s"`. */
  timeOffset?: string;
  /**
   * Scene seconds a second: 1 (real time, the default), 60 (an hour a
   * minute), 0 (frozen), negative to run backwards.
   */
  timeRate?: number;
  /**
   * 3D Tiles tilesets of the catalog offered over the globe, each a switch in
   * the menu: off until the person turns it on (the choice is kept for the
   * next visit), or on from the start with `on: true`. Drawn where they have
   * content, replacing the ground there; their credits are shown in a bar
   * below the picture while they are drawn. None by default.
   */
  tilesets?: TilesetOffer[];
  /**
   * Where the viewer's performance numbers are sent, over OTLP/HTTP (JSON):
   * frame times, uploads, the graphics budget, each tile request's duration
   * and whether the browser's cache answered, and the camera's pose
   * (position, height, orientation, field of view). Nothing is sent without
   * it. Never sent: the device's own location (the browser's geolocation),
   * a tile's address, anything about the person. The menu's *Telemetry*
   * item switches it off and on.
   *
   * A token in `headers` is visible to anyone who reads the page: use one
   * that can only push, limited by origin and rate on the collector's side.
   */
  telemetry?: TelemetryOptions;
}

/** A collector to send the viewer's performance numbers to. */
export interface TelemetryOptions {
  /** The OTLP/HTTP base URL; `/v1/metrics` is appended. No query, no user. */
  endpoint: string;
  /** Request headers: typically `{ Authorization: "Bearer <push token>" }`. */
  headers?: Record<string, string>;
  /** Resource attributes, kept only if allow-listed (`deployment.environment`). */
  attributes?: Record<string, string>;
  /** Seconds between two pushes: 15 by default. */
  intervalSeconds?: number;
  /** The service name; `tuile-viewer` by default. */
  serviceName?: string;
}

/** A 3D Tiles tileset of the catalog, offered over the globe. */
export interface TilesetOffer {
  /** Its asset number in the catalog. */
  asset: number;
  /** What the menu calls it; `3D Tiles <asset>` when left out. */
  name?: string;
  /** On from the start, whatever the last visit left. */
  on?: boolean;
}

export interface ViewerEvents {
  /** The viewer draws, through this backend. */
  ready: {
    backend: string;
    /** The graphics memory the ground got, MiB. */
    gpuMemoryMib: number;
    /** Whether `gpuMemoryMib` as stated was above what a tab and this device allow, and held to it. */
    gpuMemoryHeld: boolean;
  };
  /** The loading indicator came or went, or its progress moved. */
  loading: { shown: boolean; progress: number | null };
  /**
   * Something went wrong that the person should hear about. It is also shown over
   * the view; a session that cannot start is tried again.
   */
  error: { title: string; message: string };
  /** The view, a few times a second at most while it moves. */
  viewChanged: Required<View>;
  /** The layer on screen changed, and with it whose pictures these are. */
  attributionChanged: { layer: string; name: string; attribution: string };
  /**
   * How far the picture is, once a second: tiles drawn (and among the wanted
   * ones those drawn bare), loads still to land (and of them in flight), the
   * coverage and the sharpness in words, whether the graphics budget has
   * converged (`null` before it says), what the GPU holds for the ground
   * (MiB), the budget's relaxation (`scale`, 1 is none) and what it holds
   * against its target (MiB).
   */
  progress: {
    tiles: number;
    bare: number;
    loading: number;
    inFlight: number;
    coverage: string;
    sharpness: string;
    converged: boolean | null;
    mib: number;
    scale: number;
    heldMib: number;
    targetMib: number;
  };
  /**
   * One turn of the loop, with the `pictures` option: what the frame lacks
   * of the picture its view asks for. All zeros and `answered`: it is that
   * picture, whole. Told in the frame's own task, so a handler can read the
   * canvas.
   */
  picture: {
    drawn: boolean;
    answered: boolean;
    coarser: number;
    lost: number;
    bare: number;
    underDraped: number;
    changing: number;
  };
  /**
   * A recording closed (`record(false)`, the viewer destroyed, or its bound held): the bytes
   * of an MCAP file in tuile's session format, and the frames it holds.
   */
  recording: {
    bytes: Uint8Array;
    frames: number;
    /** `asked`: closed by `record(false)` or the viewer destroyed; `bound`: it held its bound. */
    reason: "asked" | "bound";
    /** The bound it had, bytes. */
    bound: number | null;
  };
}

/** The diagnostic views, in the order the `D` key cycles them. */
export type DiagnosticView = "normal" | "unlit" | "coverage" | "geometry" | "levels" | "lag" | "cap";

export interface Viewer {
  /** What the viewer draws through. */
  readonly backend: "webgpu" | "webgl2" | undefined;
  /** Puts the eye there at once. */
  setView(view: View): void;
  /** Glides there: up, across and down, over `duration` seconds (2.5 unless said). */
  flyTo(view: View, options?: { duration?: number }): void;
  /** The view the last frame was drawn from; `undefined` before the first. */
  getView(): Required<View> | undefined;
  /** Calls `listener` on each `event`; returns the function that stops it. */
  on<K extends keyof ViewerEvents>(event: K, listener: (detail: ViewerEvents[K]) => void): () => void;
  /** Draws a frame now. The canvas size is observed, so a layout change needs nothing. */
  resize(): void;
  /** Stops drawing and holds the loads, as a hidden tab does. */
  pause(): void;
  /** Draws and loads again. */
  resume(): void;
  /**
   * Draws a diagnostic view until another is asked; the `D` key cycles the
   * same views. `levels` colours each tile by the imagery level it wears,
   * one hue a level round a wheel of eight (red 8 and 16, orange 9, yellow
   * 10, green 11, cyan 12, blue 13, violet 14, magenta 15); `lag` colours
   * each tile by how far under the level it asked for it wears (green at
   * it, yellow one under, orange two, red three or more, blue finer).
   */
  diagnostic(view: DiagnosticView): void;
  /**
   * Lights the ground (`"on"`) or draws the imagery as sampled (`"off"`,
   * the default), from now on and for the next session — as the menu's
   * **View › Lighting** does.
   */
  lighting(mode: "off" | "on"): void;
  /**
   * Asks the budget what a `tuile://budget?…` link asks a desktop viewer,
   * `query` being the link's query: `"in_flight_drape=128"`,
   * `"spec=fpv&margin=300"`, `"spec=auto"`. Throws on a key or a value the
   * link would refuse.
   */
  budget(query: string): void;
  /** Drapes another of the page's imagery layers, by key or name. */
  imagery(layer: string): void;
  /** How finely the ground is chosen: 1 as it is, 2 each tile as from half as far, within [0.25, 4]. */
  detail(times: number): void;
  /**
   * Records the session — every frame's camera and context, the sky's state,
   * the input, a few pictures a second, the picture's progress once a second,
   * the page's notes — or closes the recording, which then comes as a
   * `recording` event for the page to save. Readable with tuile's tools
   * (`tuile-record`, Foxglove) and replayable in tuile's viewer.
   */
  record(on: boolean, boundMib?: number): void;
  /** A few words of the page's onto the recording, on the frame being drawn. */
  note(text: string): void;
  /** Releases the GPU, the worker and every listener. The viewer is unusable after. */
  destroy(): void;
  /**
   * Reserved for the control API of the graphics budget: budgets, GPU
   * figures, frame readback, scripted moves. Not available yet.
   */
  readonly debug?: never;
}

/** Neither WebGPU nor WebGL2 is available, or the one asked for is not. */
export class UnsupportedError extends Error {
  readonly name: "UnsupportedError";
}

/** The options are wrong. */
export class StartError extends Error {
  readonly name: "StartError";
}

/**
 * Creates a viewer in `container` — an element it fills with a canvas, or a
 * canvas to draw into — and resolves once it draws.
 */
export function createViewer(container: HTMLElement, options: ViewerOptions): Promise<Viewer>;
