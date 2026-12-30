#!/bin/bash
# Submit from the test directory on the build host:
#   cd ~/aarnn-cluster-test/multinet && . run/site.sh && sbatch -w "$MULTINET_HOST_A" run/build.sbatch
#SBATCH --job-name=mn-build
#SBATCH --cpus-per-task=16
#SBATCH --mem=12G
#SBATCH --time=03:00:00
#SBATCH --output=logs/build-%j.log
BASE=$HOME/aarnn-cluster-test/multinet
cd "$BASE/src" || exit 1
export CARGO_TARGET_DIR=$BASE/target
export CARGO_BUILD_JOBS=16
FULL=$BASE/logs/build-$SLURM_JOB_ID.full
start=$(date +%s)
nice -n 10 ~/.cargo/bin/cargo build --locked --release --all-features --bin aarnn_rust --bin aarnn-multinet-probe > $FULL 2>&1
rc=$?
grep -E "^error|^warning: unused" -A6 $FULL | head -150
echo "BUILD_EXIT=$rc secs=$(( $(date +%s) - start ))"
[ $rc -eq 0 ] || exit $rc
cp $CARGO_TARGET_DIR/release/aarnn_rust $CARGO_TARGET_DIR/release/aarnn-multinet-probe $BASE/bin/
if [ "${RUN_TESTS:-1}" = 1 ]; then
  start=$(date +%s)
  nice -n 10 ~/.cargo/bin/cargo test --locked --release --all-features --lib -- autoscale:: distributed::tests:: distributed::worker_supervision_tests > $FULL.test 2>&1
  rc=$?
  grep -E "^error|^test |test result|panicked|FAILED" $FULL.test | tail -80
  echo "TEST_EXIT=$rc secs=$(( $(date +%s) - start ))"
fi
