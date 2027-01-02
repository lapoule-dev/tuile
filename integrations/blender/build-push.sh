#!/usr/bin/env bash
# SPDX-License-Identifier: MIT OR Apache-2.0
# Copyright (c) lapoule.dev
#
# Builds the film image (integrations/film/Dockerfile) on a buildx builder and
# pushes it to Artifact Registry, where Cloud Run pulls it.
#
#   ./integrations/blender/build-push.sh film
#
# The Blender images this script also built moved to tuile-openusd with their
# Dockerfiles.
#
# # Configuration
#
# Nothing about the deployment is baked in; it all comes from the environment.
#
#   TUILE_BUILDER        buildx builder to build on                  (always)
#   TUILE_REGISTRY       home registry, passed as build arg REGISTRY (always)
#   TUILE_GCP_PROJECT    Google Cloud project
#   TUILE_GCP_REGION     Artifact Registry region, default europe-west1
#   TUILE_GCP_REPO       Artifact Registry repository, default tuile
#   TUILE_FILM_TAG       image tag, default the short commit
#
# The shared compilation cache, all optional (integrations/docker/sccache-env.sh);
# with no bucket or no key the images compile as they always did:
#
#   TUILE_SCCACHE_BUCKET    S3 bucket of the sccache cache
#   TUILE_SCCACHE_REGION    its region
#   TUILE_SCCACHE_ENDPOINT  an S3-compatible endpoint, if not AWS
#   TUILE_SCCACHE_KEY_ID    access key id     } handed to the build as BuildKit
#   TUILE_SCCACHE_SECRET    secret access key } secrets, never as build args
#
set -euo pipefail

# Fails with the variable's name and what it is for when it is unset.
need() {
    if [ -z "${!1:-}" ]; then
        echo "error: $1 is not set — $2" >&2
        exit 2
    fi
}

AWS_REGION_NAME="${TUILE_AWS_REGION:-us-west-1}"
GCP_REGION="${TUILE_GCP_REGION:-europe-west1}"
GCP_REPO="${TUILE_GCP_REPO:-tuile}"
GAR_HOST="${GCP_REGION}-docker.pkg.dev"

# Which image, how it is built, and where it is expected.
#
# The tag travels with the name: a worker pulling `globe` must get the same bits
# the builder just made. `shared-usd` carries a date tag because it is rebuilt
# rarely and its contents change meaningfully when it is : le nom porte la
# version de Blender puis celle de l'USD contre lequel il est lié — 5.2-2603,
# c'est Blender 5.2.2 sur OpenUSD 26.03.
case "${1:-}" in
    film)
        # The wgpu film, not Blender: it lives here because this is where the
        # farm's images are built and pushed. Its build jobs are its own
        # argument (FILM_BUILD_JOBS, through TUILE_EXTRA_BUILD_ARGS).
        DOCKERFILE=integrations/film/Dockerfile
        IMAGE=film
        TAG="${TUILE_FILM_TAG:-$(git rev-parse --short HEAD)}"
        CONTEXT=.
        # Run on Cloud Run only: Artifact Registry, nowhere else.
        DESTS=(gar)
        ;;
    *)
        echo "usage: $0 {film} [--gcp] [--runpod] [--registry]" >&2
        exit 2
        ;;
esac
shift

need TUILE_BUILDER "the buildx builder to build on"
need TUILE_REGISTRY "the home registry the base images are pulled from"
BUILDER="$TUILE_BUILDER"
REGISTRY="$TUILE_REGISTRY"
# The ECR repository name; the registry and Artifact Registry use the bare
# image name under their own namespace.
REPO="${TUILE_REPO_PREFIX:+${TUILE_REPO_PREFIX}/}${IMAGE}"

WITH_RUNPOD=0
for arg in "$@"; do
    case "$arg" in
        --gcp)    DESTS+=(gar) ;;
        --registry) DESTS+=(registry) ;;
        --runpod) DESTS+=(ecr); WITH_RUNPOD=1 ;;
        *) echo "argument inconnu: $arg" >&2; exit 2 ;;
    esac
done

# A destination named twice must be logged into once and pushed to once.
seen=()
for dest in "${DESTS[@]}"; do
    case " ${seen[*]-} " in *" $dest "*) ;; *) seen+=("$dest") ;; esac
done
DESTS=("${seen[@]}")
if [ "$WITH_RUNPOD" = 1 ]; then
    need TUILE_RUNPOD_CRED "the name of the RunPod registry credential to refresh"
fi

cd "$(dirname "$0")/../.."

TAGS=()
IMAGES=()
for dest in "${DESTS[@]}"; do
    case "$dest" in
        ecr)
            need TUILE_AWS_PROFILE "the AWS CLI profile used to push to ECR"
            need TUILE_ECR_ACCOUNT "the AWS account id owning the ECR repositories"
            AWS_PROFILE_NAME="$TUILE_AWS_PROFILE"
            ECR_HOST="${TUILE_ECR_ACCOUNT}.dkr.ecr.${AWS_REGION_NAME}.amazonaws.com"
            # The repository must exist before a push names it; creating it
            # here keeps a new region one command away instead of a console
            # visit.
            if ! aws ecr describe-repositories --profile "$AWS_PROFILE_NAME" \
                    --region "$AWS_REGION_NAME" --repository-names "$REPO" \
                    > /dev/null 2>&1; then
                echo "== création du dépôt ECR $REPO"
                aws ecr create-repository --profile "$AWS_PROFILE_NAME" \
                    --region "$AWS_REGION_NAME" --repository-name "$REPO" \
                    --image-tag-mutability MUTABLE > /dev/null
            fi
            # buildx forwards the client's credentials to the builder for the
            # push, so the login happens here even though nothing is built here.
            echo "== login ECR ($AWS_REGION_NAME)"
            aws ecr get-login-password --profile "$AWS_PROFILE_NAME" \
                --region "$AWS_REGION_NAME" \
                | docker login --username AWS --password-stdin "$ECR_HOST" \
                > /dev/null
            IMAGES+=("${ECR_HOST}/${REPO}:${TAG}")
            ;;
        gar)
            need TUILE_GCP_PROJECT "the Google Cloud project hosting Artifact Registry"
            # Artifact Registry nests images under a *repository*, so any
            # namespace prefix is dropped: the repository is the namespace, and
            # it is created by whoever provisions the cloud project, not here.
            # The job definition that pulls the image must name the very path
            # built below, so a change to either must be a change to both.
            #
            # gcloud's python is picked up from the environment, and a terminal
            # opened before ~/.zshrc was fixed still exports a version Homebrew
            # removed. Pinning it here makes the script independent of which
            # shell started it.
            #
            # An inherited value is honoured only if it EXISTS. `:-` alone was
            # not enough: a shell exporting a removed interpreter is precisely
            # the case this guard is for, and `:-` keeps a set-but-dead value.
            # gcloud then dies on `exec: cannot execute`, in a sentence that
            # says nothing about python and nothing about authentication.
            [ -x "${CLOUDSDK_PYTHON:-}" ] \
                || CLOUDSDK_PYTHON=/opt/homebrew/bin/python3.13
            [ -x "$CLOUDSDK_PYTHON" ] || CLOUDSDK_PYTHON=$(command -v python3)
            export CLOUDSDK_PYTHON
            echo "== login Artifact Registry ($GCP_REGION)"
            gcloud auth print-access-token \
                | docker login --username oauth2accesstoken \
                    --password-stdin "$GAR_HOST" > /dev/null
            IMAGES+=("${GAR_HOST}/${TUILE_GCP_PROJECT}/${GCP_REPO}/${IMAGE}:${TAG}")
            ;;
        registry)
            IMAGES+=("${REGISTRY}/${IMAGE}:${TAG}")
            ;;
    esac
done

for image in "${IMAGES[@]}"; do TAGS+=(-t "$image"); done

echo "== build sur $BUILDER"
printf '   → %s\n' "${IMAGES[@]}"
t0=$(date +%s)
BUILD_ARGS=(--build-arg "REGISTRY=${REGISTRY}")
# Extra `--build-arg` pairs, because the job counts belong to the machine and
# not to the recipe.
#
# `BUILD_JOBS` and `USD_BUILD_JOBS` default to what fits the reference k8s builder —
# 8 cores for 12 GiB, where four parallel compilers already reached the ceiling.
# On a 32-core builder those defaults leave 28 cores idle, so `build-on-gcp.sh`
# raises them here. Space-separated `name=value`, forwarded verbatim.
for pair in ${TUILE_EXTRA_BUILD_ARGS:-}; do
    BUILD_ARGS+=(--build-arg "$pair")
    echo "   build-arg: $pair"
done
# The compilation cache: its bucket as build args, its key as secrets read by
# buildx from this environment (the value never appears on a command line).
if [ -n "${TUILE_SCCACHE_BUCKET:-}" ] && [ -n "${TUILE_SCCACHE_KEY_ID:-}" ] \
    && [ -n "${TUILE_SCCACHE_SECRET:-}" ]; then
    BUILD_ARGS+=(--build-arg "SCCACHE_BUCKET=${TUILE_SCCACHE_BUCKET}"
        --secret "id=sccache_key_id,env=TUILE_SCCACHE_KEY_ID"
        --secret "id=sccache_secret,env=TUILE_SCCACHE_SECRET")
    [ -n "${TUILE_SCCACHE_REGION:-}" ] && BUILD_ARGS+=(--build-arg "SCCACHE_REGION=${TUILE_SCCACHE_REGION}")
    [ -n "${TUILE_SCCACHE_ENDPOINT:-}" ] && BUILD_ARGS+=(--build-arg "SCCACHE_ENDPOINT=${TUILE_SCCACHE_ENDPOINT}")
    echo "   sccache: s3://${TUILE_SCCACHE_BUCKET}"
else
    echo "   sccache: off (TUILE_SCCACHE_BUCKET / _KEY_ID / _SECRET not all set)"
fi
docker buildx build --builder "$BUILDER" --platform linux/amd64 \
    -f "$DOCKERFILE" "${TAGS[@]}" "${BUILD_ARGS[@]}" \
    --push "$CONTEXT"
echo "== poussée en $(($(date +%s) - t0))s"

if [ "$WITH_RUNPOD" = 1 ]; then
    RUNPOD_CRED_NAME="$TUILE_RUNPOD_CRED"
    # RUNPOD_API_KEY lives in tuile/.env, gitignored. The password is an ECR
    # token: it is written to the API and never echoed here.
    set -a; . ./.env; set +a
    : "${RUNPOD_API_KEY:?RUNPOD_API_KEY absent de .env}"
    token=$(aws ecr get-login-password --profile "$AWS_PROFILE_NAME" \
                --region "$AWS_REGION_NAME")
    api="https://rest.runpod.io/v1"
    ua="tuile-build-push/1.0"
    # Replace rather than update: a credential is a password, and a stale one
    # fails the pull with an unauthorised that reads like a missing image.
    old=$(curl -fsS -H "Authorization: Bearer $RUNPOD_API_KEY" \
              -H "User-Agent: $ua" "$api/containerregistryauth" \
          | python3 -c "import json,sys
data = json.load(sys.stdin)
rows = data if isinstance(data, list) else data.get('containerRegistryAuths', [])
print(next((r['id'] for r in rows if r.get('name') == '$RUNPOD_CRED_NAME'), ''))")
    if [ -n "$old" ]; then
        curl -fsS -X DELETE -H "Authorization: Bearer $RUNPOD_API_KEY" \
            -H "User-Agent: $ua" "$api/containerregistryauth/$old" > /dev/null
    fi
    python3 - "$RUNPOD_API_KEY" "$RUNPOD_CRED_NAME" "$token" <<'PY' > /dev/null
import json, sys, urllib.request
key, name, token = sys.argv[1], sys.argv[2], sys.argv[3]
body = json.dumps({"name": name, "username": "AWS", "password": token}).encode()
req = urllib.request.Request(
    "https://rest.runpod.io/v1/containerregistryauth", data=body,
    headers={"Authorization": f"Bearer {key}", "Content-Type": "application/json",
             "User-Agent": "tuile-build-push/1.0"}, method="POST")
urllib.request.urlopen(req).read()
PY
    echo "== credential RunPod '$RUNPOD_CRED_NAME' rafraîchi (valable 12 h)"
    echo "   lancer avec: --image ${ECR_HOST}/${REPO}:${TAG} --registry-name $RUNPOD_CRED_NAME"
fi
