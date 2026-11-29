#!/usr/bin/env bash
# SPDX-FileCopyrightText: masterkiga
# SPDX-License-Identifier: MIT
#
# Licensed under the MIT License. See LICENSE in the project root.
#
# One closed-loop lock-step run of a C. elegans network in the MuJoCo worm
# body for the GNAT study (docs/connectome-explorer/celegans-gnat.md), then
# its gait report (crawl speed, gait, tap-evoked reversal). Thin wrapper over
# scripts/run_sim.sh; the analysis is the Rust example celegans_gnat gait.
#
#   scripts/qa/celegans_gnat_closed_loop.sh NETWORK CONFIG OUT_DIR [SECONDS]
#
# Needs target/release/{aarnn_rust,tcp_aer_ipc_bridge,aarnn-mujoco,examples/celegans_gnat}
# (see the doc for the build commands) and MuJoCo 3.17 in AARNN_MUJOCO_DIR.
# Runs inside a memory-capped user scope (NM_GNAT_MEMORY_MAX, default 6G).
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
NET="$(realpath "$1")"
CFG="$(realpath "$2")"
OUT="$3"
SECONDS_SIM="${4:-60}"
STEPS=$((SECONDS_SIM * 500))
mkdir -p "$OUT"
OUT="$(realpath "$OUT")"
SDK="${AARNN_MUJOCO_DIR:-$HOME/Developer/mujoco-3.17.0}"
cd "$ROOT"
# A heavily loaded host can miss run_sim's Start acknowledgement window; such
# a run applies no step, so retry it (up to NM_GNAT_ATTEMPTS times).
for attempt in $(seq 1 "${NM_GNAT_ATTEMPTS:-3}"); do
  rm -rf "$OUT/trace" "$OUT/run.json"
  PORT="$(python3 -I -c 'import socket; s=socket.socket(); s.bind(("127.0.0.1",0)); print(s.getsockname()[1])')"
  env NM_DISABLE_OPENCL=1 RAYON_NUM_THREADS="${RAYON_NUM_THREADS:-2}" NM_AUTO_AARNN_DEPTH=0 \
    NM_AER_REFERENCE_DATA_TIMEOUT_MS="${NM_AER_REFERENCE_DATA_TIMEOUT_MS:-60000}" NM_CLUSTER_NODES=1 \
    AARNN_MUJOCO_DIR="$SDK" LD_LIBRARY_PATH="$SDK/lib${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}" \
    NM_MUJOCO_BIN="${NM_MUJOCO_BIN:-$ROOT/target/release/aarnn-mujoco}" \
    systemd-run --user --scope -q -p MemoryMax="${NM_GNAT_MEMORY_MAX:-6G}" -p MemorySwapMax=0 \
    bash scripts/run_sim.sh --sim mujoco --robots celegans=1 --no-build \
      --tcp-base-port "$PORT" --tcp-ready-timeout 300 --headless --steps "$STEPS" --lockstep \
      --output "$OUT/run.json" --trace "$OUT/trace" --trace-every 20 \
      --network-map "celegans_0=$NET" --config-map "celegans_0=$CFG" > "$OUT/run.log.$attempt" 2>&1 || true
  cp "$OUT/run.log.$attempt" "$OUT/run.log"
  if [ -s "$OUT/trace/celegans_0.jsonl" ] && python3 -I -c 'import json,sys; w=json.load(open(sys.argv[1]))["worlds"][0]; sys.exit(0 if w.get("status")=="pass" and w.get("applied",0)>0 else 1)' "$OUT/run.json" 2>/dev/null; then
    break
  fi
  echo "attempt $attempt applied no step; retrying" >&2
done
"$ROOT/target/release/examples/celegans_gnat" gait --trace "$OUT/trace/celegans_0.jsonl" --out "$OUT/gait.json" > /dev/null
python3 -I -c 'import json,sys; g=json.load(open(sys.argv[1])); print(json.dumps({k:g[k] for k in ("net_move_L","speed_L_s","forward_time_fraction","dv_muscle_correlation","taps_reversed")}|{"wave":g["wave"]}))' "$OUT/gait.json"
