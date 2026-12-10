#!/bin/bash
# e3j.sh RUN: placement dynamics. One worker with 8 networks and the capacity
# policy on (no provider: moves only); workers 2, 3, 4 join 90 s apart, then
# worker 4 leaves. Depth control on, held by default.
set -u
BASE=$HOME/aarnn-cluster-test/multinet; cd "$BASE" || exit 1
RUN=$1; SPEC=e3i-strong.json
CPUS=${CPUS:-4}; WMEM=${WMEM:-3G}; WCAP=${WCAP:-2800}
OUT=$BASE/results/e3b/$RUN; mkdir -p "$OUT"
PROBE=$BASE/bin-final/aarnn-multinet-probe
export AARNN_BIN=$BASE/bin-final/aarnn_rust
H=qc04; declare -A IPS=([qc00]=192.168.1.60 [qc04]=192.168.1.64)
ORCH=${IPS[$H]}:51051
log() { echo "{\"t\": $(date +%s%3N), \"event\": \"$1\"}" | tee -a "$OUT/events.jsonl"; }
T=${TARGET_MS:-40}
OENV="ALL,NM_AUTOSCALE=1,NM_AUTOSCALE_TARGET_STEP_MS=$T,NM_AARNN_DEPTH_TARGET_STEP_MS=$T,NM_AUTOSCALE_SUSTAIN_S=${SUSTAIN_S:-15},NM_AUTOSCALE_HEADROOM=0.6,NM_AUTOSCALE_COOLDOWN_S=20,NM_AUTOSCALE_MIN_RESIDENCE_S=30,NM_AUTOSCALE_TICK_MS=2000,NM_AUTOSCALE_MAX_NODES=4,NM_AUTOSCALE_METRICS_ADDR=0.0.0.0:51151,NM_PRIMARY_LOAD_GRACE_SECS=${LOAD_GRACE_S:-600}"
WENV="ALL,NM_AUTO_AARNN_DEPTH=1,NM_AARNN_DEPTH_TARGET_STEP_MS=$T,NM_AARNN_DEPTH_HOLD_DEFAULT=1,NM_NETWORK_THREAD_POOLS=1"
o=$(sbatch --parsable -J mn-orch -w $H -c 2 --mem=3G -t 01:00:00 -o "$OUT/orch.log" --export="$OENV" run/orch.sh 51051 ${IPS[$H]} 2800 "specs/$SPEC")
w() { sbatch --parsable -J mn-$1 -w $2 -c $CPUS --mem=$WMEM -t 01:00:00 -o "$BASE/logs/e3b-$RUN-$1.log" --export="$WENV" run/worker.sh $1 $3 ${IPS[$2]} $ORCH $WCAP; }
j1=$(w w1 qc04 51061); jobs="$o $j1"; echo "$jobs" > "$OUT/jobs"
cleanup() { [ -n "${SAMPLER:-}" ] && kill "$SAMPLER" 2>/dev/null; kill "${MET:-}" 2>/dev/null; scancel $jobs 2>/dev/null; log end; }
trap cleanup EXIT
log submitted
for i in $(seq 1 900); do
  $PROBE status --orch $ORCH 2>/dev/null | python3 run/ready.py "specs/$SPEC" w1 2>/dev/null && break
  sleep 1
done
log loaded
nets=$(python3 -c "import json;print(' '.join(s['network_id'] for s in json.load(open('specs/$SPEC'))))")
for x in $nets; do run/ctl.sh $ORCH "$x" start >> "$OUT/ctl.log" 2>&1; done
log started
$PROBE sample --orch $ORCH --out "$OUT/sample.jsonl" --seconds 720 --every-ms 1000 & SAMPLER=$!
( while true; do echo "## $(date +%s%3N)"; curl -s -m 5 http://127.0.0.1:51151/metrics; sleep 10; done ) > "$OUT/metrics.txt" 2>&1 & MET=$!
T0=$(date +%s); at() { local d=$(( T0 + $1 - $(date +%s) )); [ $d -gt 0 ] && sleep $d; }
at 90;  j=$(w w2 qc04 51062); jobs="$jobs $j"; log join_w2
at 180; j=$(w w3 qc04 51063); jobs="$jobs $j"; log join_w3
at 270; j4=$(w w4 qc04 51064); jobs="$jobs $j4"; log join_w4
at 480; scancel $j4; log leave_w4
wait $SAMPLER; SAMPLER=""
log sampled
