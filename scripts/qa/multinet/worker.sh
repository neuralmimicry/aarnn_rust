#!/bin/bash
# worker.sh NODE_ID PORT ADVERTISE_IP ORCH_ADDR CAP_MB [extra aarnn_rust args]
NODE_ID=$1; PORT=$2; ADV=$3; ORCH=${4#http://}; CAP_MB=$5; shift 5
. "$HOME/aarnn-cluster-test/multinet/run/common.sh"
export NM_PRELOAD_NODE_NETWORK=${NM_PRELOAD_NODE_NETWORK:-0}
export NM_ADVERTISE_ADDR=$ADV:$PORT AARNN_ADVERTISE_ADDR=$ADV:$PORT
export NM_ORCHESTRATOR_ADDRS=http://$ORCH
WD=$BASE/wd/$NODE_ID; mkdir -p "$WD"; cd "$WD" || exit 1
export AARNN_STATE=$WD/aarnn_state.bin
echo "[worker] $(date -u +%FT%T) $NODE_ID on $(hostname) port $PORT cpus $(nproc) cap ${CAP_MB} MB"
env | grep -E '^(NM_|AARNN_|RAYON|MALLOC)' | grep -v -iE 'token|secret|bearer' | sort
nice -n 10 "$BIN" --node --node-id "$NODE_ID" --grpc-addr "0.0.0.0:$PORT" \
  --advertise-addr "$ADV:$PORT" --orchestrator-addr "http://$ORCH" \
  --brain-id "$BRAIN" --config "$NETS/config.json" "$@" &
PID=$!
echo "[worker] pid $PID"
trap 'kill -TERM $PID 2>/dev/null' TERM INT
watch_rss "$PID" "$CAP_MB" &
while kill -0 "$PID" 2>/dev/null; do wait "$PID"; rc=$?; done
echo "[worker] $(date -u +%FT%T) exit $rc"
