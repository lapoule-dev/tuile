// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

// The colour tokens read from `styles/tokens.css`, and their contrast. The
// check script, the design page and the rustdoc theme all read them here, so
// none of them can state a colour the stylesheet does not hold.

/** What text must reach against what is behind it (WCAG AA, body text). */
export const AA = 4.5;

const surfaces = ['bg', 'bg-sunk', 'bg-raised'];
const tints = ['link-soft', 'ok-soft', 'accent-soft'];
const fields = ['space-field', 'night-field', 'ocean-field', 'leaf-field', 'earth-field'];

const on = (texts, grounds) => texts.flatMap((text) => grounds.map((ground) => [text, ground]));

/** Every text-on-background pair the system allows. Add a use, add its pair. */
export const pairs = [
  ...on(['fg', 'fg-muted', 'fg-faint', 'link', 'ok', 'accent'], surfaces),
  ...on(['fg', 'fg-muted'], tints),
  ['link', 'link-soft'],
  ['ok', 'ok-soft'],
  ['accent', 'accent-soft'],
  // A link in a card tinted as owed.
  ['link', 'accent-soft'],
  // The primary button.
  ['bg', 'accent'],
  ['bg', 'accent-hover'],
  ...on(['on-field', 'on-field-muted'], fields),
  ...on(['code-fg', 'code-comment', 'code-keyword', 'code-string', 'code-constant', 'code-punct'], ['bg-sunk']),
];

/** Colour tokens that carry no text and that nothing is written on. */
export const decorative = ['border', 'border-strong', 'art-air', 'art-ocean', 'art-leaf', 'art-earth', 'art-sand'];

/** `{ name: { light, dark } }` for every colour token of the stylesheet. */
export function colours(css) {
  const declared = new Map(
    [...css.replace(/\/\*[\s\S]*?\*\//g, '').matchAll(/--([\w-]+):\s*([^;]+);/g)].map((m) => [m[1], m[2].trim()]),
  );
  const resolve = (value) => {
    const both = /^light-dark\(\s*(#[0-9a-f]{6})\s*,\s*(#[0-9a-f]{6})\s*\)$/i.exec(value);
    if (both) return { light: both[1], dark: both[2] };
    const alias = /^var\(--([\w-]+)\)$/.exec(value);
    return alias && declared.has(alias[1]) ? resolve(declared.get(alias[1])) : null;
  };
  return Object.fromEntries(
    [...declared].map(([name, value]) => [name, resolve(value)]).filter(([, v]) => v),
  );
}

const luminance = (hex) => {
  const [r, g, b] = [1, 3, 5].map((i) => {
    const c = parseInt(hex.slice(i, i + 2), 16) / 255;
    return c <= 0.04045 ? c / 12.92 : ((c + 0.055) / 1.055) ** 2.4;
  });
  return 0.2126 * r + 0.7152 * g + 0.0722 * b;
};

export function ratio(a, b) {
  const [hi, lo] = [luminance(a), luminance(b)].sort((x, y) => y - x);
  return (hi + 0.05) / (lo + 0.05);
}

/** Two decimals, rounded down: a figure never reads better than it is. */
export const figure = (r) => (Math.floor(r * 100) / 100).toFixed(2);

/** Every pair in both themes, worst first. */
export function measure(tokens) {
  return ['light', 'dark']
    .flatMap((theme) =>
      pairs.map(([text, ground]) => {
        if (!tokens[text] || !tokens[ground]) throw new Error(`no colour token for --${text} on --${ground}`);
        return { theme, text, ground, ratio: ratio(tokens[text][theme], tokens[ground][theme]) };
      }),
    )
    .sort((a, b) => a.ratio - b.ratio);
}
