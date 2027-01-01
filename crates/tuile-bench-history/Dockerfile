# SPDX-License-Identifier: MIT OR Apache-2.0
# Copyright (c) lapoule.dev
#
# The flight bench's history server and the page it serves
# (`docs/23-flight-bench.md` §2, §8.1).
#
# It reads an object store and that is all: no card, no display, no volume, no
# state of its own. So none of the job image's apparatus is here — no CUDA, no
# Vulkan loader, no encoder. Two binaries' worth of build and a slim runtime.
#
#   docker build -f crates/tuile-bench-history/Dockerfile -t tuile-bench-history .
#
# The build context is the repository root, because it builds the workspace.
# This file sits beside its crate rather than under `integrations/`, so that a
# rearrangement of the deployment's own files leaves it where it belongs.
#
# Nothing secret is given to a build: no key, no token, no store credential,
# no hostname. Everything the server needs is in its environment at run time,
# and the names are in the binary's own documentation.

ARG RUST=1-slim-bookworm
ARG DEBIAN=bookworm-slim

FROM rust:${RUST} AS build
RUN apt-get update && apt-get install -y --no-install-recommends \
        pkg-config libssl-dev ca-certificates \
    && rm -rf /var/lib/apt/lists/*
WORKDIR /src
COPY . .
# How many compilers at once: the builder's memory decides, not the recipe.
ARG BUILD_JOBS=8
# The page first: `wasm-bindgen` at exactly the version in `Cargo.lock`, which
# it refuses to work without, then the crate as a cdylib for wasm32 and its
# bindings. `build.sh` is the same recipe a workstation runs.
RUN rustup target add wasm32-unknown-unknown \
    && version=$(awk '/^name = "wasm-bindgen"$/ { getline; gsub(/version = |"/, ""); print; exit }' Cargo.lock) \
    && cargo install wasm-bindgen-cli --version "$version" --locked \
    && CARGO_BUILD_JOBS=${BUILD_JOBS} crates/tuile-bench-page/build.sh
RUN cargo build --release --locked -j ${BUILD_JOBS} \
        -p tuile-bench-history --bin tuile-bench-history \
    && cp target/release/tuile-bench-history /usr/local/bin/

FROM debian:${DEBIAN}
RUN apt-get update && apt-get install -y --no-install-recommends \
        ca-certificates \
    && rm -rf /var/lib/apt/lists/*
COPY --from=build /usr/local/bin/tuile-bench-history /usr/local/bin/
COPY --from=build /src/crates/tuile-bench-page/dist/ /srv/page/
# Read-only, as a server that writes nothing should be. The page's files and
# the binary are all it opens.
RUN useradd --system --uid 10001 --no-create-home history
USER 10001
# The page's files, and the port the platform routes to. Both are read from the
# environment so a deployment can move them without a new image; these are the
# defaults the image ships with.
ENV BENCH_PAGE_DIR=/srv/page \
    BENCH_LISTEN=0.0.0.0:8080 \
    RUST_LOG=info
EXPOSE 8080
# Everything else — the store's endpoint, its bucket, and a **read-only**
# credential on it — comes from the environment at deploy time and is named
# nowhere in this repository (§8.1):
#   BENCH_STORE_ENDPOINT, BENCH_STORE_BUCKET, BENCH_STORE_REGION
#   BENCH_STORE_ACCESS_KEY_ID, BENCH_STORE_SECRET_ACCESS_KEY
# The server refuses to start without them rather than answer an empty listing
# because one was misspelt.
ENTRYPOINT ["tuile-bench-history"]
