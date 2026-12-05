# SPDX-License-Identifier: MIT OR Apache-2.0
# Copyright (c) lapoule.dev
"""One synthetic store for the whole run (generation takes about a second)."""

from __future__ import annotations

from pathlib import Path

import pytest

from bench.store import Store
from bench.synth import generate_store


@pytest.fixture(scope="session")
def store_dir(tmp_path_factory: pytest.TempPathFactory) -> Path:
    return generate_store(tmp_path_factory.mktemp("bench") / "store")


@pytest.fixture(scope="session")
def store(store_dir: Path) -> Store:
    return Store(store_dir)

