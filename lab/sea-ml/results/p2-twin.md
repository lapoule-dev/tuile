# P2 — the twin, its gradient and the descent in tract (2026-12-20)

Measured on an Apple M5 Max (Metal through wgpu-native for the shader; tract
0.23.12 on the CPU through its Python bindings). The shader is
`crates/tuile-sea/src/sea.wgsl` as on main.

| Criterion (plan) | Threshold | Measured |
|---|---|---|
| Twin vs WGSL, t = 0, 1 M inputs | within 1/255 on 99.9 %, mean ΔE2000 ≤ 0.5 | 100 %, max 1 byte, mean ΔE2000 1.6e-5 |
| Twin vs WGSL, t = 1234.5, 1 M inputs | same | 99.9998 % (2 inputs at 2 bytes, f32 floor at a cell edge), mean ΔE2000 1.0e-3 |
| Gradient vs central differences (f64, 40 coordinates) | relative error ≤ 1e-3 | median 1.7e-7, max 9.4e-6 |
| tract (ONNX) vs PyTorch, K = 8, 128² | max \|Δ\| ≤ 1e-4 | θ 9.3e-10, loss trail 1.1e-6 |
| tract (NNEF) vs PyTorch | same | same |

The descent graph: 53 KB as NNEF, 12 ms a 128² window on one CPU core
(K = 8, 5 channels on an 8 × 8 grid), no fallback needed: the hand-written
adjoint the plan kept as a fallback is not needed.

What it took to export:

- The noise is taken out of the differentiated graph (`twin.noise_fields`):
  it depends on the position and the time only, and its hash's integer work
  has no place in an ONNX graph a device differentiates.
- The descent is traced with `make_fx` over `torch.func.grad`, then exported
  by the dynamo exporter (the TorchScript one lacks `select_backward` and the
  lifted constants' copy).
- The exporter's constant folding expanded scalars to the window's size
  (3.7 MB): exported without it; the channels are selected on the grid,
  before the interpolation, so their backward stays on the grid.
- tract 0.23.12 infers f64 for a `ConstantOfShape` with no `value` (a float32
  zero by the standard): the value is written in.
- The exporter's per-node Python stacks (5.5 MB) are dropped.

Not yet measured: `tract-wgpu` coverage of the graph's operators (P5), the
L4 under CUDA (needs the GPU quota), the loss's terms (P3's).
