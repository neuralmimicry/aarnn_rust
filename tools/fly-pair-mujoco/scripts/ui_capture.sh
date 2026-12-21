#!/bin/bash
# SPDX-FileCopyrightText: masterkiga
# SPDX-License-Identifier: MIT
# One UI replay capture on Xvfb :93 (CPU llvmpipe, glow renderer), never the NVIDIA GPU.
# usage: ui_capture.sh NETWORK SENSORS_JSONL OUT_DIR [MAX_FRAMES] [TIMEOUT_S]
# Resumable: the capture stores itself every CKPT_S (5) simulated seconds under OUT_DIR/ckpt;
# run again with the same arguments it goes on from the newest checkpoint, and does nothing
# once OUT_DIR/frames/DONE exists. Empty OUT_DIR yourself to start over.
# The network is streamed into the runner as the closed loop loads it and never written.
# SEED: that brain's encoder seed in the closed loop (female --seed, male --seed + 1), so the
# replay is the recorded run: OUT_DIR/frames/out_spikes.jsonl equals its *_mn_spikes.jsonl.
# Runs in a scratch cwd without config.json, so no I/O contract is applied (as in the closed loop).
# PROBES: oscilloscope cells (NM_UI_REPLAY_PROBES): cell-type globs, e.g. DNp01,LPLC2,DA1_lPN,KC*,
# or whole cell labels (region:type:side:id), which are shown from the first picture.
set -u
NET=$(readlink -f "$1"); IN=$(readlink -f "$2"); OUT=$3; MAXF=${4:-}; TO=${5:-86400}
W=${W:-$(cd "$(dirname "${BASH_SOURCE[0]}")/../../.." && pwd)}
UI=${UI:-${CARGO_TARGET_DIR:-$W/target}/release/aarnn_rust}
mkdir -p "$OUT/frames"
OUT=$(readlink -f "$OUT")
[ -e "$OUT/frames/DONE" ] && { echo "complete: $OUT ($(cat "$OUT/frames/DONE") frames)"; exit 0; }
UICWD=${UICWD:-$OUT/cwd}
mkdir -p "$UICWD"
cd "$UICWD" || exit 1
{
  echo "start $(date -u +%FT%T), $(ls "$OUT/frames" | grep -c '^frame_.*png') frames there"
  echo "gpu before: $(nvidia-smi --query-gpu=memory.used,utilization.gpu --format=csv,noheader) apps=[$(nvidia-smi --query-compute-apps=pid,process_name --format=csv,noheader | tr '\n' ' ')]"
  echo "rc_watchdog before: $(journalctl -k --since '-24h' --no-pager 2>/dev/null | grep -i -c 'RC watchdog')"
} >> "$OUT/checks.log"
# park the pointer off the window (PARK_POINTER: a helper taking the display)
[ -n "${PARK_POINTER:-}" ] && python3 "$PARK_POINTER" "${DISPLAY_NUM:-:93}" >/dev/null 2>&1
t0=$(date +%s)
env -u WAYLAND_DISPLAY DISPLAY=${DISPLAY_NUM:-:93} __GLX_VENDOR_LIBRARY_NAME=mesa \
  __EGL_VENDOR_LIBRARY_FILENAMES=/usr/share/glvnd/egl_vendor.d/50_mesa.json LIBGL_ALWAYS_SOFTWARE=1 \
  GALLIUM_DRIVER=llvmpipe WGPU_BACKEND=gl NM_UI_RENDERER=glow NM_UI_WINDOW_SIZE=1920x540 \
  NM_UI_VISUALIZATION_STAGE=${STAGE:-6} NM_UI_VISUALIZATION_AUTO=0 ${CAM:-} \
  NM_UI_REPLAY_LOAD="$NET" NM_UI_REPLAY_SEED=${SEED:-7} \
  NM_UI_REPLAY_CHECKPOINT_DIR="$OUT/ckpt" NM_UI_REPLAY_CHECKPOINT_S=${CKPT_S:-5} \
  NM_UI_REPLAY_INPUT="$IN" NM_UI_REPLAY_CAPTURE_DIR="$OUT/frames" NM_UI_REPLAY_EVERY=10 \
  NM_UI_REPLAY_WARMUP_FRAMES=${WARMUP:-60} ${MAXF:+NM_UI_REPLAY_MAX_FRAMES=$MAXF} \
  NM_UI_REPLAY_PROBES="${PROBES:-}" NM_MORPHO_ASYNC=0 \
  NM_DISABLE_OPENCL=1 RAYON_NUM_THREADS=${THREADS:-8} NM_AUTO_AARNN_DEPTH=0 \
  systemd-run --user --scope -q --slice-inherit -p MemoryMax=${MEM:-20G} nice -n 10 timeout "$TO" \
  "$UI" --ui >> "$OUT/ui.log" 2>&1
rc=$?
{
  echo "exit $rc after $(( $(date +%s)-t0 )) s, frames $(ls "$OUT/frames" | grep -c '^frame_.*png')"
  echo "gpu after: $(nvidia-smi --query-gpu=memory.used,utilization.gpu --format=csv,noheader) apps=[$(nvidia-smi --query-compute-apps=pid,process_name --format=csv,noheader | tr '\n' ' ')]"
  echo "rc_watchdog after: $(journalctl -k --since '-24h' --no-pager 2>/dev/null | grep -i -c 'RC watchdog')"
} >> "$OUT/checks.log"
tail -5 "$OUT/checks.log"
if [ -e "$OUT/frames/DONE" ]; then
  # nothing left to go on from: free the checkpoints this capture made
  rm -rf "$OUT/ckpt"
  exit 0
fi
[ $rc = 0 ] && rc=1
exit $rc
