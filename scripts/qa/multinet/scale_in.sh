#!/bin/bash
# NM_AUTOSCALE_SCALE_IN_CMD: release the worker's Slurm job.
BASE=$HOME/aarnn-cluster-test/multinet
echo "[scale-in] $(date -u +%T) node $AARNN_CAPACITY_NODE_ID ticket $AARNN_CAPACITY_TICKET" >> "$BASE/logs/provider.log"
case "$AARNN_CAPACITY_TICKET" in ''|*[!0-9]*) exit 1;; esac
scancel "$AARNN_CAPACITY_TICKET"
