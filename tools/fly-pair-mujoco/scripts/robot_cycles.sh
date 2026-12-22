#!/usr/bin/env bash
# SPDX-FileCopyrightText: masterkiga
# SPDX-License-Identifier: MIT
# The robot pane, path-traced: every frame of an exported run (export_cycles.py) rendered in
# Blender Cycles (render_cycles.py), then tagged and joined (finish_cycles.py).
#   robot_cycles.sh EXPORT_DIR FRAMES_DIR OUT.mp4
# Resumable: a frame already rendered is kept, so the same command goes on where it stopped.
# Frames go CHUNK at a time; each chunk asks for the GPU first (CYCLES_GPU, a command prefix that
# leases it, e.g. "fly-gpu 3500"; rc 3 or 4 = not spare / none) and renders on the CPU when the
# GPU is not spare. A chunk stopped by a GPU release request is retried on the CPU.
# Env: BLENDER, PY; CYCLES_GPU (empty: CPU only), CYCLES_SAMPLES (64), CYCLES_THREADS (12),
#      CYCLES_CHUNK (25), CYCLES_LABEL (the corner label of finish_cycles.py)
set -u
[ $# -eq 3 ] || { sed -n 4,13p "$0"; exit 2; }
S=$(cd "$(dirname "$(readlink -f "${BASH_SOURCE[0]}")")" && pwd)
exp=$1; frames=$2; out=$3
: "${BLENDER:?}" "${PY:?}"
mkdir -p "$frames" || exit 1
n=$("$PY" -I -c 'import json, sys; print(json.load(open(sys.argv[1]))["frames"])' "$exp/scene.json") || exit 1
samples=${CYCLES_SAMPLES:-64}; threads=${CYCLES_THREADS:-12}; chunk=${CYCLES_CHUNK:-25}
# shellcheck disable=SC2206
gpu=(${CYCLES_GPU:-})
render() {  # START END DEVICE DENOISER [PREFIX...]
  local a=$1 b=$2 dev=$3 den=$4; shift 4
  "$@" "$BLENDER" -b --factory-startup -P "$S/render_cycles.py" -- "$exp" "$frames" --start "$a" --end "$b" \
    --samples "$samples" --device "$dev" --denoiser "$den" --threads "$threads" >> "$frames/render.log" 2>&1
}
missing() {  # frames of [START, END) not rendered yet
  local a=$1 b=$2 k c=0
  for (( k = a; k < b; ++k )); do [ -e "$(printf '%s/frame_%06d.png' "$frames" "$k")" ] || c=$(( c + 1 )); done
  echo $c
}
for (( a = 0; a < n; a += chunk )); do
  b=$(( a + chunk < n ? a + chunk : n ))
  [ "$(missing $a $b)" -eq 0 ] && continue
  rc=1
  if [ ${#gpu[@]} -gt 0 ]; then
    render $a $b gpu optix "${gpu[@]}"; rc=$?
    [ $rc -ne 0 ] && echo "$(date -u +%FT%T) frames $a..$b: GPU rc $rc, CPU" >> "$frames/render.log"
  fi
  if [ "$(missing $a $b)" -gt 0 ]; then
    render $a $b cpu oidn; rc=$?
  fi
  [ "$(missing $a $b)" -eq 0 ] || { echo "frames $a..$b not rendered (rc $rc), see $frames/render.log" >&2; exit 1; }
done
"$PY" -I "$S/finish_cycles.py" "$exp" "$frames" "$out" \
  ${CYCLES_LABEL:+--label "$CYCLES_LABEL"}
