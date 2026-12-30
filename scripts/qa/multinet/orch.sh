#!/bin/bash
# orch.sh PORT ADVERTISE_IP CAP_MB SPECS_FILE [extra aarnn_rust args]
PORT=$1; ADV=$2; CAP_MB=$3; SPECS=$4; shift 4
. "$HOME/aarnn-cluster-test/multinet/run/common.sh"
# The specs name the network files under @MULTINET_BASE@/nets.
export NM_ORCHESTRATOR_NETWORK_SPECS="$(sed "s#@MULTINET_BASE@#$BASE#g" "$SPECS")"
WD=$BASE/wd/orch-$PORT; mkdir -p "$WD"; cd "$WD" || exit 1
export AARNN_STATE=$WD/aarnn_state.bin
echo "[orch] $(date -u +%FT%T) on $(hostname) port $PORT specs $SPECS"
env | grep -E '^(NM_|AARNN_)' | grep -v -iE 'token|secret|bearer|NETWORK_SPECS' | sort
"$BIN" --orchestrator --grpc-addr "0.0.0.0:$PORT" --advertise-addr "$ADV:$PORT" \
  --brain-id "$BRAIN" --config "$NETS/config.json" "$@" &
PID=$!
echo "[orch] pid $PID"
trap 'kill -TERM $PID 2>/dev/null' TERM INT
watch_rss "$PID" "$CAP_MB" &
while kill -0 "$PID" 2>/dev/null; do wait "$PID"; rc=$?; done
echo "[orch] $(date -u +%FT%T) exit $rc"
