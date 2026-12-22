"""A window's sea as tuile draws it, from above: the crate's own shaders on a GPU, through wgpu-py.

Two steps, both the crate's code unchanged:

- `derive`: `derive.wgsl` (`sea_bake` then `sea_derive`) on the window's footprint — the water mask of the
  terrain and the imagery — to the tile's sea texture: per texel the water colour (display bytes) and the
  depth on the log ladder (alpha, 0 land). That is the hand-made rule the network is meant to replace.
- `render`: per imagery pixel, what `sea_here` in tuile-wgpu's shader does — the sea texture sampled, the
  surface (`sea_surface`), its reflection of a flat sky, `sea_compose` — composed over the imagery like the
  globe does (`mix(albedo, water, alpha)`), seen from a fixed oblique eye under a fixed sun. The air and the
  ground's lambert are left out: they are the same on both sides of a comparison.

The network's version is the same texture with its water and depth in place of the rule's (`learned`).
"""

from __future__ import annotations

import math
from dataclasses import dataclass
from pathlib import Path

import numpy as np

from . import oracle

WAVES = oracle.WAVES
LONG_WAVES = 10
DEEP = (0.010, 0.075, 0.160)


@dataclass(frozen=True)
class Look:
    """What the renders share: the sea state, the light and the eye."""

    swell: float = 1.0
    bearing: float = 45.0  # degrees clockwise from north the waves travel towards
    gusts: float = 0.7
    time: float = 0.0
    sun: tuple[float, float, float] = (0.45, -0.55, 0.70)  # towards the sun, east-north-up
    eye: tuple[float, float, float] = (
        0.0,
        -0.5,
        0.866,
    )  # towards the eye: 30 degrees off nadir, from the south


def wave_table(swell: float, bearing: float) -> dict:
    """`WaveTable::build` (tuile-sea's lib.rs), line for line."""
    wind = math.radians(bearing)
    s = max(swell, 0.0)
    big = max(s, 1.0)
    longest, shortest = 80.0 * math.sqrt(big), 2.4
    waves = np.zeros((WAVES, 4), np.float64)
    phases = np.zeros(WAVES)
    long_steep = long_amp = 0.0
    for i in range(WAVES):
        t = i / (WAVES - 1)
        uneven = ((i * 0.7548776662) % 1.0) * 2.0 - 1.0
        length = longest * (shortest / longest) ** t * (1.0 + 0.22 * uneven)
        k = 2 * math.pi / length
        base = 0.026 + 0.030 * t
        gain = s if s <= 1.0 else s ** (0.75 - 0.60 * t)
        steep = base * gain
        jitter = ((i * 0.61803398875) % 1.0) * 2.0 - 1.0
        angle = wind + jitter * (0.38 + 0.80 * t)
        waves[i] = (math.sin(angle), math.cos(angle), k, steep / k)
        phases[i] = i * 1.731
        if i < LONG_WAVES:
            long_steep += steep
            long_amp += steep / k
    return {
        "waves": waves,
        "phases": phases,
        "chop": min(0.8 / max(long_steep, 1e-6), 1.0),
        "foam_norm": max(long_steep, 1e-6),
        "foam_th": 0.56 + 0.4 * (1.0 - s) if s < 1.0 else 0.56 - 0.20 * min((s - 1.0) / 4.0, 1.0),
        "ripple": min(s * 2.0, 1.0) * (1.0 + 0.12 * min(s, 4.0)),
        "crest_norm": max(0.45 * long_amp, 0.4),
    }


def sea_uniform(look: Look) -> bytes:
    """`SeaUniform::of` for a field anchored at the render origin, in its own frame."""
    t = wave_table(look.swell, look.bearing)
    u = np.zeros((8 + WAVES + WAVES // 4, 4), np.float32)
    u[0, :3], u[1, :3], u[2, :3] = (1, 0, 0), (0, 1, 0), (0, 0, 1)
    u[3] = (0, 0, 0, 1)
    u[4] = (look.time, 1.0, t["chop"], 1.0)
    u[5] = (t["foam_norm"], t["foam_th"], t["ripple"], t["crest_norm"])
    u[6] = (*DEEP, WAVES)
    u[7, 0] = min(max(look.gusts, 0.0), 1.0)
    u[8 : 8 + WAVES] = t["waves"]
    k = t["waves"][:, 2]
    ph = np.mod(t["phases"] - np.sqrt(9.81 * k) * look.time, 2 * math.pi)
    u[8 + WAVES :] = ph.reshape(WAVES // 4, 4)
    return u.tobytes()


def _crate() -> Path:
    return Path(__file__).resolve().parents[4] / "crates" / "tuile-sea"


_DERIVE_BINDINGS = """struct SeaDerive {
    size: vec4f,
    reach: vec4f,
    neighbours: array<vec4f, 4>,
}
struct SeaDeriveImagery {
    layers: array<vec4f, 2>,
}
@group(0) @binding(0) var<uniform> derive: SeaDerive;
@group(0) @binding(1) var derive_samp: sampler;
@group(0) @binding(2) var<uniform> derive_imagery: SeaDeriveImagery;
@group(0) @binding(3) var derive_mask: texture_2d<f32>;
@group(0) @binding(4) var derive_out: texture_storage_2d<rgba8unorm, write>;
@group(0) @binding(5) var derive_baked: texture_2d<f32>;
@group(0) @binding(6) var derive_near0: texture_2d<f32>;
@group(0) @binding(7) var derive_near1: texture_2d<f32>;
@group(0) @binding(8) var derive_near2: texture_2d<f32>;
@group(0) @binding(9) var derive_near3: texture_2d<f32>;
@group(0) @binding(10) var derive_img0: texture_2d<f32>;
"""

_RENDER_ENTRY = """
@group(0) @binding(1) var sea_tex: texture_2d<f32>;
@group(0) @binding(2) var sea_samp: sampler;
@group(0) @binding(3) var under_tex: texture_2d<f32>;
@group(0) @binding(4) var shown: texture_storage_2d<rgba8unorm, write>;
struct View {
    eye: vec4f,
    sun: vec4f,
    size: vec4f,
}
@group(0) @binding(5) var<uniform> view: View;

fn to_srgb(c: vec3f) -> vec3f {
    let lo = c * 12.92;
    let hi = 1.055 * pow(max(c, vec3f(0.0)), vec3f(1.0 / 2.4)) - 0.055;
    return select(hi, lo, c <= vec3f(0.0031308));
}

@compute @workgroup_size(8, 8, 1)
fn render(@builtin(global_invocation_id) id: vec3u) {
    let side = u32(view.size.x);
    if (id.x >= side || id.y >= side) { return; }
    let uv = (vec2f(id.xy) + 0.5) / f32(side);
    let mpp = view.size.y;
    let albedo = textureLoad(under_tex, vec2i(id.xy), 0).rgb;
    var seen = albedo;
    let texel = textureSampleLevel(sea_tex, sea_samp, uv, 0.0);
    let depth = sea_depth_of(texel.a);
    if (depth > 0.0) {
        // Metres east and north: x east, image rows run south.
        let p = vec2f(uv.x, 1.0 - uv.y) * f32(side) * mpp;
        let fp = mpp;
        let surface = sea_surface(p, depth, fp);
        let v = normalize(view.eye.xyz);
        let s = normalize(view.sun.xyz);
        let sun_col = sea_sun_colour(s.z);
        let reflection = sea_reflection(surface, v);
        let sky_r = sea_flat_sky(reflection.xyz, s, sun_col);
        let has_local = step(1.0 / 255.0, max(texel.r, max(texel.g, texel.b)));
        let local = sea_srgb_to_linear(texel.rgb);
        let water = sea_compose(p, depth, fp, surface, local, has_local, v, s, sun_col, sky_r, reflection.w, reflection.xyz);
        seen = mix(albedo, sea_srgb_to_linear(water.rgb), water.a);
    }
    textureStore(shown, vec2i(id.xy), vec4f(to_srgb(seen), 1.0));
}
"""


class Gpu:
    """One device and the two pipelines, reused for every window."""

    def __init__(self, crate: Path | None = None):
        import wgpu

        self.wgpu = wgpu
        crate = crate or _crate()
        adapter = wgpu.gpu.request_adapter_sync(power_preference="high-performance")
        self.dev = adapter.request_device_sync()
        src = crate / "src"
        derive = (
            (src / "derive.wgsl")
            .read_text()
            .replace("//#SEA_BAKE_SAMPLES", "ground = sea_bake_layer(ground, derive_img0, uv, 0u, grad);")
        )
        sea = (src / "sea.wgsl").read_text()
        d = self.dev
        self.samp = d.create_sampler(
            mag_filter="linear",
            min_filter="linear",
            mipmap_filter="linear",
            address_mode_u="clamp-to-edge",
            address_mode_v="clamp-to-edge",
        )
        T, S, B = wgpu.ShaderStage.COMPUTE, wgpu.TextureSampleType.float, wgpu.BufferBindingType.uniform
        tex = lambda i: {"binding": i, "visibility": T, "texture": {"sample_type": S, "view_dimension": "2d"}}
        self.derive_layout = d.create_bind_group_layout(
            entries=[
                {"binding": 0, "visibility": T, "buffer": {"type": B}},
                {"binding": 1, "visibility": T, "sampler": {"type": wgpu.SamplerBindingType.filtering}},
                {"binding": 2, "visibility": T, "buffer": {"type": B}},
                tex(3),
                {
                    "binding": 4,
                    "visibility": T,
                    "storage_texture": {
                        "access": "write-only",
                        "format": "rgba8unorm",
                        "view_dimension": "2d",
                    },
                },
                *[tex(i) for i in range(5, 11)],
            ]
        )
        module = d.create_shader_module(code=_DERIVE_BINDINGS + derive)
        layout = d.create_pipeline_layout(bind_group_layouts=[self.derive_layout])
        self.bake = d.create_compute_pipeline(
            layout=layout, compute={"module": module, "entry_point": "sea_bake"}
        )
        self.derive_pipe = d.create_compute_pipeline(
            layout=layout, compute={"module": module, "entry_point": "sea_derive"}
        )
        self.render_layout = d.create_bind_group_layout(
            entries=[
                {"binding": 0, "visibility": T, "buffer": {"type": B}},
                tex(1),
                {"binding": 2, "visibility": T, "sampler": {"type": wgpu.SamplerBindingType.filtering}},
                tex(3),
                {
                    "binding": 4,
                    "visibility": T,
                    "storage_texture": {
                        "access": "write-only",
                        "format": "rgba8unorm",
                        "view_dimension": "2d",
                    },
                },
                {"binding": 5, "visibility": T, "buffer": {"type": B}},
            ]
        )
        module = d.create_shader_module(code=oracle._BINDINGS + sea + _RENDER_ENTRY)
        self.render_pipe = d.create_compute_pipeline(
            layout=d.create_pipeline_layout(bind_group_layouts=[self.render_layout]),
            compute={"module": module, "entry_point": "render"},
        )
        self.blank = self._texture(np.zeros((1, 1, 4), np.uint8))

    def _texture(self, rgba: np.ndarray, fmt: str = "rgba8unorm", levels: list[np.ndarray] | None = None):
        wgpu = self.wgpu
        levels = levels or [rgba]
        h, w = rgba.shape[:2]
        t = self.dev.create_texture(
            size=(w, h, 1),
            format=fmt,
            mip_level_count=len(levels),
            usage=wgpu.TextureUsage.TEXTURE_BINDING | wgpu.TextureUsage.COPY_DST,
        )
        for i, lv in enumerate(levels):
            lh, lw = lv.shape[:2]
            self.dev.queue.write_texture(
                {"texture": t, "mip_level": i},
                np.ascontiguousarray(lv).tobytes(),
                {"bytes_per_row": lw * 4, "rows_per_image": lh},
                (lw, lh, 1),
            )
        return t

    def _storage(self, side: int):
        wgpu = self.wgpu
        return self.dev.create_texture(
            size=(side, side, 1),
            format="rgba8unorm",
            usage=wgpu.TextureUsage.STORAGE_BINDING
            | wgpu.TextureUsage.TEXTURE_BINDING
            | wgpu.TextureUsage.COPY_SRC,
        )

    def _read(self, t, side: int) -> np.ndarray:
        raw = self.dev.queue.read_texture(
            {"texture": t}, {"bytes_per_row": side * 4, "rows_per_image": side}, (side, side, 1)
        )
        return np.frombuffer(raw, np.uint8).reshape(side, side, 4).copy()

    def _run(self, pipe, layout, entries, side: int) -> None:
        group = self.dev.create_bind_group(layout=layout, entries=entries)
        enc = self.dev.create_command_encoder()
        cp = enc.begin_compute_pass()
        cp.set_pipeline(pipe)
        cp.set_bind_group(0, group)
        cp.dispatch_workgroups((side + 7) // 8, (side + 7) // 8)
        cp.end()
        self.dev.queue.submit([enc.finish()])

    def derive(self, imagery: np.ndarray, water: np.ndarray, texel_m: float) -> np.ndarray:
        """The sea texture the rule derives: (side, side, 4) bytes, colour and the depth's ladder byte."""
        side = water.shape[0]
        u8 = self.dev.create_buffer_with_data
        usage = self.wgpu.BufferUsage.UNIFORM
        params = np.zeros((6, 4), np.float32)
        params[0] = (side, texel_m, side, 1.0)
        params[1] = (
            2.0 / side,
            min(max(round(40.0 / texel_m), 1.0), 8.0),
            min(max(600.0 / texel_m, 4.0), 160.0),
            0,
        )
        table = np.array([[0, 0, 1, 1], [0, 0, 1, 1]], np.float32)
        rgba = np.dstack([imagery, np.full(imagery.shape[:2], 255, np.uint8)])
        levels = [rgba]
        while levels[-1].shape[0] > side:
            a = levels[-1].astype(np.float32)
            levels.append(
                ((a[0::2, 0::2] + a[1::2, 0::2] + a[0::2, 1::2] + a[1::2, 1::2]) / 4).round().astype(np.uint8)
            )
        img = self._texture(rgba, "rgba8unorm-srgb", levels)
        m = np.where(water, 255, 0).astype(np.uint8)
        mask = self._texture(np.dstack([m, m, m, np.full_like(m, 255)]))
        baked, out = self._storage(side), self._storage(side)
        b_params, b_table = u8(data=params.tobytes(), usage=usage), u8(data=table.tobytes(), usage=usage)

        def entries(write, read):
            e = [
                {"binding": 0, "resource": {"buffer": b_params}},
                {"binding": 1, "resource": self.samp},
                {"binding": 2, "resource": {"buffer": b_table}},
                {"binding": 3, "resource": mask.create_view()},
                {"binding": 4, "resource": write.create_view()},
                {"binding": 5, "resource": read.create_view()},
            ]
            e += [{"binding": i, "resource": self.blank.create_view()} for i in range(6, 10)]
            return [*e, {"binding": 10, "resource": img.create_view()}]

        self._run(self.bake, self.derive_layout, entries(baked, self.blank), side)
        self._run(self.derive_pipe, self.derive_layout, entries(out, baked), side)
        return self._read(out, side)

    def render(self, sea_tex: np.ndarray, imagery: np.ndarray, mpp: float, look: Look) -> np.ndarray:
        """The window's imagery with the sea drawn over it: (side, side, 3) display bytes."""
        side = imagery.shape[0]
        usage = self.wgpu.BufferUsage.UNIFORM
        under = self._texture(
            np.dstack([imagery, np.full(imagery.shape[:2], 255, np.uint8)]), "rgba8unorm-srgb"
        )
        st = self._texture(sea_tex)
        out = self._storage(side)
        view = np.array([[*look.eye, 0], [*look.sun, 0], [side, mpp, 0, 0]], np.float32)
        entries = [
            {
                "binding": 0,
                "resource": {"buffer": self.dev.create_buffer_with_data(data=sea_uniform(look), usage=usage)},
            },
            {"binding": 1, "resource": st.create_view()},
            {"binding": 2, "resource": self.samp},
            {"binding": 3, "resource": under.create_view()},
            {"binding": 4, "resource": out.create_view()},
            {
                "binding": 5,
                "resource": {"buffer": self.dev.create_buffer_with_data(data=view.tobytes(), usage=usage)},
            },
        ]
        self._run(self.render_pipe, self.render_layout, entries, side)
        return self._read(out, side)[..., :3]


def depth_byte(depth: np.ndarray) -> np.ndarray:
    """`sea_depth_texel` as a byte: the log ladder from 0.1 m to 200 m, 1..=255."""
    t = np.clip(np.log(np.maximum(depth, 1e-6) / 0.1) / math.log(2000.0), 0.0, 1.0)
    return np.round(1.0 + 254.0 * t).astype(np.uint8)


def depth_of_byte(a: np.ndarray) -> np.ndarray:
    """`sea_depth_of` of a byte: metres, 0 on land."""
    a = a.astype(np.float64)
    return np.where(a > 0, 0.1 * np.power(2000.0, (a - 1.0) / 254.0), 0.0)


def learned(
    rule_tex: np.ndarray, imagery_grid: np.ndarray, water: np.ndarray, depth: np.ndarray
) -> np.ndarray:
    """The rule's texture with the network's water and depth: the colour stays the imagery's (the network
    has no colour head yet), the rule's where it had one, the imagery's own where the network finds water
    the rule did not."""
    out = rule_tex.copy()
    colour = np.where(rule_tex[..., 3:4] > 0, rule_tex[..., :3], imagery_grid)
    out[..., :3] = np.where(water[..., None], colour, rule_tex[..., :3])
    out[..., 3] = np.where(water, depth_byte(depth), 0)
    return out
