#!/usr/bin/env bash
# SPDX-FileCopyrightText: masterkiga
# SPDX-License-Identifier: MIT
#
# Licensed under the MIT License. See LICENSE in the project root.
#
# Bit-identity check for representation-only changes to `Runner`: build
# examples/runner_equivalence at a base revision (default origin/main) and
# at the working tree, run both with the same arguments, and compare the
# spike-train, state and snapshot digests. Exits 1 when they differ.
#
# Usage:
#   scripts/qa/runner_equivalence.sh [--base REV] [--keep] -- <probe args>
#
# Examples (the runs of the runner memory change, 10-11 Dec 2026):
#   # (a) a production snapshot, 200 steps with growth/plasticity as stored
#   RUN_PREFIX="systemd-run --user --scope -q -p MemoryMax=14G -p MemorySwapMax=0" \
#     scripts/qa/runner_equivalence.sh -- --snapshot shared.snapshot.json --steps 200
#   # (b) a small network whose growth and morphology change structure
#   #     (neuron births, synapse formation) during the run
#   scripts/qa/runner_equivalence.sh -- --default-config --steps 2000 \
#     --set num_hidden_layers=2 --set num_hidden_per_layer_initial=48 \
#     --set growth_enabled=true --set use_morphology=true \
#     --set morpho_growth_enabled=true --set use_aarnn_delays=true \
#     --set neuron_removal_delay_ms=40
#
# A network built without morphology draws its initial weights from an
# unseeded generator: export its start once with the working-tree probe
# (`--steps 0 --export start.json`) and pass `--snapshot start.json`.
#
# Environment: CARGO_TARGET_DIR (default target/equivalence; the base and
# the working tree build in its base/ and head/ subdirectories, because
# both trees map to the same artifacts and cargo's mtime fingerprint would
# hand one side's binary back to the other), FEATURES (default
# growth3d,morpho), RUN_PREFIX (for example a memory-capped systemd-run
# scope for multi-GB snapshots). NM_MORPHO_ASYNC=0 keeps morphology on the
# stepping thread so both runs are deterministic.
set -euo pipefail
repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
cd "$repo_root"

base=origin/main
keep=0
while (($#)); do
  case "$1" in
    --base) base="$2"; shift 2 ;;
    --keep) keep=1; shift ;;
    --) shift; break ;;
    *) echo "usage: $0 [--base REV] [--keep] -- <runner_equivalence args>" >&2; exit 2 ;;
  esac
done
(($#)) || { echo "no probe arguments (see the header)" >&2; exit 2; }

features="${FEATURES:-growth3d,morpho}"
target_root="${CARGO_TARGET_DIR:-$repo_root/target/equivalence}"
export NM_MORPHO_ASYNC=0
work="$(mktemp -d)"
base_tree="$work/base"
cleanup() {
  git -C "$repo_root" worktree remove --force "$base_tree" >/dev/null 2>&1 || true
  ((keep)) || rm -rf "$work"
}
trap cleanup EXIT

git worktree add --detach "$base_tree" "$base" >/dev/null
# The base may predate the probe: run the same probe source on both sides.
cp examples/runner_equivalence.rs "$base_tree/examples/runner_equivalence.rs"

build() {
  (cd "$1" && CARGO_TARGET_DIR="$target_root/$3" \
    cargo build --release --features "$features" --example runner_equivalence)
  cp "$target_root/$3/release/examples/runner_equivalence" "$2"
}
build "$base_tree" "$work/probe-base" base
build "$repo_root" "$work/probe-head" head
if cmp -s "$work/probe-base" "$work/probe-head"; then
  echo "note: the base and head probes are the same binary" >&2
fi

run_probe() {
  local bin="$1" out="$2"
  shift 2
  # shellcheck disable=SC2086
  if ! ${RUN_PREFIX:-} "$bin" "$@" --out "$out" >"$out.log" 2>&1; then
    tail -20 "$out.log" >&2
    exit 1
  fi
}
run_probe "$work/probe-base" "$work/base.json" "$@"
run_probe "$work/probe-head" "$work/head.json" "$@"

python3 - "$work/base.json" "$work/head.json" "$base" <<'EOF'
import json, sys
a = json.load(open(sys.argv[1]))
b = json.load(open(sys.argv[2]))
print(f"base {sys.argv[3]}: {json.dumps(a['digests'])}")
print(f"head working tree: {json.dumps(b['digests'])}")
for k in ("steps", "t", "hidden_spikes", "layers_start", "layers_end", "neuron_births",
          "neuron_removals", "morph_synapses", "structure_events", "snapshot_json_bytes"):
    print(f"  {k}: {json.dumps(a.get(k))}" + ("" if a.get(k) == b.get(k) else f" != {json.dumps(b.get(k))}"))
print(f"  step_ms base {a['step_ms']} head {b['step_ms']}")
same = a["digests"] == b["digests"]
print("IDENTICAL" if same else "DIFFERENT")
sys.exit(0 if same else 1)
EOF
