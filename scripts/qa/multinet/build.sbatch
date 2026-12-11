#!/bin/bash
#SBATCH --job-name=mn-build
#SBATCH --nodelist=qc00
#SBATCH --cpus-per-task=16
#SBATCH --mem=12G
#SBATCH --time=03:00:00
#SBATCH --output=/home/pbisaacs/aarnn-cluster-test/multinet/logs/build-%j.log
cd /home/pbisaacs/aarnn-cluster-test/multinet/src
export CARGO_TARGET_DIR=/home/pbisaacs/aarnn-cluster-test/multinet/target
export CARGO_BUILD_JOBS=16
FULL=/home/pbisaacs/aarnn-cluster-test/multinet/logs/build-$SLURM_JOB_ID.full
start=$(date +%s)
nice -n 10 ~/.cargo/bin/cargo build --locked --release --all-features --bin aarnn_rust --bin aarnn-multinet-probe > $FULL 2>&1
rc=$?
grep -E "^error|^warning: unused" -A6 $FULL | head -150
echo "BUILD_EXIT=$rc secs=$(( $(date +%s) - start ))"
[ $rc -eq 0 ] || exit $rc
cp $CARGO_TARGET_DIR/release/aarnn_rust $CARGO_TARGET_DIR/release/aarnn-multinet-probe /home/pbisaacs/aarnn-cluster-test/multinet/bin/
if [ "${RUN_TESTS:-1}" = 1 ]; then
  start=$(date +%s)
  nice -n 10 ~/.cargo/bin/cargo test --locked --release --all-features --lib -- autoscale:: distributed::tests:: distributed::worker_supervision_tests > $FULL.test 2>&1
  rc=$?
  grep -E "^error|^test |test result|panicked|FAILED" $FULL.test | tail -80
  echo "TEST_EXIT=$rc secs=$(( $(date +%s) - start ))"
fi
