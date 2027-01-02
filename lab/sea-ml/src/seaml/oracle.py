"""The shader itself as the twin's oracle: `sea_compose` run on a GPU.

The crate's own `sea.wgsl`, after the uniform's declaration (`wgsl_bindings`),
called once per record of a storage buffer by a compute entry point, through
wgpu-native (wgpu-py). No renderer and no build: what comes back is what the
fragment stages that call `sea_compose` compute, for the same inputs.
"""

from __future__ import annotations

from pathlib import Path

import numpy as np

# Floats a record carries, in order (see `_ENTRY`).
LAYOUT = [
    ("p", 2),
    ("depth", 1),
    ("fp", 1),
    ("normal", 3),
    ("crest", 1),
    ("foam_age", 1),
    ("aerated", 1),
    ("state", 1),
    ("gust", 1),
    ("local", 3),
    ("has_local", 1),
    ("v", 3),
    ("sun", 3),
    ("sun_col", 3),
    ("sky_r", 3),
    ("f", 1),
    ("r", 3),
]
STRIDE = sum(n for _, n in LAYOUT)
WAVES = 16

_BINDINGS = (
    "struct Sea {\n    east: vec4f,\n    north: vec4f,\n    up: vec4f,\n    anchor: vec4f,\n"
    "    params: vec4f,\n    foam: vec4f,\n    look: vec4f,\n    wind: vec4f,\n"
    f"    waves: array<vec4f, {WAVES}>,\n    phases: array<vec4f, {WAVES // 4}>,\n}}\n"
    "@group(0) @binding(0) var<uniform> sea: Sea;\n"
)


def _entry() -> str:
    off, lines = 0, []
    for name, n in LAYOUT:
        if n == 1:
            lines.append(f"    let {name} = rec[b + {off}u];")
        else:
            comps = ", ".join(f"rec[b + {off + i}u]" for i in range(n))
            lines.append(f"    let {name} = vec{n}f({comps});")
        off += n
    body = "\n".join(lines)
    return f"""
@group(0) @binding(1) var<storage, read> rec: array<f32>;
@group(0) @binding(2) var<storage, read_write> out: array<vec4f>;
@group(0) @binding(3) var<uniform> count: vec4u;

@compute @workgroup_size(64)
fn oracle(@builtin(global_invocation_id) id: vec3u) {{
    let i = id.x;
    if (i >= count.x) {{ return; }}
    let b = i * {STRIDE}u;
{body}
    var s: SeaSurface;
    s.normal = normal;
    s.crest = crest;
    s.foam_age = foam_age;
    s.aerated = aerated;
    s.state = state;
    s.gust = gust;
    out[i] = sea_compose(p, depth, fp, s, local, has_local, v, sun, sun_col, sky_r, f, r);
}}
"""


def sea_wgsl(crate: Path) -> str:
    return (crate / "src" / "sea.wgsl").read_text()


def uniform_bytes(time: float, crest_norm: float, gusts: float, deep) -> bytes:
    u = np.zeros((8 + WAVES + WAVES // 4, 4), np.float32)
    u[0, :3] = (1, 0, 0)
    u[1, :3] = (0, 1, 0)
    u[2, :3] = (0, 0, 1)
    u[3, 3] = 1.0
    u[4] = (time, 1.0, 1.0, 1.0)
    u[5] = (1.0, 1.0, 0.0, crest_norm)
    u[6] = (*deep, WAVES)
    u[7, 0] = gusts
    return u.tobytes()


def pack(records: dict[str, np.ndarray]) -> np.ndarray:
    """Interleave named fields (shape (N,) or (N, k)) into records of STRIDE floats."""
    n = len(records["depth"])
    cols = []
    for name, k in LAYOUT:
        a = np.asarray(records[name], np.float32).reshape(n, k)
        cols.append(a)
    return np.ascontiguousarray(np.concatenate(cols, axis=1))


def run(
    crate: Path,
    records: dict[str, np.ndarray],
    *,
    time=0.0,
    crest_norm=1.0,
    gusts=0.7,
    deep=(0.010, 0.075, 0.160),
) -> np.ndarray:
    """`sea_compose` of every record on the GPU: (N, 4) colour and opacity."""
    import wgpu

    data = pack(records)
    n = data.shape[0]
    adapter = wgpu.gpu.request_adapter_sync(power_preference="high-performance")
    dev = adapter.request_device_sync()
    module = dev.create_shader_module(code=_BINDINGS + sea_wgsl(crate) + _entry())
    usage = wgpu.BufferUsage
    b_sea = dev.create_buffer_with_data(
        data=uniform_bytes(time, crest_norm, gusts, deep), usage=usage.UNIFORM
    )
    b_rec = dev.create_buffer_with_data(data=data.tobytes(), usage=usage.STORAGE)
    b_out = dev.create_buffer(size=n * 16, usage=usage.STORAGE | usage.COPY_SRC)
    b_cnt = dev.create_buffer_with_data(data=np.array([n, 0, 0, 0], np.uint32).tobytes(), usage=usage.UNIFORM)
    pipe = dev.create_compute_pipeline(layout="auto", compute={"module": module, "entry_point": "oracle"})
    group = dev.create_bind_group(
        layout=pipe.get_bind_group_layout(0),
        entries=[
            {"binding": 0, "resource": {"buffer": b_sea}},
            {"binding": 1, "resource": {"buffer": b_rec}},
            {"binding": 2, "resource": {"buffer": b_out}},
            {"binding": 3, "resource": {"buffer": b_cnt}},
        ],
    )
    enc = dev.create_command_encoder()
    cp = enc.begin_compute_pass()
    cp.set_pipeline(pipe)
    cp.set_bind_group(0, group)
    cp.dispatch_workgroups((n + 63) // 64)
    cp.end()
    dev.queue.submit([enc.finish()])
    return np.frombuffer(dev.queue.read_buffer(b_out), np.float32).reshape(n, 4).copy()
