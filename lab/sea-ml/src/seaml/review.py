"""Renders to judge, side by side, in Label Studio: the imagery, tuile's sea from the hand rule, the same sea
from the network, and the depth each of them reads.

    python -m seaml.review render --data data/review --net cache/pilot3/net.pt --out cache/review
    python -m seaml.review push --out cache/review --url https://<label-studio> --project "Sea renders v1"

`render` writes, per window, the five pictures and a task (``tasks.jsonl``): the pictures go in the task
itself as data URIs, so the tool needs no storage of its own and a task is whole wherever it is imported.
`push` creates the project with `CONFIG` when it does not exist and imports the tasks it has not got yet
(keyed by window). The token is read from ``LABEL_STUDIO_TOKEN``, never printed.
"""

from __future__ import annotations

import argparse
import base64
import io
import json
import os
from pathlib import Path

import numpy as np
import torch
from PIL import Image

from . import mercator, scene
from .net import UNet
from .sites import SITES
from .train_pilot import DEEP, DEPTH, WATER, split_of

DEFECTS = (
    "Eau manquée",
    "Terre prise pour de l'eau",
    "Rivage / bord du masque faux",
    "Profondeur fausse (trop clair)",
    "Profondeur fausse (trop sombre)",
    "Couleur de l'eau fausse",
    "Turbidité perdue",
    "Écume / déferlement perdu",
    "Blocs, coutures, artefacts",
    "Vagues / reflets faux",
)
INPUT = (
    "Nuages",
    "Glint / reflet du soleil",
    "Couture d'acquisition",
    "Imagerie floue ou ancienne",
    "Glace",
    "Rien à signaler",
)

CONFIG = f"""<View>
  <Header value="$title"/>
  <Text name="about" value="$about"/>
  <View style="display:grid;grid-template-columns:repeat(3,minmax(0,1fr));gap:8px">
    <View><Header value="Entrée (imagerie)" size="5"/><Image name="input" value="$input" zoom="true"/></View>
    <View><Header value="Manuel (règle canal vert)" size="5"/><Image name="manual" value="$manual" zoom="true"/></View>
    <View><Header value="Deep learning" size="5"/><Image name="dl" value="$dl" zoom="true"/></View>
  </View>
  <View style="display:grid;grid-template-columns:repeat(3,minmax(0,1fr));gap:8px">
    <View><Header value="Légende profondeur : clair 0 m → sombre 30 m, violet = profond, gris = terre" size="6"/></View>
    <View><Image name="depth_manual" value="$depth_manual"/></View>
    <View><Image name="depth_dl" value="$depth_dl"/></View>
  </View>
  <RectangleLabels name="where_input" toName="input">
    <Label value="Défaut de l'entrée" background="#c1121f"/>
    <Label value="Eau réelle ici" background="#0b4f8a"/>
  </RectangleLabels>
  <RectangleLabels name="where_manual" toName="manual">
    <Label value="Défaut (manuel)" background="#c1121f"/>
  </RectangleLabels>
  <RectangleLabels name="where_dl" toName="dl">
    <Label value="Défaut (deep learning)" background="#c1121f"/>
  </RectangleLabels>
  <Header value="Préférence" size="5"/>
  <Choices name="prefer" toName="input" choice="single-radio" required="true" showInline="true">
    <Choice value="Manuel"/><Choice value="Deep learning"/><Choice value="Égal"/><Choice value="Les deux mauvais"/>
  </Choices>
  <Header value="Note du manuel" size="5"/>
  <Rating name="score_manual" toName="manual" maxRating="5"/>
  <Choices name="defects_manual" toName="manual" choice="multiple" showInline="true">
    {"".join(f'<Choice value="{d}"/>' for d in DEFECTS)}
  </Choices>
  <TextArea name="note_manual" toName="manual" placeholder="Commentaire sur le manuel" rows="2" maxSubmissions="1"/>
  <Header value="Note du deep learning" size="5"/>
  <Rating name="score_dl" toName="dl" maxRating="5"/>
  <Choices name="defects_dl" toName="dl" choice="multiple" showInline="true">
    {"".join(f'<Choice value="{d}"/>' for d in DEFECTS)}
  </Choices>
  <TextArea name="note_dl" toName="dl" placeholder="Commentaire sur le deep learning" rows="2" maxSubmissions="1"/>
  <Header value="L'entrée" size="5"/>
  <Choices name="input_quality" toName="input" choice="multiple" showInline="true">
    {"".join(f'<Choice value="{d}"/>' for d in INPUT)}
  </Choices>
  <TextArea name="note_input" toName="input" placeholder="Commentaire sur l'entrée" rows="2" maxSubmissions="1"/>
</View>
"""

# Depth's colour: light (0 m) to dark (30 m) on a blue ramp, violet past it, grey on land.
_STOPS = np.array(
    [[0.0, 236, 248, 224], [0.25, 122, 204, 196], [0.5, 43, 140, 190], [0.75, 8, 64, 129], [1.0, 3, 25, 60]]
)


def depth_picture(depth: np.ndarray, water: np.ndarray) -> np.ndarray:
    t = np.clip(np.log1p(depth) / np.log1p(30.0), 0, 1)
    rgb = np.stack([np.interp(t, _STOPS[:, 0], _STOPS[:, i]) for i in (1, 2, 3)], -1)
    rgb = np.where((depth > 30.0)[..., None], np.array([88, 44, 120]), rgb)
    return np.where(water[..., None], rgb, np.array([128, 128, 128])).astype(np.uint8)


def data_uri(a: np.ndarray, fmt: str = "JPEG") -> str:
    b = io.BytesIO()
    Image.fromarray(a).save(b, fmt, quality=88) if fmt == "JPEG" else Image.fromarray(a).save(b, fmt)
    mime = "jpeg" if fmt == "JPEG" else "png"
    return f"data:image/{mime};base64," + base64.b64encode(b.getvalue()).decode()


def render(a: argparse.Namespace) -> None:
    net = UNet(cin=3, widths=tuple(int(x) for x in a.widths.split(",")))
    net.load_state_dict(torch.load(a.net, map_location="cpu"))
    net.eval()
    tree = Path(a.trained) if Path(a.trained).is_dir() else None
    trained = {d.name for d in tree.iterdir() if d.is_dir()} if tree else set(a.trained.split(","))
    by_name = {s.name: s for s in SITES}
    gpu = scene.Gpu()
    look = scene.Look()
    a.out.mkdir(parents=True, exist_ok=True)
    tasks = a.out / "tasks.jsonl"
    done = {json.loads(line)["data"]["key"] for line in tasks.open()} if tasks.exists() else set()
    with tasks.open("a") as out:
        for f in sorted(a.data.glob("*/*.npz")):
            key = f"{f.parent.name}/{f.stem}"
            if key in done or f.name.endswith(".part.npz"):
                continue
            d = np.load(f)
            img = d["imagery"]
            fz, fx, fy, iz, m = (int(v) for v in d["window"])
            w = mercator.Window(fz, fx, fy, iz, m)
            lon, lat = w.lonlat(m + w.inner / 2, m + w.inner / 2)
            mpp = mercator.metres_per_pixel(lat, iz)
            inner = img[m:-m, m:-m]
            side = d["cwt"].shape[0]
            rule = gpu.derive(inner, d["cwt"] == 1, mpp * w.scale)
            with torch.no_grad():
                o = net(torch.from_numpy(img).permute(2, 0, 1).float()[None] / 255.0)[0]
            water = torch.sigmoid(o[WATER]).numpy() > 0.5
            deep = torch.sigmoid(o[DEEP]).numpy() > 0.5
            depth = np.where(deep, 150.0, torch.expm1(o[DEPTH]).clamp(min=0.1).numpy())
            s = w.scale
            grid = inner.reshape(side, s, side, s, 3).mean((1, 3)).round().astype(np.uint8)
            dl = scene.learned(rule, grid, water, depth)
            rule_depth = scene.depth_of_byte(rule[..., 3])
            site = by_name.get(f.parent.name)
            kind = site.kind if site else "?"
            seen = (
                "site vu à l'entraînement" if f.parent.name in trained else "site jamais vu à l'entraînement"
            )
            if (
                (tree / f.parent.name / f.name).exists()
                if tree
                else f.parent.name in trained and split_of(fx, fy) == "train"
            ):
                seen = "fenêtre vue à l'entraînement"
            task = {
                "data": {
                    "key": key,
                    "title": f"{f.parent.name} — {kind}",
                    "about": f"{lat:.4f}, {lon:.4f} · fenêtre z{fz}/{fx}/{fy} · {mpp:.1f} m/px · {seen}",
                    "site": f.parent.name,
                    "kind": kind,
                    "lat": round(lat, 5),
                    "lon": round(lon, 5),
                    "seen": seen,
                    "input": data_uri(inner),
                    "manual": data_uri(gpu.render(rule, inner, mpp, look)),
                    "dl": data_uri(gpu.render(dl, inner, mpp, look)),
                    "depth_manual": data_uri(depth_picture(rule_depth, rule[..., 3] > 0), "PNG"),
                    "depth_dl": data_uri(depth_picture(depth, water), "PNG"),
                }
            }
            out.write(json.dumps(task) + "\n")
            out.flush()
            print(key, flush=True)


def push(a: argparse.Namespace) -> None:
    import requests

    token = os.environ.get("LABEL_STUDIO_TOKEN")
    if not token:
        raise SystemExit("LABEL_STUDIO_TOKEN is not set")
    s = requests.Session()
    s.headers["Authorization"] = f"Token {token}"
    base = a.url.rstrip("/")
    projects = s.get(f"{base}/api/projects", params={"page_size": 1000}, timeout=60)
    projects.raise_for_status()
    found = [p for p in projects.json()["results"] if p["title"] == a.project]
    if found:
        pid = found[0]["id"]
        if a.config:
            s.patch(
                f"{base}/api/projects/{pid}", json={"label_config": CONFIG}, timeout=60
            ).raise_for_status()
    else:
        r = s.post(f"{base}/api/projects", json={"title": a.project, "label_config": CONFIG}, timeout=60)
        r.raise_for_status()
        pid = r.json()["id"]
    have: set[str] = set()
    page = 1
    while True:
        r = s.get(
            f"{base}/api/tasks",
            params={"project": pid, "page": page, "page_size": 100, "fields": "all"},
            timeout=120,
        )
        if r.status_code == 404:
            break
        r.raise_for_status()
        body = r.json()
        rows = body["tasks"] if isinstance(body, dict) else body
        have |= {t["data"].get("key") for t in rows}
        if len(rows) < 100:
            break
        page += 1
    todo = [json.loads(line) for line in (a.out / "tasks.jsonl").open()]
    todo = [t for t in todo if t["data"]["key"] not in have]
    for i in range(0, len(todo), 20):
        s.post(f"{base}/api/projects/{pid}/import", json=todo[i : i + 20], timeout=300).raise_for_status()
    print(json.dumps({"project": pid, "imported": len(todo), "already": len(have)}))


def main() -> None:
    ap = argparse.ArgumentParser()
    sub = ap.add_subparsers(dest="cmd", required=True)
    r = sub.add_parser("render")
    r.add_argument("--data", type=Path, required=True)
    r.add_argument("--net", type=Path, required=True)
    r.add_argument("--widths", default="24,48,72,96")
    r.add_argument("--out", type=Path, required=True)
    r.add_argument(
        "--trained",
        help="the sites trained on, comma-separated (a window of the train split counts as seen), "
        "or the training tree itself (a window counts as seen when it is in it)",
        default="mauritius-le-morne,leman-lavaux,rhone-avignon,wadden-ameland,svalbard-isfjorden,azores-faial",
    )
    p = sub.add_parser("push")
    p.add_argument("--out", type=Path, required=True)
    p.add_argument("--url", required=True)
    p.add_argument("--project", default="Rendus de la mer v1")
    p.add_argument("--config", action="store_true", help="rewrite the project's labelling config")
    a = ap.parse_args()
    render(a) if a.cmd == "render" else push(a)


if __name__ == "__main__":
    main()
