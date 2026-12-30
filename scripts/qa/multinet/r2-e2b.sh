#!/bin/bash
# Round 2b on host A: build with the FPAA-unit and source-unload fixes, run the
# tests, then E2 with single-target networks (functional runs, not timing).
cd ~/aarnn-cluster-test/multinet || exit 1
. run/site.sh
sed -e 's/--job-name=mn-build2/--job-name=mn-build3/' -e 's#multinet/bin-final/#multinet/bin-r2b/#' \
    -e 's#a_moved_network_is_loaded_on_its_new_node placement_shares_the_held_checkpoint#a_moved_network_is_loaded_on_its_new_node placement_shares_the_held_checkpoint a_modelled_pool_unit_serves_one_network#' \
    run/build-final.sbatch > run/build-r2b.sbatch
mkdir -p bin-r2b
J=$(sbatch --parsable --wait run/build-r2b.sbatch)
grep -E "BUILD_EXIT|TEST_EXIT|ALL_TARGETS_EXIT|test result|FAILED" logs/build-$J.log
grep -q "TEST_EXIT=0" logs/build-$J.log || { echo R2B_FAILED; exit 1; }
export AARNN_BIN=$HOME/aarnn-cluster-test/multinet/bin-r2b/aarnn_rust E2_SPEC=e2i.json
export NM_NETWORK_THREAD_POOLS=1 NM_AARNN_DEPTH_HOLD_DEFAULT=1 SCALE_HOSTS=$MULTINET_HOST_A SCALE_PER_HOST=2
MAX_NODES=3 SETTLE_S=480 TAIL_S=300 run/e2.sh e2a4 a 10; sleep 5
FPAA_UNITS=1 SETTLE_S=240 TAIL_S=30 run/e2.sh e2b4 b 10
echo R2B_DONE
