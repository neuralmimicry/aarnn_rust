#!/bin/bash
# ctl.sh ORCH NETWORK ACTION  (start|stop|reset|repeat|new)
. "$HOME/aarnn-cluster-test/multinet/run/common.sh"
ORCH=${1#http://}
exec "$BIN" --orchestrator-addr "http://$ORCH" --cluster-control-network "$2" --cluster-control-action "$3"
