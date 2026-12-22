# SPDX-License-Identifier: MIT OR Apache-2.0
# Copyright (c) lapoule.dev
"""Google Cloud Batch jobs on preemptible capacity only, and the idempotent writes their tasks make.

Every job is built here so that its invariants hold by construction:

- **Spot only.** ``provisioningModel`` is ``SPOT``; there is no parameter to change it.
- **Short idempotent tasks.** A job is ``task_count`` tasks over shards; a task writes each output object with
  ``if_generation_match=0`` — created only if absent — so a task run again after a preemption skips what an
  earlier run already wrote, and two runs can never leave a half-written object behind (an upload is atomic).
- **Preemption is retried, failure is not hidden.** ``maxRetryCount`` is 3, and the lifecycle policy retries
  the exit code Batch gives a preempted VM (``PREEMPTED_EXIT_CODE``); any other failure ends the task.
- **Bounded.** ``parallelism`` and ``max_run_duration`` cap what a job may spend; every resource carries the
  label ``job=<name>`` so that billing can be read per job.

``write_spec`` writes the JSON that ``gcloud batch jobs submit <name> --location <region> --config <file>``
takes. Nothing here submits a job: submitting is a decision made at a gate, with the spec in hand.
"""

from __future__ import annotations

import json
from dataclasses import dataclass, field
from pathlib import Path

PREEMPTED_EXIT_CODE = 50001
MAX_RETRIES = 3


@dataclass(frozen=True)
class JobSpec:
    name: str
    image: str
    command: list[str]
    task_count: int
    parallelism: int
    machine_type: str = "e2-standard-4"
    gpu: str | None = None  # e.g. "nvidia-l4"; g2 machine types carry their GPU
    gpu_count: int = 1
    max_run_duration_s: int = 3600
    boot_disk_gb: int = 50
    env: dict[str, str] = field(default_factory=dict)
    labels: dict[str, str] = field(default_factory=dict)
    service_account: str | None = None
    # (bucket path, mount path): a Cloud Storage bucket mounted in the task (and its container).
    gcs_volume: tuple[str, str] | None = None

    def __post_init__(self) -> None:
        if not (1 <= self.parallelism <= self.task_count):
            raise ValueError("parallelism must be within 1..task_count")
        if self.max_run_duration_s > 4 * 3600:
            raise ValueError("a task runs at most 4 h: shard the work smaller")

    def to_json(self) -> dict[str, object]:
        runnable = {"container": {"imageUri": self.image, "commands": self.command}}
        task = {
            "runnables": [runnable],
            "environment": {"variables": dict(self.env)},
            "maxRetryCount": MAX_RETRIES,
            "maxRunDuration": f"{self.max_run_duration_s}s",
            "lifecyclePolicies": [
                {"action": "RETRY_TASK", "actionCondition": {"exitCodes": [PREEMPTED_EXIT_CODE]}},
            ],
        }
        if self.gcs_volume:
            remote, mount = self.gcs_volume
            task["volumes"] = [{"gcs": {"remotePath": remote}, "mountPath": mount}]
        policy: dict[str, object] = {
            "machineType": self.machine_type,
            "provisioningModel": "SPOT",
            "bootDisk": {"sizeGb": self.boot_disk_gb},
        }
        instance: dict[str, object] = {"policy": policy}
        if self.gpu:
            policy["accelerators"] = [{"type": self.gpu, "count": self.gpu_count}]
            instance["installGpuDrivers"] = True
        alloc: dict[str, object] = {"instances": [instance]}
        if self.service_account:
            alloc["serviceAccount"] = {"email": self.service_account}
        return {
            "taskGroups": [{"taskSpec": task, "taskCount": self.task_count, "parallelism": self.parallelism}],
            "allocationPolicy": alloc,
            "labels": {"job": self.name, **self.labels},
            "logsPolicy": {"destination": "CLOUD_LOGGING"},
        }


def write_spec(spec: JobSpec, out: Path) -> Path:
    out.parent.mkdir(parents=True, exist_ok=True)
    out.write_text(json.dumps(spec.to_json(), indent=2) + "\n")
    return out


def task_shard(index: int, count: int, items: list[str]) -> list[str]:
    """The items task ``index`` of ``count`` owns: a stable round-robin, so a retried task owns the same ones."""
    if not 0 <= index < count:
        raise ValueError("task index out of range")
    return items[index::count]


def put_once(bucket: object, name: str, data: bytes, content_type: str = "application/octet-stream") -> bool:
    """Upload ``data`` as ``name`` only if no such object exists. True when written, False when it was already
    there (a task run again after a preemption). ``bucket`` is a ``google.cloud.storage.Bucket``."""
    from google.api_core.exceptions import PreconditionFailed

    blob = bucket.blob(name)  # type: ignore[attr-defined]
    try:
        blob.upload_from_string(data, content_type=content_type, if_generation_match=0)
    except PreconditionFailed:
        return False
    return True


def missing(expected: list[str], present: set[str]) -> list[str]:
    """The coverage manifest's check: the expected objects a finished job did not write."""
    return [n for n in expected if n not in present]
