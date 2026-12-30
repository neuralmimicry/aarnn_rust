#!/bin/bash
# e4.sh RUN NET_ID FILE CAP_MB [WORKER_ENV] : one preloading worker hosts a large network.
set -u
BASE=$HOME/aarnn-cluster-test/multinet; cd "$BASE" || exit 1
RUN=$1; NET=$2; FILE=$3; CAP=$4; WENV=${5:-}
OUT=$BASE/results/e4/$RUN; mkdir -p "$OUT"
PROBE=$BASE/bin/aarnn-multinet-probe
. "$BASE/run/site.sh"
ORCH=$(addr "$MULTINET_HOST_A"):51051
log() { echo "{\"t\": $(date +%s%3N), \"event\": \"$1\"}" | tee -a "$OUT/events.jsonl"; }
python3 -c "import json;json.dump([{'network_id':'$NET','network_path':'$BASE/nets/$FILE'}],open('$OUT/spec.json','w'))"
MEMG=$(( CAP / 1024 + 1 ))G
o=$(sbatch --parsable -J mn-orch -w "$MULTINET_HOST_A" -c 2 --mem=3G -t 01:00:00 -o "$OUT/orch.log" \
    --export=ALL,BRAIN=$NET run/orch.sh 51051 "${ORCH%:*}" 2800 "$OUT/spec.json")
w=$(sbatch --parsable -J mn-w1 -w "$MULTINET_HOST_A" -c 8 --mem=$MEMG -t 01:00:00 -o "$OUT/w1.log" \
    --export=ALL,BRAIN=$NET,NM_PRELOAD_NODE_NETWORK=1,NM_AUTO_AARNN_DEPTH=0${WENV:+,$WENV} \
    run/worker.sh w1 51061 "${ORCH%:*}" "$ORCH" "$CAP" --network "$BASE/nets/$FILE")
echo "$o $w" > "$OUT/jobs"
SAMPLER=""
cleanup() { [ -n "$SAMPLER" ] && kill "$SAMPLER" 2>/dev/null; scancel "$o" "$w" 2>/dev/null; log end; }
trap cleanup EXIT
log submitted
# RSS of the worker process every second, from the start (load included).
( while squeue -h -j "$w" | grep -q .; do
    pid=$(pgrep -u "$USER" -f "[n]ode-id w1 --grpc-addr 0.0.0.0:51061" | head -1)
    avail=$(awk '/^MemAvailable/{print int($2/1024)}' /proc/meminfo)
    [ -n "$pid" ] && echo "$(date +%s%3N) $(awk '/^VmRSS/{print $2}' /proc/$pid/status 2>/dev/null) $avail"
    if [ "$avail" -lt "${MIN_AVAIL_MB:-8192}" ]; then
      echo "$(date +%s%3N) host MemAvailable ${avail} MB below floor; stopping" >> "$OUT/events.jsonl"
      scancel "$w"
    fi
    sleep 1
  done ) > "$OUT/rss.txt" 2>/dev/null &
for i in $(seq 1 1500); do
  $PROBE status --orch $ORCH 2>/dev/null | python3 run/ready.py "$OUT/spec.json" w1 2>/dev/null && break
  squeue -h -j "$w" | grep -q . || { log worker_gone; exit 1; }
  sleep 1
done
log loaded
$PROBE sample --orch $ORCH --out "$OUT/sample.jsonl" --seconds "${STEADY_S:-180}" --every-ms 2000
log sampled
