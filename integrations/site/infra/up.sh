#!/usr/bin/env bash
# SPDX-License-Identifier: MIT OR Apache-2.0
# Copyright (c) lapoule.dev
#
# Declares the project's names (`__main__.py`) from the operator's environment:
#
#   TUILE_SITE_ZONE        the domain, e.g. example.io
#   TUILE_SITE_ACCOUNT     the account that holds it
#   TUILE_BENCH_ORIGIN     optional: the address bench.<zone> points at. Until
#                          the history server is deployed there is nothing to
#                          point at, and the name is not declared at all.
#   TUILE_BENCH_VIEWERS    optional: who may read the bench, comma separated.
#                          Absent, the access policy allows nobody.
#   CLOUDFLARE_API_TOKEN   read by the provider, never written to config or
#                          state. See README.md for the permissions it needs.
#
# No domain, zone or credential is created here. The zone is looked up, so a
# registration that has not landed yet fails the run rather than inventing one.
#
# The state is kept where PULUMI_BACKEND_URL says (default: a directory in
# the operator's home). It holds no secret value; PULUMI_CONFIG_PASSPHRASE is
# required all the same, and must not be empty.
#
#   integrations/site/infra/up.sh            preview
#   integrations/site/infra/up.sh --yes      apply
set -euo pipefail
cd "$(dirname "$0")"
: "${TUILE_SITE_ZONE:?the domain}" "${TUILE_SITE_ACCOUNT:?the account that holds it}"
: "${CLOUDFLARE_API_TOKEN:?a token with the permissions in README.md}"
: "${PULUMI_CONFIG_PASSPHRASE:?a non-empty passphrase for the stack}"
export PULUMI_BACKEND_URL="${PULUMI_BACKEND_URL:-file://$HOME/.pulumi-tuile-site}"
mkdir -p "${PULUMI_BACKEND_URL#file://}" 2>/dev/null || true
pulumi stack select --create site >/dev/null
pulumi config set zone "$TUILE_SITE_ZONE"
pulumi config set accountId "$TUILE_SITE_ACCOUNT"
if [ -n "${TUILE_BENCH_ORIGIN:-}" ]; then
  pulumi config set benchOrigin "$TUILE_BENCH_ORIGIN"
else
  pulumi config rm benchOrigin 2>/dev/null || true
fi
if [ -n "${TUILE_BENCH_VIEWERS:-}" ]; then
  pulumi config set benchViewers "$TUILE_BENCH_VIEWERS"
else
  pulumi config rm benchViewers 2>/dev/null || true
fi

if [ "${1:-}" = "--yes" ]; then
  pulumi up --yes
else
  pulumi preview
fi
