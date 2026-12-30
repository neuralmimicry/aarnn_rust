#!/bin/bash
# Capacity provider for the test (NM_AUTOSCALE_SCALE_OUT_CMD): submits one
# worker as a Slurm job and prints the job id as the ticket. Hosts are tried
# in the order of SCALE_HOSTS (default MULTINET_HOST_B then MULTINET_HOST_A).
BASE=$HOME/aarnn-cluster-test/multinet
. "$BASE/run/site.sh"
HOSTS=${SCALE_HOSTS:-$MULTINET_HOST_B $MULTINET_HOST_A}
CPUS=${SCALE_CPUS:-4}
CAP_MB=${SCALE_CAP_MB:-3500}
MEM=${SCALE_MEM:-4G}
n=$(( $(cat "$BASE/run/scale.counter" 2>/dev/null || echo 0) + 1 ))
echo "$n" > "$BASE/run/scale.counter"
PORT=$(( 51080 + n ))
NODE=${AARNN_CAPACITY_NODE_ID:-auto-$n}
for h in $HOSTS; do
  # At most SCALE_PER_HOST provisioned test workers per host.
  running=$(squeue -h -u "$USER" -w "$h" -n mn-auto -o %i 2>/dev/null | wc -l)
  [ "$running" -ge "${SCALE_PER_HOST:-1}" ] && continue
  job=$(sbatch --parsable --job-name=mn-auto --nodelist="$h" --cpus-per-task="$CPUS" \
        --mem="$MEM" --time=02:00:00 --output="$BASE/logs/auto-$NODE-%j.log" \
        --export=ALL,NM_PRELOAD_NODE_NETWORK=0 \
        "$BASE/run/worker.sh" "$NODE" "$PORT" "$(addr "$h")" "$AARNN_CAPACITY_ORCHESTRATOR" "$CAP_MB" 2>&1) || continue
  echo "[scale-out] $(date -u +%T) node $NODE request $AARNN_CAPACITY_REQUEST_ID network $AARNN_CAPACITY_NETWORK host $h job $job" >> "$BASE/logs/provider.log"
  echo "${job%%;*}"
  exit 0
done
echo "[scale-out] $(date -u +%T) no host free for $NODE" >> "$BASE/logs/provider.log"
exit 1
