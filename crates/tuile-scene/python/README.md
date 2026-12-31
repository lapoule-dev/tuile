# tuile-scene (Python)

The scene document from Python: the whole of it the model reads in this
version — `time`, `define`, `sky`, `atmosphere`, `look`, `ground`,
`layers`, `camera` and `authoring` — written as plain data and handed to
the Rust model, which alone decides.

Nothing of this package is written by hand in Python:

- **The functions and classes** are the Rust crate of this directory,
  `tuile-scene-python`, a PyO3 extension (`tuile_scene._native`).
  `check(document)`, `drawn(document)`, `from_json(text)` and
  `from_yaml(text)` hand the
  document to the model (`tuile-scene`), which validates it, writes its
  canonical form (RFC 8785 JSON) and its digest (`sha256:` and the
  hexadecimal SHA-256 of the canonical form) — the same as the Rust and
  TypeScript surfaces give — and returns them in a `Checked`, with the
  document in the YAML profile. A refusal is raised as `SceneRefusal`
  carrying `path` (a JSON Pointer), `code` (the refusal's stable name) and
  `message`, the model's sentence. There is no second validator in Python.
  `drawn` reads as `check` does and refuses besides what the **engine** does
  not draw of a scene's sky, air and look — the Sun set by hand, the Moon
  switched off, an air that changes with time (`code` is then `not-drawn`) —
  so that an author sees it where the scene is written and not when a render
  is launched. What a particular host refuses beyond that stays the host's.
- **The package's `__init__.py` and the extension's stub**
  (`tuile_scene/_native/__init__.pyi`) are written by pyo3-stub-gen from the
  crate's own items (feature `stubs`); `tests/stubs.rs` holds the committed
  ones equal (`TUILE_SCENE_WRITE_STUBS=1 cargo test -p tuile-scene-python
  --features stubs --test stubs` rewrites them; it links libpython).
- **The document's types** (`tuile_scene.types`: `Document`, `ExprNumber`,
  `KeysAngle`…, `TypedDict`s closed to other keys) are derived from the
  model's own Rust types (`tuile_scene::types`, through a `specta` derive
  behind the crate's `types` feature), held equal by
  `crates/tuile-scene/tests/types.rs`. Not generated from the JSON Schema:
  the schema is for editors and tools.

```python
from __future__ import annotations

from typing import TYPE_CHECKING

from tuile_scene import check

if TYPE_CHECKING:
    from tuile_scene.types import Document

evening: Document = {
    "scene": 0,
    "time": {"at": "2026-06-21T18:30:00+02:00"},
    "atmosphere": {"use": "clear", "clarity": {"keys": [(0, 0.4), (3600, 0.85)]}},
}
print(check(evening).digest)
```

The types need `typing-extensions` (the package's one dependency), for type
checkers only: at run time a document is plain dicts and lists.

Build: `maturin build` in this directory (the workspace's `Cargo.lock` is the
one lock). One wheel per platform serves every CPython from 3.10 (the stable
ABI, `abi3-py310`). The wheel ships the extension, the `__init__.py`, the
stub, `types.py` and `py.typed`.

Written by hand, and why: `pyproject.toml` (the package's metadata and the
tools' configuration), `pyrightconfig.json`, `tools/package.json` (the
pinned type checker), and `tests/test_shared.py`, which proves the generated
surface from the language its authors write — including, through pyright
failing on an ignore it does not need, that the types refuse a wrong word,
an unknown key, a malformed pair and `None`.

The exception's attributes are declared to pyo3-stub-gen in `src/lib.rs`
rather than derived: under the stable ABI before CPython 3.12 an exception
cannot be a `#[pyclass]`, so the derive cannot read them.

CI (`scene-python`): the wheel built, its contents listed, installed into
clean virtual environments on CPython 3.10 and 3.13, the tests run against
the installed wheel, the package type-checked by pyright (strict), and the
stub and `__init__.py` written again and compared. Linux x86-64 only.

The five wheels: `.github/workflows/wheels.yml`, asked for
(`gh workflow run wheels.yml --ref <branch>`) or run on a release tag —
Linux x86-64 and aarch64 (manylinux 2_28), macOS arm64 and x86-64, and
Windows x86-64, one per platform thanks to the stable ABI. Each is an
artifact of the run, kept a fortnight and downloaded by hand. The pull
request builds and tests one wheel (`scene-python` in `ci.yml`); five on
every push would buy nothing and the Linux runners are paid for by the hour.

**Nothing is published.** No index, no token, no trusted publisher: a test
reads every workflow of the repository and fails on the first step that
would send a package anywhere (`tests/test_wheels.py`). The day that
changes it is its own change, with the owner's word on it. Still missing
for a release besides: an sdist, which needs the workspace's crates beside
the extension's or a vendored tree.

Not in this version: the rest of the expression algebra. Every number is a
constant or `{ keys: … }`, and the operators read are `turn` and `course`
where a heading is, `timed` and `ref` where a place is, `offset` where a
gaze is. The others of the design (`add`, `mul`, `lerp`, `clamp`, `pursue`,
`leash`, `velocity`, `retime`, `series`…) are known by name and refused as
not in this version, so a document written for a later one is never misread
as a typo.

## An example

`examples/chamonix_flight.py` writes a ten-second flight up the Arve valley
— a line, a timed flight along it, the course it is looked along, the
clearance over the relief, the morning's light, the air, the look, and the
relief and pictures named by an asset of the host's service — and, given
`--render`, hands the scene to `tuile-film-produce` for the film. The
author of that scene writes Python and nothing else.

```text
python examples/chamonix_flight.py scene.yaml
python examples/chamonix_flight.py scene.yaml --render film.mp4
```

## The crate `tuile-scene-python`

A workspace member like `tuile-scene-web`. Its manifest is `rlib` and turns
on neither `extension-module` nor `auto-initialize`, so a workspace build or
lint needs a Python interpreter (PyO3 reads its version) but no Python
development files; only the `stubs` test links libpython. maturin builds the
wheel from `pyproject.toml`, asking for the `cdylib` and the
`extension-module` feature for that build alone.
