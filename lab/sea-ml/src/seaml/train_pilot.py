"""The pilot's training (P1p): the whole chain on the pilot windows, with the one label they carry yet.

Water presence — JRC occurrence of 50 % or more, or the terrain's mask saying water — is the contract's
P(water) channel; depth and colour labels join from their own sources. What the pilot proves is the chain:
samples read from disk, a split by held-out blocks, bf16 training on the GPU at hand (MPS here, CUDA on an
L4), a checkpoint every few minutes written atomically and resumed from, the network exported to ONNX and
run by tract alike.

    python -m seaml.train_pilot --data data/pilot --out cache/pilot [--epochs 20] [--until 06:55]
"""

from __future__ import annotations

import argparse
import json
import time
from pathlib import Path

import numpy as np
import torch

from .harvest import deadline
from .net import OUT, UNet

WATER = OUT - 1  # the last channel: P(water)
BLOCK = 4  # footprint tiles a side of a split block
HELD_OUT = 0.15


def split_of(fx: int, fy: int) -> str:
    h = ((fx // BLOCK) * 73856093 ^ (fy // BLOCK) * 19349663) % 1000
    return "val" if h < HELD_OUT * 1000 else "train"


class Windows(torch.utils.data.Dataset):
    def __init__(self, files: list[Path]):
        self.files = files

    def __len__(self) -> int:
        return len(self.files)

    def __getitem__(self, i: int):
        d = np.load(self.files[i])
        img = torch.from_numpy(d["imagery"]).permute(2, 0, 1).float() / 255.0
        jrc, cwt = d["jrc"], d["cwt"]
        water = ((jrc >= 50) & (jrc <= 100)) | (cwt == 1)
        known = (jrc <= 100) | (cwt != 255)
        return img, torch.from_numpy(water.astype(np.float32)), torch.from_numpy(known.astype(np.float32))


def files_by_split(root: Path) -> dict[str, list[Path]]:
    out: dict[str, list[Path]] = {"train": [], "val": []}
    for f in sorted(root.glob("*/*.npz")):
        if f.name.endswith(".part.npz"):
            continue
        _, fx, fy = map(int, f.stem.split("_"))
        out[split_of(fx, fy)].append(f)
    return out


def save_atomic(obj: dict, path: Path) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    tmp = path.with_suffix(".part")
    torch.save(obj, tmp)
    tmp.replace(path)


def evaluate(net, loader, dev) -> dict:
    inter = union = 0.0
    n = 0
    net.eval()
    with torch.no_grad():
        for img, water, known in loader:
            img, water, known = img.to(dev), water.to(dev), known.to(dev)
            with torch.autocast(dev.type, dtype=torch.bfloat16):
                p = torch.sigmoid(net(img)[:, WATER].float()) > 0.5
            w = water > 0.5
            k = known > 0.5
            inter += float((p & w & k).sum())
            union += float(((p | w) & k).sum())
            n += img.shape[0]
    net.train()
    return {"iou_water": inter / max(union, 1.0), "n": n}


def main() -> None:
    ap = argparse.ArgumentParser()
    ap.add_argument("--data", type=Path, default=Path("data/pilot"))
    ap.add_argument("--out", type=Path, default=Path("cache/pilot"))
    ap.add_argument("--epochs", type=int, default=20)
    ap.add_argument("--batch", type=int, default=16)
    ap.add_argument("--lr", type=float, default=2e-3)
    ap.add_argument("--every-min", type=float, default=10.0)
    ap.add_argument("--until", default=None)
    a = ap.parse_args()

    end = deadline(a.until)
    dev = torch.device(
        "cuda" if torch.cuda.is_available() else "mps" if torch.backends.mps.is_available() else "cpu"
    )
    sets = files_by_split(a.data)
    print(json.dumps({"device": dev.type, "train": len(sets["train"]), "val": len(sets["val"])}), flush=True)
    mk = lambda fs, sh: torch.utils.data.DataLoader(
        Windows(fs), batch_size=a.batch, shuffle=sh, num_workers=6, persistent_workers=True, drop_last=sh
    )
    train, val = mk(sets["train"], True), mk(sets["val"], False)
    net = UNet(cin=3).to(dev)
    opt = torch.optim.AdamW(net.parameters(), a.lr, weight_decay=1e-4)
    steps_total = a.epochs * max(1, len(train))
    sched = torch.optim.lr_scheduler.OneCycleLR(opt, a.lr, total_steps=steps_total)
    ckpt = a.out / "checkpoint.pt"
    start_epoch, step = 0, 0
    if ckpt.exists():
        st = torch.load(ckpt, map_location=dev)
        net.load_state_dict(st["net"])
        opt.load_state_dict(st["opt"])
        sched.load_state_dict(st["sched"])
        start_epoch, step = st["epoch"], st["step"]
        print(f"resumed at epoch {start_epoch}, step {step}", flush=True)
    last_save = time.time()
    bce = torch.nn.functional.binary_cross_entropy_with_logits
    a.out.mkdir(parents=True, exist_ok=True)
    log = (a.out / "log.jsonl").open("a")
    for epoch in range(start_epoch, a.epochs):
        t0, seen, total = time.time(), 0, 0.0
        for img, water, known in train:
            if time.time() > end:
                save_atomic(
                    {
                        "net": net.state_dict(),
                        "opt": opt.state_dict(),
                        "sched": sched.state_dict(),
                        "epoch": epoch,
                        "step": step,
                    },
                    ckpt,
                )
                print("deadline reached: checkpoint written", flush=True)
                return
            img, water, known = img.to(dev), water.to(dev), known.to(dev)
            with torch.autocast(dev.type, dtype=torch.bfloat16):
                logit = net(img)[:, WATER].float()
            loss = (bce(logit, water, reduction="none") * known).sum() / known.sum().clamp(min=1)
            opt.zero_grad(set_to_none=True)
            loss.backward()
            opt.step()
            sched.step()
            step += 1
            seen += img.shape[0]
            total += float(loss) * img.shape[0]
            if time.time() - last_save > a.every_min * 60:
                save_atomic(
                    {
                        "net": net.state_dict(),
                        "opt": opt.state_dict(),
                        "sched": sched.state_dict(),
                        "epoch": epoch,
                        "step": step,
                    },
                    ckpt,
                )
                last_save = time.time()
        m = evaluate(net, val, dev)
        rec = {
            "epoch": epoch + 1,
            "loss": total / max(seen, 1),
            "samples_per_s": seen / (time.time() - t0),
            **m,
        }
        print(json.dumps(rec), flush=True)
        log.write(json.dumps(rec) + "\n")
        log.flush()
        save_atomic(
            {
                "net": net.state_dict(),
                "opt": opt.state_dict(),
                "sched": sched.state_dict(),
                "epoch": epoch + 1,
                "step": step,
            },
            ckpt,
        )
    torch.save(net.state_dict(), a.out / "net.pt")
    export(net.cpu().eval(), a.out)


def export(net: UNet, out: Path) -> None:
    """The network as ONNX and NNEF, and tract's output against PyTorch's on one window."""
    x = torch.rand(1, 3, 640, 640)
    torch.onnx.export(
        net,
        (x,),
        str(out / "net.onnx"),
        input_names=["imagery"],
        output_names=["fields"],
        opset_version=17,
        dynamo=False,
    )
    try:
        import tract

        tract.nnef().write_model_to_tar_gz(
            tract.onnx().load(str(out / "net.onnx")).into_model(), str(out / "net.nnef.tgz")
        )
        with torch.no_grad():
            ref = net(x).numpy()
        got = tract.nnef().load(str(out / "net.nnef.tgz")).into_runnable().run([x.numpy()])[0].to_numpy()
        rec: dict[str, object] = {
            "tract_max_abs": float(np.abs(got - ref).max()),
            "nnef_bytes": (out / "net.nnef.tgz").stat().st_size,
            "params": sum(p.numel() for p in net.parameters()),
        }
    except Exception as e:  # noqa: BLE001 — reported, the checkpoint stands
        rec = {"tract_error": str(e)[:300]}
    print(json.dumps(rec), flush=True)
    (out / "export.json").write_text(json.dumps(rec, indent=2))


if __name__ == "__main__":
    main()
