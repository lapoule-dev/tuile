# SPDX-License-Identifier: MIT OR Apache-2.0
# Copyright (c) lapoule.dev
"""The flight bench's job: `tuile-bench-job` as a Cloud Run job, one card.

A job is a definition — image, card, resources, timeout, the store it writes
— and each run is an execution of it, its scenario, its corridor and its
repetition given as the execution's environment by `tuile-launch-job bench`
(`docs/23-flight-bench.md` §2, lot L11). It is not a service: it runs when
asked, exits when the session is stored, and bills nothing between runs.

The bench store is named here and created by nobody: no bucket, credential
or policy is made by this program, by a test or by a CI job (§8.1). Where
the store is an S3-compatible bucket rather than a Google one, the keys come
from Secret Manager by reference (`tuile-bench-store-access-key-id`,
`tuile-bench-store-secret-access-key`) and never from this program's config
or its state.

Config (set by `up.sh` from the environment):
  gcp:project        the project
  image              the bench image, `<registry>/bench:<commit>`
  serviceAccount     the identity the job runs as
  storeBucket        the bench store: `gs://<bucket>`, or a bucket name with
                     storeEndpoint for an S3-compatible one
  storeEndpoint      optional: the S3 endpoint of that bucket
  readbackBytesMax   the machine's bound on the readback buffer (§4)
  tilesTokenVar      the variable a corridor reads its service's credential from
  tilesTokenSecret   the secret that variable is filled from, by reference
"""

import pulumi
import pulumi_gcp as gcp

config = pulumi.Config()
image = config.require("image")
service_account = config.require("serviceAccount")
store_bucket = config.require("storeBucket")
store_endpoint = config.get("storeEndpoint")
# A run's readback buffer, bounded by what the machine has (§4): a capture
# that cannot keep up fills it and the run is invalid, which is the point —
# it is never silently dropped.
readback_bytes_max = config.get("readbackBytesMax") or str(2 << 30)

env = gcp.cloudrunv2.JobTemplateTemplateContainerEnvArgs


def secret(name, secret_id):
    """An environment variable whose value is a secret, by reference."""
    return env(
        name=name,
        value_source=gcp.cloudrunv2.JobTemplateTemplateContainerEnvValueSourceArgs(
            secret_key_ref=gcp.cloudrunv2.JobTemplateTemplateContainerEnvValueSourceSecretKeyRefArgs(
                secret=secret_id, version="latest"
            )
        ),
    )


envs = [
    env(name="TUILE_STORE_BUCKET", value=store_bucket),
    # The half this job runs. The film half of the bench goes through the
    # film job (`docs/22-film-jobs.md`) and is keyed apart, because the two
    # halves measure different things and their figures never compare (§6).
    env(name="BENCH_HALF", value="viewer"),
    env(name="BENCH_READBACK_BYTES_MAX", value=readback_bytes_max),
    # The card's H.264 encoder is not bound on Linux yet (L10): the capture
    # goes through the software encoder, which the image builds with rav1e's
    # assembly.
    env(name="BENCH_ENCODER", value="software"),
    env(name="BENCH_WORK", value="/work"),
    env(name="RUST_LOG", value="info"),
]
# The credential a run's tile service takes, where it takes one: the corridor
# names the variable it is read from (§3.1), and that variable is filled from
# the platform's secret store, by reference. Neither the service nor the
# secret is named in this repository, and no value of either is ever printed.
tiles_token_var = config.get("tilesTokenVar")
tiles_token_secret = config.get("tilesTokenSecret")
if tiles_token_var and tiles_token_secret:
    envs.append(secret(tiles_token_var, tiles_token_secret))

if store_endpoint:
    envs += [
        env(name="TUILE_STORE_ENDPOINT", value=store_endpoint),
        secret("TUILE_STORE_ACCESS_KEY_ID", "tuile-bench-store-access-key-id"),
        secret("TUILE_STORE_SECRET_ACCESS_KEY", "tuile-bench-store-secret-access-key"),
    ]

# One job, one card. The run draws on the card and encodes on the CPU; the
# scenario, the corridor, the recorded session and the stored one all live in
# the task's memory-backed working directory, which is what the memory is for.
JOB = "tuile-bench-oneoff"
REGION = "europe-west1"

job = gcp.cloudrunv2.Job(
    JOB,
    name=JOB,
    location=REGION,
    deletion_protection=False,
    template=gcp.cloudrunv2.JobTemplateArgs(
        task_count=1,
        template=gcp.cloudrunv2.JobTemplateTemplateArgs(
            # A failed run is read, not retried blind: a retry would hide the
            # very thing the bench measures.
            max_retries=0,
            # Cloud Run's most for a task with a card. A scenario longer than
            # that is split, never run twice over.
            timeout="3600s",
            service_account=service_account,
            gpu_zonal_redundancy_disabled=True,
            node_selector=gcp.cloudrunv2.JobTemplateTemplateNodeSelectorArgs(
                accelerator="nvidia-l4"
            ),
            volumes=[
                gcp.cloudrunv2.JobTemplateTemplateVolumeArgs(
                    name="work",
                    empty_dir=gcp.cloudrunv2.JobTemplateTemplateVolumeEmptyDirArgs(
                        medium="MEMORY", size_limit="16Gi"
                    ),
                )
            ],
            containers=[
                gcp.cloudrunv2.JobTemplateTemplateContainerArgs(
                    image=image,
                    commands=["tuile-bench-job"],
                    envs=envs,
                    volume_mounts=[
                        gcp.cloudrunv2.JobTemplateTemplateContainerVolumeMountArgs(
                            name="work", mount_path="/work"
                        )
                    ],
                    resources=gcp.cloudrunv2.JobTemplateTemplateContainerResourcesArgs(
                        limits={"cpu": "8", "memory": "32Gi", "nvidia.com/gpu": "1"}
                    ),
                )
            ],
        ),
    ),
)
pulumi.export(JOB, job.id)
pulumi.export("region", REGION)
pulumi.export("store", store_bucket)
