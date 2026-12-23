#!/usr/bin/env bash
# SPDX-FileCopyrightText: masterkiga
# SPDX-License-Identifier: MIT
# The robot pane, path-traced on two hosts: a frame queue that sm01 and sm00 drain together.
#   render_farm.sh EXPORT_DIR FRAMES_DIR OUT.mp4
# EXPORT_DIR and FRAMES_DIR are on this machine (the laptop worktree); it only orchestrates (ssh,
# rsync), every frame renders on a host. Each host claims the next unrendered frames (CHUNK at a
# time, claims are atomic mkdirs under FRAMES_DIR/.claim) only while its nm-gpu lease is granted
# (the host's fly-gpu wrapper), renders them into its own copy, and the frames are copied back
# into FRAMES_DIR. When every frame is back, finish_cycles.py joins them on sm01 and OUT.mp4 is
# copied back.
#   sm01 (fly-gpu in flyjobs.slice): when its GPU is not spare it renders ONE frame on the CPU
#        (fly-run, as robot_cycles.sh does) and asks for the GPU again.
#   sm00 (fly-gpu in flyrender.slice, GPU ONLY): no CPU fallback, ever. Not spare -> wait and ask
#        again. World-pace guard, from the shared Webots world's own journal pace lines
#        (world-pace): sm00 never starts, and stops for good, if the pace falls below
#        SM00_PACE_FLOOR (0.5x) or below SM00_PACE_DROP (0.85) x its baseline, or if no pace line
#        can be read. The baseline is the median pace over the 10 min before sm00 starts, taken
#        only while no build or copy runs on sm00 (cargo, rustc, cmake, nvcc, rsync, cc1plus: a
#        depressed window is no baseline); the reason is written to FRAMES_DIR/farm_sm00_stop.txt.
# Resumable: a frame already in FRAMES_DIR is kept; a second driver on the same FRAMES_DIR is
# refused (flock).
# Env: CYCLES_SAMPLES (64), CYCLES_CHUNK (3), CYCLES_LABEL (finish_cycles.py corner label),
#      FARM_TAG (host-side directory name; default: the FRAMES_DIR basename's parent),
#      SM01_NEED_MIB / SM00_NEED_MIB (the lease: the measured VRAM peak of a frame plus about
#      15 %; 1024 for the default options, 1792 with "--denoiser optix"; LOCAL_CHANGES / the
#      2026-12-23 sm01 measurement), SM01_ARGS / SM00_ARGS (render_cycles.py GPU options; default
#      OptiX with OIDN on the CPU at tile 512, the smallest footprint; the OptiX denoiser only
#      when the CPU is the bottleneck), FARM_HOSTS ("sm01 sm00"), SM00_PACE_DROP (0.85),
#      SM00_PACE_FLOOR (0.5), FARM_WAIT_S (60),
#      FARM_NO_FINISH (1: stop once every frame of the export is back, without joining; for an
#      export that is still growing, render_progressive.sh),
#      SM01_CPU_FALLBACK (1; 0: sm01 never renders on the CPU either and waits for its GPU like
#      sm00, e.g. while a closed loop shares flyjobs.slice's CPUs),
#      SM01_THREADS / SM00_THREADS (4): Blender's CPU threads of a GPU frame (scene sync and the
#      OIDN denoise; 8 on sm01 took a frame from 51 to 37 s while a closed loop ran, 23 Dec;
#      sm00's flyrender.slice has 4 CPUs),
#      SM01_RENDER_GIB (3): sm01 claims frames only while flyjobs.slice's anonymous memory plus
#      this stays below the slice's MemoryHigh (a closed loop in the slice keeps its room).
set -u
[ $# -eq 3 ] || { sed -n 4,35p "$0"; exit 2; }
exp=$(readlink -f "$1"); frames=$(readlink -f "$2"); out=$(readlink -f "$3")
mkdir -p "$frames/.claim" || exit 1
exec 9> "$frames/.farm.lock"
flock -n 9 || { echo "another render_farm.sh drives $frames" >&2; exit 1; }
rm -rf "$frames/.claim"; mkdir -p "$frames/.claim"
n=$(python3 -I -c 'import json, sys; print(json.load(open(sys.argv[1]))["frames"])' "$exp/scene.json") || exit 1
samples=${CYCLES_SAMPLES:-64}; chunk=${CYCLES_CHUNK:-3}; wait_s=${FARM_WAIT_S:-60}
tag=${FARM_TAG:-$(basename "$(dirname "$frames")")}
hosts=${FARM_HOSTS:-sm01 sm00}
SSH=(ssh -n -o BatchMode=yes -o ConnectTimeout=10 -o ServerAliveInterval=30 -o ServerAliveCountMax=4)
RS=(rsync -a -e "ssh -o BatchMode=yes -o ConnectTimeout=10")
SM01=pbisaacs@192.168.1.68; SM01_W=/home/pbisaacs/Developer/neuralmimicry/wt/aarnn-fly-complete
SM00=pbisaacs@192.168.1.66
log=$frames/farm.log
say() { echo "$(date -u +%FT%TZ) $*" >> "$log"; }
png() { printf '%s/frame_%06d.png' "$1" "$2"; }

host_addr() { [ "$1" = sm01 ] && echo $SM01 || echo $SM00; }
host_dir() { [ "$1" = sm01 ] && echo "$SM01_W/target/flyc/farm/$tag" || echo "/home/pbisaacs/flyrender/work/$tag"; }
host_blender() {
  [ "$1" = sm01 ] && echo /home/pbisaacs/flyc-remote/opt/blender-5.3.1-linux-x64/blender ||
    echo /home/pbisaacs/flyrender/opt/blender-5.3.1-linux-x64/blender
}
DEFAULT_ARGS="--gpu-kind optix --denoiser oidn --denoise-device cpu --tile 512"
host_gpu() { [ "$1" = sm01 ] && echo "/home/pbisaacs/flyc-remote/bin/fly-gpu ${SM01_NEED_MIB:-1024}" ||
  echo "/home/pbisaacs/flyrender/bin/fly-gpu ${SM00_NEED_MIB:-1024}"; }
host_args() { [ "$1" = sm01 ] && echo "${SM01_ARGS:-$DEFAULT_ARGS}" || echo "${SM00_ARGS:-$DEFAULT_ARGS}"; }
host_threads() { [ "$1" = sm01 ] && echo "${SM01_THREADS:-4}" || echo "${SM00_THREADS:-4}"; }
host_script() { [ "$1" = sm01 ] && echo "$SM01_W/tools/fly-pair-mujoco/scripts/render_cycles.py" ||
  echo "/home/pbisaacs/flyrender/work/render_cycles.py"; }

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
    cmd="/home/pbisaacs/flyc-remote/bin/fly-run $cmd --device cpu --denoiser oidn --threads 12"
  fi
  "${SSH[@]}" "$(host_addr "$h")" "$cmd >> $d/render.log 2>&1"
}

pace_base=
sm00_busy() {  # a build or copy running on sm00 (anyone's): no baseline from such a window
  "${SSH[@]}" $SM00 "ps -eo comm= | grep -E -x -q 'cargo|rustc|cmake|nvcc|cicc|ptxas|cc1plus|rsync'"
}
pace_ok() {  # sm00 only: the world's pace is above the floor and has not dropped since sm00 started
  local nl med floor=${SM00_PACE_FLOOR:-0.5}
  read -r nl med < <("${SSH[@]}" $SM00 /home/pbisaacs/flyrender/bin/world-pace "$1" 2>/dev/null || echo "0 0")
  if [ "${nl:-0}" -lt 2 ]; then
    echo "$(date -u +%FT%TZ) fewer than 2 world pace lines in the last $1 s" > "$frames/farm_sm00_stop.txt"; return 1
  fi
  if awk -v m="$med" -v f="$floor" 'BEGIN{exit !(m < f)}'; then
    echo "$(date -u +%FT%TZ) world pace ${med}x (median of $nl lines, last $1 s) below the ${floor}x floor" > "$frames/farm_sm00_stop.txt"
    return 1
  fi
  if [ -z "$pace_base" ]; then
    [ "$nl" -ge 4 ] || { echo "$(date -u +%FT%TZ) fewer than 4 world pace lines in the last $1 s before sm00 started" > "$frames/farm_sm00_stop.txt"; return 1; }
    pace_base=$med; say "sm00: world pace before rendering ${med}x (median of $nl lines, no build or copy running)"; return 0
  fi
  if awk -v m="$med" -v b="$pace_base" -v f="${SM00_PACE_DROP:-0.85}" 'BEGIN{exit !(m < f * b)}'; then
    echo "$(date -u +%FT%TZ) world pace ${med}x (median of $nl lines, last $1 s) below ${SM00_PACE_DROP:-0.85} x ${pace_base}x before sm00 rendered" > "$frames/farm_sm00_stop.txt"
    return 1
  fi
  return 0
}

sm01_room() {  # flyjobs.slice keeps SM01_RENDER_GIB below its MemoryHigh for a render (anonymous memory)
  "${SSH[@]}" $SM01 'cg=/sys/fs/cgroup$(systemctl --user show -p ControlGroup --value flyjobs.slice); \
    hi=$(cat "$cg/memory.high"); [ "$hi" = max ] && exit 0; \
    an=$(awk "\$1 == \"anon\" {print \$2}" "$cg/memory.stat"); \
    [ $(( ${an:-0} + '"${SM01_RENDER_GIB:-3}"' * 1073741824 )) -lt "$hi" ]'
}

worker() {  # HOST
  local h=$1 ab a b rc k fails=0 roomless=0
  while [ "$(missing)" -gt 0 ]; do
    if [ "$h" = sm00 ] && ! pace_ok 120; then say "sm00 STOPPED: $(cat "$frames/farm_sm00_stop.txt")"; return 1; fi
    if [ "$h" = sm01 ] && ! sm01_room; then
      [ $(( roomless++ % 30 )) -eq 0 ] && say "sm01: flyjobs.slice has no room for a render, waiting"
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
    if [ "$h" = sm01 ] && [ $rc -ne 75 ] && [ "${SM01_CPU_FALLBACK:-1}" = 1 ]; then
      k=$(first_missing_in $a $b)
      render_on sm01 $k $(( k + 1 )) cpu; rc=$?; fetch sm01 $k $(( k + 1 ))
      say "sm01 frame $k on the CPU: rc $rc"
      [ -e "$(png "$frames" $k)" ] && fails=0 || fails=$(( fails + 1 ))
      release $a $b
    else
      release $a $b; sleep "$wait_s"   # sm00: GPU only, never the CPU
    fi
  done
}
missing_in() { local k c=0; for (( k = $1; k < $2; ++k )); do [ -e "$(png "$frames" $k)" ] || c=$(( c + 1 )); done; echo $c; }
first_missing_in() { local k; for (( k = $1; k < $2; ++k )); do [ -e "$(png "$frames" $k)" ] || break; done; echo $k; }

say "start: $n frames, $samples samples, chunk $chunk, hosts $hosts, tag $tag"
for h in $hosts; do  # each host's copy of the export (and of render_cycles.py on sm00)
  "${SSH[@]}" "$(host_addr "$h")" "mkdir -p $(host_dir "$h")/export $(host_dir "$h")/frames" || exit 1
  "${RS[@]}" --delete "$exp/" "$(host_addr "$h"):$(host_dir "$h")/export/" || exit 1
done
case " $hosts " in *" sm00 "*)
  "${RS[@]}" "$(dirname "$(readlink -f "${BASH_SOURCE[0]}")")/render_cycles.py" $SM00:/home/pbisaacs/flyrender/work/ || exit 1
  rm -f "$frames/farm_sm00_stop.txt"
  # the baseline window: 10 min in which no build or copy ran on sm00 (ps every 30 s)
  ok=1; for (( i = 0; i < 20; ++i )); do sm00_busy && { ok=0; break; }; sleep 30; done
  if [ $ok -eq 1 ] && pace_ok 600; then :; else
    [ $ok -eq 1 ] || echo "$(date -u +%FT%TZ) a build or copy ran on sm00 during the baseline window" > "$frames/farm_sm00_stop.txt"
    say "sm00 not used: $(cat "$frames/farm_sm00_stop.txt")"; hosts=${hosts/sm00/}
  fi ;;
esac
pids=()
for h in $hosts; do worker "$h" & pids+=($!); done
for p in "${pids[@]}"; do wait "$p"; done
[ "$(missing)" -eq 0 ] || { say "frames missing: $(missing)"; exit 1; }
[ "${FARM_NO_FINISH:-0}" = 1 ] && { say "all $n frames back (FARM_NO_FINISH: not joined)"; exit 0; }
say "all $n frames back; joining on sm01"
d=$(host_dir sm01)
"${RS[@]}" "$frames/" $SM01:$d/frames/ || exit 1
"${SSH[@]}" $SM01 "cd $SM01_W && /home/pbisaacs/flyc-remote/bin/fly-run /home/pbisaacs/flyc-remote/venv/bin/python -I tools/fly-pair-mujoco/scripts/finish_cycles.py $d/export $d/frames $d/out.mp4 ${CYCLES_LABEL:+--label '$CYCLES_LABEL'} >> $d/finish.log 2>&1" || exit 1
"${RS[@]}" $SM01:$d/out.mp4 "$out" && say "done: $out"
