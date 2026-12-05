# bench: the flight bench's lab

Reads the bench's store (`docs/23-flight-bench.md`), compares engine versions run against run, and holds the three
notebooks of lot L13. Without `BENCH_STORE` the notebooks run on a synthetic store (`bench.synth`): invented numbers
with planted effects, for the tests and the notebooks only.

No CI job runs this lab's Python: the project's runner cannot reach the Python package index. Run the checks locally,
from this directory:

```sh
python3 -m venv .venv
.venv/bin/pip install -e '.[dev,explore]'
.venv/bin/mypy                 # strict typing over src/bench
.venv/bin/pytest -q            # the tests
```

Notebooks are kept as `notebooks/*.py` (`# %%` cells) beside `.ipynb` without outputs; regenerate one with
`.venv/bin/python tools/py2nb.py notebooks/01_waterfall.py notebooks/01_waterfall.ipynb`. To save the figures as PNG,
set `BENCH_FIGDIR` to a directory before running a notebook. `BENCH_STORE` is a directory or an HTTP root;
`BENCH_SCENARIO` and `BENCH_DIGEST` pick a flight.
