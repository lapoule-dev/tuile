#!/usr/bin/env bash
# SPDX-License-Identifier: MIT OR Apache-2.0
# Copyright (c) lapoule.dev
#
# Run ONCE, by an owner of the cloud project, to give
# .github/workflows/bench.yml an identity without a key. It needs the rights
# to create an identity pool and to set IAM policies, and `gh` rights on the
# repository.
#
#   BENCH_PROJECT=… BENCH_BUCKET=… BENCH_BOOT_IMAGE=<any bench image> \
#     scripts/bench-ci-identity.sh
#
# What it grants, and to whom:
#   the workflow on main     push images to one repository, update and start
#                            one job, read the bench bucket
#   the job (its own card)   read and write the bench bucket, nothing else
#
# A step that already exists stops the script: remove it and run again.
set -euo pipefail

project=${BENCH_PROJECT:?}
bucket=${BENCH_BUCKET:?}
boot_image=${BENCH_BOOT_IMAGE:?}
region=${BENCH_REGION:-europe-west1}
repository=${BENCH_REPOSITORY:-lapoule-dev/tuile}
pool=github-tuile
job=tuile-bench-ci
images=tuile-bench
ci=tuile-bench-ci@$project.iam.gserviceaccount.com
runner=tuile-bench-runner@$project.iam.gserviceaccount.com
number=$(gcloud projects describe "$project" --format='value(projectNumber)')

gcloud services enable iamcredentials.googleapis.com sts.googleapis.com \
    run.googleapis.com artifactregistry.googleapis.com --project "$project"

# A pool of its own: no grant made to another repository's pool reaches it.
gcloud iam workload-identity-pools create "$pool" \
    --location global --project "$project"
gcloud iam workload-identity-pools providers create-oidc bench \
    --location global --project "$project" --workload-identity-pool "$pool" \
    --issuer-uri https://token.actions.githubusercontent.com \
    --attribute-mapping 'google.subject=assertion.sub,attribute.repository=assertion.repository' \
    --attribute-condition "assertion.repository == '$repository' && assertion.ref == 'refs/heads/main' && assertion.workflow_ref == '$repository/.github/workflows/bench.yml@refs/heads/main'"

gcloud iam service-accounts create tuile-bench-ci --project "$project" \
    --display-name "Flight bench: launched by CI"
gcloud iam service-accounts create tuile-bench-runner --project "$project" \
    --display-name "Flight bench: the job"

gcloud iam service-accounts add-iam-policy-binding "$ci" --project "$project" \
    --role roles/iam.workloadIdentityUser \
    --member "principalSet://iam.googleapis.com/projects/$number/locations/global/workloadIdentityPools/$pool/attribute.repository/$repository"

# The images of CI, apart from every other image of the project; old ones go.
gcloud artifacts repositories create "$images" --project "$project" \
    --location "$region" --repository-format docker
policy=$(mktemp)
trap 'rm -f "$policy"' EXIT
cat > "$policy" <<'JSON'
[
  {"name": "keep-recent", "action": {"type": "Keep"}, "mostRecentVersions": {"keepCount": 10}},
  {"name": "delete-old", "action": {"type": "Delete"}, "condition": {"olderThan": "7d"}}
]
JSON
gcloud artifacts repositories set-cleanup-policies "$images" --project "$project" \
    --location "$region" --policy "$policy" --no-dry-run
gcloud artifacts repositories add-iam-policy-binding "$images" --project "$project" \
    --location "$region" --role roles/artifactregistry.writer --member "serviceAccount:$ci"

gcloud storage buckets add-iam-policy-binding "gs://$bucket" \
    --role roles/storage.objectUser --member "serviceAccount:$runner"
gcloud storage buckets add-iam-policy-binding "gs://$bucket" \
    --role roles/storage.objectViewer --member "serviceAccount:$ci"

# One card, no retry (a retry is a second bill), half an hour at most.
gcloud run jobs create "$job" --project "$project" --region "$region" \
    --image "$boot_image" --service-account "$runner" \
    --gpu 1 --gpu-type nvidia-l4 --no-gpu-zonal-redundancy \
    --cpu 8 --memory 32Gi --max-retries 0 --task-timeout 1800 \
    --add-volume name=work,type=in-memory,size-limit=16Gi \
    --add-volume-mount volume=work,mount-path=/work \
    --set-env-vars "BENCH_ENCODER=software,RUST_LOG=info,BENCH_READBACK_BYTES_MAX=2147483648,BENCH_WORK=/work,BENCH_HALF=viewer,TUILE_STORE_BUCKET=gs://$bucket"

gcloud run jobs add-iam-policy-binding "$job" --project "$project" --region "$region" \
    --role roles/run.developer --member "serviceAccount:$ci"
gcloud iam service-accounts add-iam-policy-binding "$runner" --project "$project" \
    --role roles/iam.serviceAccountUser --member "serviceAccount:$ci"
# Reading the operation an update or a launch returns.
gcloud projects add-iam-policy-binding "$project" --condition None \
    --role roles/run.viewer --member "serviceAccount:$ci"

set_variable() { gh variable set "$1" --repo "$repository" --body "$2"; }
set_variable BENCH_GCP_PROJECT "$project"
set_variable BENCH_GCP_REGION "$region"
set_variable BENCH_JOB "$job"
set_variable BENCH_STORE "gs://$bucket"
set_variable BENCH_IMAGE_REPO "$region-docker.pkg.dev/$project/$images"
set_variable BENCH_WIF_PROVIDER "projects/$number/locations/global/workloadIdentityPools/$pool/providers/bench"
set_variable BENCH_CI_SERVICE_ACCOUNT "$ci"
