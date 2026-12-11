#!/bin/bash
# SPDX-FileCopyrightText: masterkiga
# SPDX-License-Identifier: MIT
# Checks C and D: legacy and retuned arms of one network, seed by seed, the
# two arms of a seed in parallel (two probe processes; run nothing else).
# Usage: run_pairs.sh NETWORK OUTDIR PATTERNS WARMUP STEPS "SEEDS" [extra probe args...]
# Writes OUTDIR/legacy_s<seed>.json and OUTDIR/retuned_s<seed>.json.
set -u
NET=$1; OUT=$2; P=$3; W=$4; S=$5; SEEDS=$6; shift 6
HERE=$(cd "$(dirname "$0")" && pwd)
for seed in $SEEDS; do
  bash "$HERE/run_silence.sh" "$NET" "$OUT" "legacy_s$seed" legacy "$P" "$W" "$S" "$seed" "$@" &
  a=$!
  bash "$HERE/run_silence.sh" "$NET" "$OUT" "retuned_s$seed" retuned "$P" "$W" "$S" "$seed" "$@" &
  b=$!
  wait $a; wait $b
done
