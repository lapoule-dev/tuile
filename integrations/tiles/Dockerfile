# SPDX-License-Identifier: MIT OR Apache-2.0
# Copyright (c) lapoule.dev
#
# The tile store's HTTP surface (`crates/tuile-tile-api`): one binary that
# reads PMTiles archives out of an S3-compatible store and answers with
# tiles. No card, no display, no GPU runtime — it draws nothing.
#
#   docker build -f integrations/tiles/Dockerfile -t tuile-tile-api .
#
# Nothing of the store is in the image: the endpoint, the bucket and a
# read-only key come from the environment where it runs, and the address it
# listens on from the command line. It writes nothing and keeps nothing it
# cannot lose, so its container needs no volume and no writable path.

ARG DEBIAN=bookworm
# The compiler the workspace says it builds with (`rust-version`).
ARG RUST=1.97

FROM rust:${RUST}-slim-${DEBIAN} AS build
RUN apt-get update && apt-get install -y --no-install-recommends \
        ca-certificates pkg-config \
    && rm -rf /var/lib/apt/lists/*
WORKDIR /src
COPY . .
# How many compilers at once: the builder's memory decides, not the recipe.
ARG TILES_BUILD_JOBS=8
RUN cargo build --release --locked -j ${TILES_BUILD_JOBS} -p tuile-tile-api \
    && cp target/release/tuile-tile-api /usr/local/bin/ \
    && ldd /usr/local/bin/tuile-tile-api

FROM debian:${DEBIAN}-slim
# The bucket is reached over TLS, and nothing else is needed.
RUN apt-get update && apt-get install -y --no-install-recommends \
        ca-certificates \
    && rm -rf /var/lib/apt/lists/*
COPY --from=build /usr/local/bin/tuile-tile-api /usr/local/bin/
# It serves, so it does not run as root.
RUN useradd --system --no-create-home --uid 10001 tiles
USER 10001
EXPOSE 8091
ENTRYPOINT ["tuile-tile-api"]
CMD ["--addr", "0.0.0.0:8091"]
