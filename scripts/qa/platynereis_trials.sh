#!/usr/bin/env bash
# SPDX-FileCopyrightText: masterkiga
# SPDX-License-Identifier: MIT
#
# Licensed under the MIT License. See LICENSE in the project root.
#
# Closed-loop larva trials of one network, one process per seed, in parallel
# (docs/connectome-explorer/platynereis-larva.md, section 5).
#
# Usage: scripts/qa/platynereis_trials.sh LABEL SOURCE SEEDS [REMOVE_LIST]
#   LABEL        output name: $OUT/LABEL-s<seed>.json, then merged $OUT/LABEL.json
#   SOURCE       explorer source in $P (or "brainless")
#   SEEDS        comma-separated trial seeds
#   REMOVE_LIST  optional file of neuron IDs to remove (lowered before the run)
# Environment: TR (trials binary), P (explorer project), SPARSE (converted
# network for the output binding), OUT (directory), AARNN_MUJOCO_DIR, and
# NETWORK (a native snapshot file used instead of the project source).
set -euo pipefail
label=${1:?label}
source=${2:?source}
seeds=${3:?seeds}
remove=${4:-}
TR=${TR:-target/release/platynereis-trials}
P=${P:-target/platynereis-explorer}
SPARSE=${SPARSE:-target/platynereis-net/platy.sparse.json}
OUT=${OUT:-target/qa/platynereis/trials}
MODEL=sim/content/embodiments/generated/platynereis_larva.xml
export LD_LIBRARY_PATH=${AARNN_MUJOCO_DIR:-/home/pbisaacs/Developer/mujoco-3.17.0}/lib
# Deterministic serial network steps (as the explorer's workers).
export NM_SIM_PAR_MAX_WORKERS=1 RAYON_NUM_THREADS=1
mkdir -p "$OUT"
pids=()
for s in ${seeds//,/ }; do
  args=(--model "$MODEL" --seeds "$s" --out "$OUT/$label-s$s.json" --label "$label" --trajectory)
  if [ "$source" = brainless ]; then
    args+=(--brainless)
  else
    if [ -n "${NETWORK:-}" ]; then
      args+=(--network "$NETWORK" --sparse "$SPARSE")
    else
      args+=(--project "$P" --source "$source" --sparse "$SPARSE")
    fi
    [ -n "$remove" ] && args+=(--remove "$remove")
  fi
  "$TR" "${args[@]}" > "$OUT/$label-s$s.log" 2>&1 &
  pids+=($!)
done
rc=0
for p in "${pids[@]}"; do wait "$p" || rc=1; done
echo "trials $label rc=$rc"
exit $rc
