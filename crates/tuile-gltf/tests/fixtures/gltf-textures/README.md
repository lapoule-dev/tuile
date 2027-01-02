# Textures of a glTF in every encoding a tile may carry

One quad, one 256 x 256 RGBA texture, written as binary glTF with the texture
held in each encoding the content decoder is tested on.

## Source and licence

`source/` is the Khronos glTF-Sample-Assets model **SimpleTexture**
(`Models/SimpleTexture/glTF`, fetched 2026-12-21 from
`https://github.com/KhronosGroup/glTF-Sample-Assets`), licence **CC0-1.0**
(`source/LICENSE.md`, `source/README.md` are the repository's own files,
unchanged). Its texture is `source/testTexture.png`.

The `.glb` files here are that model repacked by `generate.py` (standard
library only) around the image encoded by the tools below. They are derived
works of a CC0 asset: CC0-1.0, and MIT OR Apache-2.0 for `generate.py`.

## The encodings

Made on 2026-12-21 in a scratch directory, from `source/testTexture.png`:

```sh
basisu -uastc -ktx2 -ktx2_no_zstandard -mipmap -output_file uastc.ktx2 testTexture.png
basisu -uastc -ktx2 -mipmap -output_file uastc-zstd.ktx2 testTexture.png
basisu -ktx2 -mipmap -output_file etc1s.ktx2 testTexture.png
cwebp -q 90 testTexture.png -o texture.webp
python3 -I generate.py <that directory> <this directory>
```

`basisu` is the Basis Universal encoder, v2.50.0 (Apache-2.0); `cwebp` is
libwebp's (BSD-3-Clause). Only the outputs are kept; neither tool is a
dependency of the build.

| File | Texture | What it exercises |
|---|---|---|
| `png.glb` | PNG | the plain path, unchanged |
| `webp.glb` | WebP lossy, `EXT_texture_webp` required | the WebP path |
| `uastc.glb` | KTX 2.0, UASTC, mips, no supercompression, `KHR_texture_basisu` required | UASTC transcoded to the device's block format, or unpacked |
| `uastc-zstd.glb` | the same, Zstandard supercompressed | the same, through the supercompression reader |
| `etc1s.glb` | KTX 2.0, ETC1S (BasisLZ), required | a texture nothing here transcodes: refused by name, tile kept |
| `etc1s-with-png.glb` | ETC1S used beside a core PNG source | the PNG is the way out |
| `required-unknown.glb` | PNG, `EXT_texture_future` required | an unsupported required extension is refused by name |

Real files, real encoders. What the tests build in memory instead (BC7 and
ASTC KTX 2.0, malformed bytes) is said in the tests that build it.

## Khronos textures, unchanged (`khronos/`)

Two KTX 2.0 textures of the Khronos glTF-Sample-Assets model
**StainedGlassLamp** (`Models/StainedGlassLamp/glTF-KTX-BasisU`, commit
`6927e3f7` of the repository), licence **CC-BY-4.0** (`khronos/LICENSE.md` is
the model's own; attribution as the model's README gives it), written by the
asset authors' encoder, unchanged:

| File | Holds | SHA-256 |
|---|---|---|
| `StainedGlassLamp_bulbs_occlusion.ktx2` | 256 x 256, 9 levels, supercompression 2 (Zstandard) | `54c646ddc5bcdbe5bcdeed17c22e47bfde61fba43739c395e656a9defd3807ee` |
| `StainedGlassLamp_hardware_basecolor.ktx2` | 512 x 512, 10 levels, supercompression 1 (BasisLZ, ETC1S) | `f96c1526e96abd9c19bba3667cc08aeec529f73e0fccfb9d5cb37be41c791c2f` |
