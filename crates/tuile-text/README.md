<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->
<!-- Copyright (c) lapoule.dev -->

# tuile-text

A line of text as pixels, with no renderer attached.

[`Font`] lays out and rasterises one line of text into a coverage mask
([`Mask`]): one byte a pixel, which a backend uploads as a one-channel texture
and draws as one quad. The glyphs are rasterised by `ab_glyph` from one
bundled font, Inter Regular (SIL Open Font License 1.1,
`fonts/Inter-OFL.txt`) — a browser has no system font a wasm module can read,
and the same font is the same line on every shell. A line too wide for its
room is drawn smaller, down to a minimum, then cut with an ellipsis
([`Font::fit`]).

## Where it sits

Depends on `ab_glyph` alone. Used by the film (`tuile-film`,
`tuile-film-render`) and by the on-screen widgets of `tuile-ui`.

## Example

```rust
use tuile_text::Font;

let mask = Font::bundled().rasterize("France", 14.0);
assert_eq!(mask.height, Font::bundled().line_height(14.0));
```
