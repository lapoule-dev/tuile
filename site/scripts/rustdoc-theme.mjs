// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

// The API reference in the site's colours: rustdoc's own theme variables, given
// the values of the design tokens for its `light` and `dark` themes. The reader
// who picks another rustdoc theme gets that theme untouched.

import { colours } from '../src/lib/tokens.mjs';

// rustdoc's variable → the token it takes.
const map = {
  'main-background-color': 'bg',
  'main-color': 'fg',
  'sidebar-background-color': 'bg-sunk',
  'sidebar-background-color-hover': 'link-soft',
  'sidebar-current-link-background-color': 'bg-raised',
  'sidebar-border-color': 'border',
  'src-sidebar-background-selected': 'bg-raised',
  'src-sidebar-background-hover': 'link-soft',
  'code-block-background-color': 'bg-sunk',
  'table-alt-row-background-color': 'bg-sunk',
  'headings-border-bottom-color': 'border',
  'border-color': 'border',
  'button-background-color': 'bg-raised',
  'right-side-color': 'fg-faint',
  'link-color': 'link',
  'sidebar-link-color': 'link',
  'type-link-color': 'accent',
  'trait-link-color': 'ok',
  'function-link-color': 'link',
  'assoc-item-link-color': 'link',
  'macro-link-color': 'ok',
  'keyword-link-color': 'link',
  'attribute-link-color': 'link',
  'mod-link-color': 'link',
  'target-background-color': 'accent-soft',
  'target-border-color': 'accent',
  'stab-background-color': 'accent-soft',
  'stab-code-color': 'fg',
  'code-highlight-kw-color': 'code-keyword',
  'code-highlight-kw-2-color': 'code-constant',
  'code-highlight-lifetime-color': 'code-keyword',
  'code-highlight-prelude-color': 'code-constant',
  'code-highlight-prelude-val-color': 'code-keyword',
  'code-highlight-number-color': 'code-constant',
  'code-highlight-string-color': 'code-string',
  'code-highlight-literal-color': 'code-constant',
  'code-highlight-attribute-color': 'code-keyword',
  'code-highlight-self-color': 'code-keyword',
  'code-highlight-macro-color': 'code-string',
  'code-highlight-question-mark-color': 'code-keyword',
  'code-highlight-comment-color': 'code-comment',
  'code-highlight-doc-comment-color': 'code-punct',
};

/** The stylesheet handed to `rustdoc --extend-css`, from the text of `tokens.css`. */
export function rustdocTheme(css) {
  const tokens = colours(css);
  return ['light', 'dark']
    .map((theme) => {
      const rules = Object.entries(map).map(([variable, token]) => {
        if (!tokens[token]) throw new Error(`rustdoc theme: no colour token --${token}`);
        return `  --${variable}: ${tokens[token][theme]};`;
      });
      return `:root[data-theme="${theme}"] {\n${rules.join('\n')}\n}\n`;
    })
    .join('');
}
