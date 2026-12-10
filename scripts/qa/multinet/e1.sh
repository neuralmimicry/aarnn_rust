#!/bin/bash
# e1.sh RUN SPEC MODE  (MODE: plain | perturb). AUTODEPTH=1 for E1d.
set -u
BASE=$HOME/aarnn-cluster-test/multinet; cd "$BASE" || exit 1
RUN=$1; SPEC=$2; MODE=$3
OUT=$BASE/results/e1/$RUN; mkdir -p "$OUT"
PROBE=$BASE/bin/aarnn-multinet-probe
H=${HOST:-qc00}; declare -A IPS=([qc00]=192.168.1.60 [qc04]=192.168.1.64); IP=${IPS[$H]}
ORCH=$IP:51051
DEPTH=${AUTODEPTH:-0}
SECONDS_REC=${REC_SECONDS:-150}
log() { echo "{\"t\": $(date +%s%3N), \"event\": \"$1\"}" | tee -a "$OUT/events.jsonl"; }
WENV="ALL,NM_AUTO_AARNN_DEPTH=$DEPTH,NM_PROBE_STIMULUS=celegans=11:150,NM_FAULT_PANIC_FILE=$OUT/fault"
[ "$DEPTH" = 1 ] && WENV="$WENV,NM_AARNN_DEPTH_TARGET_STEP_MS=10"
WENV="$WENV${WORKER_ENV:+,$WORKER_ENV}"
o=$(sbatch --parsable -J mn-orch -w $H -c 2 --mem=3G -t 01:00:00 -o "$OUT/orch.log" \
    --export=ALL,NM_DISTRIBUTED_AUTOSTART=0 run/orch.sh 51051 $IP 2800 "specs/$SPEC")
w=$(sbatch --parsable -J mn-w1 -w $H -c ${CPUS:-8} --mem=${WMEM:-10G} -t 01:00:00 -o "$OUT/w1.log" \
    --export="$WENV" run/worker.sh w1 51061 $IP "$ORCH" ${WCAP:-9500})
echo "$o $w" > "$OUT/jobs"
SAMPLER=""
cleanup() { [ -n "$SAMPLER" ] && kill "$SAMPLER" 2>/dev/null; scancel "$o" "$w" 2>/dev/null; log end; }
trap cleanup EXIT
log submitted
for i in $(seq 1 900); do
  $PROBE status --orch $ORCH 2>/dev/null | python3 run/ready.py "specs/$SPEC" w1 2>/dev/null && break
  sleep 1
done
log loaded
$PROBE sample --orch $ORCH --out "$OUT/sample.jsonl" --seconds $((SECONDS_REC + 60)) --every-ms 1000 &
SAMPLER=$!
$PROBE record --orch $ORCH --network celegans --out "$OUT/celegans.jsonl" --seconds "$SECONDS_REC" --poll-ms 20 > "$OUT/record.log" 2>&1 &
REC=$!
sleep 2
nets=$(python3 -c "import json;print(' '.join(s['network_id'] for s in json.load(open('specs/$SPEC'))))")
for n in $nets; do run/ctl.sh $ORCH "$n" start >> "$OUT/ctl.log" 2>&1; done
log started
T0=$(date +%s)
at() { local d=$(( T0 + $1 - $(date +%s) )); [ $d -gt 0 ] && sleep $d; }
if [ "$MODE" = perturb ]; then
  set -a; . run/mgmt.env; set +a
  at 20; log inject_b
  $PROBE inject --orch $ORCH --network nao --seconds 20 --hz 50 --permille 300 --seed 21 >> "$OUT/inject.log" 2>&1 &
  at 45; log stop_b;  run/ctl.sh $ORCH nao stop  >> "$OUT/ctl.log" 2>&1
  at 55; log start_b; run/ctl.sh $ORCH nao start >> "$OUT/ctl.log" 2>&1
  at 65; log reset_b; run/ctl.sh $ORCH nao reset >> "$OUT/ctl.log" 2>&1
  at 68; log start_b; run/ctl.sh $ORCH nao start >> "$OUT/ctl.log" 2>&1
  at 75; log overload_bcd
  for n in nao hexapod zebrafish; do
    $PROBE inject --orch $ORCH --network $n --seconds 20 --hz 200 --permille 500 --seed 22 >> "$OUT/inject.log" 2>&1 &
  done
  at 100; log crash_b; echo nao > "$OUT/fault"
  at 130; log after_crash
fi
wait $REC
log recorded
sleep 2
