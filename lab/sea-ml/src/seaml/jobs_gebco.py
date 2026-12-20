"""The GEBCO job: the global grid cut to a box around every reference site, on one Spot VM.

GEBCO 2024 (15 arc-seconds, ~450 m; public domain, attribution) is one 7.5 GB archive: a task downloads it
from BODC to its own disk, cuts a GeoTIFF box (`HALF` degrees about the site) per site with GDAL, and
writes each under `labels/gebco2024/<site>.tif` in the lab's bucket, which Batch mounts. A box already there
is kept, and a marker says the whole set is done, so a task run again after a preemption only does what is
left. The depth labels read these boxes where no finer source covers a window.

    python -m seaml.jobs_gebco --spec jobs/gebco.json   # then: gcloud batch jobs submit ...
"""

from __future__ import annotations

import argparse
from pathlib import Path

from .batch import JobSpec, write_spec
from .sites import SITES

URL = "https://www.bodc.ac.uk/data/open_download/gebco/gebco_2024/zip/"
HALF = 0.75
BUCKET = "stl-sea-ml-data"
MOUNT = "/mnt/disks/lab"
IMAGE = "ghcr.io/osgeo/gdal:ubuntu-full-latest"


def boxes() -> list[str]:
    return [
        f"{s.name} {s.lon - HALF:.5f} {s.lat + HALF:.5f} {s.lon + HALF:.5f} {s.lat - HALF:.5f}" for s in SITES
    ]


def script() -> str:
    lines = "\n".join(boxes())
    return f"""set -euo pipefail
out={MOUNT}/labels/gebco2024
mkdir -p "$out"
if [ -f "$out/_DONE" ]; then echo "already done"; exit 0; fi
work=/tmp/gebco && mkdir -p "$work" && cd "$work"
if [ ! -f GEBCO_2024.nc ]; then
  python3 - <<'PY'
import urllib.request, zipfile, shutil
req = urllib.request.Request("{URL}", headers={{"User-Agent": "tuile-sea-lab/0.1 (research dataset)"}})
with urllib.request.urlopen(req, timeout=600) as r, open("g.zip", "wb") as f:
    shutil.copyfileobj(r, f, 1 << 22)
with zipfile.ZipFile("g.zip") as z:
    nc = [n for n in z.namelist() if n.endswith(".nc")][0]
    with z.open(nc) as src, open("GEBCO_2024.nc", "wb") as dst:
        shutil.copyfileobj(src, dst, 1 << 22)
PY
  rm -f g.zip
fi
while read -r name w n e s; do
  [ -z "$name" ] && continue
  if [ -f "$out/$name.tif" ]; then continue; fi
  gdal_translate -q -of GTiff -co COMPRESS=DEFLATE -projwin "$w" "$n" "$e" "$s" \\
    NETCDF:GEBCO_2024.nc:elevation "$work/$name.tif"
  cp "$work/$name.tif" "$out/$name.tif.part" && mv "$out/$name.tif.part" "$out/$name.tif"
  echo "cut $name"
done <<'BOXES'
{lines}
BOXES
ls "$out"/*.tif | wc -l > "$out/_DONE"
echo "done: $(cat "$out/_DONE") boxes"
"""


def spec() -> JobSpec:
    return JobSpec(
        name="sea-ml-gebco",
        image=IMAGE,
        command=["bash", "-c", script()],
        task_count=1,
        parallelism=1,
        machine_type="e2-standard-4",
        max_run_duration_s=2 * 3600,
        boot_disk_gb=60,
        gcs_volume=(BUCKET, MOUNT),
        labels={"phase": "p1"},
    )


def main() -> None:
    ap = argparse.ArgumentParser()
    ap.add_argument("--spec", type=Path, default=Path("jobs/gebco.json"))
    a = ap.parse_args()
    print(write_spec(spec(), a.spec))


if __name__ == "__main__":
    main()
