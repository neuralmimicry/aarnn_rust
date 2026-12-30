#!/usr/bin/env bash
# SPDX-FileCopyrightText: masterkiga
# SPDX-License-Identifier: MIT
# The robot pane, path-traced on two hosts: a frame queue that the loop host and a GPU-only host
# drain together.
#   render_farm.sh EXPORT_DIR FRAMES_DIR OUT.mp4
# EXPORT_DIR and FRAMES_DIR are on this machine; it only orchestrates (ssh, rsync), every frame
# renders on a host. Each host claims the next unrendered frames (CHUNK at a time, claims are
# atomic mkdirs under FRAMES_DIR/.claim) only while its nm-gpu lease is granted (the host's fly-gpu
# wrapper), renders them into its own copy, and the frames are copied back into FRAMES_DIR. When
# every frame is back, finish_cycles.py joins them on the loop host and OUT.mp4 is copied back.
# Hosts are named by role in FARM_HOSTS ("loop gpu"); their addresses and paths come from
# farm.local.env beside this script (untracked; copy farm.example.env) or FARM_CONFIG, or the
# environment. No host name, address or home path belongs in this file.
#   loop (fly-gpu in the fly job slice, the host that runs the closed loops): when its GPU is not
#        spare it renders ONE frame on the CPU (fly-run, as robot_cycles.sh does) and asks for the
#        GPU again.
#   gpu  (fly-gpu in its render slice, GPU ONLY): no CPU fallback, ever. Not spare -> wait and ask
#        again. World-pace guard, from the shared Webots world's own journal pace lines
#        (FLY_GPU_PACE): the gpu host never starts, and stops for good, if the pace falls below
#        GPU_PACE_FLOOR (0.5x) or below GPU_PACE_DROP (0.85) x its baseline, or if no pace line
#        can be read. The baseline is the median pace over the 10 min before it starts, taken
#        only while no build or copy runs there (cargo, rustc, cmake, nvcc, rsync, cc1plus: a
#        depressed window is no baseline); the reason is written to FRAMES_DIR/farm_gpu_stop.txt.
# Resumable: a frame already in FRAMES_DIR is kept; a second driver on the same FRAMES_DIR is
# refused (flock).
# Hosts (farm.example.env): FLY_RUN_HOST, FLY_RUN_WORKTREE, FLY_RUN_WRAP, FLY_RUN_GPU_WRAP,
#      FLY_RUN_BLENDER, FLY_RUN_PYTHON, FLY_RUN_SLICE (flyjobs.slice); FLY_GPU_HOST,
#      FLY_GPU_WORKDIR, FLY_GPU_WRAP, FLY_GPU_BLENDER, FLY_GPU_PACE.
# Env: CYCLES_SAMPLES (64), CYCLES_CHUNK (3), CYCLES_LABEL (finish_cycles.py corner label),
#      FARM_TAG (host-side directory name; default: the FRAMES_DIR basename's parent),
#      LOOP_NEED_MIB / GPU_NEED_MIB (the lease: the measured VRAM peak of a frame plus about
#      15 %; 1024 for the default options, 1792 with "--denoiser optix"; LOCAL_CHANGES / the
#      2026-12-23 measurement), LOOP_ARGS / GPU_ARGS (render_cycles.py GPU options; default
#      OptiX with OIDN on the CPU at tile 512, the smallest footprint; the OptiX denoiser only
#      when the CPU is the bottleneck), FARM_HOSTS ("loop gpu"), GPU_PACE_DROP (0.85),
#      GPU_PACE_FLOOR (0.5), FARM_WAIT_S (60),
#      FARM_NO_FINISH (1: stop once every frame of the export is back, without joining; for an
#      export that is still growing, render_progressive.sh),
#      LOOP_CPU_FALLBACK (1; 0: the loop host never renders on the CPU either and waits for its
#      GPU like the gpu host, e.g. while a closed loop shares the fly job slice's CPUs),
#      LOOP_CPU_THREADS (12): Blender's threads of a CPU frame,
#      LOOP_THREADS / GPU_THREADS (4): Blender's CPU threads of a GPU frame (scene sync and the
#      OIDN denoise; 8 on the loop host took a frame from 51 to 37 s while a closed loop ran,
#      23 Dec; the gpu host's render slice has 4 CPUs),
#      LOOP_RENDER_GIB (3): the loop host claims frames only while the fly job slice's anonymous
#      memory plus this stays below the slice's MemoryHigh (a closed loop in the slice keeps its
#      room).
set -u
[ $# -eq 3 ] || { sed -n 4,48p "$0"; exit 2; }
exp=$(readlink -f "$1"); frames=$(readlink -f "$2"); out=$(readlink -f "$3")
mkdir -p "$frames/.claim" || exit 1
exec 9> "$frames/.farm.lock"
flock -n 9 || { echo "another render_farm.sh drives $frames" >&2; exit 1; }
rm -rf "$frames/.claim"; mkdir -p "$frames/.claim"
n=$(python3 -I -c 'import json, sys; print(json.load(open(sys.argv[1]))["frames"])' "$exp/scene.json") || exit 1
samples=${CYCLES_SAMPLES:-64}; chunk=${CYCLES_CHUNK:-3}; wait_s=${FARM_WAIT_S:-60}
tag=${FARM_TAG:-$(basename "$(dirname "$frames")")}
hosts=${FARM_HOSTS:-loop gpu}
conf=${FARM_CONFIG:-$(dirname "$(readlink -f "${BASH_SOURCE[0]}")")/farm.local.env}
# shellcheck disable=SC1090
[ -r "$conf" ] && . "$conf"
need() {  # VAR...: each must be set (farm.local.env or the environment)
  local v; for v; do
    [ -n "${!v:-}" ] || { echo "render_farm.sh: $v is not set (see farm.example.env)" >&2; exit 2; }
  done
}
need FLY_RUN_HOST FLY_RUN_WORKTREE FLY_RUN_WRAP FLY_RUN_GPU_WRAP FLY_RUN_BLENDER FLY_RUN_PYTHON
case " $hosts " in *" gpu "*) need FLY_GPU_HOST FLY_GPU_WORKDIR FLY_GPU_WRAP FLY_GPU_BLENDER FLY_GPU_PACE ;; esac
slice=${FLY_RUN_SLICE:-flyjobs.slice}
SSH=(ssh -n -o BatchMode=yes -o ConnectTimeout=10 -o ServerAliveInterval=30 -o ServerAliveCountMax=4)
RS=(rsync -a -e "ssh -o BatchMode=yes -o ConnectTimeout=10")
LOOP=$FLY_RUN_HOST; LOOP_W=$FLY_RUN_WORKTREE
GPU=${FLY_GPU_HOST:-}
log=$frames/farm.log
say() { echo "$(date -u +%FT%TZ) $*" >> "$log"; }
png() { printf '%s/frame_%06d.png' "$1" "$2"; }

host_addr() { [ "$1" = loop ] && echo "$LOOP" || echo "$GPU"; }
host_dir() { [ "$1" = loop ] && echo "$LOOP_W/target/flyc/farm/$tag" || echo "$FLY_GPU_WORKDIR/$tag"; }
host_blender() { [ "$1" = loop ] && echo "$FLY_RUN_BLENDER" || echo "$FLY_GPU_BLENDER"; }
DEFAULT_ARGS="--gpu-kind optix --denoiser oidn --denoise-device cpu --tile 512"
host_gpu() { [ "$1" = loop ] && echo "$FLY_RUN_GPU_WRAP ${LOOP_NEED_MIB:-1024}" ||
  echo "$FLY_GPU_WRAP ${GPU_NEED_MIB:-1024}"; }
host_args() { [ "$1" = loop ] && echo "${LOOP_ARGS:-$DEFAULT_ARGS}" || echo "${GPU_ARGS:-$DEFAULT_ARGS}"; }
host_threads() { [ "$1" = loop ] && echo "${LOOP_THREADS:-4}" || echo "${GPU_THREADS:-4}"; }
host_script() { [ "$1" = loop ] && echo "$LOOP_W/tools/fly-pair-mujoco/scripts/render_cycles.py" ||
  echo "$FLY_GPU_WORKDIR/render_cycles.py"; }

claim() {  # -> "a b": the next run of up to CHUNK unrendered, unclaimed frames (claimed), or nothing
  local k a=-1 b=-1
  for (( k = 0; k < n; ++k )); do
    [ -e "$(png "$frames" $k)" ] && { [ $a -ge 0 ] && break; continue; }
    if mkdir "$frames/.claim/$k" 2>/dev/null; then
      [ $a -lt 0 ] && a=$k; b=$(( k + 1 )); [ $(( b - a )) -ge $chunk ] && break
    else
      [ $a -ge 0 ] && break
    fi
  done
  [ $a -ge 0 ] && echo "$a $b"
}
release() { local k; for (( k = $1; k < $2; ++k )); do rmdir "$frames/.claim/$k" 2>/dev/null; done; }
missing() { local k c=0; for (( k = 0; k < n; ++k )); do [ -e "$(png "$frames" $k)" ] || c=$(( c + 1 )); done; echo $c; }
fetch() {  # HOST A B: copy back the frames the host has of [A, B)
  local h=$1 k files=()
  for (( k = $2; k < $3; ++k )); do files+=("$(printf 'frame_%06d.png' $k)"); done
  "${RS[@]}" --ignore-missing-args "${files[@]/#/$(host_addr "$h"):$(host_dir "$h")/frames/}" "$frames/" 2>> "$log"
}
render_on() {  # HOST A B DEVICE: rc of the host's render of [A, B)
  local h=$1 a=$2 b=$3 dev=$4 d; d=$(host_dir "$h")
  local cmd
  cmd="$(host_blender "$h") -b --factory-startup -P $(host_script "$h") -- $d/export $d/frames"
  cmd+=" --start $a --end $b --samples $samples"
  if [ "$dev" = gpu ]; then
    cmd="$(host_gpu "$h") $cmd --device gpu --threads $(host_threads "$h") $(host_args "$h")"
  else
    cmd="$FLY_RUN_WRAP $cmd --device cpu --denoiser oidn --threads ${LOOP_CPU_THREADS:-12}"
  fi
  "${SSH[@]}" "$(host_addr "$h")" "$cmd >> $d/render.log 2>&1"
}

pace_base=
gpu_busy() {  # a build or copy running on the gpu host (anyone's): no baseline from such a window
  "${SSH[@]}" "$GPU" "ps -eo comm= | grep -E -x -q 'cargo|rustc|cmake|nvcc|cicc|ptxas|cc1plus|rsync'"
}
pace_ok() {  # gpu host only: the world's pace is above the floor and has not dropped since it started
  local nl med floor=${GPU_PACE_FLOOR:-0.5}
  read -r nl med < <("${SSH[@]}" "$GPU" "$FLY_GPU_PACE" "$1" 2>/dev/null || echo "0 0")
  if [ "${nl:-0}" -lt 2 ]; then
    echo "$(date -u +%FT%TZ) fewer than 2 world pace lines in the last $1 s" > "$frames/farm_gpu_stop.txt"; return 1
  fi
  if awk -v m="$med" -v f="$floor" 'BEGIN{exit !(m < f)}'; then
    echo "$(date -u +%FT%TZ) world pace ${med}x (median of $nl lines, last $1 s) below the ${floor}x floor" > "$frames/farm_gpu_stop.txt"
    return 1
  fi
  if [ -z "$pace_base" ]; then
    [ "$nl" -ge 4 ] || { echo "$(date -u +%FT%TZ) fewer than 4 world pace lines in the last $1 s before the gpu host started" > "$frames/farm_gpu_stop.txt"; return 1; }
    pace_base=$med; say "gpu: world pace before rendering ${med}x (median of $nl lines, no build or copy running)"; return 0
  fi
  if awk -v m="$med" -v b="$pace_base" -v f="${GPU_PACE_DROP:-0.85}" 'BEGIN{exit !(m < f * b)}'; then
    echo "$(date -u +%FT%TZ) world pace ${med}x (median of $nl lines, last $1 s) below ${GPU_PACE_DROP:-0.85} x ${pace_base}x before the gpu host rendered" > "$frames/farm_gpu_stop.txt"
    return 1
  fi
  return 0
}

loop_room() {  # the fly job slice keeps LOOP_RENDER_GIB below its MemoryHigh for a render (anonymous memory)
  "${SSH[@]}" "$LOOP" 'cg=/sys/fs/cgroup$(systemctl --user show -p ControlGroup --value '"$slice"'); \
    hi=$(cat "$cg/memory.high"); [ "$hi" = max ] && exit 0; \
    an=$(awk "\$1 == \"anon\" {print \$2}" "$cg/memory.stat"); \
    [ $(( ${an:-0} + '"${LOOP_RENDER_GIB:-3}"' * 1073741824 )) -lt "$hi" ]'
}

worker() {  # HOST
  local h=$1 ab a b rc k fails=0 roomless=0
  while [ "$(missing)" -gt 0 ]; do
    if [ "$h" = gpu ] && ! pace_ok 120; then say "gpu STOPPED: $(cat "$frames/farm_gpu_stop.txt")"; return 1; fi
    if [ "$h" = loop ] && ! loop_room; then
      [ $(( roomless++ % 30 )) -eq 0 ] && say "loop: $slice has no room for a render, waiting"
      sleep "$wait_s"; continue
    fi
    [ $fails -ge 3 ] && { say "$h STOPPED: 3 failed renders in a row (see $(host_dir "$h")/render.log)"; return 1; }
    ab=$(claim) || true
    [ -n "$ab" ] || { sleep 20; continue; }   # everything left is claimed by the other host
    read -r a b <<< "$ab"
    render_on "$h" $a $b gpu; rc=$?
    fetch "$h" $a $b
    if [ "$(missing_in $a $b)" -eq 0 ]; then
      say "$h frames $a..$b done"; fails=0; release $a $b; continue
    fi
    say "$h frames $a..$b: GPU rc $rc"
    # rc 3 / 4: GPU not spare / none; 75: MemAvailable guard; anything else: a release request
    # (the scope killed) or a failed render
    case $rc in 3|4|75) ;; *) [ "$(missing_in $a $b)" -eq $(( b - a )) ] && fails=$(( fails + 1 )) ;; esac
    if [ "$h" = loop ] && [ $rc -ne 75 ] && [ "${LOOP_CPU_FALLBACK:-1}" = 1 ]; then
      k=$(first_missing_in $a $b)
      render_on loop $k $(( k + 1 )) cpu; rc=$?; fetch loop $k $(( k + 1 ))
      say "loop frame $k on the CPU: rc $rc"
      [ -e "$(png "$frames" $k)" ] && fails=0 || fails=$(( fails + 1 ))
      release $a $b
    else
      release $a $b; sleep "$wait_s"   # gpu host: GPU only, never the CPU
    fi
  done
}
missing_in() { local k c=0; for (( k = $1; k < $2; ++k )); do [ -e "$(png "$frames" $k)" ] || c=$(( c + 1 )); done; echo $c; }
first_missing_in() { local k; for (( k = $1; k < $2; ++k )); do [ -e "$(png "$frames" $k)" ] || break; done; echo $k; }

say "start: $n frames, $samples samples, chunk $chunk, hosts $hosts, tag $tag"
for h in $hosts; do  # each host's copy of the export (and of render_cycles.py on the gpu host)
  "${SSH[@]}" "$(host_addr "$h")" "mkdir -p $(host_dir "$h")/export $(host_dir "$h")/frames" || exit 1
  "${RS[@]}" --delete "$exp/" "$(host_addr "$h"):$(host_dir "$h")/export/" || exit 1
done
case " $hosts " in *" gpu "*)
  "${RS[@]}" "$(dirname "$(readlink -f "${BASH_SOURCE[0]}")")/render_cycles.py" "$GPU:$FLY_GPU_WORKDIR/" || exit 1
  rm -f "$frames/farm_gpu_stop.txt"
  # the baseline window: 10 min in which no build or copy ran on the gpu host (ps every 30 s)
  ok=1; for (( i = 0; i < 20; ++i )); do gpu_busy && { ok=0; break; }; sleep 30; done
  if [ $ok -eq 1 ] && pace_ok 600; then :; else
    [ $ok -eq 1 ] || echo "$(date -u +%FT%TZ) a build or copy ran on the gpu host during the baseline window" > "$frames/farm_gpu_stop.txt"
    say "gpu not used: $(cat "$frames/farm_gpu_stop.txt")"; hosts=${hosts/gpu/}
  fi ;;
esac
pids=()
for h in $hosts; do worker "$h" & pids+=($!); done
for p in "${pids[@]}"; do wait "$p"; done
[ "$(missing)" -eq 0 ] || { say "frames missing: $(missing)"; exit 1; }
[ "${FARM_NO_FINISH:-0}" = 1 ] && { say "all $n frames back (FARM_NO_FINISH: not joined)"; exit 0; }
say "all $n frames back; joining on the loop host"
d=$(host_dir loop)
"${RS[@]}" "$frames/" "$LOOP:$d/frames/" || exit 1
"${SSH[@]}" "$LOOP" "cd $LOOP_W && $FLY_RUN_WRAP $FLY_RUN_PYTHON -I tools/fly-pair-mujoco/scripts/finish_cycles.py $d/export $d/frames $d/out.mp4 ${CYCLES_LABEL:+--label '$CYCLES_LABEL'} >> $d/finish.log 2>&1" || exit 1
"${RS[@]}" "$LOOP:$d/out.mp4" "$out" && say "done: $out"
