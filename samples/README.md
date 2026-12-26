<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->
# Sample data

Public sample data, fetched by `scripts/fetch-samples.sh` into this directory.
Nothing fetched is part of this repository: the directory is gitignored except
this index, each set is another repository at one pinned commit, and each keeps
its own licence. Neither a plain clone nor CI fetches them.

```bash
scripts/fetch-samples.sh                    # every set, about 2 GB
scripts/fetch-samples.sh 3d-tiles-samples   # the sets named
scripts/fetch-samples.sh --list
```

| Path | What it exercises | Licence |
|---|---|---|
| `gltf-sample-assets` | glTF 2.0 models with `KHR_texture_basisu` (KTX 2.0), `EXT_texture_webp`, `EXT_meshopt_compression`, `KHR_mesh_quantization`, `KHR_draco_mesh_compression` variants | per model, in each model's `README.md` and `LICENSE.md` |
| `3d-tiles-samples` | 3D Tiles 1.0 and 1.1 tilesets: `b3dm`, `i3dm`, `pnts`, implicit tiling, multiple contents, metadata | stated in its `README.md` |
| `3d-tiles-spec-data` | Under `Specs/Data/Cesium3DTiles/`: point clouds (Draco, quantized, RGB565, normals, batched), Gaussian splats (`KHR_gaussian_splatting`), composite, instanced and implicit tilesets | Apache-2.0 |
| `spz` | Reference repository of the compressed Gaussian splat format, with its samples | MIT |

A test never depends on a set being present. A file a test needs is
copied into `fixtures/` with its source and licence beside it; a demonstration
that reads from here skips, by name, when the set is absent.
