#!/bin/bash
# SPDX-FileCopyrightText: masterkiga
# SPDX-License-Identifier: MIT
# Check D: C. elegans depth probe (open loop, scripted protocol), legacy vs mg_block.
set -u
BIN=$HOME/.cache/aarnn-targets/nmda-recheck/release/examples/celegans_depth_probe
NET=$HOME/.cache/aarnn-nmda-recheck/nets/network_celegans_frozen.json
OUT=$HOME/.cache/aarnn-nmda-recheck/out/celegans; mkdir -p $OUT
export NM_DISABLE_OPENCL=1 NM_MORPHO_ASYNC=0 RAYON_NUM_THREADS=4
for depth in 5 3; do for seed in 7 11 13; do for arm in legacy_input_sigmoid mg_block; do
  tag=d${depth}_${arm%%_*}_s${seed}
  [ -s $OUT/$tag.json ] && continue
  systemd-run --user --scope -q -p MemoryMax=4G -p MemorySwapMax=0 timeout 900 "$BIN" --network "$NET" --depth $depth --ms 4000 --seed $seed --no-raster \
    --set "aarnn_nmda_gate_model=\"$arm\"" --out $OUT/$tag.json > $OUT/$tag.log 2>&1
  echo "$(date -u +%T) $tag rc=$? $(grep -E '^depth=' $OUT/$tag.log | tail -1)"
done; done; done
