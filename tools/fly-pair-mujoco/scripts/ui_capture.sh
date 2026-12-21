#!/bin/bash
# SPDX-FileCopyrightText: masterkiga
# SPDX-License-Identifier: MIT
# One UI replay capture on Xvfb :93 (CPU llvmpipe, glow renderer), never the NVIDIA GPU.
# usage: ui_capture.sh NETWORK_COPY SENSORS_JSONL OUT_DIR [MAX_FRAMES] [TIMEOUT_S]
# The UI migrates a legacy network in memory and leaves the file as it is; a scratch copy is
# still used so a run can never touch the source network.
# Runs in a scratch cwd without config.json, so no I/O contract is applied (as in the closed loop).
# PROBES: oscilloscope cell-type globs (NM_UI_REPLAY_PROBES), e.g. DNp01,LPLC2,DA1_lPN,KC*,pC1*.
set -u
NET=$1; IN=$2; OUT=$3; MAXF=${4:-}; TO=${5:-43200}
W=${W:-$(cd "$(dirname "${BASH_SOURCE[0]}")/../../.." && pwd)}
UI=${UI:-${CARGO_TARGET_DIR:-$W/target}/release/aarnn_rust}
rm -rf "$OUT"; mkdir -p "$OUT/frames"
UICWD=${UICWD:-$W/target/flyshow/uicwd}
mkdir -p "$UICWD"
cd "$UICWD" || exit 1
{
  echo "gpu before: $(nvidia-smi --query-gpu=memory.used,utilization.gpu --format=csv,noheader) apps=[$(nvidia-smi --query-compute-apps=pid,process_name --format=csv,noheader | tr '\n' ' ')]"
  echo "rc_watchdog before: $(journalctl -k --since '-24h' --no-pager 2>/dev/null | grep -i -c 'RC watchdog')"
} > "$OUT/checks.log"
# park the pointer off the window (PARK_POINTER: a helper taking the display)
[ -n "${PARK_POINTER:-}" ] && python3 "$PARK_POINTER" "${DISPLAY_NUM:-:93}" >/dev/null 2>&1
t0=$(date +%s)
env -u WAYLAND_DISPLAY DISPLAY=${DISPLAY_NUM:-:93} __GLX_VENDOR_LIBRARY_NAME=mesa \
  __EGL_VENDOR_LIBRARY_FILENAMES=/usr/share/glvnd/egl_vendor.d/50_mesa.json LIBGL_ALWAYS_SOFTWARE=1 \
  GALLIUM_DRIVER=llvmpipe WGPU_BACKEND=gl NM_UI_RENDERER=glow NM_UI_WINDOW_SIZE=1920x540 \
  NM_UI_VISUALIZATION_STAGE=${STAGE:-6} NM_UI_VISUALIZATION_AUTO=0 ${CAM:-} \
  NM_UI_REPLAY_INPUT="$IN" NM_UI_REPLAY_CAPTURE_DIR="$OUT/frames" NM_UI_REPLAY_EVERY=10 \
  NM_UI_REPLAY_WARMUP_FRAMES=${WARMUP:-60} ${MAXF:+NM_UI_REPLAY_MAX_FRAMES=$MAXF} \
  NM_UI_REPLAY_PROBES="${PROBES:-}" \
  NM_DISABLE_OPENCL=1 RAYON_NUM_THREADS=${THREADS:-8} NM_AUTO_AARNN_DEPTH=0 \
  systemd-run --user --scope -q --slice-inherit -p MemoryMax=${MEM:-20G} nice -n 10 timeout "$TO" \
  "$UI" --ui --network "$NET" > "$OUT/ui.log" 2>&1
rc=$?
{
  echo "exit $rc after $(( $(date +%s)-t0 )) s, frames $(ls "$OUT/frames" | grep -c png)"
  echo "gpu after: $(nvidia-smi --query-gpu=memory.used,utilization.gpu --format=csv,noheader) apps=[$(nvidia-smi --query-compute-apps=pid,process_name --format=csv,noheader | tr '\n' ' ')]"
  echo "rc_watchdog after: $(journalctl -k --since '-24h' --no-pager 2>/dev/null | grep -i -c 'RC watchdog')"
} >> "$OUT/checks.log"
cat "$OUT/checks.log"
