<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->
# Sample data

Public sample data, as git submodules. Nothing here is part of this
repository: a submodule is a pointer to another repository at one commit, and
each keeps its own licence. They are not fetched by a plain clone nor by CI.

```bash
git submodule update --init --depth 1 samples/3d-tiles-samples   # one of them
git submodule update --init --depth 1                             # all (about 2 GB)
```

| Path | What it exercises | Licence |
|---|---|---|
| `gltf-sample-assets` | glTF 2.0 models with `KHR_texture_basisu` (KTX 2.0), `EXT_texture_webp`, `EXT_meshopt_compression`, `KHR_mesh_quantization`, `KHR_draco_mesh_compression` variants | per model, in each model's `README.md` and `LICENSE.md` |
| `3d-tiles-samples` | 3D Tiles 1.0 and 1.1 tilesets: `b3dm`, `i3dm`, `pnts`, implicit tiling, multiple contents, metadata | stated in its `README.md` |
| `3d-tiles-spec-data` | Under `Specs/Data/Cesium3DTiles/`: point clouds (Draco, quantized, RGB565, normals, batched), Gaussian splats (`KHR_gaussian_splatting`), composite, instanced and implicit tilesets | Apache-2.0 |
| `spz` | Reference repository of the compressed Gaussian splat format, with its samples | MIT |

A test never depends on a submodule being present. A file a test needs is
copied into `fixtures/` with its source and licence beside it; a demonstration
that reads from here skips, by name, when the submodule is absent.
