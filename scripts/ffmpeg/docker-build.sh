#!/usr/bin/env bash
# Build the Linux or Windows sidecars in Docker, with the toolchain CI uses.
# Works from Windows (Git Bash), macOS and Linux.
#
# Usage: scripts/ffmpeg/docker-build.sh [--target <triple>] [--out-dir DIR]
#   --target defaults to x86_64-pc-windows-msvc
#   --out-dir defaults to src-tauri/binaries

set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
TARGET="x86_64-pc-windows-msvc"
OUT_DIR="$ROOT/src-tauri/binaries"

while [[ $# -gt 0 ]]; do
  case "$1" in
    --target) TARGET="${2:?}"; shift 2 ;;
    --out-dir) OUT_DIR="${2:?}"; shift 2 ;;
    *) echo "Unknown arg: $1" >&2; exit 1 ;;
  esac
done

case "$TARGET" in
  x86_64-pc-windows-msvc|x86_64-unknown-linux-gnu) ;;
  *) echo "error: Docker builds cover Linux and Windows only, macOS needs a Mac" >&2; exit 1 ;;
esac

mkdir -p "$OUT_DIR"
OUT_DIR="$(cd "$OUT_DIR" && pwd)"
IMAGE="squeeze-ffmpeg-build"

docker build -t "$IMAGE" "$ROOT/scripts/ffmpeg"

# Sources and objects stay in a named volume: faster than a bind mount on
# Windows and macOS, and kept between runs.
MSYS_NO_PATHCONV=1 docker run --rm \
  -v "$ROOT/scripts/ffmpeg:/src/scripts/ffmpeg:ro" \
  -v "$OUT_DIR:/out" \
  -v squeeze-ffmpeg-work:/work \
  -e SQUEEZE_FFMPEG_WORK_DIR=/work \
  "$IMAGE" \
  bash /src/scripts/ffmpeg/build.sh --target "$TARGET" --out-dir /out
