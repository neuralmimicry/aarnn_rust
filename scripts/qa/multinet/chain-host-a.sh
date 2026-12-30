#!/bin/bash
# E1 with per-network pools, then E2a, E2b, then E4 (BANC), all on host A.
cd ~/aarnn-cluster-test/multinet || exit 1
. run/site.sh
RUNS="a1 a2 b1 c1" run/e1p-batch.sh
export NM_NETWORK_THREAD_POOLS=1 SCALE_HOSTS=$MULTINET_HOST_A SCALE_PER_HOST=2
MAX_NODES=3 SETTLE_S=420 TAIL_S=300 run/e2.sh e2a a 50; sleep 5
SETTLE_S=240 TAIL_S=30 run/e2.sh e2b b 50; sleep 5
unset NM_NETWORK_THREAD_POOLS
STEADY_S=120 MIN_AVAIL_MB=8192 run/e4.sh banc-a mn-banc network_drosophila_banc.json 16384; sleep 5
STEADY_S=120 MIN_AVAIL_MB=8192 run/e4.sh banc-b mn-banc network_drosophila_banc.json 16384 NM_REALTIME_IPC=1; sleep 5
echo CHAIN_DONE
