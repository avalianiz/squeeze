#!/usr/bin/env bash
# Check that a built ffmpeg exposes every component configure-flags.sh enables,
# and that the binaries only link system libraries.
# Usage: ./scripts/ffmpeg/verify-capabilities.sh /path/to/ffmpeg [/path/to/ffprobe]

set -euo pipefail

FFMPEG="${1:?usage: verify-capabilities.sh <ffmpeg-binary> [ffprobe-binary]}"
FFPROBE="${2:-}"
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=configure-flags.sh
source "$HERE/configure-flags.sh"

missing=0

# Names as ffmpeg lists them, one per line. A demuxer may list several
# comma separated aliases (mov,mp4,m4a,3gp,3g2,mj2).
list_names() {
  local flag="$1" prog
  case "$flag" in
    -encoders|-decoders|-muxers|-demuxers) prog='seen && NF >= 2 { print $2 } /^ *-+$/ { seen = 1 }' ;;
    -filters) prog='/^ [T.][S.][C.] / { print $2 }' ;;
    -bsfs) prog='NR > 1 && NF { print $1 }' ;;
    -protocols) prog='/^  [^ ]/ { print $1 }' ;;
  esac
  "$FFMPEG" -hide_banner "$flag" 2>/dev/null | tr -d '\r' | awk "$prog" | tr ',' '\n' | sort -u
}

# Configure names that ffmpeg lists under another name.
listed_name() {
  case "$1:$2" in
    decoder:msmpeg4v3) echo msmpeg4 ;;
    demuxer:mpegps) echo mpeg ;;
    *) echo "$2" ;;
  esac
}

check_kind() {
  local kind="$1" flag="$2"
  local have wanted name
  have="$(list_names "$flag")"
  wanted="$(printf '%s\n' "${SQUEEZE_FFMPEG_CONFIGURE_FLAGS[@]}" | sed -n "s/^--enable-${kind}=//p")"
  for name in $wanted; do
    if ! grep -qx "$(listed_name "$kind" "$name")" <<<"$have"; then
      echo "MISSING ${kind}: ${name}" >&2
      missing=1
    fi
  done
}

check_kind encoder -encoders
check_kind decoder -decoders
check_kind muxer -muxers
check_kind demuxer -demuxers
check_kind filter -filters
check_kind bsf -bsfs
check_kind protocol -protocols

# Built in filters the app relies on through ffmpeg's own autorotate.
have_filters="$(list_names -filters)"
for name in transpose hflip vflip; do
  grep -qx "$name" <<<"$have_filters" || { echo "MISSING filter: $name" >&2; missing=1; }
done

# Network access stays off: only local protocols may exist.
for name in http https tcp udp rtmp hls; do
  if list_names -protocols | grep -qx "$name"; then
    echo "UNEXPECTED protocol: $name" >&2
    missing=1
  fi
done

# Shared libraries outside the OS would not ship with the app.
check_linked() {
  local bin="$1" deps=""
  case "$(file -b "$bin" 2>/dev/null || true)" in
    *PE32*)
      local objdump
      objdump="$(command -v x86_64-w64-mingw32-objdump || command -v objdump || true)"
      [[ -z "$objdump" ]] && { echo "skip link check for $bin (no objdump)"; return 0; }
      deps="$("$objdump" -p "$bin" | sed -n 's/^[[:space:]]*DLL Name: //p' | grep -i '^lib' || true)"
      ;;
    *Mach-O*)
      deps="$(otool -L "$bin" | tail -n +2 | awk '{print $1}' | grep -Ev '^(/usr/lib/|/System/)' || true)"
      ;;
    *ELF*)
      deps="$(readelf -d "$bin" | sed -n 's/.*Shared library: \[\(.*\)\]/\1/p' \
        | grep -Ev '^(libc|libm|libdl|libpthread|librt|libmvec|ld-linux[^ ]*)\.so' || true)"
      ;;
    *)
      echo "skip link check for $bin (unknown format)"
      return 0
      ;;
  esac
  if [[ -n "$deps" ]]; then
    echo "UNEXPECTED shared libraries in $bin:" >&2
    echo "$deps" >&2
    missing=1
  fi
}

check_linked "$FFMPEG"
[[ -n "$FFPROBE" ]] && check_linked "$FFPROBE"

if [[ "$missing" != 0 ]]; then
  echo "Capability check failed for: $FFMPEG" >&2
  exit 1
fi
echo "All required capabilities present in: $FFMPEG"
