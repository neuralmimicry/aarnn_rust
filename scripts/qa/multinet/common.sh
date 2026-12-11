# Sourced by the test launch scripts. Keeps every test process away from
# production: no discovery beacons, no management API, no OpenCL, test ports.
BASE=$HOME/aarnn-cluster-test/multinet
BIN=${AARNN_BIN:-$BASE/bin/aarnn_rust}
NETS=$BASE/nets
BRAIN=${BRAIN:-mn-test}
export NM_DISCOVERY_DISABLE_DEFAULTS=1
export NM_DISCOVERY_TARGETS=127.0.0.1:59999
export NM_MANAGEMENT_ENABLED=0
export NM_DISABLE_OPENCL=1
[ -f "$BASE/run/mgmt.env" ] && { set -a; . "$BASE/run/mgmt.env"; set +a; }
# Kill the child if its resident memory passes CAP_MB (Slurm here does not
# enforce --mem: proctrack is linuxproc).
watch_rss() {
  local pid=$1 cap=$2 peak=0 rss
  while kill -0 "$pid" 2>/dev/null; do
    rss=$(awk '/^VmRSS/{print int($2/1024)}' /proc/$pid/status 2>/dev/null)
    rss=${rss:-0}
    [ "$rss" -gt "$peak" ] && peak=$rss
    if [ "$rss" -gt "$cap" ]; then
      echo "[watchdog] $(date -u +%T) RSS ${rss} MB over cap ${cap} MB; killing $pid"
      kill -KILL "$pid"
    fi
    sleep 1
  done
  echo "[watchdog] peak RSS ${peak} MB"
}
