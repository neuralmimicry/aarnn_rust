#!/bin/bash
# e3b.sh RUN SPEC "w1@qc04 w2@qc00 ..." [MEASURE_S]
# Round 2 scaling run, driven from the orchestrator host (qc04): per-network
# pools, single-target networks, placement waits for every worker, then is
# frozen (NM_PLACEMENT_FREEZE_FILE) for the whole measurement.
set -u
BASE=$HOME/aarnn-cluster-test/multinet; cd "$BASE" || exit 1
RUN=$1; SPEC=$2; WORKERS=$3; MEASURE=${4:-180}
CPUS=${CPUS:-4}; WMEM=${WMEM:-3G}; WCAP=${WCAP:-2800}
OUT=$BASE/results/e3b/$RUN; mkdir -p "$OUT"; rm -f "$OUT/freeze"
PROBE=$BASE/bin-final/aarnn-multinet-probe
export AARNN_BIN=$BASE/bin-final/aarnn_rust
H=${HOST:-qc04}; declare -A IPS=([qc00]=192.168.1.60 [qc04]=192.168.1.64)
ORCH=${IPS[$H]}:51051
log() { echo "{\"t\": $(date +%s%3N), \"event\": \"$1\"}" | tee -a "$OUT/events.jsonl"; }
n=$(echo $WORKERS | wc -w)
o=$(sbatch --parsable -J mn-orch -w $H -c 2 --mem=3G -t 01:00:00 -o "$OUT/orch.log" \
    --export=ALL,NM_PLACEMENT_MIN_NODES=$n,NM_PLACEMENT_QUORUM_WAIT_S=600,NM_PLACEMENT_FREEZE_FILE=$OUT/freeze,NM_PRIMARY_LOAD_GRACE_SECS=${LOAD_GRACE_S:-600}${ORCH_ENV:+,$ORCH_ENV} \
    run/orch.sh 51051 ${IPS[$H]} 2800 "specs/$SPEC")
jobs="$o"; ids=""; port=51061
for spec in $WORKERS; do
  id=${spec%@*}; h=${spec#*@}
  j=$(sbatch --parsable -J mn-$id -w $h -c $CPUS --mem=$WMEM -t 01:00:00 -o "$BASE/logs/e3b-$RUN-$id.log" \
      --export=ALL,NM_AUTO_AARNN_DEPTH=0,NM_NETWORK_THREAD_POOLS=1${WORKER_ENV:+,$WORKER_ENV} run/worker.sh $id $port ${IPS[$h]} $ORCH $WCAP)
  jobs="$jobs $j"; ids="$ids $id"; port=$((port + 1))
done
echo "$jobs" > "$OUT/jobs"
cleanup() { scancel $jobs 2>/dev/null; log end; }
trap cleanup EXIT
log submitted
N=$(python3 -c "import json;print(len(json.load(open('specs/$SPEC'))))")
export READY_MIN_PER_NODE=$((N / n)) READY_UNIQUE=1
for i in $(seq 1 900); do
  $PROBE status --orch $ORCH 2>/dev/null | python3 run/ready.py "specs/$SPEC" $ids 2>/dev/null && break
  sleep 1
done
$PROBE status --orch $ORCH > "$OUT/placement.json" 2>/dev/null
log loaded
touch "$OUT/freeze"; log frozen
nets=$(python3 -c "import json;print(' '.join(s['network_id'] for s in json.load(open('specs/$SPEC'))))")
for x in $nets; do run/ctl.sh $ORCH "$x" start >> "$OUT/ctl.log" 2>&1; done
log started
$PROBE sample --orch $ORCH --out "$OUT/sample.jsonl" --seconds "$MEASURE" --every-ms 1000
log sampled
$PROBE rates "$OUT/sample.jsonl" --from-s 30 --to-s 150 > "$OUT/rates.json" 2>&1
rm -f "$OUT/freeze"
head -c 400 "$OUT/rates.json"; echo
