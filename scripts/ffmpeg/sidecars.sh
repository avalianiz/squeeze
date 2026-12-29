#!/usr/bin/env bash
# Download sidecar release assets and check them against sidecars.lock.
#
#   sidecars.sh tag                     print the locked release tag
#   sidecars.sh download ASSET DIR [TAG]
#                                       download ASSET into DIR and check its
#                                       sha256. Without TAG, or with the locked
#                                       tag, the hash comes from sidecars.lock;
#                                       any other release must have SHA256SUMS.
#   sidecars.sh verify FILE             check FILE against the lock
#
# Needs the gh CLI with access to this repository.

set -euo pipefail

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
LOCK="$HERE/sidecars.lock"

locked_tag() {
  awk '$1 == "tag" { print $2; exit }' "$LOCK" | tr -d '\r'
}

locked_sha() {
  awk -v name="$1" '$2 == name && length($1) == 64 { print $1; exit }' "$LOCK" | tr -d '\r'
}

sha256_of() {
  # Read from stdin: given a path with backslashes, sha256sum puts a \ before the hash.
  if command -v sha256sum >/dev/null 2>&1; then
    sha256sum < "$1" | awk '{ print $1 }'
  else
    shasum -a 256 < "$1" | awk '{ print $1 }'
  fi
}

# verify FILE [SUMS_FILE]: check against SUMS_FILE, or the lock by default.
verify() {
  local file="$1" sums="${2:-}" name want got
  name="$(basename "$file")"
  if [[ -n "$sums" ]]; then
    want="$(tr -d '\r' < "$sums" | awk -v name="$name" '{ sub(/^\*/, "", $2) } $2 == name { print $1; exit }')"
  else
    want="$(locked_sha "$name")"
  fi
  if [[ -z "$want" ]]; then
    echo "error: no sha256 for $name in ${sums:-$LOCK}" >&2
    exit 1
  fi
  got="$(sha256_of "$file")"
  if [[ "$got" != "$want" ]]; then
    echo "error: sha256 of $name is $got, expected $want" >&2
    exit 1
  fi
  echo "sha256 ok: $name"
}

case "${1:-}" in
  tag)
    locked_tag
    ;;
  download)
    asset="${2:?asset name}"
    dir="${3:?download dir}"
    tag="${4:-$(locked_tag)}"
    mkdir -p "$dir"
    gh release download "$tag" -p "$asset" -D "$dir" --clobber
    if [[ "$tag" == "$(locked_tag)" ]]; then
      verify "$dir/$asset"
    else
      gh release download "$tag" -p SHA256SUMS -D "$dir" --clobber \
        || { echo "error: $tag has no SHA256SUMS, refusing an unchecked download" >&2; exit 1; }
      verify "$dir/$asset" "$dir/SHA256SUMS"
    fi
    ;;
  verify)
    verify "${2:?file}"
    ;;
  *)
    echo "usage: sidecars.sh tag | download ASSET DIR [TAG] | verify FILE" >&2
    exit 1
    ;;
esac
