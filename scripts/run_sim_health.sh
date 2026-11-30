#!/usr/bin/env bash
# SPDX-FileCopyrightText: masterkiga
# SPDX-License-Identifier: MIT
#
# Licensed under the MIT License. See LICENSE in the project root.
#
# run_sim_health.sh - memory cap and process-health helpers for run_sim.sh.
#
# Sourced by scripts/run_sim.sh (and by scripts/qa/test_run_sim_health.py,
# which drives these functions with fake processes, logs and cgroup files).
# Only functions and defaults live here; nothing runs on source.
#
# Why (29 Nov 2026): the FAFB worker was killed by the kernel OOM killer while
# run_sim.sh kept "retrying idempotent Start ... pending worker
# acknowledgement" until Ctrl-C. The launcher watched only its direct children
# (run_webot.sh stays alive when a worker dies) and never said why the fly did
# not move. These helpers find the worker PIDs from their logs, notice any
# exit, name the likely cause (OOM kills are read from the scope's
# memory.events and the kernel log) and bound the Start acknowledgement wait.
#
# Environment:
#   NM_START_ACK_TIMEOUT        seconds to wait for every worker to apply Start
#                               (default 300; --start-ack-timeout overrides)
#   NM_MEMORY_MAX               explicit systemd MemoryMax for the launch scope
#   NM_MEMORY_HOST_RESERVE_MB   memory left to the rest of the host when the cap
#                               is derived from MemAvailable (default 2048)
#   NM_RUN_SIM_MEMINFO          meminfo path (tests; default /proc/meminfo)
#   NM_RUN_SIM_MEMORY_EVENTS    memory.events path (tests; default: this
#                               process's cgroup v2 memory.events)
#   NM_RUN_SIM_KERNEL_LOG       file to search instead of the kernel log (tests)

# Worker log path -> "pid starttime", filled lazily from the session logs.
declare -gA SIM_WORKER_PIDS=()

nm_meminfo_kb() {
  # nm_meminfo_kb <Key>: value in kB from /proc/meminfo (empty when unknown).
  awk -v key="$1:" '$1 == key { print $2; exit }' "${NM_RUN_SIM_MEMINFO:-/proc/meminfo}" 2>/dev/null
}

nm_memory_guard_max() {
  # Print the MemoryMax for the launch scope and, on stderr, why.
  #
  # The old cap was a flat 80 % of RAM. On a 60 GB laptop that is 48 GB while
  # only ~32 GB were actually available, so the scope cap never applied: the
  # worker grew to 31.5 GB and the *global* OOM killer fired, which may pick
  # any process on the host. Capping at MemAvailable minus a reserve keeps a
  # runaway inside the scope (memcg OOM), where it is recorded in
  # memory.events and reported below.
  if [ -n "${NM_MEMORY_MAX:-}" ]; then
    echo "$NM_MEMORY_MAX"
    return 0
  fi
  local total_kb avail_kb reserve_kb ratio_kb avail_cap_kb floor_kb cap_kb
  total_kb="$(nm_meminfo_kb MemTotal)"
  avail_kb="$(nm_meminfo_kb MemAvailable)"
  if ! [[ "$total_kb" =~ ^[0-9]+$ && "$avail_kb" =~ ^[0-9]+$ ]]; then
    echo "80%"
    return 0
  fi
  reserve_kb=$(( ${NM_MEMORY_HOST_RESERVE_MB:-2048} * 1024 ))
  ratio_kb=$(( total_kb * 80 / 100 ))
  avail_cap_kb=$(( avail_kb - reserve_kb ))
  floor_kb=$(( 2 * 1024 * 1024 ))
  cap_kb="$ratio_kb"
  if [ "$avail_cap_kb" -lt "$ratio_kb" ]; then
    cap_kb="$avail_cap_kb"
    if [ "$cap_kb" -lt "$floor_kb" ]; then cap_kb="$floor_kb"; fi
    echo "run_sim.sh: MemAvailable is $(( avail_kb / 1024 )) MB, below 80% of RAM ($(( ratio_kb / 1024 )) MB);" \
      "capping the launch at $(( cap_kb / 1024 )) MB (MemAvailable - ${NM_MEMORY_HOST_RESERVE_MB:-2048} MB reserve)" \
      "so a runaway is stopped inside the scope instead of by the global OOM killer. Set NM_MEMORY_MAX to override." >&2
  fi
  echo "$(( cap_kb / 1024 ))M"
}

nm_memory_events_path() {
  if [ -n "${NM_RUN_SIM_MEMORY_EVENTS:-}" ]; then
    echo "$NM_RUN_SIM_MEMORY_EVENTS"
    return 0
  fi
  local rel
  rel="$(awk -F'::' '/^0::/{print $2; exit}' /proc/self/cgroup 2>/dev/null)"
  [ -n "$rel" ] || return 1
  echo "/sys/fs/cgroup${rel}/memory.events"
}

nm_oom_kill_count() {
  # OOM kills of processes in this launch's cgroup (memory.events is
  # hierarchical and counts global as well as cgroup OOM kills); 0 if unknown.
  local events count
  events="$(nm_memory_events_path)" || { echo 0; return 0; }
  count="$(awk '$1 == "oom_kill" { print $2; exit }' "$events" 2>/dev/null)"
  [[ "$count" =~ ^[0-9]+$ ]] || count=0
  echo "$count"
}

sim_health_init() {
  # Record the OOM-kill baseline; call once before launching the runtime.
  SIM_OOM_KILL_BASELINE="$(nm_oom_kill_count)"
  SIM_HEALTH_STARTED_EPOCH="$(date +%s)"
  declare -gA SIM_WORKER_PIDS=()
}

sim_pid_identity() {
  # "<state> <starttime>" of a live process (from /proc/<pid>/stat, after the
  # parenthesised command name), or nothing when it is gone.
  sed 's/.*) //' "/proc/$1/stat" 2>/dev/null | awk '{ print $1, $20 }'
}

sim_pid_alive() {
  # sim_pid_alive <pid> [<starttime>]: running, not a zombie and, when a start
  # time is given, still the same process (PIDs are reused).
  local identity state started
  identity="$(sim_pid_identity "$1")"
  [ -n "$identity" ] || return 1
  state="${identity%% *}"
  started="${identity##* }"
  [ "$state" != "Z" ] || return 1
  [ -z "${2:-}" ] || [ "$2" = "$started" ]
}

worker_pid_from_log() {
  # The runtime logs "[session] pid=N started_unix_seconds=T" first. A session
  # that started before this launch (a stale log in a reused directory) is
  # ignored.
  local line pid started
  line="$(grep -m 1 '^\[session\] pid=[0-9]' "$1" 2>/dev/null)" || return 0
  pid="$(sed -n 's/^\[session\] pid=\([0-9][0-9]*\).*/\1/p' <<<"$line")"
  started="$(sed -n 's/.*started_unix_seconds=\([0-9][0-9]*\).*/\1/p' <<<"$line")"
  if [ -n "$started" ] && [ -n "${SIM_HEALTH_STARTED_EPOCH:-}" ] \
     && [ "$started" -lt $(( SIM_HEALTH_STARTED_EPOCH - 5 )) ]; then
    return 0
  fi
  echo "$pid"
}

sim_kernel_oom_line() {
  # Best-effort kernel log line recording an OOM kill of <pid>.
  local pid="$1"
  if [ -n "${NM_RUN_SIM_KERNEL_LOG:-}" ]; then
    grep -E "Killed process ${pid}\b" "$NM_RUN_SIM_KERNEL_LOG" 2>/dev/null | tail -n 1
    return 0
  fi
  local since="${SIM_HEALTH_STARTED_EPOCH:-$(( $(date +%s) - 3600 ))}"
  if command -v journalctl >/dev/null 2>&1; then
    timeout 5 journalctl -k -q --no-pager --since "@$since" -g "Killed process ${pid}\b" 2>/dev/null | tail -n 1
  fi
}

sim_memory_summary() {
  local avail_kb events_dir current max
  avail_kb="$(nm_meminfo_kb MemAvailable)"
  events_dir="$(dirname "$(nm_memory_events_path 2>/dev/null || echo /nonexistent/x)")"
  current="$(cat "$events_dir/memory.current" 2>/dev/null || true)"
  max="$(cat "$events_dir/memory.max" 2>/dev/null || true)"
  printf 'MemAvailable %s MB' "$(( ${avail_kb:-0} / 1024 ))"
  if [[ "$current" =~ ^[0-9]+$ ]]; then printf ', scope usage %s MB' "$(( current / 1048576 ))"; fi
  if [[ "$max" =~ ^[0-9]+$ ]]; then printf ', scope cap %s MB' "$(( max / 1048576 ))"; fi
  printf '\n'
}

sim_log_tail() {
  # Last lines of a runtime log without the per-second inventory chatter.
  local log="$1" lines="${2:-20}"
  grep -v -e 'inventory accepted from' -e '^ - ' -e 'METRICS REPORT' -e '^-----' "$log" 2>/dev/null \
    | grep -v '^[[:space:]]*$' | tail -n "$lines" | sed 's/^/    /'
}

sim_report_process_exit() {
  # sim_report_process_exit <role> <name> <pid> <log> <phase>
  local role="$1" name="$2" pid="$3" log="$4" phase="$5"
  local now_oom kernel_line cause
  now_oom="$(nm_oom_kill_count)"
  kernel_line="$(sim_kernel_oom_line "$pid")"
  if [ -n "$kernel_line" ] || [ "$now_oom" -gt "${SIM_OOM_KILL_BASELINE:-0}" ]; then
    cause="killed by the kernel OOM killer (scope memory.events oom_kill ${SIM_OOM_KILL_BASELINE:-0} -> ${now_oom})"
  elif grep -q -e 'memory-peak' -e 'needs ~[0-9]* MB but only' "$log" 2>/dev/null; then
    cause="memory admission warning or refusal in its log"
  else
    cause="unexpected exit; see its log"
  fi
  {
    echo ""
    echo "run_sim.sh: ERROR: $role '$name' (pid $pid) exited $phase."
    echo "  likely cause: $cause"
    if [ -n "$kernel_line" ]; then echo "  kernel: $kernel_line"; fi
    echo "  memory now: $(sim_memory_summary)"
    if [ -f "$log" ]; then
      echo "  last lines of $log:"
      sim_log_tail "$log" 20
    fi
    case "$cause" in
      killed*)
        echo "  hint: the network did not fit in memory. Close other applications, raise NM_MEMORY_MAX," \
          "or spread the brain across more workers (--nodes N); check the '[warn] memory-peak' line above."
        ;;
    esac
    echo "run_sim.sh: shutting down the simulation."
  } >&2
}

distributed_worker_logs_with_roles() {
  # "<role>|<name>|<log>" lines for every runtime process with a session log.
  local log name
  if [ -n "${CLUSTER_LOG_DIR:-}" ]; then
    printf 'orchestrator|orchestrator|%s\n' "$CLUSTER_LOG_DIR/webots_orchestrator.log"
  fi
  while IFS= read -r log; do
    [ -n "$log" ] || continue
    name="$(basename "$log" .log)"
    printf 'distributed worker|%s|%s\n' "${name#webots_}" "$log"
  done < <(distributed_worker_log_paths)
}

distributed_runtime_health_check() {
  # distributed_runtime_health_check <phase description>
  # Returns 1 (after a report) when a worker, the orchestrator, a TCP bridge,
  # the runtime launcher or the physics owner has exited.
  local phase="${1:-while running}" role name log pid started entry i
  local -a bridges=("${BRIDGE_PIDS[@]+"${BRIDGE_PIDS[@]}"}")
  local -a brains=("${BRAIN_IDS[@]+"${BRAIN_IDS[@]}"}")
  local -a launchers=("${CLUSTER_PIDS[@]+"${CLUSTER_PIDS[@]}"}")
  while IFS='|' read -r role name log; do
    [ -n "$log" ] || continue
    entry="${SIM_WORKER_PIDS[$log]:-}"
    if [ -z "$entry" ]; then
      pid="$(worker_pid_from_log "$log")"
      [ -n "$pid" ] || continue   # not started yet
      started="$(sim_pid_identity "$pid")"
      started="${started##* }"
      entry="$pid ${started:-gone}"
      SIM_WORKER_PIDS[$log]="$entry"
    fi
    pid="${entry%% *}"
    started="${entry##* }"
    if [ "$started" = "gone" ] || ! sim_pid_alive "$pid" "$started"; then
      sim_report_process_exit "$role" "$name" "$pid" "$log" "$phase"
      return 1
    fi
  done < <(distributed_worker_logs_with_roles)
  for (( i=0; i<${#bridges[@]}; i++ )); do
    pid="${bridges[$i]}"
    if [ -n "$pid" ] && ! sim_pid_alive "$pid"; then
      name="${brains[$i]:-bridge$i}"
      sim_report_process_exit "TCP bridge" "$name" "$pid" "${CLUSTER_LOG_DIR:-.}/bridge_${name}.log" "$phase"
      return 1
    fi
  done
  for pid in "${launchers[@]}"; do
    if [ -n "$pid" ] && ! sim_pid_alive "$pid"; then
      sim_report_process_exit "distributed runtime launcher" "run_webot.sh" "$pid" \
        "${CLUSTER_LOG_DIR:-.}/runtime.log" "$phase"
      return 1
    fi
  done
  if [ -n "${MUJOCO_PID:-}" ] && ! sim_pid_alive "$MUJOCO_PID"; then
    sim_report_process_exit "${SIM_BACKEND:-physics} physics owner" "${SIM_BACKEND:-physics}" "$MUJOCO_PID" \
      "${CLUSTER_LOG_DIR:-.}/${SIM_BACKEND:-physics}.log" "$phase"
    return 1
  fi
  return 0
}

wait_for_distributed_networks_armed() {
  # Wait until every worker logs "simulator network <id> armed (playing=true)".
  # Bounded by START_ACK_TIMEOUT; fails fast when a runtime process exits.
  local timeout_s="${START_ACK_TIMEOUT:-${NM_START_ACK_TIMEOUT:-300}}"
  local deadline=$((SECONDS + timeout_s))
  local next_retry=$((SECONDS + 5))
  local -a worker_logs=()
  mapfile -t worker_logs < <(distributed_worker_log_paths)
  local brain_id
  local -a missing_brains=()

  echo "run_sim.sh: waiting up to ${timeout_s}s for Start to reach all distributed workers …"
  while :; do
    missing_brains=()
    local log_file brain_ready
    for brain_id in "${BRAIN_IDS[@]}"; do
      brain_ready=1
      for log_file in "${worker_logs[@]}"; do
        if ! grep -Fq "simulator network ${brain_id} armed (playing=true)" "$log_file" 2>/dev/null; then
          brain_ready=0
          break
        fi
      done
      if [ "$brain_ready" -eq 0 ]; then missing_brains+=("$brain_id"); fi
    done
    if [ "${#missing_brains[@]}" -eq 0 ]; then
      echo "run_sim.sh: Start reached all ${#worker_logs[@]} distributed worker(s) for all ${#BRAIN_IDS[@]} network(s)."
      return 0
    fi
    if ! distributed_runtime_health_check "while waiting for its Start acknowledgement"; then
      return 1
    fi
    if [ "$SECONDS" -ge "$deadline" ]; then
      break
    fi
    if [ "$SECONDS" -ge "$next_retry" ]; then
      # Start only sets playing=true in the existing reference RPC. Retry
      # unacknowledged delivery after membership/load changes, without Reset,
      # Repeat, biological time advancement or a new actuator route.
      for brain_id in "${missing_brains[@]}"; do
        echo "run_sim.sh: retrying idempotent Start for '$brain_id' pending worker acknowledgement ($((deadline - SECONDS))s left) …"
        send_distributed_start "$brain_id" || \
          echo "run_sim.sh: Start delivery for '$brain_id' failed; retrying until the deadline." >&2
      done
      next_retry=$((SECONDS + 5))
    fi
    sleep 1
  done
  {
    echo ""
    echo "run_sim.sh: ERROR: no Start acknowledgement after ${timeout_s}s for: ${missing_brains[*]}."
    echo "  The worker processes are still running but have not applied Start. A worker applies"
    echo "  commands in order, so a long network load, a large snapshot export or memory pressure"
    echo "  ahead of Start delays it."
    echo "  memory now: $(sim_memory_summary)"
    local log_file
    for log_file in "${worker_logs[@]}"; do
      echo "  last lines of $log_file:"
      sim_log_tail "$log_file" 12
    done
    echo "  Raise --start-ack-timeout (NM_START_ACK_TIMEOUT) if the network is still loading."
    echo "run_sim.sh: shutting down the simulation."
  } >&2
  return 1
}

wait_for_physics_owner() {
  # Wait for the physics owner (MuJoCo, Isaac Sim, Webots) to exit while
  # watching the distributed runtime; returns the owner's exit status, or 1
  # after reporting a runtime process that died first.
  local pid="$1"
  while sim_pid_alive "$pid"; do
    # The owner's own exit is the normal end of the run, not a fault.
    if ! MUJOCO_PID="" distributed_runtime_health_check "while the simulation was running"; then
      return 1
    fi
    sleep 2
  done
  local status=0
  wait "$pid" || status=$?
  return "$status"
}
