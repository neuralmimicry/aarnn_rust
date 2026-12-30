#!/bin/bash
# e2.sh RUN MODE TARGET_MS   MODE a: provider + up to MAX nodes; b: one node, FPAA pool units.
set -u
BASE=$HOME/aarnn-cluster-test/multinet; cd "$BASE" || exit 1
RUN=$1; MODE=$2; T=$3
OUT=$BASE/results/e2/$RUN; mkdir -p "$OUT"
PROBE=$BASE/bin/aarnn-multinet-probe
. "$BASE/run/site.sh"
ORCH=$(addr "$MULTINET_HOST_A"):51051
SETTLE=${SETTLE_S:-420}; TAIL=${TAIL_S:-360}
log() { echo "{\"t\": $(date +%s%3N), \"event\": \"$1\"}" | tee -a "$OUT/events.jsonl"; }
rm -f run/scale.counter
COMMON="NM_AARNN_DEPTH_TARGET_STEP_MS=$T"
if [ "$MODE" = a ]; then
  POLICY="NM_AUTOSCALE_MAX_NODES=${MAX_NODES:-3},NM_AUTOSCALE_FPAA_UNITS=0,NM_AUTOSCALE_PROVIDER=command,NM_AUTOSCALE_SCALE_OUT_CMD=$BASE/run/scale_out.sh,NM_AUTOSCALE_SCALE_IN_CMD=$BASE/run/scale_in.sh"
else
  POLICY="NM_AUTOSCALE_MAX_NODES=1,NM_AUTOSCALE_FPAA_UNITS=${FPAA_UNITS:-2},NM_AUTOSCALE_PROVIDER=command,NM_AUTOSCALE_SCALE_OUT_CMD=$BASE/run/scale_out.sh,NM_AUTOSCALE_SCALE_IN_CMD=$BASE/run/scale_in.sh"
fi
OENV="ALL,$COMMON,NM_AUTOSCALE=1,NM_AUTOSCALE_TARGET_STEP_MS=$T,NM_AUTOSCALE_SUSTAIN_S=15,NM_AUTOSCALE_HEADROOM=0.6,NM_AUTOSCALE_COOLDOWN_S=30,NM_AUTOSCALE_SCALE_IN_AFTER_S=90,NM_AUTOSCALE_MIN_RESIDENCE_S=30,NM_AUTOSCALE_TICK_MS=2000,NM_AUTOSCALE_ORCHESTRATOR_ADDR=$ORCH,NM_AUTOSCALE_METRICS_ADDR=127.0.0.1:51151,NM_AUTOSCALE_NODE_PREFIX=auto-$RUN,$POLICY"
o=$(sbatch --parsable -J mn-orch -w "$MULTINET_HOST_A" -c 2 --mem=3G -t 02:00:00 -o "$OUT/orch.log" --export="$OENV" \
    run/orch.sh 51051 "${ORCH%:*}" 2800 specs/${E2_SPEC:-e2.json})
w=$(sbatch --parsable -J mn-w1 -w "$MULTINET_HOST_A" -c 4 --mem=6G -t 02:00:00 -o "$OUT/w1.log" \
    --export="ALL,$COMMON,NM_AUTO_AARNN_DEPTH=1" run/worker.sh w1 51061 "${ORCH%:*}" "$ORCH" 5500)
echo "$o $w" > "$OUT/jobs"
SAMPLER=""; METRICS=""
cleanup() {
  [ -n "$SAMPLER" ] && kill "$SAMPLER" 2>/dev/null
  [ -n "$METRICS" ] && kill "$METRICS" 2>/dev/null
  scancel "$o" "$w" 2>/dev/null
  # Any worker the provider started and the policy did not release.
  scancel -u "$USER" -n mn-auto 2>/dev/null
  log end
}
trap cleanup EXIT
log submitted
for i in $(seq 1 600); do
  $PROBE status --orch $ORCH 2>/dev/null | python3 run/ready.py specs/${E2_SPEC:-e2.json} w1 2>/dev/null && break
  sleep 1
done
log loaded
$PROBE sample --orch $ORCH --out "$OUT/sample.jsonl" --seconds $((SETTLE + TAIL + 30)) --every-ms 2000 &
SAMPLER=$!
( while true; do echo "## $(date +%s%3N)"; curl -s -m 5 http://127.0.0.1:51151/metrics; sleep 10; done ) > "$OUT/metrics.txt" 2>&1 &
METRICS=$!
sleep "$SETTLE"
log drop_load
for n in nao-2 hexapod-1 hexapod-2; do run/ctl.sh $ORCH $n stop >> "$OUT/ctl.log" 2>&1; done
sleep "$TAIL"
log done
$PROBE status --orch $ORCH > "$OUT/final-status.json" 2>&1
squeue -u "$USER" -h -o "%i %j %T %N" > "$OUT/final-squeue.txt"
