# tuile-gltf

Binary glTF (glb) as this engine reads it: the codec `tuile-core` asks for,
and the decoder behind it.

`tuile-core` knows no content format. It states what one must answer —
`ContentCodec` — and owns the vocabulary a decode produces (`DecodedMesh`,
`DecodedTexture`, `DecodedPoints`, `DecodedTileContent`). This crate answers
for glb, and a host that wants glb registers `GltfCodec`:

```rust,ignore
use tuile_core::content::Codecs;

let codecs = Codecs::new().with(tuile_gltf::GltfCodec::shared());
```

The dependency runs from the format to the core, never the other way. That is
the whole arrangement: adding a format adds a crate, it does not touch the
engine.

## What it reads

glTF 2.0 and 2.1, in a glb container:

- The node hierarchy, composed in f64 — content placed in ECEF carries
  millions of metres, which f32 rounds by up to a quarter of a metre — then
  rebased onto the tile's origin and cast to f32 (`tuile-core`'s precision
  protocol).
- The implicit Y-up → Z-up rotation the 3D Tiles specification mandates on
  glTF content.
- Triangles and points. A primitive drawn as `POINTS` becomes a point cloud
  beside the meshes; lines and a 2.1 custom topology are skipped rather than
  failing the tile.
- Textures, by the core's format-neutral image reader
  (`tuile_core::images::decode_image`): PNG, JPEG, WebP, and KTX 2.0 with
  UASTC, BC7 or ASTC. A texture that cannot be read is the stand-in slate and
  a named refusal in the report — never a black one, and never a lost tile.
- `asset.copyright`, as the credit a consumer must show while it draws.
- glTF 2.1's external assets: a node standing in for a whole glTF held in
  another file. The bytes are fetched by the traversal, which owns the
  fetcher and the budget, and handed to the decode, which does no I/O.

The extensions it implements are listed, each with its reason, in
`SUPPORTED_REQUIRED`. A glTF whose `extensionsRequired` names one that is not
there is refused by that name — the tile cannot be drawn as its author meant,
and its parent stays drawn.

## What it is not

It is not the b3dm container. A b3dm holds a glb, and its codec
(`tuile-b3dm`) unwraps into one without knowing what a glb is; the registry
hands the payload here. Nothing in this crate reads b3dm, and nothing in
`tuile-b3dm` reads glTF.

It is not a glTF writer: the decode is all there is. Nothing in the workspace
encodes glb outside of test fixtures.
