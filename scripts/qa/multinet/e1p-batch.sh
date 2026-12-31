#!/bin/bash
# E1 with per-network pools (A on one seeded thread), on host A.
cd ~/aarnn-cluster-test/multinet || exit 1
. run/site.sh
export HOST=$MULTINET_HOST_A CPUS=8 WMEM=4G WCAP=3500 REC_SECONDS=${REC_SECONDS:-150}
export WORKER_ENV="NM_NETWORK_THREAD_POOLS=1,NM_NETWORK_THREADS=celegans=1${EXTRA_WORKER_ENV:+,$EXTRA_WORKER_ENV}"
P=${PREFIX:-P}
for r in ${RUNS:-a1 a2}; do
  case $r in
    a*) run/e1.sh $P-$r e1a.json plain ;;
    b*) run/e1.sh $P-$r e1b.json plain ;;
    c*) run/e1.sh $P-$r e1b.json perturb ;;
  esac
  sleep 3
done
echo E1P_DONE
