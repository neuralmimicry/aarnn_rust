#!/usr/bin/env bash
# SPDX-FileCopyrightText: masterkiga
# SPDX-License-Identifier: MIT
#
# Licensed under the MIT License. See LICENSE in the project root.
#
# The load peak declared for each checkpoint by release #194 (what runs now)
# and by this tree, per load-path capability set, before a rollout: a
# checkpoint whose new peak no host's load budget can take becomes
# unplaceable at its next restart.
#
#   scripts/qa/load_peak_old_vs_new.sh <checkpoint.json>...
#
# Release #194 declared one peak to every worker. This tree declares, to a
# worker that reports every load-path bit (set 3, this release), the peak of
# its own path; to any other (set 0: a #194 worker during the rollout) the
# legacy path's peak. Sets 1 and 2 are builds that never ran; they are
# listed by `load_peak_report` itself.
#
# It builds two examples once, in release with all features (as the
# images are): `load_peak_report` in this tree, and a five-line example on
# release #194's API in a detached worktree of OLD_REV. Each reads a
# checkpoint in one streaming pass, holding only its metadata.
#
# Cost: two full release builds of the crate with --all-features (tens of
# minutes each, several GB of target dir apiece), unless NEW_BIN/OLD_BIN
# are given. --all-features links the optional system libraries (OpenCL,
# among others): build where the images are built, or on a host with their
# development packages installed. An existing $WORK/old must be a worktree
# at OLD_REV: the script refuses to build any other revision as the old one.
#
# Environment:
#   OLD_REV         the release to compare with (default a6ed6788, #194)
#   WORK            work directory (default ${TMPDIR:-/tmp}/load-peak-compare):
#                   the old worktree, its target dir and the outputs
#   NEW_BIN/OLD_BIN prebuilt binaries: skip the builds
#   CARGO_TARGET_DIR  this tree's target dir (default <repo>/target)
#
# The old worktree stays for the next run; remove it with
#   git worktree remove "$WORK/old"
set -euo pipefail

if (($# == 0)) || [[ "$1" == "-h" || "$1" == "--help" ]]; then
  sed -n '7,40p' "$0" | sed 's/^# \{0,1\}//'
  exit 2
fi

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
old_rev="${OLD_REV:-a6ed6788}"
work="${WORK:-${TMPDIR:-/tmp}/load-peak-compare}"
mkdir -p "$work"

if [[ -z "${NEW_BIN:-}" ]]; then
  (cd "$repo_root" && cargo build --release --locked --all-features --example load_peak_report)
  NEW_BIN="${CARGO_TARGET_DIR:-$repo_root/target}/release/examples/load_peak_report"
fi

if [[ -z "${OLD_BIN:-}" ]]; then
  if [[ ! -d "$work/old" ]]; then
    git -C "$repo_root" worktree add --detach "$work/old" "$old_rev"
  fi
  # A worktree left by a run against another OLD_REV (or moved since) is
  # not the release asked for: refuse rather than compare with it.
  want="$(git -C "$repo_root" rev-parse --verify "${old_rev}^{commit}")"
  have="$(git -C "$work/old" rev-parse --verify HEAD 2>/dev/null || true)"
  if [[ "$have" != "$want" ]]; then
    echo "error: $work/old is at ${have:-no commit}, not OLD_REV $old_rev ($want)." >&2
    echo "Remove it (git worktree remove \"$work/old\") or set WORK elsewhere." >&2
    exit 1
  fi
  cat >"$work/old/examples/load_peak_old.rs" <<'RUST'
//! What release #194 declared for each checkpoint: path, payload bytes,
//! declared peak, modelled steady heap (tab-separated).
use aarnn_rust::runner::{decode_snapshot_metadata_from_path, estimate_runner_memory};

fn main() -> anyhow::Result<()> {
    for path in std::env::args().skip(1) {
        let payload = std::fs::metadata(&path)?.len();
        let meta = decode_snapshot_metadata_from_path(std::path::Path::new(&path))?;
        let estimate = estimate_runner_memory(&meta, payload);
        println!(
            "{path}\t{payload}\t{}\t{}",
            estimate.worker_load_peak(payload),
            estimate.steady
        );
    }
    Ok(())
}
RUST
  (cd "$work/old" && CARGO_TARGET_DIR="$work/target-old" \
    cargo build --release --locked --all-features --example load_peak_old)
  OLD_BIN="$work/target-old/release/examples/load_peak_old"
fi

"$OLD_BIN" "$@" >"$work/old.tsv"
"$NEW_BIN" --json "$@" >"$work/new.jsonl"

python3 -I - "$work/old.tsv" "$work/new.jsonl" <<'PY'
import json
import sys

GIB = float(1 << 30)
old = {}
with open(sys.argv[1]) as lines:
    for line in lines:
        path, payload, declared, steady = line.rstrip("\n").split("\t")
        old[path] = (int(payload), int(declared), int(steady))
print(
    f"{'checkpoint':<60} {'payload':>9} {'#194':>9} {'set 0':>9} {'set 3':>9}"
    f" {'set 0/#194':>10} {'set 3/#194':>10}   (GiB declared; set 0: a #194 worker,"
    " set 3: this release)"
)
with open(sys.argv[2]) as lines:
    for line in lines:
        row = json.loads(line)
        path = row["checkpoint"]
        sets = {entry["set"]: entry["declared_bytes"] for entry in row["sets"]}
        before = old.get(path, (row["payload_bytes"], 0, 0))[1]
        ratio = lambda after: f"{after / before:>10.2f}" if before else f"{'-':>10}"
        print(
            f"{path[-60:]:<60} {row['payload_bytes'] / GIB:>9.2f} {before / GIB:>9.2f}"
            f" {sets[0] / GIB:>9.2f} {sets[3] / GIB:>9.2f} {ratio(sets[0])} {ratio(sets[3])}"
        )
PY
echo "(raw: $work/old.tsv, $work/new.jsonl)"
