# SPDX-License-Identifier: MIT OR Apache-2.0
# Copyright (c) lapoule.dev
#
# The flight bench for a Linux x86-64 machine with an NVIDIA card: the
# interactive viewer, headless, on Vulkan, flying a scenario over a frozen
# corridor it serves to itself (`docs/23-flight-bench.md`).
#
# Two binaries, and a job runs the first: `tuile-bench-job` stages the
# scenario and the corridor from the bench store, runs `tuile-bench-run` and
# stores the `session.mcap` it made. Nothing else is in the image: no
# credential of the sources, no corridor, no scenario — a corridor is frozen
# at bake time and comes down at run time.
#
#   docker build -f integrations/bench/Dockerfile \
#     --build-arg TUILE_COMMIT=<40 hex> --build-arg TUILE_ENGINE_VERSION=v<version>-<12 hex> \
#     -t tuile-bench .
#
# The run's video is H.264 from the card's own encoder (NVENC, over CUDA:
# the `nvenc` feature), which every machine that reads a recording decodes in
# hardware. rav1e's assembly (`asm`) is for `BENCH_ENCODER=software`. The
# render is Vulkan on the card.

ARG CUDA=12.4.1
ARG UBUNTU=22.04
ARG NVIDIA_DRIVER=550

FROM nvidia/cuda:${CUDA}-devel-ubuntu${UBUNTU} AS build
ARG NVIDIA_DRIVER
# libnvidia-encode and libnvcuvid come with the driver, not with CUDA, and
# the bindings link both by their unversioned names: see
# integrations/film/Dockerfile.
RUN apt-get update && apt-get install -y --no-install-recommends \
        build-essential ca-certificates cmake curl nasm pkg-config \
        libnvidia-encode-${NVIDIA_DRIVER} libnvidia-decode-${NVIDIA_DRIVER} \
    && rm -rf /var/lib/apt/lists/* \
    && cd /usr/lib/x86_64-linux-gnu \
    && for lib in libnvidia-encode libnvcuvid; do \
        test -e $lib.so.1 && ln -sf $lib.so.1 $lib.so || exit 1; \
    done
# The Vulkan loader, at the version of the API the card's driver offers, built
# from Khronos's sources with no window system: nothing here has a display.
# Why this and not the system's loader: see integrations/film/Dockerfile.
ARG VULKAN=1.4.312
RUN mkdir -p /tmp/vk && cd /tmp/vk \
    && curl -sSfL https://github.com/KhronosGroup/Vulkan-Headers/archive/refs/tags/v${VULKAN}.tar.gz | tar xz \
    && curl -sSfL https://github.com/KhronosGroup/Vulkan-Loader/archive/refs/tags/v${VULKAN}.tar.gz | tar xz \
    && cmake -S Vulkan-Headers-${VULKAN} -B headers -DCMAKE_INSTALL_PREFIX=/opt/vulkan \
    && cmake --install headers \
    && cmake -S Vulkan-Loader-${VULKAN} -B loader -DCMAKE_BUILD_TYPE=Release \
        -DCMAKE_INSTALL_PREFIX=/opt/vulkan -DVULKAN_HEADERS_INSTALL_DIR=/opt/vulkan \
        -DBUILD_WSI_XCB_SUPPORT=OFF -DBUILD_WSI_XLIB_SUPPORT=OFF \
        -DBUILD_WSI_WAYLAND_SUPPORT=OFF -DBUILD_WSI_DIRECTFB_SUPPORT=OFF -DBUILD_TESTS=OFF \
    && cmake --build loader -j 4 && cmake --install loader \
    && ls -l /opt/vulkan/lib/libvulkan.so.1 \
    && rm -rf /tmp/vk
RUN curl -sSf https://sh.rustup.rs | sh -s -- -y --profile minimal
ENV PATH=/root/.cargo/bin:$PATH CUDA_PATH=/usr/local/cuda
WORKDIR /src
COPY . .
# How many compilers at once: the builder's memory decides, not the recipe.
ARG BENCH_BUILD_JOBS=8
RUN cargo build --release --locked -j ${BENCH_BUILD_JOBS} \
        -p tuile-bench-run --features asm,nvenc --bin tuile-bench-run \
    && cargo build --release --locked -j ${BENCH_BUILD_JOBS} \
        -p tuile-farm --bin tuile-bench-job \
    && cp target/release/tuile-bench-run target/release/tuile-bench-job /usr/local/bin/ \
    && ldd /usr/local/bin/tuile-bench-run \
    && ldd /usr/local/bin/tuile-bench-run | grep -q libnvidia-encode

FROM nvidia/cuda:${CUDA}-runtime-ubuntu${UBUNTU}
RUN apt-get update && apt-get install -y --no-install-recommends \
        ca-certificates libegl1 libgbm1 \
    && rm -rf /var/lib/apt/lists/*
COPY --from=build /usr/local/bin/tuile-bench-run /usr/local/bin/tuile-bench-job /usr/local/bin/
# The loader built above, in place of the system's.
COPY --from=build /opt/vulkan/lib/libvulkan.so* /usr/lib/x86_64-linux-gnu/
# The card's Vulkan driver comes from the host with no manifest of its own;
# this names the EGL ICD, the one that starts with no display (measured on a
# Cloud Run L4: see integrations/film/Dockerfile).
RUN mkdir -p /etc/vulkan/icd.d \
    && printf '%s\n' '{"file_format_version": "1.0.0", "ICD": {"library_path": "libEGL_nvidia.so.0", "api_version": "1.3.0"}}' \
        > /etc/vulkan/icd.d/nvidia_icd.json
# The engine the image holds, as §3.2 writes it: the job states it to the
# runner, and a run is keyed by it. A run of a tree with uncommitted changes
# is refused, so these are the build's arguments and never a default.
ARG TUILE_COMMIT
ARG TUILE_ENGINE_VERSION
ENV BENCH_COMMIT=${TUILE_COMMIT} BENCH_ENGINE_VERSION=${TUILE_ENGINE_VERSION}
ENV NVIDIA_DRIVER_CAPABILITIES=all WGPU_BACKEND=vulkan BENCH_WORK=/work
VOLUME /work
ENTRYPOINT ["tuile-bench-job"]
