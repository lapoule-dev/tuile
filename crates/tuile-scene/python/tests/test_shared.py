# SPDX-License-Identifier: MIT OR Apache-2.0
# Copyright (c) lapoule.dev
"""The package from Python's side: the shared documents
(crates/tuile-scene/tests/shared/), read through the extension, each
reaching the digest the Rust and TypeScript surfaces reach. One of the few
files of the package written by hand: it proves the generated surface from
the language its authors use."""

from __future__ import annotations

import importlib.util
import json
import unittest
from pathlib import Path
from typing import TYPE_CHECKING

from tuile_scene import (
    SceneRefusal,
    check,
    drawn,
    from_json,
    from_yaml,
    language_version,
    schema,
)

if TYPE_CHECKING:
    # The generated types, for the type checker only: at run time a document
    # is plain dicts and lists, and nothing imports typing-extensions.
    from tuile_scene.types import Document, ExprNumber, Place

SHARED = Path(__file__).resolve().parents[2] / "tests" / "shared"
DIGESTS: dict[str, str] = json.loads((SHARED / "digests.json").read_text())
# The package's own examples, and the digest of the one that is a film.
EXAMPLES = Path(__file__).resolve().parents[1] / "examples"
FLIGHT = "sha256:602b97d51a088ef2ef0c769ddad2fded774557c833465cf0d67696324b7ecb18"


class Shared(unittest.TestCase):
    def test_the_model_reads_scene_0(self) -> None:
        self.assertEqual(language_version(), 0)
        self.assertEqual(json.loads(schema())["properties"]["scene"]["type"], "integer")

    def test_every_shared_document_reaches_its_digest(self) -> None:
        for name, digest in DIGESTS.items():
            with self.subTest(name):
                written = (SHARED / f"{name}.json").read_text()
                read = from_json(written)
                self.assertEqual(read.digest, digest)
                self.assertEqual(check(json.loads(written)).digest, digest)
                # Its YAML reads back to the same document.
                self.assertEqual(from_yaml(read.yaml).digest, digest)

    def test_a_typed_document_is_read(self) -> None:
        clarity: ExprNumber = {"keys": [(0, 0.4), (3600, 0.85)]}
        evening: Document = {
            "scene": 0,
            "time": {"at": "2026-06-21T18:30:00+02:00"},
            "sky": {"sun": {"azimuth_deg": 250, "elevation_deg": 12}, "stars": "on"},
            "atmosphere": {"use": "clear", "clarity": clarity},
            "look": {"exposure_ev": "auto", "white_balance": (1, 0.95, 0.9)},
        }
        self.assertTrue(check(evening).digest.startswith("sha256:"))

    def test_a_typed_camera_is_read(self) -> None:
        flyover: Document = {
            "scene": 0,
            "time": {
                "at": "2026-06-21T06:30:00+02:00",
                "pace": {"keys": [(0, 0, "pass"), (8, "2026-06-21T07:30:00+02:00")]},
            },
            "camera": {
                "follow": {
                    "subject": {
                        "timed": {
                            "of": {"line": [(6.208, 45.837, 494), (6.265, 45.845, 1685)]},
                            "stops": [(0, "2026-06-21T06:30:00+02:00"), ({"along_m": 900}, 3600), (1, 16200)],
                        }
                    },
                    "heading_deg": {"turn": {"from_deg": {"keys": [(0, 60), (14, 70)]}, "start_s": 14, "rate_deg_s": 8}},
                    "pitch_deg": {"keys": [(0, 26.6, "pass"), (8, 29.1, "pass"), (14, 71.6)]},
                    "distance_m": 1030,
                    "look_at": {"offset": {"of": "subject", "up_m": 210}},
                },
                "field_deg": {"keys": [(0, 50), (14, 45, "smooth"), (24, 55)]},
            },
        }
        self.assertTrue(check(flyover).digest.startswith("sha256:"))
        # A route, and a place with no name under a text that reads it.
        film: Document = {
            "scene": 0,
            "define": {
                "route": {"line": [(6.208, 45.837, 494), (6.265, 45.845, 1685)]},
                "walk": {"timed": {"of": {"ref": "route"}, "stops": [(0, 0), (1, 16200)]}},
                "hut": {"lon": 6.22, "lat": 45.84, "height_m": 900},
            },
            "time": {"chapters": {"turn": 14}},
            "camera": {
                "then": [
                    {
                        "follow": {
                            "subject": {"ref": "walk"},
                            "heading_deg": {"course": {"of": {"ref": "walk"}, "over_m": 600}},
                            "pitch_deg": 27,
                            "distance_m": 1342,
                        },
                        "until": "turn",
                    },
                    {
                        "follow": {
                            "subject": {"ref": "walk"},
                            "heading_deg": {"turn": {"rate_deg_s": 8}},
                            "pitch_deg": 31,
                            "distance_m": 2915,
                        },
                        "until": 24,
                    },
                ],
                "blend_s": 2,
                "clear": {"clearance_m": 60, "level": 12, "smooth_s": 1},
            },
            "layers": [
                {"name": "way", "kind": "trail", "from": {"ref": "walk"}, "width_ln": 4, "colour": "#f2c14e"},
                {
                    "name": "hut",
                    "kind": "text",
                    "from": {"ref": "hut"},
                    "text": {"get": "name"},
                    "size_ln": 32,
                    "colour": "#ffffff",
                    "visible": {"near": {"ref": "walk"}, "within_m": 150, "for_s": 3},
                },
            ],
        }
        self.assertTrue(check(film).digest.startswith("sha256:"))
        glide: ExprNumber = {"keys": [(0, 1, "glide")]}  # pyright: ignore[reportAssignmentType]
        eye: Place = {"lon": 0, "lat": 0, "height_m": 0}
        with self.assertRaises(SceneRefusal) as caught:
            check({"scene": 0, "camera": {"pose": {"eye": eye, "heading_deg": 0, "pitch_deg": glide}}})
        self.assertEqual(caught.exception.path, "/camera/pose/pitch_deg/keys/0/2")


class Drawn(unittest.TestCase):
    """`drawn`: the language's reading, and besides it what the engine draws
    of a scene's sky, air and look — so that an author sees the refusal here
    and not when a film is launched."""

    def test_a_scene_the_engine_draws_is_checked_like_any_other(self) -> None:
        taken: Document = {
            "scene": 0,
            "sky": {"sun": "real", "moon": "real", "stars": "on"},
            "atmosphere": {"use": "clear", "clarity": 0.8},
            "look": {"exposure_ev": "auto", "contrast": 1.05},
        }
        self.assertEqual(drawn(taken).digest, check(taken).digest)

    def test_what_the_engine_does_not_draw_is_refused_at_its_node(self) -> None:
        # The sky is the date's: nothing of it is switched off or set.
        dark: Document = {"scene": 0, "sky": {"moon": "off"}}
        # A white balance the look has none to set.
        balanced: Document = {"scene": 0, "look": {"white_balance": (1.0, 0.95, 0.9)}}
        for document, node in ((dark, "/sky/moon"), (balanced, "/look/white_balance")):
            with self.subTest(node):
                # The language takes it; only a host refuses it.
                self.assertTrue(check(document).digest.startswith("sha256:"))
                with self.assertRaises(SceneRefusal) as caught:
                    drawn(document)
                self.assertEqual(caught.exception.path, node)
                self.assertEqual(caught.exception.code, "not-drawn")

    def test_a_sun_set_by_hand_is_a_scene_the_engine_draws(self) -> None:
        # The light of a shot, stated rather than dated: the engine places
        # this Sun and the film is lit by it throughout.
        placed: Document = {
            "scene": 0,
            # An undated sky: the Moon goes off with the dated Sun by the
            # language's own default, the stars are said off beside it.
            "sky": {"sun": {"azimuth_deg": 145, "elevation_deg": 22.5}, "stars": "off"},
        }
        self.assertEqual(drawn(placed).digest, check(placed).digest)
        # One Sun for a whole shot: one that moves by hand is refused.
        moving: Document = {
            "scene": 0,
            "sky": {
                "sun": {"azimuth_deg": {"keys": [(0, 120), (10, 150)]}, "elevation_deg": 20},
                "stars": "off",
            },
        }
        with self.assertRaises(SceneRefusal) as caught:
            drawn(moving)
        self.assertEqual(caught.exception.path, "/sky/sun/azimuth_deg")

    def test_an_air_and_a_grade_that_change_are_drawn(self) -> None:
        # The haze lifting and the shot opening up through ten seconds: a
        # host follows them frame by frame, so `drawn` takes them.
        shot: Document = {
            "scene": 0,
            "atmosphere": {"use": "clear", "clarity": {"keys": [(0, 0.7), (10, 0.9)]}},
            "look": {
                "exposure_ev": {"keys": [(0, 0.0), (10, 1.5)]},
                "contrast": {"keys": [(0, 1.0), (10, 1.2)]},
            },
        }
        self.assertEqual(drawn(shot).digest, check(shot).digest)

    def test_a_picture_the_scene_states_is_drawn(self) -> None:
        # What is to be made of the scene, said in the scene: a film reads
        # it, and `tuile-film-produce scene.yaml` needs no flag.
        shot: Document = {
            "scene": 0,
            "picture": {
                "width_px": 1280,
                "height_px": 720,
                "fps": 24,
                "samples": 2,
                "encode": {"codec": "h264", "mbps": 12},
            },
        }
        self.assertEqual(drawn(shot).digest, check(shot).digest)

    def test_the_algebra_is_a_scene_the_engine_draws(self) -> None:
        # A curve built from others: the pitch is a base plus a nodding
        # motion, the field is interpolated between two angles.
        shot: Document = {
            "scene": 0,
            "camera": {
                "pose": {
                    "eye": {"lon": 6.87, "lat": 45.92, "height_m": 2000},
                    "heading_deg": {"add": [90, {"keys": [(0, -5), (10, 5)]}]},
                    "pitch_deg": {"mul": {"of": {"keys": [(0, 1), (10, 2)]}, "by": 3}},
                },
                "field_deg": {"lerp": {"from": 50, "to": 42, "by": 0.5}},
            },
        }
        self.assertEqual(drawn(shot).digest, check(shot).digest)

    def test_the_example_flight_is_a_scene_the_engine_draws(self) -> None:
        flight = EXAMPLES / "chamonix_flight.py"
        loaded = importlib.util.spec_from_file_location("chamonix_flight", flight)
        assert loaded is not None and loaded.loader is not None
        module = importlib.util.module_from_spec(loaded)
        loaded.loader.exec_module(module)
        self.assertEqual(drawn(module.document()).digest, FLIGHT)


class Refusals(unittest.TestCase):
    def test_a_refusal_carries_its_node_and_its_name(self) -> None:
        with self.assertRaises(SceneRefusal) as caught:
            check({"scene": 0, "look": {"contrast": 9}})
        self.assertEqual(caught.exception.path, "/look/contrast")
        self.assertEqual(caught.exception.code, "out-of-range")
        self.assertTrue(str(caught.exception).startswith("/look/contrast: "))
        self.assertEqual(caught.exception.message, str(caught.exception))

        with self.assertRaises(SceneRefusal) as caught:
            from_yaml("scene: 0\nlook: &a { contrast: 1 }\n")
        self.assertEqual((caught.exception.path, caught.exception.code), ("/look", "yaml-anchor"))

    def test_the_types_refuse_what_the_model_refuses(self) -> None:
        # Each of these is an error to the type checker (pyright fails on an
        # ignore it does not need) and a refusal to the model.
        stars: Document = {"scene": 0, "sky": {"stars": "maybe"}}  # pyright: ignore[reportAssignmentType]
        typo: Document = {"scene": 0, "look": {"contrst": 1}}  # pyright: ignore[reportAssignmentType]
        null: Document = {"scene": 0, "look": {"contrast": None}}  # pyright: ignore[reportAssignmentType]
        pair: ExprNumber = {"keys": [(0, 1, 2)]}  # pyright: ignore[reportAssignmentType]
        wrong: list[Document] = [stars, typo, null, {"scene": 0, "look": {"contrast": pair}}]
        for document in wrong:
            with self.assertRaises(SceneRefusal):
                check(document)

    def test_an_infinity_is_refused_before_the_model(self) -> None:
        with self.assertRaises(ValueError):
            check({"scene": 0, "look": {"contrast": float("inf")}})


if __name__ == "__main__":
    unittest.main()
