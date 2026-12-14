#!/bin/bash
# e3.sh RUN SPEC "w1@qc00 w2@qc04 ..." [MEASURE_S]
# Strong/weak scaling run: workers with CPUS each (default 4), placement
# waits for all of them, depth control off, rates from the sample file.
set -u
BASE=$HOME/aarnn-cluster-test/multinet; cd "$BASE" || exit 1
RUN=$1; SPEC=$2; WORKERS=$3; MEASURE=${4:-180}
CPUS=${CPUS:-4}; WMEM=${WMEM:-3G}; WCAP=${WCAP:-2800}
OUT=$BASE/results/e3/$RUN; mkdir -p "$OUT"
PROBE=$BASE/bin/aarnn-multinet-probe
H=${HOST:-qc04}; declare -A IPS=([qc00]=192.168.1.60 [qc04]=192.168.1.64)
ORCH=${IPS[$H]}:51051
log() { echo "{\"t\": $(date +%s%3N), \"event\": \"$1\"}" | tee -a "$OUT/events.jsonl"; }
n=$(echo $WORKERS | wc -w)
o=$(sbatch --parsable -J mn-orch -w $H -c 2 --mem=3G -t 01:00:00 -o "$OUT/orch.log" \
    --export=ALL,NM_DISTRIBUTED_AUTOSTART=0,NM_PLACEMENT_MIN_NODES=$n,NM_PLACEMENT_QUORUM_WAIT_S=300${ORCH_ENV:+,$ORCH_ENV} \
    run/orch.sh 51051 ${IPS[$H]} 2800 "specs/$SPEC")
jobs="$o"; ids=""; port=51061
for spec in $WORKERS; do
  id=${spec%@*}; h=${spec#*@}
  j=$(sbatch --parsable -J mn-$id -w $h -c $CPUS --mem=$WMEM -t 01:00:00 -o "$BASE/logs/e3-$RUN-$id.log" --export=ALL,NM_AUTO_AARNN_DEPTH=0${WORKER_ENV:+,$WORKER_ENV} run/worker.sh $id $port ${IPS[$h]} $ORCH $WCAP)
  jobs="$jobs $j"; ids="$ids $id"; port=$((port + 1))
done
echo "$jobs" > "$OUT/jobs"
SAMPLER=""
cleanup() { [ -n "$SAMPLER" ] && kill "$SAMPLER" 2>/dev/null; scancel $jobs 2>/dev/null; log end; }
trap cleanup EXIT
log submitted
for i in $(seq 1 600); do
  $PROBE status --orch $ORCH 2>/dev/null | python3 run/ready.py "specs/$SPEC" $ids 2>/dev/null && break
  sleep 1
done
log loaded
nets=$(python3 -c "import json;print(' '.join(s['network_id'] for s in json.load(open('specs/$SPEC'))))")
for x in $nets; do run/ctl.sh $ORCH "$x" start >> "$OUT/ctl.log" 2>&1; done
log started
$PROBE sample --orch $ORCH --out "$OUT/sample.jsonl" --seconds "$MEASURE" --every-ms 1000
log sampled
$PROBE rates "$OUT/sample.jsonl" --from-s 30 --to-s 150 > "$OUT/rates.json" 2>&1
cat "$OUT/rates.json" | head -c 600; echo
