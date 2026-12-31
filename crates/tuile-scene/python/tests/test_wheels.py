# SPDX-License-Identifier: MIT OR Apache-2.0
# Copyright (c) lapoule.dev
"""The workflow that builds the package's wheels, read as data.

The package claims one wheel per platform, thanks to the stable ABI. This
holds the claim to a workflow that actually builds each of them, and holds
the workflow to building them and nothing more: a wheel is an artifact of
the run, and nothing here sends one to an index. Publication is a decision
with an owner, not a step that arrives with a green check."""

from __future__ import annotations

import re
import unittest
from pathlib import Path

PACKAGE = Path(__file__).resolve().parents[1]
WORKFLOWS = PACKAGE.parents[2] / ".github" / "workflows"
WHEELS = WORKFLOWS / "wheels.yml"

# The platforms the package's README says one wheel each is built for.
TARGETS = (
    "x86_64-unknown-linux-gnu",
    "aarch64-unknown-linux-gnu",
    "aarch64-apple-darwin",
    "x86_64-apple-darwin",
    "x86_64-pc-windows-msvc",
)

# What sends a package to an index. None of it belongs in this repository
# until the owner says so.
PUBLISHING = (
    "maturin publish",
    "maturin upload",
    "twine",
    "pypi-publish",
    "upload.pypi.org",
    "PYPI_API_TOKEN",
    "PYPI_TOKEN",
)


class Wheels(unittest.TestCase):
    def setUp(self) -> None:
        self.assertTrue(WHEELS.is_file(), f"{WHEELS} is the workflow that builds the wheels")
        self.text = WHEELS.read_text(encoding="utf-8")

    def test_one_wheel_is_built_for_every_platform_the_package_claims(self) -> None:
        for target in TARGETS:
            with self.subTest(target):
                self.assertIn(target, self.text)

    def test_every_wheel_is_kept_as_an_artifact_of_the_run(self) -> None:
        self.assertIn("actions/upload-artifact", self.text)

    def test_the_wheels_are_not_sent_to_an_index(self) -> None:
        for word in PUBLISHING:
            for workflow in sorted(WORKFLOWS.glob("*.yml")):
                with self.subTest(f"{workflow.name}: {word}"):
                    self.assertNotIn(word, workflow.read_text(encoding="utf-8"))

    def test_the_wheels_are_not_built_on_every_pull_request(self) -> None:
        # The Linux runners are the project's own and are paid for by the
        # hour: five wheels are built when they are asked for, not on every
        # push.
        trigger = self.text.split("jobs:", 1)[0]
        self.assertIn("workflow_dispatch", trigger)
        self.assertNotIn("pull_request", trigger)

    def test_the_abi_the_wheels_are_built_for_is_the_package_s(self) -> None:
        manifest = (PACKAGE / "Cargo.toml").read_text(encoding="utf-8")
        abi = re.search(r"abi3-py(\d+)", manifest)
        assert abi is not None, "the crate pins the stable ABI's lowest CPython"
        self.assertIn(f"cp3{abi.group(1)[1:]}-abi3", self.text)


if __name__ == "__main__":
    unittest.main()
