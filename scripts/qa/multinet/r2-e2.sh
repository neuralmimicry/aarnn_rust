#!/bin/bash
# Round 2 E2 on host A (functional, not timing): target 10 ms so the four
# networks are over target with depth held. E2a: nodes may be added (Slurm);
# E2b: one node, one modelled FPAA unit, so FPAA then depth permit.
cd ~/aarnn-cluster-test/multinet || exit 1
. run/site.sh
export AARNN_BIN=$HOME/aarnn-cluster-test/multinet/bin-final/aarnn_rust
export NM_NETWORK_THREAD_POOLS=1 NM_AARNN_DEPTH_HOLD_DEFAULT=1 SCALE_HOSTS=$MULTINET_HOST_A SCALE_PER_HOST=2
MAX_NODES=3 SETTLE_S=480 TAIL_S=300 run/e2.sh e2a3 a 10; sleep 5
FPAA_UNITS=1 SETTLE_S=240 TAIL_S=30 run/e2.sh e2b3 b 10
echo E2_DONE
