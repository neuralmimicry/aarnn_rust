#!/usr/bin/env bash
# SPDX-FileCopyrightText: masterkiga
# SPDX-License-Identifier: MIT
# The whole fly-pair video, from the two networks to the MP4. Every stage is resumable and
# skipped once complete, so after a crash or a reboot the same command goes on from there:
#   showcase.sh DIR SECONDS NAME
# closed loop (checkpoints) -> robot render (segments) -> male UI, female UI (checkpoints)
# -> compose (parts) -> DIR/NAME.mp4. Everything stays under DIR; nothing goes to /tmp.
#
# Env:
#   NETS        directory with banc_v888_complete.snapshot.json, malecns_v1_complete.snapshot.json,
#               banc_tables/ and male_tables/ (channel_labels.json); read only
#   WORLD       fly_pair_world binary             PY     python with mujoco and PyOpenGL
#   CARGO_TARGET_DIR  release builds of fly_pair_brains and aarnn_rust (ui_screenshot)
#   GATE        command every heavy stage is started through (e.g. a temperature gate)
#   CKPT_S      simulated seconds between checkpoints (5)
#   ROBOT_RENDER cycles (path-traced, the default), raster, or external (path-traced elsewhere
#               into DIR/robot.mp4, e.g. render_progressive.sh while the loop runs; compose
#               stops with rc 4 until it is there); COMPOSE_GATE: a file that must exist
#               before the compose (rc 4 until then, e.g. a replay check); CYCLES_GPU, CYCLES_SAMPLES,
#               CYCLES_THREADS: see robot_cycles.sh
#   MALE_CAM, FEMALE_CAM, STAGE, MALE_LABEL, FEMALE_LABEL   picture settings
#   PROBE_TYPES oscilloscope cell types, best first; MALE_PROBES/FEMALE_PROBES override the choice
#   DISPLAY_NUM X display of the captures (:97), started here (-noreset) when absent
#   MIN_DISK_GB, MIN_RAM_GB   stop before a stage below these (50, 8)
set -u
[ $# -eq 3 ] || { sed -n 4,30p "$0"; exit 2; }
S=$(cd "$(dirname "$(readlink -f "${BASH_SOURCE[0]}")")" && pwd)
W=$(cd "$S/../../.." && pwd)
cd "$W" || exit 1
mkdir -p "$1" || exit 1
D=$(readlink -f "$1"); secs=$2; name=$3
: "${NETS:?}" "${WORLD:?}" "${PY:?}" "${CARGO_TARGET_DIR:?}"
export CARGO_TARGET_DIR TMPDIR=$D/tmp
GATE=${GATE:-}; DISPLAY_NUM=${DISPLAY_NUM:-:97}; CKPT_S=${CKPT_S:-5}
run=$D/run; mkdir -p "$TMPDIR" "$run"
model=sim/mujoco/drosophila_melanogaster/fly_pair_arena.xml
lattice=tools/fly-pair-mujoco/lattice
types=${PROBE_TYPES:-DNp01,LPLC2,DA1_lPN,KC*,pC1*,P1*}
say() { echo "$(date -u +%FT%T) $*" | tee -a "$D/showcase.log"; }
exec 9>"$D/.lock"; flock -n 9 || { echo "showcase.sh already runs on $D" >&2; exit 1; }

# stage NAME DONE_FILE CMD...: run through the gate until DONE_FILE exists, at most 3 times
stage() {
  local what=$1 ready=$2 try rc ram disk; shift 2
  [ -e "$ready" ] && { say "$what: complete"; return; }
  for try in 1 2 3; do
    ram=$(awk '/MemAvailable/ {print int($2/1048576)}' /proc/meminfo)
    disk=$(df -BG --output=avail "$D" | tail -1 | tr -dc 0-9)
    if (( ram < ${MIN_RAM_GB:-8} || disk < ${MIN_DISK_GB:-50} )); then
      say "$what: stopped, ${ram} GB RAM and ${disk} GB disk free"; exit 3
    fi
    say "$what: start, attempt $try"
    # shellcheck disable=SC2086
    $GATE "$@" >> "$D/$what.log" 2>&1 < /dev/null 9>&-; rc=$?
    [ -e "$ready" ] && { say "$what: done"; return; }
    say "$what: ended with $rc before it was complete, see $D/$what.log"
  done
  exit 1
}

THREADS=${THREADS:-8} MEM=${LOOP_MEM:-30G} TMO=${TMO:-172800} \
FEMALE_LABELS=$NETS/banc_tables/channel_labels.json MALE_LABELS=$NETS/male_tables/channel_labels.json \
stage closed_loop "$run/summary.json" bash "$S/closed_loop.sh" "$run" "$secs" \
  "$NETS/banc_v888_complete.snapshot.json" "$NETS/malecns_v1_complete.snapshot.json" "$WORLD" \
  --checkpoint-every "$CKPT_S" --resume --trace-every 1 \
  --world-arg --female-eye-lattice --world-arg $lattice/drosophila_eye_lattice_banc_v888.json \
  --world-arg --male-eye-lattice --world-arg $lattice/drosophila_eye_lattice_malecns_v1.json \
  --type-log "${TYPE_LOG:-L1,L2,T4*,T5*,LPLC2,LC4,DNp01,JO-A*,JO-B*,AMMC*,ORN_DA1,DA1_lPN,KC*,MBON*,PAM*,PPL1*,pC1*,P1*,pIP10,vPR6,dPR1}" \
  --cell-log "$types" --type-window-ms 50

mesa=(env -u WAYLAND_DISPLAY DISPLAY="$DISPLAY_NUM" MUJOCO_GL=glx __GLX_VENDOR_LIBRARY_NAME=mesa
  __EGL_VENDOR_LIBRARY_FILENAMES=/usr/share/glvnd/egl_vendor.d/50_mesa.json LIBGL_ALWAYS_SOFTWARE=1
  GALLIUM_DRIVER=llvmpipe)
if [ ! -e "$D/$name.mp4" ] && [ ! -S "/tmp/.X11-unix/X${DISPLAY_NUM#:}" ]; then
  Xvfb "$DISPLAY_NUM" -screen 0 1920x1200x24 -noreset >> "$D/xvfb.log" 2>&1 9>&- &
  xvfb=$!; trap 'kill $xvfb 2>/dev/null' EXIT
  sleep 2
fi
# A nested systemd-run --scope needs a process of its own: a gate that is itself a scope
# (fly-run: systemd-run --scope ... nice ionice CMD) execs into CMD with the same PID, and a
# second scope for that PID is refused ("run-p<pid>-i<n>.scope was already loaded"). bash
# forks it first (the command is not bash's last).
fork=(bash -c '"$@"; exit $?' fork)
# The robot pane: path-traced in Blender Cycles from the recorded physics (ROBOT_RENDER=cycles,
# the default: export_cycles.py, then robot_cycles.sh with CYCLES_GPU leasing the GPU), or the
# MuJoCo raster view for a quick look only (ROBOT_RENDER=raster).
if [ "${ROBOT_RENDER:-cycles}" = external ]; then
  [ -e "$D/$name.mp4" ] || [ -e "$D/robot.mp4" ] || say "robot: rendered elsewhere into $D/robot.mp4, not there yet"
elif [ "${ROBOT_RENDER:-cycles}" = cycles ]; then
  [ -e "$D/$name.mp4" ] || stage robot_export "$D/cycles/export/scene.json" \
    "${fork[@]}" systemd-run --user --scope -q --slice-inherit -p MemoryMax=10G nice -n 10 \
    "$PY" -I "$S/export_cycles.py" $model "$run/physics_trace.jsonl" "$D/cycles/export" --fps 50 --size 1920x1080
  [ -e "$D/$name.mp4" ] || stage robot "$D/robot.mp4" bash "$S/robot_cycles.sh" "$D/cycles/export" \
    "$D/cycles/frames" "$D/robot.mp4"
else
  [ -e "$D/$name.mp4" ] || stage robot "$D/robot.mp4" "${mesa[@]}" \
    "${fork[@]}" systemd-run --user --scope -q --slice-inherit -p MemoryMax=10G nice -n 10 \
    "$PY" "$S/render_trace.py" $model "$run/physics_trace.jsonl" "$D/robot.mp4" --size 1920x1080 \
    --fps 50 --stills "$D/robot_stills" --segments "$D/robot_segments"
fi

# UI captures: the recorded run again, one brain after the other (encoder seeds: 7 and 8)
capture() {
  local fly=$1 net=$2 seed=$3 mem=$4 cam=$5 probes=$6
  if [ -z "$probes" ]; then
    probes=$("$PY" "$S/pick_probes.py" "$run/${fly}_cells.jsonl" "$types") || exit 1
  fi
  say "$fly oscilloscope: $probes"
  CAM="$cam" SEED=$seed PROBES="$probes" DISPLAY_NUM=$DISPLAY_NUM STAGE=${STAGE:-5} MEM=$mem \
  THREADS=${THREADS:-8} CKPT_S=$CKPT_S UI=$CARGO_TARGET_DIR/release/aarnn_rust \
  stage "ui_$fly" "$D/ui_$fly/frames/DONE" bash "$S/ui_capture.sh" "$net" \
    "$run/${fly}_sensors.jsonl" "$D/ui_$fly" $(( secs * 500 )) 172800
  if cmp -s "$D/ui_$fly/frames/out_spikes.jsonl" "$run/${fly}_mn_spikes.jsonl"; then
    say "$fly UI: motor spikes identical to the closed loop's"
  else
    say "$fly UI: motor spikes DIFFER from the closed loop's"
  fi
}
if [ ! -e "$D/$name.mp4" ]; then
  capture male "$NETS/malecns_v1_complete.snapshot.json" 8 "${MALE_MEM:-26G}" "${MALE_CAM:-}" "${MALE_PROBES:-}"
  capture female "$NETS/banc_v888_complete.snapshot.json" 7 "${FEMALE_MEM:-18G}" "${FEMALE_CAM:-}" "${FEMALE_PROBES:-}"
fi
if [ ! -e "$D/$name.mp4" ] && [ ! -e "$D/robot.mp4" ]; then
  say "compose: waiting for the robot pane $D/robot.mp4"; exit 4
fi
if [ ! -e "$D/$name.mp4" ] && [ -n "${COMPOSE_GATE:-}" ] && [ ! -e "$COMPOSE_GATE" ]; then
  say "compose: waiting for $COMPOSE_GATE"; exit 4
fi
MALE_LABEL=${MALE_LABEL:-male CNS v1.0 connectome, complete - 211,577 neurons, 26.0 M connections} \
FEMALE_LABEL=${FEMALE_LABEL:-BANC v888 connectome, complete - 188,508 neurons, 13.6 M connections} \
stage compose "$D/$name.mp4" bash "$S/compose.sh" "$D/robot.mp4" "$D/ui_male/frames" \
  "$D/ui_female/frames" "$D/$name.mp4" "$secs"
say "finished: $D/$name.mp4"
