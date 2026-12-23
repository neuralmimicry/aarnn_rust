#!/usr/bin/env bash
# SPDX-FileCopyrightText: masterkiga
# SPDX-License-Identifier: MIT
#
# Licensed under the MIT License. See LICENSE in the project root.
set -euo pipefail

RUST_TOOLCHAIN="${RUST_TOOLCHAIN:-1.92.0}"

usage() {
  cat <<'USAGE'
Usage: prepare_container_package.sh [options]

Build or reuse the workload-specific Debian package consumed by Containerfile.

Options:
  --workload NAME             Container workload name. Default: standalone.
  --arch ARCH                 Target architecture (amd64 or arm64). Default: host arch.
  --output-dir DIR            Staging directory copied into the container build context.
                              Default: ./dist/container
  --cache-dir DIR             Cache directory for reusable workload packages.
                              Default: ./.container-cache/debs
  --cargo-features FEATURES   Override Cargo feature selection.
  --cargo-build-targets LIST  Override space-delimited cargo binary targets.
  --force                     Rebuild the package even when the cache fingerprint matches.
  -h, --help                  Show this help text.
USAGE
}

die() {
  printf 'error: %s\n' "$*" >&2
  exit 1
}

normalize_arch() {
  case "$1" in
    x86_64|amd64) printf '%s\n' 'amd64' ;;
    aarch64|arm64) printf '%s\n' 'arm64' ;;
    *) die "unsupported architecture: $1" ;;
  esac
}

host_arch() {
  normalize_arch "$(uname -m)"
}

rust_target_for_arch() {
  case "$1" in
    amd64) printf '%s\n' 'x86_64-unknown-linux-gnu' ;;
    arm64) printf '%s\n' 'aarch64-unknown-linux-gnu' ;;
    *) die "unsupported architecture: $1" ;;
  esac
}

platform_for_arch() {
  case "$1" in
    amd64) printf '%s\n' 'linux-x86_64' ;;
    arm64) printf '%s\n' 'linux-aarch64' ;;
    *) die "unsupported architecture: $1" ;;
  esac
}

deb_arch_for_arch() {
  case "$1" in
    amd64|arm64) printf '%s\n' "$1" ;;
    *) die "unsupported architecture: $1" ;;
  esac
}

cargo_version() {
  sed -n 's/^version = "\(.*\)"/\1/p' "$ROOT_DIR/Cargo.toml" | head -n 1
}

resolve_abs_dir() {
  local dir="$1"
  mkdir -p "$dir"
  (
    cd "$dir"
    pwd
  )
}

collect_fingerprint_inputs() {
  local rel path
  for rel in \
    Cargo.toml \
    Cargo.lock \
    build.rs \
    config.json \
    crates/nm-gpu \
    docs/operations.md \
    docs/architecture.md \
    proto \
    src \
    web_ui \
    third_party/ibverbs-sys \
    third_party/mpi-sys \
    scripts/container_workloads.sh \
    scripts/ensure_container_rustup.sh \
    scripts/prepare_container_package.sh \
    scripts/package-release.sh
  do
    path="$ROOT_DIR/$rel"
    if [[ -d "$path" ]]; then
      find "$path" -type f -print0
    elif [[ -f "$path" ]]; then
      printf '%s\0' "$path"
    fi
  done | sort -z
}

compute_fingerprint() {
  {
    printf 'workload=%s\n' "$WORKLOAD"
    printf 'arch=%s\n' "$ARCH"
    printf 'platform=%s\n' "$PLATFORM"
    printf 'rust_target=%s\n' "$RUST_TARGET"
    printf 'deb_arch=%s\n' "$DEB_ARCH"
    printf 'cargo_features=%s\n' "$CARGO_FEATURES"
    printf 'cargo_build_targets=%s\n' "$CARGO_BUILD_TARGETS"
    printf 'package_build_image=%s\n' "$PACKAGE_BUILD_IMAGE"
    while IFS= read -r -d '' file; do
      sha256sum "$file"
    done < <(collect_fingerprint_inputs)
  } | sha256sum | awk '{print $1}'
}

build_package_in_container() {
  local run_tool
  run_tool="${CONTAINER_DEB_RUN_TOOL:-${CONTAINER_BUILD_TOOL:-${BUILD_TOOL:-podman}}}"
  case "$run_tool" in
    docker|docker-buildx|buildx)
      run_tool="docker"
      command -v docker >/dev/null 2>&1 || die "docker is required to build container-targeted packages"
      ;;
    podman)
      command -v podman >/dev/null 2>&1 || die "podman is required to build container-targeted packages"
      ;;
    *)
      die "unsupported CONTAINER_DEB_RUN_TOOL '$run_tool' (expected podman or docker)"
      ;;
  esac

  local build_cache_root container_platform cargo_net_retry cargo_http_timeout cargo_http_multiplexing
  build_cache_root="$CACHE_DIR/_build-env/$ARCH"
  container_platform="linux/$ARCH"
  cargo_net_retry="${CARGO_NET_RETRY:-20}"
  cargo_http_timeout="${CARGO_HTTP_TIMEOUT:-600}"
  cargo_http_multiplexing="${CARGO_HTTP_MULTIPLEXING:-false}"

  mkdir -p \
    "$PACKAGE_CACHE_DIR" \
    "$build_cache_root/cargo" \
    "$build_cache_root/rustup" \
    "$build_cache_root/target"

  "$run_tool" run --rm -i --pull=missing \
    --platform "$container_platform" \
    -e DEBIAN_FRONTEND=noninteractive \
    -e CARGO_HOME=/cargo \
    -e RUSTUP_HOME=/rustup \
    -e CARGO_TARGET_DIR=/target \
    -e CARGO_BUILD_JOBS="${CARGO_BUILD_JOBS:-1}" \
    -e CARGO_INCREMENTAL=0 \
    -e CARGO_NET_RETRY="$cargo_net_retry" \
    -e CARGO_HTTP_TIMEOUT="$cargo_http_timeout" \
    -e CARGO_HTTP_MULTIPLEXING="$cargo_http_multiplexing" \
    -v "$ROOT_DIR:/workspace:ro" \
    -v "$PACKAGE_CACHE_DIR:/out" \
    -v "$build_cache_root/cargo:/cargo" \
    -v "$build_cache_root/rustup:/rustup" \
    -v "$build_cache_root/target:/target" \
    -w /workspace \
    "$PACKAGE_BUILD_IMAGE" \
    bash -s -- "$RUST_TARGET" "$VERSION" "$PLATFORM" "$DEB_ARCH" "$CARGO_FEATURES" "$CARGO_BUILD_TARGETS" <<'SCRIPT'
set -euo pipefail

. /workspace/scripts/apt_retry.sh

export AARNN_APT_UPDATE_ATTEMPTS="${AARNN_APT_UPDATE_ATTEMPTS:-8}"
export AARNN_APT_INSTALL_ATTEMPTS="${AARNN_APT_INSTALL_ATTEMPTS:-5}"
export AARNN_APT_RETRY_DELAY_SEC="${AARNN_APT_RETRY_DELAY_SEC:-8}"
export AARNN_APT_FETCH_RETRIES="${AARNN_APT_FETCH_RETRIES:-8}"
export AARNN_APT_HTTP_TIMEOUT_SEC="${AARNN_APT_HTTP_TIMEOUT_SEC:-45}"
export AARNN_APT_REQUIRED_BINS="${AARNN_APT_REQUIRED_BINS:-cc}"

RUST_TARGET="$1"
VERSION="$2"
PLATFORM="$3"
DEB_ARCH="$4"
CARGO_FEATURES="$5"
CARGO_BUILD_TARGETS="$6"

packages=(
  ca-certificates
  curl
  xz-utils
  build-essential
  pkg-config
  libssl-dev
  protobuf-compiler
  dpkg-dev
  git
  perl
  python3
)

feature_enabled() {
  local feature="$1"
  [[ ",${CARGO_FEATURES}," == *,all-features,* \
    || ",${CARGO_FEATURES}," == *,all,* \
    || ",${CARGO_FEATURES}," == *,${feature},* ]]
}

# Keep native package preparation small on constrained ARM builders. The
# engine workloads use OpenCL; desktop/video/OpenMPI libraries are installed
# only when their selected Cargo feature set needs them.
if feature_enabled engine_runtime || feature_enabled opencl \
  || feature_enabled standalone_workload || feature_enabled orchestrator_workload \
  || feature_enabled node_workload || feature_enabled web_ui_workload; then
  packages+=(ocl-icd-opencl-dev)
fi

if feature_enabled openmpi; then
  packages+=(libopenmpi-dev)
fi

if feature_enabled rdma; then
  packages+=(clang cmake libclang-dev libnl-3-dev libnl-route-3-dev)
fi

if feature_enabled video_input; then
  packages+=(clang cmake libclang-dev libopencv-dev)
fi

if feature_enabled webcam_input; then
  packages+=(libv4l-dev)
fi

if feature_enabled ui || feature_enabled image_input || feature_enabled desktop_ui_workload \
  || feature_enabled container; then
  packages+=(
    libclang-dev
    clang
    cmake
    libudev-dev
    libasound2-dev
    libgl1-mesa-dev
    libegl1-mesa-dev
    libgtk-3-dev
    libx11-dev
    libxext-dev
    libxrender-dev
    libice-dev
    libsm-dev
    libxcursor-dev
    libxi-dev
    libxrandr-dev
    libxcomposite-dev
    libxdamage-dev
    libxfixes-dev
    libxkbcommon-dev
    libxkbcommon-x11-dev
    libwayland-dev
    libx11-xcb-dev
    libxcb-randr0-dev
    libxcb-shape0-dev
    libxcb-xfixes0-dev
    libfontconfig1-dev
    libfreetype6-dev
  )
fi

aarnn_apt_install_with_retry -y --no-install-recommends "${packages[@]}"

. /workspace/scripts/ensure_container_rustup.sh "$RUST_TARGET"

bash /workspace/scripts/package-release.sh \
  --version "$VERSION" \
  --output-dir /out \
  --target-triple "$RUST_TARGET" \
  --platform "$PLATFORM" \
  --deb-arch "$DEB_ARCH" \
  --cargo-features "$CARGO_FEATURES" \
  --cargo-build-targets "$CARGO_BUILD_TARGETS"
SCRIPT
}

WORKLOAD='standalone'
ARCH=''
OUTPUT_DIR=''
CACHE_DIR=''
CARGO_FEATURES=''
CARGO_BUILD_TARGETS=''
FORCE='false'

while (($#)); do
  case "$1" in
    --workload)
      shift
      (($#)) || die "--workload requires a value"
      WORKLOAD="$1"
      ;;
    --arch)
      shift
      (($#)) || die "--arch requires a value"
      ARCH="$1"
      ;;
    --output-dir)
      shift
      (($#)) || die "--output-dir requires a value"
      OUTPUT_DIR="$1"
      ;;
    --cache-dir)
      shift
      (($#)) || die "--cache-dir requires a value"
      CACHE_DIR="$1"
      ;;
    --cargo-features)
      shift
      (($#)) || die "--cargo-features requires a value"
      CARGO_FEATURES="$1"
      ;;
    --cargo-build-targets)
      shift
      (($#)) || die "--cargo-build-targets requires a value"
      CARGO_BUILD_TARGETS="$1"
      ;;
    --force)
      FORCE='true'
      ;;
    -h|--help)
      usage
      exit 0
      ;;
    *)
      die "unknown option: $1"
      ;;
  esac
  shift
done

SCRIPT_DIR=$(CDPATH='' cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
ROOT_DIR=$(CDPATH='' cd -- "$SCRIPT_DIR/.." && pwd)
# shellcheck source=scripts/container_workloads.sh
source "$SCRIPT_DIR/container_workloads.sh"

aarnn_container_validate_workload "$WORKLOAD" >/dev/null
ARCH="${ARCH:-$(host_arch)}"
ARCH="$(normalize_arch "$ARCH")"
OUTPUT_DIR="${OUTPUT_DIR:-$ROOT_DIR/dist/container}"
CACHE_DIR="${CACHE_DIR:-$ROOT_DIR/.container-cache/debs}"
CARGO_FEATURES="${CARGO_FEATURES:-$(aarnn_container_workload_features "$WORKLOAD")}"
CARGO_BUILD_TARGETS="${CARGO_BUILD_TARGETS:-$(aarnn_container_workload_targets "$WORKLOAD")}"
RUST_TARGET="$(rust_target_for_arch "$ARCH")"
PLATFORM="$(platform_for_arch "$ARCH")"
DEB_ARCH="$(deb_arch_for_arch "$ARCH")"
VERSION="$(cargo_version)"
PACKAGE_BUILD_IMAGE="${CONTAINER_DEB_BUILD_IMAGE:-${PACKAGE_BUILD_IMAGE:-ubuntu:24.04}}"
OUTPUT_DIR="$(resolve_abs_dir "${OUTPUT_DIR:-$ROOT_DIR/dist/container}")"
CACHE_DIR="$(resolve_abs_dir "${CACHE_DIR:-$ROOT_DIR/.container-cache/debs}")"
PACKAGE_CACHE_DIR="$CACHE_DIR/$WORKLOAD/$ARCH"
FINGERPRINT_FILE="$PACKAGE_CACHE_DIR/.fingerprint"
FINGERPRINT="$(compute_fingerprint)"

mkdir -p "$PACKAGE_CACHE_DIR"

cached_deb() {
  find "$PACKAGE_CACHE_DIR" -maxdepth 1 -type f -name 'aarnn-rust_*_*.deb' | sort | head -n 1
}

DEB_PATH="$(cached_deb || true)"
if [[ "$FORCE" == 'true' || ! -f "$FINGERPRINT_FILE" || "$(cat "$FINGERPRINT_FILE" 2>/dev/null || true)" != "$FINGERPRINT" || -z "$DEB_PATH" ]]; then
  rm -rf "$PACKAGE_CACHE_DIR"
  mkdir -p "$PACKAGE_CACHE_DIR"
  build_package_in_container
  printf '%s\n' "$FINGERPRINT" >"$FINGERPRINT_FILE"
  DEB_PATH="$(cached_deb || true)"
fi

[[ -n "$DEB_PATH" && -f "$DEB_PATH" ]] || die "failed to prepare cached Debian package"

rm -rf "$OUTPUT_DIR"
mkdir -p "$OUTPUT_DIR"
STAGED_DEB="$OUTPUT_DIR/$(basename "$DEB_PATH")"
cp -f "$DEB_PATH" "$STAGED_DEB"

printf '%s\n' "$STAGED_DEB"
