<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->
<!-- Copyright (c) lapoule.dev -->

# tuile-film

A pre-baked film, read frame by frame.

Everything a frame needs was decided by the bake: which tiles, which
meshes, which imagery. What is left for a renderer is bookkeeping — which
tiles enter and leave between two frames — plus the camera and the look.
That bookkeeping lives here, free of any GPU and any I/O, so the same film
drives any renderer, a headless binary as well as one compiled to wasm.

A film may be written as a scene document (`tuile-scene`): `scene::SceneFilm`
gives the bake its cameras, and the render each frame's light, route and
names. It opens no file, starts no thread and reads no source: it asks its
host for the heights its camera is held over.

`parts` cuts a film in packs and parts, and `make::make` makes them: over two
traits, one that bakes a stretch of frames and one that renders a part from
its pack, it gives the parts in the film's order. A farm, a machine and a page
implement the two; how many run at once and how often a step is tried are the
caller's.

## Where it sits

Depends on `tuile-core`, `tuile-pack`, `tuile-terrain`, `tuile-atmosphere`,
`tuile-overlay`, `tuile-scene` and `tuile-text` (the font names are set in). Used by `tuile-film-gpu` (which draws what it plans),
`tuile-film-native`, `tuile-bake` and `tuile-pack-api`.

## Example

```rust
use tuile_film::Look;

// The look a film gets unless it asks for another: no shadow, no air.
let look = Look::default();
assert_eq!(look.shadow, 0.0);
```

## Features

None. Wasm-clean.

## Documentation

- [`docs/22-film-jobs.md`](https://github.com/lapoule-dev/tuile/blob/main/docs/22-film-jobs.md)
- [`docs/19-sky-atmosphere.md`](https://github.com/lapoule-dev/tuile/blob/main/docs/19-sky-atmosphere.md)
