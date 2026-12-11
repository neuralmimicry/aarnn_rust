#!/bin/bash
# SPDX-FileCopyrightText: masterkiga
# SPDX-License-Identifier: MIT
# Check B: C. elegans depth probe (open loop, scripted protocol), legacy vs retuned.
# Usage: run_celegans.sh NETWORK TAG OUTDIR
set -u
NET=$1; NAME=$2; OUT=$3
BIN=${BIN:-$HOME/.cache/aarnn-targets/nmda-retune/release/examples/celegans_depth_probe}
mkdir -p "$OUT"
export NM_DISABLE_OPENCL=1 NM_MORPHO_ASYNC=0 RAYON_NUM_THREADS=4
for depth in 5 3; do for seed in 7 11 13; do for arm in legacy retuned; do
  tag=${NAME}_d${depth}_${arm}_s${seed}
  [ -s "$OUT/$tag.json" ] && continue
  if [ "$arm" = legacy ]; then
    ARGS=(--no-nmda-migration --set 'aarnn_nmda_gate_model="legacy_input_sigmoid"')
  else
    ARGS=()
  fi
  systemd-run --user --scope -q -p MemoryMax=4G -p MemorySwapMax=0 timeout 1800 "$BIN" --network "$NET" \
    --depth $depth --ms 4000 --seed $seed --no-raster "${ARGS[@]}" --out "$OUT/$tag.json" > "$OUT/$tag.log" 2>&1
  echo "$(date -u +%T) $tag rc=$? $(grep -E '^depth=' "$OUT/$tag.log" | tail -1)"
done; done; done
