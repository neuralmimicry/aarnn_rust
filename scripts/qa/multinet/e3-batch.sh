#!/bin/bash
# E3 strong and weak scaling on host B (workers 4 CPUs each), three rounds.
cd ~/aarnn-cluster-test/multinet || exit 1
. run/site.sh
while kill -0 "$(cat results/e1/batch.pid)" 2>/dev/null; do sleep 5; done
export HOST=$MULTINET_HOST_B CPUS=4 WMEM=2G WCAP=1500
for rep in 1 2 3; do
  run/e3.sh s1-r$rep e3-strong.json "w1@$MULTINET_HOST_B"; sleep 5
  run/e3.sh s2-r$rep e3-strong.json "w1@$MULTINET_HOST_B w2@$MULTINET_HOST_B"; sleep 5
  run/e3.sh s4-r$rep e3-strong.json "w1@$MULTINET_HOST_B w2@$MULTINET_HOST_B w3@$MULTINET_HOST_B w4@$MULTINET_HOST_B"; sleep 5
  run/e3.sh w1-r$rep e3-weak-1.json "w1@$MULTINET_HOST_B"; sleep 5
  run/e3.sh w2-r$rep e3-weak-2.json "w1@$MULTINET_HOST_B w2@$MULTINET_HOST_B"; sleep 5
done
echo E3_BATCH_DONE
