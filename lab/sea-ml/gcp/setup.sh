#!/usr/bin/env bash
# SPDX-License-Identifier: MIT OR Apache-2.0
# Copyright (c) lapoule.dev
#
# The lab's own GCP project: isolated from any production project, with a budget that alerts at
# ALERT and a kill switch that detaches billing at CAP (a budget alone only alerts). Amounts are in the
# billing account's CURRENCY (EUR here: 45 / 135 EUR, about 50 / 150 USD).
# Idempotent: every step checks before it creates. Usage:
#   PROJECT=stl-sea-ml BILLING=<id> ORG=<id> REGION=europe-west4 bash gcp/setup.sh <step>
# Steps: project, apis, bucket, budget, killswitch, all.
set -euo pipefail

: "${PROJECT:?}" "${BILLING:?}" "${REGION:=europe-west4}" "${CURRENCY:=EUR}" "${ALERT:=45}" "${CAP:=135}"
BUCKET="${BUCKET:-${PROJECT}-data}"
TOPIC=budget-cap
HERE="$(cd "$(dirname "$0")" && pwd)"

step_project() {
  if ! gcloud projects describe "$PROJECT" >/dev/null 2>&1; then
    gcloud projects create "$PROJECT" --name="sea-ml lab" ${ORG:+--organization="$ORG"} --labels=purpose=sea-ml-lab
  fi
  gcloud billing projects link "$PROJECT" --billing-account="$BILLING"
}

step_apis() {
  gcloud services enable --project "$PROJECT" \
    compute.googleapis.com batch.googleapis.com cloudbuild.googleapis.com artifactregistry.googleapis.com \
    storage.googleapis.com logging.googleapis.com pubsub.googleapis.com billingbudgets.googleapis.com \
    cloudbilling.googleapis.com cloudfunctions.googleapis.com run.googleapis.com eventarc.googleapis.com
}

step_bucket() {
  if ! gcloud storage buckets describe "gs://$BUCKET" >/dev/null 2>&1; then
    gcloud storage buckets create "gs://$BUCKET" --project "$PROJECT" --location "$REGION" \
      --uniform-bucket-level-access --public-access-prevention
  fi
  if ! gcloud artifacts repositories describe seaml --project "$PROJECT" --location "$REGION" >/dev/null 2>&1; then
    gcloud artifacts repositories create seaml --project "$PROJECT" --location "$REGION" --repository-format=docker
  fi
}

step_budget() {
  gcloud pubsub topics describe "$TOPIC" --project "$PROJECT" >/dev/null 2>&1 \
    || gcloud pubsub topics create "$TOPIC" --project "$PROJECT"
  local n
  n=$(gcloud billing budgets list --billing-project="$PROJECT" --billing-account="$BILLING" --format="value(displayName)" | grep -cx "sea-ml-lab" || true)
  if [ "$n" = 0 ]; then
    gcloud billing budgets create --billing-project="$PROJECT" --billing-account="$BILLING" --display-name="sea-ml-lab" \
      --budget-amount="${CAP}${CURRENCY}" --filter-projects="projects/$PROJECT" \
      --threshold-rule=percent=$(python3 -c "print(round($ALERT/$CAP, 3))") \
      --threshold-rule=percent=0.8 --threshold-rule=percent=1.0 \
      --notifications-rule-pubsub-topic="projects/$PROJECT/topics/$TOPIC"
  fi
}

step_killswitch() {
  # The function detaches billing from $PROJECT once the cost reported by the budget reaches CAP.
  local sa="budget-cap@$PROJECT.iam.gserviceaccount.com"
  gcloud iam service-accounts describe "$sa" --project "$PROJECT" >/dev/null 2>&1 \
    || gcloud iam service-accounts create budget-cap --project "$PROJECT" --display-name="detaches billing at the cap"
  gcloud projects add-iam-policy-binding "$PROJECT" --member="serviceAccount:$sa" \
    --role=roles/billing.projectManager --condition=None >/dev/null
  gcloud functions deploy budget-cap --gen2 --project "$PROJECT" --region "$REGION" --runtime python312 \
    --source "$HERE/killswitch" --entry-point stop_billing --trigger-topic "$TOPIC" \
    --service-account "$sa" --trigger-service-account "$sa" \
    --set-env-vars "PROJECT=$PROJECT,CAP=$CAP" --max-instances 1 --memory 256Mi
  # The trigger calls the function as $sa: without run.invoker the budget messages are refused and the cap
  # never acts (found by the below-cap test, 2026-12-20).
  gcloud run services add-iam-policy-binding budget-cap --project "$PROJECT" --region "$REGION" \
    --member="serviceAccount:$sa" --role=roles/run.invoker >/dev/null
}

case "${1:-all}" in
  project) step_project ;; apis) step_apis ;; bucket) step_bucket ;; budget) step_budget ;;
  killswitch) step_killswitch ;;
  all) step_project; step_apis; step_bucket; step_budget; step_killswitch ;;
  *) echo "unknown step $1" >&2; exit 2 ;;
esac
