#!/usr/bin/env bash
# Build Squeeze-minimal static ffmpeg + ffprobe for one Tauri target triple.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
# shellcheck source=versions.env
source "$ROOT/scripts/ffmpeg/versions.env"
# shellcheck source=configure-flags.sh
source "$ROOT/scripts/ffmpeg/configure-flags.sh"

TARGET=""
OUT_DIR="$ROOT/src-tauri/binaries"
WORK_DIR="${SQUEEZE_FFMPEG_WORK_DIR:-${FFMPEG_WORK_DIR:-$ROOT/.ffmpeg-build}}"
JOBS="${SQUEEZE_FFMPEG_JOBS:-$(nproc 2>/dev/null || sysctl -n hw.ncpu 2>/dev/null || echo 4)}"

# Resolved after arg parse — must be absolute before we cd into WORK_DIR.

usage() {
  cat <<'EOF'
Usage: build.sh --target <triple> [--out-dir DIR]
EOF
}

while [[ $# -gt 0 ]]; do
  case "$1" in
    --target) TARGET="${2:?}"; shift 2 ;;
    --out-dir) OUT_DIR="${2:?}"; shift 2 ;;
    -h|--help) usage; exit 0 ;;
    *) echo "Unknown arg: $1" >&2; usage >&2; exit 1 ;;
  esac
done

if [[ -z "$TARGET" ]]; then
  echo "error: --target is required" >&2
  exit 1
fi

# Absolute paths before any cd — relative --out-dir would otherwise resolve under WORK_DIR.
if [[ "$OUT_DIR" != /* && "$OUT_DIR" != [A-Za-z]:* ]]; then
  OUT_DIR="$ROOT/$OUT_DIR"
fi
# Normalize (also works on macOS without GNU readlink -f)
mkdir -p "$OUT_DIR"
OUT_DIR="$(cd "$OUT_DIR" && pwd)"
mkdir -p "$WORK_DIR"
WORK_DIR="$(cd "$WORK_DIR" && pwd)"

EXE_SUFFIX=""
case "$TARGET" in
  x86_64-pc-windows-msvc) EXE_SUFFIX=".exe" ;;
  x86_64-unknown-linux-gnu|aarch64-apple-darwin|x86_64-apple-darwin) ;;
  *) echo "error: unsupported target '$TARGET'" >&2; exit 1 ;;
esac

cd "$WORK_DIR"
echo "WORK_DIR=$WORK_DIR OUT_DIR=$OUT_DIR TARGET=$TARGET JOBS=$JOBS"

# Check out exactly COMMIT of URL into DIR. A shallow fetch is enough for
# FFmpeg and dav1d; x264 needs its history to compute its version string.
fetch_pinned() {
  local dir="$1" url="$2" commit="$3" depth="${4:-1}"
  if [[ -d "$dir/.git" && "$(git -C "$dir" rev-parse HEAD 2>/dev/null)" == "$commit" ]]; then
    echo "$dir already at $commit"
    return 0
  fi
  rm -rf "$dir"
  echo "Fetching $dir $commit from $url"
  git init -q "$dir"
  git -C "$dir" remote add origin "$url"
  local depth_args=()
  [[ "$depth" != "full" ]] && depth_args=(--depth "$depth")
  local attempt
  for attempt in 1 2 3; do
    if git -C "$dir" fetch -q ${depth_args[@]+"${depth_args[@]}"} origin "$commit"; then
      break
    fi
    [[ "$attempt" == 3 ]] && { echo "error: could not fetch $commit from $url" >&2; exit 1; }
    sleep $((attempt * 10))
  done
  git -C "$dir" checkout -q --detach FETCH_HEAD
  local got
  got="$(git -C "$dir" rev-parse HEAD)"
  if [[ "$got" != "$commit" ]]; then
    echo "error: $dir is at $got, expected $commit" >&2
    exit 1
  fi
}

# Fail when versions.env names a tag that does not point at the pinned commit.
check_tag() {
  local url="$1" tag="$2" commit="$3"
  local got
  got="$(git ls-remote "$url" "refs/tags/${tag}^{}" | cut -f1)"
  [[ -z "$got" ]] && got="$(git ls-remote "$url" "refs/tags/${tag}" | cut -f1)"
  if [[ "$got" != "$commit" ]]; then
    echo "error: tag $tag of $url is ${got:-missing}, versions.env pins $commit" >&2
    exit 1
  fi
}

fetch_sources() {
  check_tag https://code.videolan.org/videolan/dav1d.git "${DAV1D_VERSION}" "$DAV1D_COMMIT"
  fetch_pinned ffmpeg https://github.com/FFmpeg/FFmpeg.git "$FFMPEG_COMMIT"
  fetch_pinned dav1d https://code.videolan.org/videolan/dav1d.git "$DAV1D_COMMIT"
  check_tag https://github.com/madler/zlib.git "v${ZLIB_VERSION}" "$ZLIB_COMMIT"
  fetch_pinned zlib https://github.com/madler/zlib.git "$ZLIB_COMMIT"
  check_tag https://github.com/sekrit-twc/zimg.git "release-${ZIMG_VERSION}" "$ZIMG_COMMIT"
  fetch_pinned zimg https://github.com/sekrit-twc/zimg.git "$ZIMG_COMMIT"
  git -C zimg submodule update -q --init --depth 1 graphengine
  fetch_pinned x264 https://code.videolan.org/videolan/x264.git "$X264_COMMIT" full
}

# Static zlib for Linux and Windows. macOS links the zlib that ships with the OS.
build_zlib() {
  local prefix="$1" chost="${2:-}"
  pushd zlib >/dev/null
  make distclean >/dev/null 2>&1 || true
  echo "Configuring zlib..."
  if [[ -n "$chost" ]]; then
    CHOST="$chost" ./configure --static --prefix="$prefix"
  else
    CFLAGS="${CFLAGS:-} -fPIC -O2" ./configure --static --prefix="$prefix"
  fi
  make -j"$JOBS" libz.a
  make install
  popd >/dev/null
}

# Build static dav1d into PREFIX. CROSS_FILE is an optional meson cross file.
build_dav1d() {
  local prefix="$1" cross_file="${2:-}"
  local build_dir="$WORK_DIR/dav1d-build-$TARGET"
  rm -rf "$build_dir"
  local cross_args=()
  [[ -n "$cross_file" ]] && cross_args=(--cross-file "$cross_file")
  echo "Configuring dav1d..."
  meson setup "$build_dir" dav1d \
    ${cross_args[@]+"${cross_args[@]}"} \
    --prefix="$prefix" \
    --libdir=lib \
    --buildtype=release \
    --default-library=static \
    -Denable_tools=false \
    -Denable_tests=false \
    -Denable_examples=false \
    -Denable_docs=false
  ninja -C "$build_dir" -j "$JOBS"
  ninja -C "$build_dir" install
}

# Build static zimg into PREFIX. STL_LIBS is the C++ runtime that ffmpeg, a C
# program, has to link for it. Remaining args go to configure.
build_zimg() {
  local prefix="$1" stl_libs="$2"
  shift 2
  pushd zimg >/dev/null
  make distclean >/dev/null 2>&1 || true
  echo "Configuring zimg..."
  ./autogen.sh
  STL_LIBS="$stl_libs" CFLAGS="-O2" CXXFLAGS="-O2" ./configure \
    --prefix="$prefix" \
    --libdir="$prefix/lib" \
    --enable-static \
    --disable-shared \
    --with-pic \
    "$@"
  make -j"$JOBS"
  make install
  popd >/dev/null
}

require_x264_pc() {
  local prefix="$1"
  local pc=""
  for candidate in \
    "$prefix/lib/pkgconfig/x264.pc" \
    "$prefix/lib64/pkgconfig/x264.pc" \
    "$prefix/lib/x86_64-linux-gnu/pkgconfig/x264.pc"
  do
    if [[ -f "$candidate" ]]; then
      pc="$candidate"
      break
    fi
  done
  if [[ -z "$pc" ]]; then
    echo "error: x264.pc not found under $prefix after install" >&2
    find "$prefix" -name 'x264*' -print >&2 || true
    exit 1
  fi
  local pcdir
  pcdir="$(dirname "$pc")"
  export PKG_CONFIG_PATH="$pcdir${PKG_CONFIG_PATH:+:$PKG_CONFIG_PATH}"
  echo "Found $pc"
  pkg-config --exists x264 || {
    echo "error: pkg-config cannot resolve x264" >&2
    pkg-config --debug x264 >&2 || true
    exit 1
  }
  echo "x264 version: $(pkg-config --modversion x264)"
  pkg-config --exists dav1d || {
    echo "error: pkg-config cannot resolve dav1d" >&2
    exit 1
  }
  echo "dav1d version: $(pkg-config --modversion dav1d)"
  echo "x264 cflags: $(pkg-config --cflags x264)"
  echo "x264 libs: $(pkg-config --libs --static x264)"
}

build_x264_unix() {
  local prefix="$1"
  shift
  pushd x264 >/dev/null
  make distclean >/dev/null 2>&1 || true
  echo "Configuring x264..."
  ./configure \
    --prefix="$prefix" \
    --enable-static \
    --disable-cli \
    --disable-shared \
    --enable-pic \
    "$@"
  make -j"$JOBS"
  make install
  popd >/dev/null
  require_x264_pc "$prefix"
}

dump_ffmpeg_config_log() {
  pushd ffmpeg >/dev/null || return 0
  for f in ffbuild/config.log config.log; do
    if [[ -f "$f" ]]; then
      echo "===== $f (tail) =====" >&2
      tail -n 120 "$f" >&2 || true
    fi
  done
  popd >/dev/null || true
}

build_ffmpeg_unix() {
  local prefix="$1"
  shift
  # remaining args: extra configure flags

  require_x264_pc "$prefix"
  pushd ffmpeg >/dev/null
  make distclean >/dev/null 2>&1 || true

  # The last release plus the pinned commit.
  echo "n${FFMPEG_VERSION}-${FFMPEG_COMMIT:0:12}" > VERSION

  echo "Configuring FFmpeg..."
  if ! ./configure \
    --prefix="$prefix" \
    --pkg-config-flags="--static" \
    --extra-cflags="-I${prefix}/include" \
    --extra-ldflags="-L${prefix}/lib" \
    "${SQUEEZE_FFMPEG_CONFIGURE_FLAGS[@]}" \
    "$@" | tee "$WORK_DIR/configure-$TARGET.log"; then
    dump_ffmpeg_config_log
    exit 1
  fi
  # configure only warns about a component name it does not know, and the
  # component is then silently left out.
  if grep 'did not match anything' "$WORK_DIR/configure-$TARGET.log"; then
    echo "error: configure-flags.sh names components this FFmpeg does not have" >&2
    exit 1
  fi

  make -j"$JOBS"
  make install
  popd >/dev/null
}

install_sidecars() {
  local prefix="$1"
  local ffmpeg_src="$prefix/bin/ffmpeg${EXE_SUFFIX}"
  local ffprobe_src="$prefix/bin/ffprobe${EXE_SUFFIX}"
  local ffmpeg_dst="$OUT_DIR/ffmpeg-${TARGET}${EXE_SUFFIX}"
  local ffprobe_dst="$OUT_DIR/ffprobe-${TARGET}${EXE_SUFFIX}"

  if [[ ! -f "$ffmpeg_src" ]]; then
    ffmpeg_src="$prefix/bin/ffmpeg"
    ffprobe_src="$prefix/bin/ffprobe"
    if [[ -n "$EXE_SUFFIX" && -f "${ffmpeg_src}${EXE_SUFFIX}" ]]; then
      ffmpeg_src="${ffmpeg_src}${EXE_SUFFIX}"
      ffprobe_src="${ffprobe_src}${EXE_SUFFIX}"
    fi
  fi

  if [[ ! -f "$ffmpeg_src" || ! -f "$ffprobe_src" ]]; then
    echo "error: expected binaries missing under $prefix/bin" >&2
    ls -la "$prefix/bin" >&2 || true
    exit 1
  fi

  cp -f "$ffmpeg_src" "$ffmpeg_dst"
  cp -f "$ffprobe_src" "$ffprobe_dst"
  chmod +x "$ffmpeg_dst" "$ffprobe_dst" 2>/dev/null || true
  ls -lh "$ffmpeg_dst" "$ffprobe_dst"
}

verify_sidecars() {
  local ffmpeg_dst="$OUT_DIR/ffmpeg-${TARGET}${EXE_SUFFIX}"
  local ffprobe_dst="$OUT_DIR/ffprobe-${TARGET}${EXE_SUFFIX}"
  if [[ "$TARGET" == *windows* && "$(uname -s)" != MINGW* && "$(uname -s)" != MSYS* && "$(uname -s)" != CYGWIN* ]]; then
    echo "Skipping runtime verify for cross-built Windows binaries (the test job runs them on Windows)."
    return 0
  fi
  if [[ "$TARGET" == "x86_64-apple-darwin" && "$(uname -m)" == "arm64" ]] \
    && ! arch -x86_64 /usr/bin/true 2>/dev/null; then
    echo "Skipping runtime verify for x86_64 macOS binary (Rosetta is not installed)."
    return 0
  fi
  if [[ "$TARGET" == "aarch64-apple-darwin" && "$(uname -m)" == "x86_64" ]]; then
    echo "Skipping runtime verify for aarch64 binary on x86_64 host."
    return 0
  fi
  bash "$ROOT/scripts/ffmpeg/verify-capabilities.sh" "$ffmpeg_dst" "$ffprobe_dst"
}

case "$TARGET" in
  x86_64-unknown-linux-gnu)
    PREFIX="$WORK_DIR/prefix-linux-x64"
    rm -rf "$PREFIX"
    mkdir -p "$PREFIX"
    fetch_sources
    build_zlib "$PREFIX"
    build_dav1d "$PREFIX"
    # The C++ and gcc runtimes go in statically, users may not have them.
    build_zimg "$PREFIX" "-l:libstdc++.a"
    build_x264_unix "$PREFIX"
    build_ffmpeg_unix "$PREFIX" \
      --extra-ldflags="-static-libgcc" \
      --extra-libs="-lpthread -lm"
    install_sidecars "$PREFIX"
    verify_sidecars
    ;;

  x86_64-pc-windows-msvc)
    if ! command -v x86_64-w64-mingw32-gcc >/dev/null 2>&1; then
      echo "error: x86_64-w64-mingw32-gcc not found" >&2
      exit 1
    fi
    PREFIX="$WORK_DIR/prefix-win-x64"
    rm -rf "$PREFIX"
    mkdir -p "$PREFIX"
    fetch_sources
    cat > "$WORK_DIR/mingw64.meson" <<'EOF'
[binaries]
c = 'x86_64-w64-mingw32-gcc'
cpp = 'x86_64-w64-mingw32-g++'
ar = 'x86_64-w64-mingw32-ar'
strip = 'x86_64-w64-mingw32-strip'
windres = 'x86_64-w64-mingw32-windres'

[host_machine]
system = 'windows'
cpu_family = 'x86_64'
cpu = 'x86_64'
endian = 'little'
EOF
    build_zlib "$PREFIX" x86_64-w64-mingw32
    build_dav1d "$PREFIX" "$WORK_DIR/mingw64.meson"
    build_zimg "$PREFIX" "-lstdc++" --host=x86_64-w64-mingw32
    build_x264_unix "$PREFIX" \
      --host=x86_64-w64-mingw32 \
      --cross-prefix=x86_64-w64-mingw32-
    # Force pkg-config to only see our mingw-built x264 (ignore host .pc files).
    mkdir -p "$PREFIX/lib/pkgconfig"
    if [[ -f "$PREFIX/lib/pkgconfig/x264.pc" ]]; then
      sed -i.bak "s|^prefix=.*|prefix=$PREFIX|" "$PREFIX/lib/pkgconfig/x264.pc"
      cat "$PREFIX/lib/pkgconfig/x264.pc"
    fi
    cat > "$WORK_DIR/pkg-config-mingw" <<EOF
#!/bin/sh
export PKG_CONFIG_PATH="$PREFIX/lib/pkgconfig"
export PKG_CONFIG_LIBDIR="$PREFIX/lib/pkgconfig"
unset PKG_CONFIG_SYSROOT_DIR
exec pkg-config "\$@"
EOF
    chmod +x "$WORK_DIR/pkg-config-mingw"
    export PKG_CONFIG_PATH="$PREFIX/lib/pkgconfig"
    export PKG_CONFIG_LIBDIR="$PREFIX/lib/pkgconfig"
    build_ffmpeg_unix "$PREFIX" \
      --target-os=mingw32 \
      --arch=x86_64 \
      --cross-prefix=x86_64-w64-mingw32- \
      --pkg-config="$WORK_DIR/pkg-config-mingw" \
      --extra-cflags="-I${PREFIX}/include" \
      --extra-ldflags="-L${PREFIX}/lib" \
      --extra-libs="-static -lx264 -lpthread" \
      --enable-cross-compile
    install_sidecars "$PREFIX"
    # The binaries cannot run here, but their imports can be read: any
    # mingw runtime DLL (libwinpthread, libgcc) would be missing on users' PCs.
    if x86_64-w64-mingw32-objdump -p "$OUT_DIR/ffmpeg-${TARGET}.exe" "$OUT_DIR/ffprobe-${TARGET}.exe" \
      | grep -i 'DLL Name: lib'; then
      echo "error: sidecars import non-system DLLs" >&2
      exit 1
    fi
    verify_sidecars
    ;;

  aarch64-apple-darwin|x86_64-apple-darwin)
    if [[ "$(uname -s)" != "Darwin" ]]; then
      echo "error: macOS targets must be built on macOS" >&2
      exit 1
    fi
    host_machine="$(uname -m)"
    want_arch="arm64"
    [[ "$TARGET" == "x86_64-apple-darwin" ]] && want_arch="x86_64"

    export MACOSX_DEPLOYMENT_TARGET="${MACOSX_DEPLOYMENT_TARGET:-11.0}"
    PREFIX="$WORK_DIR/prefix-${TARGET}"
    rm -rf "$PREFIX"
    mkdir -p "$PREFIX"
    fetch_sources

    if [[ "$host_machine" == "$want_arch" ]]; then
      build_dav1d "$PREFIX"
      build_zimg "$PREFIX" "-lc++"
      build_x264_unix "$PREFIX"
      build_ffmpeg_unix "$PREFIX" --extra-libs="-lpthread -lm"
    else
      echo "Cross-compiling macOS $want_arch on $host_machine host..."
      cat > "$WORK_DIR/darwin-${want_arch}.meson" <<EOF
[binaries]
c = ['clang', '-arch', '${want_arch}']
cpp = ['clang++', '-arch', '${want_arch}']
ar = 'ar'
strip = 'strip'

[host_machine]
system = 'darwin'
cpu_family = '${want_arch/arm64/aarch64}'
cpu = '${want_arch}'
endian = 'little'
EOF
      build_dav1d "$PREFIX" "$WORK_DIR/darwin-${want_arch}.meson"
      # nasm runs on the build host and assembles x86_64 code for any host,
      # so cross builds keep x264's hand-written asm (several times faster).
      export CC="clang -arch ${want_arch}"
      export CXX="clang++ -arch ${want_arch}"
      build_zimg "$PREFIX" "-lc++" --host="${want_arch}-apple-darwin"
      build_x264_unix "$PREFIX" \
        --host="${want_arch}-apple-darwin" \
        --extra-cflags="-arch ${want_arch}" \
        --extra-ldflags="-arch ${want_arch}"
      build_ffmpeg_unix "$PREFIX" \
        --enable-cross-compile \
        --arch="${want_arch}" \
        --target-os=darwin \
        --cc="clang -arch ${want_arch}" \
        --extra-cflags="-arch ${want_arch}" \
        --extra-ldflags="-arch ${want_arch}" \
        --extra-libs="-lpthread -lm"
      unset CC CXX
    fi
    install_sidecars "$PREFIX"
    verify_sidecars
    ;;
esac

echo "Done: $TARGET"
