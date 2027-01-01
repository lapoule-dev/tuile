// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

// The coarse globe the front page carries with it, and where the finer one is.
// Read by the build script, the Worker and the page alike, so that the three
// cannot disagree.

/** Imagery levels that ship with the site: 85 tiles, the whole Earth. */
export const SHIPPED_IMAGERY = 3;

/** The deepest imagery level of the source. */
export const DEEPEST_IMAGERY = 8;

/** Terrain levels the page fetches before the engine starts. */
export const PRELOADED_TERRAIN = 2;

/**
 * The source: NASA's Blue Marble with shaded relief and bathymetry, a public
 * domain composite served with no key. Web Mercator, row before column.
 */
export const upstream = (z, x, y) =>
  `https://gibs.earthdata.nasa.gov/wmts/epsg3857/best/BlueMarble_ShadedRelief_Bathymetry/default/GoogleMapsCompatible_Level8/${z}/${y}/${x}.jpeg`;

/** Every `[z, x, y]` of a square tile grid down to `deepest`. */
export function mercatorTiles(deepest) {
  const out = [];
  for (let z = 0; z <= deepest; z++) {
    for (let x = 0; x < 2 ** z; x++) for (let y = 0; y < 2 ** z; y++) out.push([z, x, y]);
  }
  return out;
}

/** The same for the terrain's geographic grid, twice as wide as it is tall. */
export function geographicTiles(deepest) {
  const out = [];
  for (let z = 0; z <= deepest; z++) {
    for (let x = 0; x < 2 << z; x++) for (let y = 0; y < 1 << z; y++) out.push([z, x, y]);
  }
  return out;
}

/** Where the globe opens, and how much of the stage its disc fills. */
export const OPENING = { lon: 12, lat: 26, fill: 0.86 };

/** The engine's vertical field of view, degrees: what sizes the disc. */
export const FOVY = 35;

/** The Earth's equatorial radius, metres. */
export const RADIUS = 6378137;
