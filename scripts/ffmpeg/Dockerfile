# Same toolchain as the Linux runners in build-ffmpeg.yml, for building the
# Linux and Windows sidecars locally. See scripts/ffmpeg/docker-build.sh.
FROM ubuntu:22.04

RUN apt-get update \
  && DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends \
    build-essential nasm pkg-config git ca-certificates \
    mingw-w64 meson ninja-build file autoconf automake libtool \
  && rm -rf /var/lib/apt/lists/*

WORKDIR /src
