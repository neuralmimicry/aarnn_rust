#!/bin/bash
# e0.sh RUN SPEC CPUS SECONDS : calibration, one worker, depth control off.
set -u
BASE=$HOME/aarnn-cluster-test/multinet; cd "$BASE" || exit 1
RUN=$1; SPEC=$2; CPUS=$3; SECS=$4
OUT=$BASE/results/e0/$RUN; mkdir -p "$OUT"
PROBE=$BASE/bin/aarnn-multinet-probe
H=${HOST:-qc00}; declare -A IPS=([qc00]=192.168.1.60 [qc04]=192.168.1.64); IP=${IPS[$H]}
ORCH=$IP:51051
log() { echo "{\"t\": $(date +%s%3N), \"event\": \"$1\"}" | tee -a "$OUT/events.jsonl"; }
o=$(sbatch --parsable -J mn-orch -w $H -c 2 --mem=3G -t 01:00:00 -o "$OUT/orch.log" \
    run/orch.sh 51051 $IP 2800 "specs/$SPEC")
w=$(sbatch --parsable -J mn-w1 -w $H -c "$CPUS" --mem=${WMEM:-10G} -t 01:00:00 -o "$OUT/w1.log" \
    --export=ALL,NM_AUTO_AARNN_DEPTH=0${WORKER_ENV:+,$WORKER_ENV} run/worker.sh w1 51061 $IP "$ORCH" ${WCAP:-9500})
echo "$o $w" > "$OUT/jobs"
cleanup() { scancel "$o" "$w" 2>/dev/null; log end; }
trap cleanup EXIT
log submitted
# Worker RSS from before the load (empty worker) to the end.
( sleep 2; while squeue -h -j "$w" | grep -q .; do
    pid=$(pgrep -u "$USER" -f "[n]ode-id w1 --grpc-addr 0.0.0.0:51061" | head -1)
    [ -n "$pid" ] && echo "$(date +%s%3N) $(awk '/^VmRSS/{print $2}' /proc/$pid/status 2>/dev/null)"
    sleep 1
  done ) > "$OUT/rss.txt" 2>/dev/null &
for i in $(seq 1 900); do
  $PROBE status --orch $ORCH 2>/dev/null | python3 run/ready.py "specs/$SPEC" w1 2>/dev/null && break
  sleep 1
done
log loaded
$PROBE sample --orch $ORCH --out "$OUT/sample.jsonl" --seconds "$SECS" --every-ms 1000
log sampled
