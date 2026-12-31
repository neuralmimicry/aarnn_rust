#!/bin/bash
# Round 2 E2a on host A (functional, not timing): single-target networks set in
# the orchestrator spec (execution_modes individual), since loading a network
# file turns an individual-only deployment back into distributed + sharded.
cd ~/aarnn-cluster-test/multinet || exit 1
. run/site.sh
while squeue -h -t R -o "%j %N" | grep -E "^dphys" | grep -q "$MULTINET_HOST_A"; do echo "$(date -u +%T) waiting: dphys on $MULTINET_HOST_A"; sleep 60; done
export AARNN_BIN=$HOME/aarnn-cluster-test/multinet/bin-r2c/aarnn_rust E2_SPEC=e2i.json
export NM_NETWORK_THREAD_POOLS=1 NM_AARNN_DEPTH_HOLD_DEFAULT=1 SCALE_HOSTS=$MULTINET_HOST_A SCALE_PER_HOST=2
MAX_NODES=3 SETTLE_S=480 TAIL_S=420 run/e2.sh e2a6 a 10; sleep 5
echo R2D_DONE
