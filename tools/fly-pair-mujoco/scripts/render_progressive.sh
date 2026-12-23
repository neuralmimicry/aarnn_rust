#!/usr/bin/env bash
# SPDX-FileCopyrightText: masterkiga
# SPDX-License-Identifier: MIT
# The ray-traced robot pane of a closed loop that is still running: frames are rendered as the
# physics trace lands, not after the run.
#   render_progressive.sh RUN_DIR OUT_DIR
# RUN_DIR is the closed loop's output directory on sm01 (physics_trace.jsonl, and summary.json
# once complete), relative to the sm01 worktree or absolute; OUT_DIR is on this machine (the
# laptop worktree) and gets export/, frames/ and robot.mp4. robot.mp4 is also copied to
# RUN_DIR/../robot.mp4 on sm01 (showcase.sh ROBOT_RENDER=external composes from it).
# Each round:
#  1. on sm01 (fly-run), the trace's complete lines so far are exported by export_cycles.py
#     with showcase.sh's options (--fps 50 --size 1920x1080) into RUN_DIR/../cycles/export.
#     The export is causal (the camera filter, the wing shutter and the frame choice look only
#     back), so a frame is the same in every round's export: on 23 Dec half of diag_r16's trace
#     exported to a byte-identical prefix of the whole trace's frames.f32 and tags.json, and an
#     identical scene, meshes and textures;
#  2. the export is copied here and render_farm.sh renders every frame not yet rendered
#     (FARM_NO_FINISH=1), on the hosts named in OUT_DIR/farm_hosts (one line; default sm01).
#     A host stopped by render_farm.sh's sm00 world-pace guard while rendering ("sm00 STOPPED"
#     in frames/farm.log) is left out of every later round and written to
#     OUT_DIR/sm00_stopped.txt; sm00 left out at a round's start (no clean baseline window) is
#     asked again in the next round.
# A round starts when ROUND_MIN_FRAMES (100) new frames can be exported, or when the run is
# complete; the round after completion exports the whole trace and joins the frames into
# robot.mp4. Resumable: run it again with the same arguments and it goes on (frames already
# rendered stay; a second driver on the same OUT_DIR is refused).
# Env: everything render_farm.sh reads (CYCLES_SAMPLES, CYCLES_LABEL, SM01_ARGS, SM00_ARGS,
#      SM01_NEED_MIB, SM00_NEED_MIB, SM01_CPU_FALLBACK, SM01_RENDER_GIB, ...); ROUND_MIN_FRAMES;
#      POLL_S (300, between checks); MIN_DISK_GB (50, free on this machine's / before a round).
set -u
[ $# -eq 2 ] || { sed -n 4,30p "$0"; exit 2; }
S=$(cd "$(dirname "$(readlink -f "${BASH_SOURCE[0]}")")" && pwd)
SM01=pbisaacs@192.168.1.68; SM01_W=/home/pbisaacs/Developer/neuralmimicry/wt/aarnn-fly-complete
SSH=(ssh -n -o BatchMode=yes -o ConnectTimeout=10 -o ServerAliveInterval=30 -o ServerAliveCountMax=4)
RS=(rsync -a -e "ssh -o BatchMode=yes -o ConnectTimeout=10")
run=$1; case $run in /*) ;; *) run=$SM01_W/$run ;; esac
pd=$(dirname "$run")
mkdir -p "$2" || exit 1
out=$(readlink -f "$2")
exec 8> "$out/.progressive.lock"
flock -n 8 || { echo "another render_progressive.sh drives $out" >&2; exit 1; }
log=$out/progressive.log
say() { echo "$(date -u +%FT%TZ) $*" >> "$log"; }
min_new=${ROUND_MIN_FRAMES:-100}; poll=${POLL_S:-300}
model=sim/mujoco/drosophila_melanogaster/fly_pair_arena.xml
export_frames() { python3 -I -c 'import json, sys; print(json.load(open(sys.argv[1]))["frames"])' "$out/export/scene.json" 2>/dev/null || echo 0; }

say "start: run $run, out $out"
while :; do
  [ -e "$out/robot.mp4" ] && { say "complete: $out/robot.mp4"; exit 0; }
  disk=$(df -BG --output=avail "$out" | tail -1 | tr -dc 0-9)
  [ "$disk" -ge "${MIN_DISK_GB:-50}" ] || { say "stopped: ${disk} GB free on this machine"; exit 3; }
  # the run's state: complete, and how many complete trace lines there are
  read -r complete lines < <("${SSH[@]}" $SM01 "[ -e $run/summary.json ] && d=1 || d=0; \
    l=\$(wc -l < $run/physics_trace.jsonl 2>/dev/null || echo 0); echo \$d \$l" 2>/dev/null || echo "x 0")
  if [ "$complete" = x ]; then say "sm01 not reachable"; sleep "$poll"; continue; fi
  # trace rows are frames 0, 1, ... (header line first); a video frame every 10th row at 50 fps
  have=$(export_frames); can=$(( lines > 1 ? (lines - 2) / 10 + 1 : 0 ))
  if [ "$complete" = 0 ] && [ $(( can - have )) -lt "$min_new" ]; then sleep "$poll"; continue; fi
  # 1. export on sm01: the whole trace once the run is complete, else its complete lines so far
  if [ "$complete" = 1 ]; then src=$run/physics_trace.jsonl; else src=$pd/cycles/trace_partial.jsonl; fi
  say "round: run complete $complete, $lines trace lines, $have frames exported before"
  # shellcheck disable=SC2029
  if ! "${SSH[@]}" $SM01 "cd $SM01_W && mkdir -p $pd/cycles && \
      { [ $complete = 1 ] || head -n $lines $run/physics_trace.jsonl > $src; } && \
      timeout 3600 ~/flyc-remote/bin/fly-run ~/flyc-remote/venv/bin/python -I \
        tools/fly-pair-mujoco/scripts/export_cycles.py $model $src $pd/cycles/export --fps 50 \
        --size 1920x1080 >> $pd/cycles/export.log 2>&1"; then
    say "export failed (see $pd/cycles/export.log on sm01)"; sleep "$poll"; continue
  fi
  mkdir -p "$out/export" "$out/frames"
  "${RS[@]}" --delete "$SM01:$pd/cycles/export/" "$out/export/" || { say "export copy failed"; sleep "$poll"; continue; }
  say "exported $(export_frames) frames"
  # 2. render what is not rendered yet
  hosts=$(head -1 "$out/farm_hosts" 2>/dev/null || echo sm01); hosts=${hosts:-sm01}
  if [ -e "$out/sm00_stopped.txt" ]; then hosts=${hosts//sm00/}; fi
  if [ "$complete" = 1 ]; then fin=0; else fin=1; fi
  FARM_NO_FINISH=$fin FARM_HOSTS="$hosts" FARM_TAG=$(basename "$out") \
    bash "$S/render_farm.sh" "$out/export" "$out/frames" "$out/robot.mp4"; rc=$?
  say "render_farm.sh (hosts $hosts) rc $rc"
  if grep -q "sm00 STOPPED" "$out/frames/farm.log" 2>/dev/null && [ ! -e "$out/sm00_stopped.txt" ]; then
    grep "sm00 STOPPED" "$out/frames/farm.log" | tail -1 > "$out/sm00_stopped.txt"
    say "sm00 left out from now on: $(cat "$out/sm00_stopped.txt")"
  fi
  if [ -e "$out/robot.mp4" ]; then
    "${RS[@]}" "$out/robot.mp4" "$SM01:$pd/robot.mp4" && say "robot.mp4 copied to sm01 $pd/robot.mp4"
    exit 0
  fi
  [ $rc -eq 0 ] || sleep "$poll"
done
