#!/bin/bash
# Round 2 batch, all on qc04 (qc00 also hosts the ARM64 GitHub Actions runner,
# outside Slurm, so it is not used for timing): E3 strong/weak x3, then join/leave.
cd ~/aarnn-cluster-test/multinet
wait_clear() {  # no other agent's dphys job on qc00/qc04 while timing
  while squeue -h -t R -o "%j %N" | grep -E "^dphys" | grep -qE "qc0[04]"; do echo "$(date -u +%T) waiting: dphys on qc00/qc04"; sleep 60; done
}
# Memory guard: keep at least 8 GB available on the host; if it falls below,
# cancel the current run's own jobs (listed in its jobs file) and note it.
( while sleep 10; do
    a=$(awk '/MemAvailable/ {print int($2/1048576)}' /proc/meminfo)
    if [ "$a" -lt 8 ]; then
      d=$(ls -td results/e3b/*/ 2>/dev/null | head -1)
      [ -n "$d" ] && [ -f "$d/jobs" ] && scancel $(cat "$d/jobs") && echo "$(date -u +%T) memory guard: ${a} GB available, cancelled $d" | tee -a "$d/memguard"
    fi
  done ) & GUARD=$!
trap 'kill $GUARD 2>/dev/null' EXIT
for rep in 1 2 3; do
  for cfg in "s1 e3i-strong.json w1@qc04" "s2 e3i-strong.json w1@qc04 w2@qc04" "s4 e3i-strong.json w1@qc04 w2@qc04 w3@qc04 w4@qc04" \
             "w1 e3i-weak-1.json w1@qc04" "w2 e3i-weak-2.json w1@qc04 w2@qc04" "w4 e3i-weak-4.json w1@qc04 w2@qc04 w3@qc04 w4@qc04"; do
    set -- $cfg; name=$1; spec=$2; shift 2
    wait_clear; echo "$(date -u +%T) run $name-r$rep"
    run/e3b.sh $name-r$rep $spec "$*"; sleep 5
  done
done
wait_clear; run/e3j.sh join-r1
echo R2_DONE
