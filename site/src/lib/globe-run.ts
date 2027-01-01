// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

// The engine running in a `components/Globe.astro`: the one way a page of
// either site starts it. The picture under it stays until the engine has drawn
// the whole globe, and for good where it cannot.

import {
  DEEPEST_IMAGERY,
  FOVY,
  OPENING,
  PRELOADED_TERRAIN,
  RADIUS,
  SHIPPED_IMAGERY,
  geographicTiles,
  mercatorTiles,
} from './coarse.mjs';

export interface View {
  lon: number;
  lat: number;
  altitude: number;
  heading?: number;
  pitch?: number;
}

export interface Running {
  getView(): Required<View>;
  setView(view: View): void;
  flyTo(view: View, options?: { duration?: number }): void;
  diagnostic(view: 'normal' | 'levels'): void;
  destroy(): void;
}

export interface Options {
  /** A scene document; without one, the bare Earth. */
  scene?: string;
  /** Where the eye opens, over the scene's own camera. */
  view?: View;
  /** Called when the engine's picture replaces the still one. */
  onLive?: () => void;
  /** Called when it goes back to the still one. */
  onStill?: () => void;
}

/** The view the still picture shows, for a stage of this shape. */
export function wholeEarth(stage: HTMLElement): View {
  const narrow = Math.min(1, stage.clientWidth / stage.clientHeight);
  const angle = Math.atan(OPENING.fill * narrow * Math.tan((FOVY * Math.PI) / 360));
  return { lon: OPENING.lon, lat: OPENING.lat, altitude: RADIUS / Math.sin(angle) - RADIUS };
}

// The coarse globe, fetched before the engine asks for it: from then on the
// network can only sharpen the picture, never empty it.
let coarse: Promise<unknown> | undefined;
const preload = () =>
  (coarse ??= Promise.all(
    [
      '/engine/relief/layer.json',
      ...geographicTiles(PRELOADED_TERRAIN).map(([z, x, y]) => `/engine/relief/${z}/${x}/${y}.terrain`),
      ...mercatorTiles(SHIPPED_IMAGERY).map(([z, x, y]) => `/imagery/${z}/${x}/${y}.jpg`),
    ].map(async (address) => {
      const answer = await fetch(address);
      if (!answer.ok) throw new Error(address);
      await answer.arrayBuffer();
    }),
  ).catch((error) => {
    coarse = undefined;
    throw error;
  }));

// The lowest the bare globe is seen from, metres: under it the free imagery is
// one blur over the whole stage.
const LOWEST = 600000;

/** Keeps the eye from going down past what the imagery can show. */
function holdAbove(engine: HTMLElement, viewer: Running) {
  // The wheel stops at the floor; a pinch or a double tap is brought back.
  engine.addEventListener(
    'wheel',
    (event) => {
      if (event.deltaY < 0 && viewer.getView()?.altitude <= LOWEST) {
        event.preventDefault();
        event.stopPropagation();
      }
    },
    { capture: true, passive: false },
  );
  const lift = () => {
    const view = viewer.getView();
    if (view && view.altitude < LOWEST * 0.8) viewer.flyTo({ ...view, altitude: LOWEST }, { duration: 0.6 });
  };
  for (const end of ['pointerup', 'touchend', 'wheel']) {
    engine.addEventListener(end, () => setTimeout(lift, 400), { passive: true });
  }
}

async function canDraw() {
  if (typeof WebAssembly !== 'object' || typeof Worker !== 'function') return false;
  const gpu = (navigator as unknown as { gpu?: { requestAdapter(): Promise<unknown> } }).gpu;
  if (gpu && (await gpu.requestAdapter().catch(() => null))) return true;
  return Boolean(document.createElement('canvas').getContext('webgl2'));
}

/**
 * Starts the engine in `root`, a `Globe` element. Resolves with the viewer
 * once it draws, or with nothing where the still picture stays.
 */
export async function runGlobe(root: HTMLElement, options: Options = {}): Promise<Running | undefined> {
  const part = <T extends Element = HTMLElement>(name: string) => root.querySelector(`[data-${name}]`) as T;
  const engine = part('engine');
  const status = part('status');
  const start = part<HTMLButtonElement>('start');

  const say = (what: string) => {
    status.hidden = false;
    status.textContent = what;
  };
  const still = (why: string) => {
    root.classList.remove('live');
    options.onStill?.();
    say(why);
  };
  root.classList.remove('live');
  start.hidden = true;

  if (!(await canDraw())) {
    still('The live globe needs WebGPU or WebGL2. This is a picture of it.');
    return;
  }
  // The person asked to save data, or the line cannot carry the engine.
  const line = (navigator as unknown as { connection?: { saveData?: boolean; effectiveType?: string } }).connection;
  if (line?.saveData || line?.effectiveType?.includes('2g')) {
    say('The live globe is a large download.');
    start.hidden = false;
    await new Promise((asked) => start.addEventListener('click', asked, { once: true }));
    start.hidden = true;
  }

  say('Starting the engine…');
  const late = setTimeout(() => say('The live globe is slow to arrive. This picture stands in.'), 20000);
  try {
    const library = '/engine/index.js';
    const [{ createViewer }] = await Promise.all([import(/* @vite-ignore */ library), preload()]);
    const view = options.view ?? (options.scene?.includes('\ncamera:') ? undefined : wholeEarth(root));
    const viewer = await createViewer(engine, {
      name: 'Tuile',
      ui: false,
      rememberView: false,
      showUnsupportedMessage: false,
      view,
      scene: options.scene,
      sources: {
        terrain: { url: '/engine/relief/layer.json' },
        imagery: [
          {
            key: 'earth',
            name: 'Blue Marble',
            attribution: 'NASA Blue Marble',
            template: `${location.origin}/imagery/{z}/{x}/{y}.jpg`,
            maxLevel: DEEPEST_IMAGERY,
          },
        ],
      },
    });
    // Shown once nothing of the first view is still on its way.
    let held = false;
    const show = () => {
      clearTimeout(late);
      root.classList.add('live');
      status.hidden = true;
      options.onLive?.();
    };
    const stop = viewer.on('loading', ({ shown }: { shown: boolean }) => {
      held = shown;
      if (!shown) {
        stop();
        show();
      }
    });
    // A viewer that never raised its indicator had nothing to wait for.
    setTimeout(() => {
      if (!held && !root.classList.contains('live')) show();
    }, 3000);
    if (!options.scene) holdAbove(engine, viewer);
    engine.addEventListener(
      'webglcontextlost',
      () => still('The graphics device was lost. Reload to start the globe again.'),
      true,
    );
    return viewer;
  } catch (error) {
    clearTimeout(late);
    console.error(error);
    still('The live globe could not start here. This is a picture of it.');
  }
}
