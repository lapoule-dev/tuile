#!/usr/bin/env python3
# SPDX-License-Identifier: MIT OR Apache-2.0
# Copyright (c) lapoule.dev
"""The flight bench, as CI launches it (`.github/workflows/bench.yml`).

    plan              which families have something to run, and why not
    run <family>      launch one run, wait for it, read the session back
    cancel            stop the execution this job started, if it still runs
    verdict           fail unless every runnable family named its run

A family is the scenario file `crates/tuile-bench/scenarios/*-<suffix>.toml`.
A run flies a scenario frozen in the bench store: the one whose `scenario.toml`
says the same values as the repository's file, which is what its digest is
made of (docs/23-flight-bench.md, 3.8).

`run` reads BENCH_GCP_PROJECT, BENCH_GCP_REGION, BENCH_JOB and BENCH_STORE
(`gs://<bucket>`), plus BENCH_COMMIT when the session must be of that commit.
GCLOUD_ACCOUNT names the account to use outside CI. `run` needs the `mcap`
package to read the session.
"""

import argparse
import datetime
import glob
import json
import os
import subprocess
import sys
import tempfile
import time
import tomllib

SCENARIOS = "crates/tuile-bench/scenarios"

# family: (file suffix, relief of the store's key, why a run cannot be flown)
FAMILIES = {
    "terrain": ("ground", "ground", None),
    "lidar": ("lidar-hd", "lidar-hd", None),
    "film": (
        "film",
        "film",
        "the film half has no runner: the bench job flies the interactive "
        "viewer only, and a film records no session (docs/23-flight-bench.md, 1)",
    ),
}

# The run id starts with the instant the run began (3.2); this allows for a
# launcher's clock that is ahead of the machine's.
CLOCK_SLACK = datetime.timedelta(minutes=2)
POLL_SECONDS = 15
RUN_DEADLINE_SECONDS = 35 * 60


class Failure(Exception):
    pass


def scenario_of(family):
    """The family's scenario file, or None. Two would be a choice nobody made."""
    suffix = FAMILIES[family][0]
    found = sorted(glob.glob(f"{SCENARIOS}/*-{suffix}.toml"))
    if len(found) > 1:
        raise Failure(f"{family}: one scenario file is run a family, found {found}")
    return found[0] if found else None


def plan():
    out = {}
    for family, (suffix, _, blocked) in FAMILIES.items():
        path = scenario_of(family)
        if path is None:
            why = f"no scenario file ({SCENARIOS}/*-{suffix}.toml)"
            if blocked:
                why += f"; and {blocked}"
            out[family] = {"state": "none", "why": why}
        elif blocked:
            out[family] = {"state": "blocked", "why": f"{path} exists, but {blocked}"}
        else:
            out[family] = {"state": "run", "why": path, "file": path}
    return out


def emit(name, value):
    if "GITHUB_OUTPUT" in os.environ:
        with open(os.environ["GITHUB_OUTPUT"], "a") as f:
            f.write(f"{name}={value}\n")


def summary(text):
    print(text)
    if "GITHUB_STEP_SUMMARY" in os.environ:
        with open(os.environ["GITHUB_STEP_SUMMARY"], "a") as f:
            f.write(text + "\n")


def command_plan():
    families = plan()
    titles = {
        "none": "NO SCENARIO, nothing runs",
        "blocked": "CANNOT RUN",
        "run": "run",
    }
    lines = ["| family | planned |", "|---|---|"]
    for family, p in families.items():
        emit(f"{family}_state", p["state"])
        emit(f"{family}_title", f"{family}: {titles[p['state']]}")
        lines.append(f"| {family} | {titles[p['state']]}: {p['why']} |")
        if p["state"] != "run":
            print(f"::warning title=bench {family} not run::{p['why']}")
    emit("any", "true" if any(p["state"] == "run" for p in families.values()) else "false")
    summary("\n".join(lines))


def need(name):
    value = os.environ.get(name, "").strip()
    if not value:
        raise Failure(f"{name} is not set: see scripts/bench-ci-identity.sh")
    return value


def gcloud(*args, project=True):
    command = ["gcloud", *args]
    if project:
        command += ["--project", need("BENCH_GCP_PROJECT")]
    if os.environ.get("GCLOUD_ACCOUNT"):
        command += ["--account", os.environ["GCLOUD_ACCOUNT"]]
    done = subprocess.run(command, capture_output=True, text=True)
    if done.returncode != 0:
        raise Failure(f"gcloud {' '.join(args[:4])}: {done.stderr.strip()}")
    return done.stdout


def state_file(family):
    return os.path.join(os.environ.get("RUNNER_TEMP", tempfile.gettempdir()), f"bench-{family}.execution")


def frozen_digest(store, path):
    """The digest of the stored scenario that says what `path` says."""
    with open(path, "rb") as f:
        wanted = tomllib.load(f)
    name = wanted["scenario"]["name"]
    try:
        listed = gcloud("storage", "ls", f"{store}/scenarios/{name}/*/scenario.toml").split()
    except Failure as e:
        raise Failure(f"no frozen scenario {name} in the store: freeze it first ({e})")
    for url in listed:
        if tomllib.loads(gcloud("storage", "cat", url)) == wanted:
            return name, url.split("/")[-2], wanted["scenario"]
    raise Failure(
        f"{path} is not frozen in the store: none of the {len(listed)} stored "
        f"scenarios named {name} says what it says. Compose it with "
        "`tuile-bench scenario` and upload the directory."
    )


def follow(execution, region):
    deadline = time.monotonic() + RUN_DEADLINE_SECONDS
    while True:
        status = json.loads(
            gcloud("run", "jobs", "executions", "describe", execution, "--region", region, "--format=json")
        ).get("status", {})
        if status.get("completionTime"):
            if status.get("succeededCount", 0) != 1:
                raise Failure(f"execution {execution} did not succeed")
            return
        if time.monotonic() > deadline:
            gcloud("run", "jobs", "executions", "cancel", execution, "--region", region, "--quiet")
            raise Failure(f"execution {execution} passed its deadline and was cancelled")
        time.sleep(POLL_SECONDS)


def run_started(url):
    """The instant a stored run began, from its run id."""
    stamp = url.split("/")[-2].split("-")[0]
    return datetime.datetime.strptime(stamp, "%Y%m%dT%H%M%SZ").replace(tzinfo=datetime.UTC)


def manifest_of(session):
    from mcap.reader import make_reader

    with open(session, "rb") as f:
        for record in make_reader(f).iter_metadata():
            if "json" in record.metadata and "validity" in record.metadata["json"]:
                return json.loads(record.metadata["json"])
    raise Failure("the session holds no manifest")


def faults(manifest, commit):
    """Why a stored session is not a measurement."""
    counts = manifest.get("counts", {})
    found = [
        f"{key} is {counts.get(key, 0)}"
        for key in ("frames_drawn", "video_messages", "requests")
        if not counts.get(key)
    ]
    found += [f"invalid: {reason}" for reason in manifest["validity"].get("reasons", [])]
    if commit and commit not in json.dumps(manifest):
        found.append(f"the session is not of commit {commit}")
    return found


def command_run(family, extra_env):
    p = plan()[family]
    if p["state"] == "none":
        summary(f"### {family}: no run\n\n{p['why']}. **Nothing was measured.**")
        return
    if p["state"] == "blocked":
        raise Failure(p["why"])

    store = need("BENCH_STORE").rstrip("/")
    region = need("BENCH_GCP_REGION")
    job = need("BENCH_JOB")
    name, digest, scenario = frozen_digest(store, p["file"])
    if "corridor_digest" not in scenario:
        raise Failure(f"{p['file']} names no corridor_digest")
    corridor = f"{scenario['corridor']}/{scenario['corridor_digest']}"
    relief = FAMILIES[family][1]
    env = {
        "BENCH_SCENARIO": f"{name}/{digest}",
        "BENCH_CORRIDOR": corridor,
        "BENCH_VARIANT": relief,
        "BENCH_HALF": "viewer",
        "BENCH_REPETITION": "1",
        **extra_env,
    }
    launched = datetime.datetime.now(datetime.UTC)
    execution = gcloud(
        "run", "jobs", "execute", job, "--region", region, "--async",
        "--update-env-vars", ",".join(f"{k}={v}" for k, v in env.items()),
        "--format=value(metadata.name)",
    ).strip()
    if not execution:
        raise Failure("the launch named no execution")
    with open(state_file(family), "w") as f:
        f.write(execution)
    print(f"{family}: execution {execution}, {env['BENCH_SCENARIO']} over {corridor}")
    follow(execution, region)

    prefix = f"{store}/runs/viewer/{relief}/{name}/{digest}"
    stored = [
        url
        for url in gcloud("storage", "ls", f"{prefix}/**").split()
        if url.endswith("/session.mcap") and run_started(url) >= launched - CLOCK_SLACK
    ]
    if len(stored) != 1:
        raise Failure(f"execution {execution} succeeded and {len(stored)} new sessions are under {prefix}")
    url = stored[0]
    with tempfile.TemporaryDirectory() as directory:
        session = os.path.join(directory, "session.mcap")
        gcloud("storage", "cp", url, session)
        size = os.path.getsize(session)
        manifest = manifest_of(session)

    path = url.removeprefix(f"{store}/")
    counts, validity = manifest["counts"], manifest["validity"]
    found = faults(manifest, os.environ.get("BENCH_COMMIT", ""))
    summary(
        f"### {family}: {'run stored' if not found else 'run stored, NOT a measurement'}\n\n"
        f"```\n{path}\n```\n\n"
        f"execution `{execution}`, {size} bytes, {counts.get('frames_drawn')} frames drawn, "
        f"{counts.get('video_messages')} video messages, {counts.get('requests')} requests\n\n"
        f"valid: {validity.get('valid')}; reasons: {validity.get('reasons')}; "
        f"unevaluated: {validity.get('unevaluated')}\n"
    )
    if found:
        raise Failure("; ".join(found))
    emit("run", path)


def command_cancel(family):
    try:
        with open(state_file(family)) as f:
            execution = f.read().strip()
    except FileNotFoundError:
        return
    region = need("BENCH_GCP_REGION")
    described = json.loads(
        gcloud("run", "jobs", "executions", "describe", execution, "--region", region, "--format=json")
    )
    if not described.get("status", {}).get("completionTime"):
        gcloud("run", "jobs", "executions", "cancel", execution, "--region", region, "--quiet")
        print(f"cancelled {execution}")


def command_verdict():
    """Reads FAMILY_RUN (the path each family's job put out) and the plan."""
    launched, missing = [], []
    lines = ["## Flight bench", "", "| family | run |", "|---|---|"]
    for family, p in plan().items():
        run = os.environ.get(f"{family.upper()}_RUN", "").strip()
        if run:
            launched.append(family)
            lines.append(f"| {family} | `{run}` |")
        elif p["state"] == "none":
            lines.append(f"| {family} | **not run**: {p['why']} |")
        else:
            missing.append(family)
            lines.append(f"| {family} | **FAILED to produce a run**: see its job |")
    lines += ["", f"**{len(launched)} of {len(FAMILIES)} families measured.**"]
    summary("\n".join(lines))
    if not launched:
        raise Failure("no run was produced")
    if missing:
        raise Failure(f"no run from: {', '.join(missing)}")


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    sub = parser.add_subparsers(dest="command", required=True)
    sub.add_parser("plan")
    run = sub.add_parser("run")
    run.add_argument("family", choices=FAMILIES)
    run.add_argument("--env", action="append", default=[], metavar="K=V")
    sub.add_parser("cancel").add_argument("family", choices=FAMILIES)
    sub.add_parser("verdict")
    args = parser.parse_args()
    try:
        if args.command == "plan":
            command_plan()
        elif args.command == "run":
            command_run(args.family, dict(pair.split("=", 1) for pair in args.env))
        elif args.command == "cancel":
            command_cancel(args.family)
        else:
            command_verdict()
    except Failure as e:
        print(f"::error::{e}")
        sys.exit(1)


if __name__ == "__main__":
    main()
