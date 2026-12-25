#!/usr/bin/env bash
# Point sidecars.lock at a published ffmpeg-sidecars release.
# Hashes the release's own assets, and checks them against its SHA256SUMS
# when the release has one.
# Usage: scripts/ffmpeg/lock-sidecars.sh <tag>

set -euo pipefail

TAG="${1:?usage: lock-sidecars.sh <tag>}"
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
LOCK="$HERE/sidecars.lock"
TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT

gh release download "$TAG" -p 'squeeze-ffmpeg-*' -D "$TMP"
if gh release download "$TAG" -p SHA256SUMS -D "$TMP" 2>/dev/null; then
  (cd "$TMP" && sha256sum -c SHA256SUMS)
fi

{
  sed -n '/^#/p' "$LOCK"
  echo "tag $TAG"
  (cd "$TMP" && sha256sum squeeze-ffmpeg-* | sed 's/ \*/  /')
} > "$LOCK.new"
mv "$LOCK.new" "$LOCK"
cat "$LOCK"
