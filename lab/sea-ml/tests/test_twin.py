# SPDX-License-Identifier: MIT OR Apache-2.0
# Copyright (c) lapoule.dev
"""P2: the twin is the shader, its gradient is the gradient, tract runs the descent alike."""

from pathlib import Path

import numpy as np
import pytest

torch = pytest.importorskip("torch")

from seaml import parity, refine, twin

CRATE = Path(__file__).resolve().parents[3] / "crates" / "tuile-sea"


def _adapter():
    wgpu = pytest.importorskip("wgpu")
    try:
        return wgpu.gpu.request_adapter_sync()
    except Exception:  # noqa: BLE001 — no GPU on this machine
        return None


@pytest.mark.parametrize("time", [0.0, 1234.5])
def test_twin_draws_what_the_shader_draws(time):
    if _adapter() is None:
        pytest.skip("no GPU adapter")
    from seaml import oracle

    rec = parity.draw(200_000, seed=7)
    u = twin.Uniform(time=time, crest_norm=0.8)
    shader = oracle.run(CRATE, rec, time=u.time, crest_norm=u.crest_norm, gusts=u.gusts, deep=u.deep)
    with torch.no_grad():
        m = parity.measure(shader, parity.twin_of(rec, u).numpy())
    assert m["share_within_1_byte"] >= 0.999, m
    assert m["mean_ciede2000"] <= 0.5, m


def test_noise_taken_out_changes_nothing():
    rec = parity.draw(10_000, seed=3)
    u = twin.Uniform(time=42.0)
    with torch.no_grad():
        whole = parity.twin_of(rec, u)
        T = lambda k: torch.as_tensor(np.asarray(rec[k]), dtype=torch.float32)
        s = twin.Surface(T("normal"), T("crest"), T("foam_age"), T("aerated"), T("state"), T("gust"))
        col, a = twin.compose(
            None,
            T("depth"),
            T("fp"),
            s,
            T("local"),
            T("has_local"),
            T("sun"),
            T("sun_col"),
            T("sky_r"),
            T("f"),
            T("r"),
            u,
            noise=twin.noise_fields(T("p"), u.time),
        )
    assert torch.equal(whole, torch.cat([col, a.unsqueeze(-1)], -1))


def test_hash_is_the_shaders_on_negative_lattice_points():
    # u32(i32) wraps: the lattice west and south of the anchor hashes like the shader's.
    h = twin.hash21(torch.tensor([-1, -2, 0, 2**31 - 1]), torch.tensor([-1, 5, 0, -(2**31)]))
    assert ((h >= 0) & (h < 1)).all()
    assert twin.hash21(torch.tensor([-1]), torch.tensor([0])) == twin.hash21(
        torch.tensor([2**32 - 1]), torch.tensor([0])
    )


def test_tent_weights_are_a_partition_of_unity():
    for side in (32, 128, 192):
        w = refine.tent(side, dtype=torch.float64)
        assert torch.allclose(w.sum(1), torch.ones(side, dtype=torch.float64), atol=1e-12)
        assert (w >= 0).all()


def test_gradient_is_the_finite_differences_one():
    from torch.func import grad

    cfg = refine.Config(side=32)
    args = refine.example(cfg, dtype=torch.float64)
    x = {n: a for (n, _), a in zip(refine.INPUTS, args)}
    x.pop("theta")
    theta = 0.1 * torch.randn(
        len(refine.CHANNELS),
        refine.CONTROL,
        refine.CONTROL,
        dtype=torch.float64,
        generator=torch.Generator().manual_seed(1),
    )
    w = refine.tent(cfg.side, dtype=torch.float64)
    g = grad(refine.loss)(theta, x, cfg, w, w)
    rng = np.random.default_rng(0)
    for _ in range(25):
        i = tuple(int(rng.integers(0, s)) for s in theta.shape)
        tp, tm = theta.clone(), theta.clone()
        tp[i] += 1e-6
        tm[i] -= 1e-6
        fd = float(refine.loss(tp, x, cfg, w, w) - refine.loss(tm, x, cfg, w, w)) / 2e-6
        assert abs(float(g[i]) - fd) <= 1e-3 * max(abs(fd), 1e-9), (i, float(g[i]), fd)


def test_descent_lowers_the_loss_and_traces_to_itself():
    cfg = refine.Config(side=64)
    args = refine.example(cfg)
    theta, trail = refine.Descent(cfg)(*args)
    assert trail[-1] < trail[0]
    t2, tr2 = refine.trace(cfg, args)(*args)
    assert torch.equal(theta, t2) and torch.equal(trail, tr2)


def test_tract_runs_the_descent_as_pytorch_does(tmp_path):
    tract = pytest.importorskip("tract")
    cfg = refine.Config(side=64)
    args = refine.example(cfg, seed=4)
    ref = [t.numpy() for t in refine.Descent(cfg)(*args)]
    onnx_path = str(tmp_path / "descent.onnx")
    refine.export(cfg, onnx_path, args)
    nnef_path = str(tmp_path / "descent.nnef.tgz")
    tract.nnef().write_model_to_tar_gz(tract.onnx().load(onnx_path).into_model(), nnef_path)
    ins = [np.ascontiguousarray(t.numpy()) for t in args]
    for model in (
        tract.onnx().load(onnx_path).into_model().into_runnable(),
        tract.nnef().load(nnef_path).into_runnable(),
    ):
        out = model.run(ins)
        assert np.abs(out[0].to_numpy() - ref[0]).max() <= 1e-4
        assert np.abs(out[1].to_numpy() - ref[1]).max() <= 1e-4
