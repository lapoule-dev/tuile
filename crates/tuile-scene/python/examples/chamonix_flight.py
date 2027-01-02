# SPDX-License-Identifier: MIT OR Apache-2.0
# Copyright (c) lapoule.dev
"""A ten-second flight up the Chamonix valley, written in Python alone.

The author of this scene writes Python and nothing else: the document below
is plain data, `tuile_scene.check` hands it to the Rust model — which
validates it, canonicalises it (RFC 8785) and digests it — and the scene
written out is what `tuile-film-produce` reads to make the film.

    python chamonix_flight.py scene.yaml                   # write the scene
    python chamonix_flight.py scene.yaml --render film.mp4 # and make the film

The render needs `tuile-film-produce` on the PATH, a run store and a tile
store in the environment (`TUILE_STORE_DIR`, `TUILE_TILES_LOCAL`) and the
asset service's credential (`TUILE_ION_TOKEN`); none of them is ever in the
document, which names the service by the host's name for it.
"""

from __future__ import annotations

import argparse
import os
import subprocess
import sys
from pathlib import Path
from typing import TYPE_CHECKING

from tuile_scene import SceneRefusal, check

if TYPE_CHECKING:
    from tuile_scene.types import Document

# The film: ten seconds of picture at twenty-four pictures a second, the
# length the camera's last span states and the rate the scene's `picture`
# states — the scene says what is to be made of it, so the command below
# carries no flag of the picture at all.
LENGTH_S = 10.0

# The valley floor from Les Houches to the Mer de Glace, WGS 84 degrees and
# metres above the ellipsoid: the line the eye travels along.
VALLEY: list[tuple[float, float, float]] = [
    (6.7995, 45.8930, 1060.0),
    (6.8290, 45.9000, 1065.0),
    (6.8652, 45.9220, 1080.0),
    (6.8800, 45.9290, 1120.0),
    (6.8990, 45.9330, 1180.0),
    (6.9200, 45.9330, 1300.0),
]


def document() -> Document:
    """The scene: a summer morning, the eye flying the valley, the air and
    the look it is seen through, and where its ground comes from."""
    scene: Document = {
        "scene": 0,
        "define": {
            # The line, named once, read by the eye and by its course.
            "valley": {"line": VALLEY},
            # The flight: the whole line over the film's ten seconds, easing
            # out of rest and back into it.
            "flight": {
                "timed": {
                    "of": {"ref": "valley"},
                    "along": {
                        "keys": [
                            (0.0, 0.0, "smooth"),
                            # Short of the head of the valley: the eye never
                            # ends up nose-first in a shaded face.
                            (LENGTH_S, 0.72),
                        ]
                    },
                }
            },
        },
        "time": {
            # A late-June morning, the sun well up: the massif is lit, and
            # the valley it shades is still read.
            "at": "2026-06-21T09:20:00+02:00",
            # One second of sky a second of picture: the light of the shot
            # is the light of one instant.
            "pace": 1,
        },
        "camera": {
            "then": [
                {
                    "pose": {
                        "eye": {"ref": "flight"},
                        # Looking the way the valley is travelled, read over
                        # six hundred metres so the heading turns gently.
                        "heading_deg": {
                            "course": {"of": {"ref": "flight"}, "over_m": 600}
                        },
                        # Just under level: the Mont Blanc massif fills the
                        # right of the frame, the valley the bottom.
                        "pitch_deg": {
                            "keys": [(0.0, 5.0, "smooth"), (LENGTH_S, 2.0)]
                        },
                    },
                    # The last span's `until` is the film's length.
                    "until": LENGTH_S,
                }
            ],
            # Low, but never through a shoulder of the massif: the eye is
            # raised to three hundred metres over the ground read at level
            # 12, and the raise is smoothed over a second.
            "clear": {"clearance_m": 450, "level": 12, "smooth_s": 1.5},
            "field_deg": {"keys": [(0.0, 50.0, "smooth"), (LENGTH_S, 42.0)]},
        },
        "ground": {
            # The host's asset service, by the host's name for it ("ion" for
            # a film): the relief, asset 1.
            "from": {"asset-service": {"service": "ion", "asset": 1}},
        },
        "layers": [
            {
                "name": "aerial",
                "kind": "imagery",
                "from": {"asset-service": {"service": "ion", "asset": 2}},
            },
        ],
        # The only sky a film takes: the Sun, the Moon and the stars where
        # the date puts them. Switching any of them off, or setting the Sun
        # by hand, is refused by the engine (`tuile_scene::host::sky`).
        "sky": {"sun": "real", "moon": "real", "stars": "on"},
        "atmosphere": {
            "use": "clear",
            # One value, not keys: a film draws the air of the scene's first
            # instant throughout, and an air that changes with time is
            # refused (`tuile_scene::host::air`).
            "clarity": 0.8,
            "aerial_perspective": "on",
        },
        # What is to be made of the scene, not what the scene is.
        "picture": {
            "width_px": 1280,
            "height_px": 720,
            "fps": 24,
            "samples": 2,
            "encode": {"codec": "h264"},
        },
        "look": {
            "exposure_ev": "auto",
            "contrast": 1.05,
            "saturation": 0.98,
            "white_balance": "daylight",
        },
    }
    return scene


def write(path: Path) -> str:
    """The scene written at `path`, in the notation its name asks for;
    returns its digest."""
    checked = check(document())
    text = checked.yaml if path.suffix in (".yaml", ".yml") else checked.canonical
    path.write_text(text, encoding="utf-8")
    return checked.digest


def render(scene: Path, film: Path, work: Path) -> None:
    """The film of the scene at `scene`, made by `tuile-film-produce` (built
    from lapoule-dev/tuile-film, and on the path) and brought to `film`."""
    runs = work / "runs"
    tiles = work / "tiles"
    for directory in (runs, tiles):
        directory.mkdir(parents=True, exist_ok=True)
    environment = dict(os.environ)
    environment.setdefault("TUILE_STORE_DIR", str(runs))
    environment.setdefault("TUILE_TILES_LOCAL", str(tiles))
    command = [
        "tuile-film-produce",
        str(scene),
        # No --resolution, no --fps, no --supersample, no --codec: the
        # scene's `picture` says all four.
        # The packs carry their own tiles: nothing is asked of a bucket.
        "--content",
        "embedded",
        "--download",
        str(film),
    ]
    print(" ".join(command), file=sys.stderr)
    subprocess.run(command, env=environment, check=True)


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("scene", type=Path, help="where the scene is written")
    parser.add_argument("--render", type=Path, help="make the film, and bring it here")
    parser.add_argument(
        "--work",
        type=Path,
        default=Path("film-work"),
        help="the run store and the tile store of the render",
    )
    arguments = parser.parse_args()
    try:
        digest = write(arguments.scene)
    except SceneRefusal as refusal:
        print(f"{refusal.path}: {refusal.code}: {refusal.message}", file=sys.stderr)
        return 2
    print(f"{arguments.scene}: {digest}")
    if arguments.render is not None:
        render(arguments.scene, arguments.render, arguments.work)
        print(f"{arguments.render}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
