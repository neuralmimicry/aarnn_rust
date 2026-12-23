#!/usr/bin/env bash
# SPDX-FileCopyrightText: masterkiga
# SPDX-License-Identifier: MIT
# closed_loop.sh OUT_DIR SECONDS FEMALE_NET MALE_NET [WORLD_BIN] [extra brains args...]
# Env: THREADS, MEM, TMO, LABELS (dir of female_labels.json/male_labels.json) or
# FEMALE_LABELS/MALE_LABELS (files), CARGO_TARGET_DIR, PLACEMENT (the world's --placement
# "xf yf yawf xm ym yawm", model m and rad; default "0 0 0 -0.0215 0.002 0").
# Resumable with --checkpoint-every S --resume (see examples/fly_pair_brains.rs): the same
# command goes on from the newest checkpoint, and does nothing once the run is complete.
set -u
W=${W:-$(cd "$(dirname "${BASH_SOURCE[0]}")/../../.." && pwd)}
out=$1; secs=$2; fnet=$3; mnet=$4; world=${5:-$W/target/flyshow/bin/fly_pair_world}
shift 5 2>/dev/null || shift $#
mkdir -p "$out/neuromod_trace"
cd "$W" || exit 1
RAYON_NUM_THREADS=${THREADS:-8} NM_NEUROMOD_TRACE_DIR="$out/neuromod_trace" NM_MORPHO_ASYNC=0 NM_AUTO_AARNN_DEPTH=0 NM_DISABLE_OPENCL=1 \
systemd-run --user --scope -q --slice-inherit -p MemoryMax=${MEM:-24G} nice -n 10 timeout ${TMO:-36000} \
  "${CARGO_TARGET_DIR:-$W/target}/release/examples/fly_pair_brains" \
  --female "$fnet" --male "$mnet" --world "$world" \
  --model sim/mujoco/drosophila_melanogaster/fly_pair_arena.xml \
  --female-labels "${FEMALE_LABELS:-${LABELS:-target/flyshow}/female_labels.json}" \
  --male-labels "${MALE_LABELS:-${LABELS:-target/flyshow}/male_labels.json}" \
  --out "$out" --seconds "$secs" --seed 7 --placement ${PLACEMENT:-0 0 0 -0.0215 0.002 0} "$@" >> "$out/brains.log" 2>&1
rc=$?
echo "rc=$rc" >> "$out/brains.log"
exit $rc
