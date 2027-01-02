# SPDX-License-Identifier: MIT OR Apache-2.0
# Copyright (c) lapoule.dev
"""Packs one quad (Khronos "SimpleTexture", CC0-1.0) into binary glTF files
whose texture is held in each of the encodings the tests read.

Usage: python3 -I generate.py <dir with the encoded images> <output dir>
The encoded images are made with the commands in README.md; this script only
puts them in a glb, so that the tests read what a real encoder wrote.
"""
import json, struct, sys, os

enc, out = sys.argv[1], sys.argv[2]
src = os.path.join(os.path.dirname(os.path.abspath(__file__)), "source")
base = json.load(open(os.path.join(src, "SimpleTexture.gltf")))
geometry = open(os.path.join(src, "SimpleTexture.bin"), "rb").read()


def pad(b, fill=b"\0"):
    return b + fill * (-len(b) % 4)


def glb(name, images, texture, used, required=()):
    """`images`: (bytes, mime) each, in order; image k is bufferView 2 + k."""
    j = json.loads(json.dumps(base))
    blob = geometry
    j["images"] = []
    for k, (data, mime) in enumerate(images):
        j["bufferViews"].append(
            {"buffer": 0, "byteOffset": len(blob), "byteLength": len(data)}
        )
        j["images"].append({"bufferView": 2 + k, "mimeType": mime})
        blob = blob + pad(data)
    j["buffers"] = [{"byteLength": len(blob)}]
    j["textures"] = [dict(texture, sampler=0)]
    if used:
        j["extensionsUsed"] = list(used)
    if required:
        j["extensionsRequired"] = list(required)
    js = pad(json.dumps(j, separators=(",", ":")).encode(), b" ")
    bin_ = pad(blob)
    total = 12 + 8 + len(js) + 8 + len(bin_)
    data = struct.pack("<4sII", b"glTF", 2, total)
    data += struct.pack("<I4s", len(js), b"JSON") + js
    data += struct.pack("<I4s", len(bin_), b"BIN\0") + bin_
    open(os.path.join(out, name), "wb").write(data)


def rd(n):
    return open(os.path.join(enc, n), "rb").read()


png = (rd("testTexture.png"), "image/png")
basisu = lambda k: {"extensions": {"KHR_texture_basisu": {"source": k}}}
glb("png.glb", [png], {"source": 0}, [])
glb("webp.glb", [(rd("texture.webp"), "image/webp")],
    {"extensions": {"EXT_texture_webp": {"source": 0}}},
    ["EXT_texture_webp"], ["EXT_texture_webp"])
for name, f in [("uastc", "uastc.ktx2"), ("uastc-zstd", "uastc-zstd.ktx2"), ("etc1s", "etc1s.ktx2")]:
    glb(name + ".glb", [(rd(f), "image/ktx2")], basisu(0),
        ["KHR_texture_basisu"], ["KHR_texture_basisu"])
# ETC1S offered beside a core PNG: used, not required, so the PNG is the way
# out for a reader that cannot transcode ETC1S.
glb("etc1s-with-png.glb", [(rd("etc1s.ktx2"), "image/ktx2"), png],
    dict(basisu(0), source=1), ["KHR_texture_basisu"])
# A required extension nothing here implements.
glb("required-unknown.glb", [png], {"source": 0}, ["EXT_texture_future"], ["EXT_texture_future"])
