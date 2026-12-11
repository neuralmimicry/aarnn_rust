#!/bin/bash
# SPDX-FileCopyrightText: masterkiga
# SPDX-License-Identifier: MIT
# Check A: output-silence probe, production shared-brain snapshot, legacy vs mg_block.
# Usage: run_a.sh PATTERN WARMUP STEPS SEEDS...   (runs sequentially, one process at a time)
set -u
P=$1; W=$2; S=$3; shift 3
BIN=$HOME/.cache/aarnn-targets/nmda-recheck/release/examples/output_silence_probe
SNAP=$HOME/.cache/aarnn-nmda-recheck/snap/shared.snapshot.json
OUT=$HOME/.cache/aarnn-nmda-recheck/out/silence/${P}_long
mkdir -p "$OUT"
export NM_DISABLE_OPENCL=1 NM_MORPHO_ASYNC=1 RAYON_NUM_THREADS=${RAYON_NUM_THREADS:-12}
for seed in "$@"; do
  for arm in legacy_input_sigmoid mg_block; do
    tag=${arm%%_*}_s${seed}
    [ -s "$OUT/$tag.json" ] && continue
    echo "$(date -u +%T) start $tag W=$W S=$S"
    systemd-run --user --scope -q -p MemoryMax=12G -p MemorySwapMax=0 \
      /usr/bin/time -v "$BIN" --snapshot "$SNAP" --warmup "$W" --steps "$S" --seed "$seed" \
      --patterns "$P" --report-every 100 --set "aarnn_nmda_gate_model=\"$arm\"" --json "$OUT/$tag.json.tmp" \
      > "$OUT/$tag.stdout" 2> "$OUT/$tag.stderr"
    rc=$?
    [ $rc -eq 0 ] && mv "$OUT/$tag.json.tmp" "$OUT/$tag.json"
    echo "$(date -u +%T) done $tag rc=$rc $(grep -E 'Maximum resident' "$OUT/$tag.stderr")"
  done
done
