#!/usr/bin/env bash
# SPDX-FileCopyrightText: masterkiga
# SPDX-License-Identifier: MIT
#
# Licensed under the MIT License. See LICENSE in the project root.
#
# Platynereis 72 hpf connectome study (docs/connectome-explorer/platynereis-larva.md):
# explorer import, baseline, GNAT analysis, GNAT-guided bulk reduction, random
# and shuffled controls, optimisation of the remainder, validation and export.
#
# Usage: scripts/qa/platynereis_study.sh STAGE
# Environment (defaults in brackets):
#   E    aarnn-explorer binary           [target/release/aarnn-explorer]
#   T    platynereis binary              [target/release/platynereis]
#   P    explorer project directory      [target/platynereis-explorer]
#   NET  converted networks directory    [target/platynereis-net]
#   CFG  explorer profile                [configs/explorer/platynereis.toml]
#   DATA directory with the five pinned input files (see SOURCE.md on qc01)
#   K    cells removed by the chosen GNAT bulk set (random-control size)
# Run from the repository root (the profile names the suite by relative path).
# Heavy stages ran on a 46-core Slurm node with max_worker_processes = 36;
# the profile's resources section is the only difference.
set -euo pipefail
E=${E:-target/release/aarnn-explorer}
T=${T:-target/release/platynereis}
P=${P:-target/platynereis-explorer}
NET=${NET:-target/platynereis-net}
CFG=${CFG:-configs/explorer/platynereis.toml}
SUITE=examples/explorer/tasks/platynereis_open_loop.toml
stage=${1:?stage}
mkdir -p "$NET"

convert() {   # name extra-args...
  local name=$1
  shift
  "$T" convert --config configs/connectomes/platynereis_72hpf.toml --data "$DATA" \
    --roots "$DATA/roots_project11.jsonl" --soma "$DATA/soma_project11.jsonl" \
    --out "$NET/$name.sparse.json" --report "$NET/$name.report.json" "$@"
}

case $stage in
convert)
  convert platy
  for s in 1 2 3; do convert platy-shuffle-s$s --shuffle-seed $s; done
  for s in 1 2 3; do convert platy-ens-s$s --unknown-inhibitory-fraction 0.2 --ensemble-seed $s; done
  "$T" suite --sparse "$NET/platy.sparse.json" --out "$SUITE"
  ;;
import)
  [ -d "$P" ] || "$E" project init --project "$P" --name platynereis-72hpf
  "$E" import --project "$P" --format sparse --input "$NET/platy.sparse.json" --name platy
  for s in 1 2 3; do
    "$E" import --project "$P" --format sparse --input "$NET/platy-shuffle-s$s.sparse.json" --name platy-shuffle-s$s
    "$E" import --project "$P" --format sparse --input "$NET/platy-ens-s$s.sparse.json" --name platy-ens-s$s
  done
  ;;
baseline)
  "$E" baseline --project "$P" --source platy --split development --label full-dev --reuse-compatible --config "$CFG"
  "$E" baseline --project "$P" --source platy --split locked-validation --label full-locked --reuse-compatible --config "$CFG"
  ;;
analyse)
  "$E" analyse --project "$P" --run full-dev --config "$CFG"
  ;;
bulk)
  # GNAT-guided bulk reduction at several participation thresholds.
  "$T" plan gnat-bulk --sparse "$NET/platy.sparse.json" --analysis "$P" --analysis-label full-dev-gnat \
    --source platy --split development --thresholds 0,1,3,10,30 --out "$P/plan-gnat-bulk.json" --list "$P/gnat-bulk-le0.txt"
  "$E" experiment --project "$P" --plan "$P/plan-gnat-bulk.json" --config "$CFG"
  ;;
random)
  "$T" plan random --sparse "$NET/platy.sparse.json" --source platy --split development \
    --count "${K:?K}" --seeds 1,2,3,4,5,6,7,8 --out "$P/plan-random-$K.json"
  "$E" experiment --project "$P" --plan "$P/plan-random-$K.json" --config "$CFG"
  ;;
shuffle)
  for s in 1 2 3; do
    "$E" baseline --project "$P" --source platy-shuffle-s$s --split development --label shuffle-s$s-dev --reuse-compatible --config "$CFG"
  done
  ;;
ensemble)
  for s in 1 2 3; do
    "$E" baseline --project "$P" --source platy-ens-s$s --split development --label ens-s$s-dev --reuse-compatible --config "$CFG"
  done
  ;;
optimise)
  # The bulk set as a persistent derived source; the optimiser first lowers
  # its now-disconnected cells (verified inert), then searches the rest.
  "$E" derive --project "$P" --source platy --name platy-gnat --interventions "$P/plan-gnat-chosen.json"
  "$E" baseline --project "$P" --source platy-gnat --split development --label gnat-dev --reuse-compatible --config "$CFG"
  "$E" optimise --project "$P" --source platy-gnat --config "$CFG" --select min-state-bytes
  "$E" validate --project "$P" --candidate selected --split locked-validation --config "$CFG"
  "$E" export --project "$P" --candidate selected --output "$P/bundle" --config "$CFG"
  "$E" verify-bundle --bundle "$P/bundle"
  ;;
final)
  # The union removal set scored on the intact network (development and locked).
  "$E" experiment --project "$P" --plan "$P/plan-final-dev.json" --config "$CFG"
  "$E" experiment --project "$P" --plan "$P/plan-final-locked.json" --config "$CFG"
  ;;
*)
  echo "unknown stage $stage" >&2
  exit 2
  ;;
esac
