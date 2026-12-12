#!/bin/bash
# SPDX-FileCopyrightText: masterkiga
# SPDX-License-Identifier: MIT
# One output-silence probe run of the NMDA retune study (one process).
# Usage: run_silence.sh NETWORK OUTDIR TAG ARM PATTERNS WARMUP STEPS SEED [extra probe args...]
#   ARM: legacy  -> stored (legacy-tuned) NMDA ratios under the legacy gate
#        retuned -> the network as the new release loads it (conversion on)
#        ratios:FILE -> conversion off, Mg2+ block, per-type ratios from FILE (fit candidates)
set -u
NET=$1; OUT=$2; TAG=$3; ARM=$4; P=$5; W=$6; S=$7; SEED=$8; shift 8
BIN=${BIN:-$HOME/.cache/aarnn-targets/nmda-retune/release/examples/output_silence_probe}
mkdir -p "$OUT"
[ -s "$OUT/$TAG.json" ] && { echo "skip $TAG"; exit 0; }
case "$ARM" in
  legacy) ARGS=(--no-nmda-migration --set 'aarnn_nmda_gate_model="legacy_input_sigmoid"') ;;
  retuned) ARGS=() ;;
  ratios:*) ARGS=(--no-nmda-migration --set 'aarnn_nmda_gate_model="mg_block"' --nmda-ratios "${ARM#ratios:}") ;;
  *) echo "unknown arm $ARM"; exit 2 ;;
esac
export NM_DISABLE_OPENCL=1 NM_MORPHO_ASYNC=1 RAYON_NUM_THREADS=${RAYON_NUM_THREADS:-6}
echo "$(date -u +%T) start $TAG ($ARM) W=$W S=$S seed=$SEED"
systemd-run --user --scope -q -p MemoryMax=${MEMMAX:-6G} -p MemorySwapMax=0 \
  /usr/bin/time -v "$BIN" --snapshot "$NET" --warmup "$W" --steps "$S" --seed "$SEED" \
  --patterns "$P" --report-every ${REPORT_EVERY:-100} "${ARGS[@]}" "$@" --json "$OUT/$TAG.json.tmp" \
  > "$OUT/$TAG.stdout" 2> "$OUT/$TAG.stderr"
rc=$?
[ $rc -eq 0 ] && mv "$OUT/$TAG.json.tmp" "$OUT/$TAG.json"
echo "$(date -u +%T) done $TAG rc=$rc $(grep -E 'Maximum resident' "$OUT/$TAG.stderr")"
exit $rc
