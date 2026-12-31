#!/bin/bash
# Waits for the calibration driver, calibrates zebrafish, then runs E1.
cd ~/aarnn-cluster-test/multinet || exit 1
. run/site.sh
while kill -0 "$(cat results/e0/driver-$MULTINET_HOST_B.pid)" 2>/dev/null; do sleep 5; done
export HOST=$MULTINET_HOST_B
WMEM=4G WCAP=3500 run/e0.sh one-zebrafish-c4 one-zebrafish.json 4 60; sleep 3
export CPUS=8 WMEM=4G WCAP=3500
run/e1.sh a1 e1a.json plain; sleep 3
run/e1.sh b1 e1b.json plain; sleep 3
run/e1.sh a2 e1a.json plain; sleep 3
run/e1.sh b2 e1b.json plain; sleep 3
run/e1.sh c1 e1b.json perturb; sleep 3
run/e1.sh c2 e1b.json perturb; sleep 3
AUTODEPTH=1 run/e1.sh d-alone e1a.json plain; sleep 3
AUTODEPTH=1 run/e1.sh d-co e1b.json plain; sleep 3
echo E1_BATCH_DONE
