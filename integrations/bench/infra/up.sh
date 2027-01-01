#!/usr/bin/env bash
# SPDX-License-Identifier: MIT OR Apache-2.0
# Copyright (c) lapoule.dev
#
# Declares the bench job (`__main__.py`) from the operator's environment:
#
#   TUILE_GCP_PROJECT, TUILE_BENCH_IMAGE, TUILE_BENCH_SERVICE_ACCOUNT,
#   TUILE_BENCH_STORE        the bench store: gs://<bucket>, or a bucket name
#   TUILE_BENCH_STORE_ENDPOINT   optional, for an S3-compatible store
#   TUILE_BENCH_READBACK_BYTES_MAX  optional, the machine's bound (§4)
#   TUILE_BENCH_TILES_TOKEN_VAR, TUILE_BENCH_TILES_SECRET
#       optional: the variable a corridor reads its tile service's credential
#       from, and the secret it is filled from — the name of a secret, never a
#       value. The service and the secret are named by the operator, not here.
#
# No key passes through here: where the store takes one, the job names
# Secret Manager secrets (see __main__.py), so neither this program's config
# nor its state holds one. No bucket, credential or policy is created here.
#
# The state is kept where PULUMI_BACKEND_URL says (default: a directory in
# the operator's home). It holds no secret value; PULUMI_CONFIG_PASSPHRASE is
# required all the same, and must not be empty.
#
#   integrations/bench/infra/up.sh            preview
#   integrations/bench/infra/up.sh --yes      apply
set -euo pipefail
cd "$(dirname "$0")"
: "${TUILE_GCP_PROJECT:?}" "${TUILE_BENCH_IMAGE:?}" "${TUILE_BENCH_SERVICE_ACCOUNT:?}"
: "${TUILE_BENCH_STORE:?}"
: "${PULUMI_CONFIG_PASSPHRASE:?a non-empty passphrase for the stack}"
export PULUMI_BACKEND_URL="${PULUMI_BACKEND_URL:-file://$HOME/.pulumi-tuile-bench}"
mkdir -p "${PULUMI_BACKEND_URL#file://}" 2>/dev/null || true
pulumi stack select --create bench >/dev/null
pulumi config set gcp:project "$TUILE_GCP_PROJECT"
pulumi config set image "$TUILE_BENCH_IMAGE"
pulumi config set serviceAccount "$TUILE_BENCH_SERVICE_ACCOUNT"
pulumi config set storeBucket "$TUILE_BENCH_STORE"
if [ -n "${TUILE_BENCH_STORE_ENDPOINT:-}" ]; then
    pulumi config set storeEndpoint "$TUILE_BENCH_STORE_ENDPOINT"
else
    pulumi config rm storeEndpoint 2>/dev/null || true
fi
if [ -n "${TUILE_BENCH_TILES_TOKEN_VAR:-}" ] && [ -n "${TUILE_BENCH_TILES_SECRET:-}" ]; then
    # Two names, never a value: Pulumi would rather encrypt anything that
    # reads like one, so both are stored as what they are.
    pulumi config set --plaintext tilesTokenVar "$TUILE_BENCH_TILES_TOKEN_VAR"
    pulumi config set --plaintext tilesTokenSecret "$TUILE_BENCH_TILES_SECRET"
else
    pulumi config rm tilesTokenVar 2>/dev/null || true
    pulumi config rm tilesTokenSecret 2>/dev/null || true
fi
if [ -n "${TUILE_BENCH_READBACK_BYTES_MAX:-}" ]; then
    pulumi config set readbackBytesMax "$TUILE_BENCH_READBACK_BYTES_MAX"
fi
if [ "${1:-}" = "--yes" ]; then
    pulumi up --yes --skip-preview
else
    pulumi preview
fi
