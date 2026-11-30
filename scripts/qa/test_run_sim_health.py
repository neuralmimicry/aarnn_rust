#!/usr/bin/env python3
# SPDX-FileCopyrightText: masterkiga
# SPDX-License-Identifier: MIT
#
# Licensed under the MIT License. See LICENSE in the project root.
"""run_sim.sh health checks: bounded Start wait, worker exit and OOM reports.

Drives scripts/run_sim_health.sh with fake worker processes (``sleep``),
fake session logs and fake cgroup/kernel files, so no brain runtime, MuJoCo or
large network is started. Regression for 29 Nov 2026, when the FAFB worker was
OOM-killed and run_sim.sh retried Start until Ctrl-C without saying why.

Run: python3 scripts/qa/test_run_sim_health.py
"""

from __future__ import annotations

import os
import signal
import subprocess
import tempfile
import time
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
HEALTH = ROOT / "scripts" / "run_sim_health.sh"

HARNESS = r"""
set -euo pipefail
source "$HEALTH"
BRAIN_IDS=(fly)
BRIDGE_PIDS=(${FAKE_BRIDGE_PIDS:-})
CLUSTER_PIDS=()
MUJOCO_PID=""
SIM_BACKEND=mujoco
distributed_worker_log_paths() { printf '%s\n' "$CLUSTER_LOG_DIR/webots_fly.log"; }
send_distributed_start() { echo "start $1" >>"$CLUSTER_LOG_DIR/start-calls"; }
sim_health_init
status=0
"$@" || status=$?
echo "status=$status"
"""


class RunSimHealthTests(unittest.TestCase):
    def setUp(self) -> None:
        self.tmp = tempfile.TemporaryDirectory(prefix="aarnn-run-sim-health-")
        self.dir = Path(self.tmp.name)
        self.events = self.dir / "memory.events"
        self.events.write_text("low 0\nhigh 0\nmax 0\noom 0\noom_kill 0\n")
        self.kernel_log = self.dir / "kernel.log"
        self.kernel_log.write_text("")
        self.meminfo = self.dir / "meminfo"
        self.meminfo.write_text(
            "MemTotal:       62914560 kB\nMemFree:  1 kB\nMemAvailable:   33554432 kB\n"
        )
        self.children: list[subprocess.Popen] = []
        self.orchestrator = self.spawn_sleeper()
        (self.dir / "webots_orchestrator.log").write_text(
            f"[session] pid={self.orchestrator.pid} started_unix_seconds={int(time.time())}\n"
        )

    def tearDown(self) -> None:
        for child in self.children:
            if child.poll() is None:
                child.kill()
            child.wait()
        self.tmp.cleanup()

    def spawn_sleeper(self) -> subprocess.Popen:
        child = subprocess.Popen(["sleep", "300"])
        self.children.append(child)
        return child

    def write_worker_log(self, pid: int, *lines: str) -> Path:
        log = self.dir / "webots_fly.log"
        body = [f"[session] pid={pid} started_unix_seconds={int(time.time())}"]
        body.extend(lines)
        log.write_text("\n".join(body) + "\n")
        return log

    def env(self, **extra: str) -> dict[str, str]:
        env = dict(os.environ)
        env.update(
            HEALTH=str(HEALTH),
            CLUSTER_LOG_DIR=str(self.dir),
            NM_RUN_SIM_MEMORY_EVENTS=str(self.events),
            NM_RUN_SIM_KERNEL_LOG=str(self.kernel_log),
            NM_RUN_SIM_MEMINFO=str(self.meminfo),
        )
        env.update(extra)
        return env

    def harness(self, *command: str, **extra: str) -> subprocess.Popen:
        return subprocess.Popen(
            ["bash", "-c", HARNESS, "harness", *command],
            env=self.env(**extra),
            text=True,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
        )

    def test_oom_killed_worker_stops_the_start_wait_with_a_named_cause(self) -> None:
        worker = self.spawn_sleeper()
        self.write_worker_log(
            worker.pid,
            "[info] Updating network fly layers to [0, 1] (redundant: []) [config changed]",
            "[remote-ui] inventory accepted from http://127.0.0.1:1",
            "[info] UI RSS: 30282MB (+18673MB)",
        )
        started = time.monotonic()
        run = self.harness("wait_for_distributed_networks_armed", START_ACK_TIMEOUT="60")
        time.sleep(1.5)
        self.events.write_text("low 0\nhigh 0\nmax 0\noom 0\noom_kill 1\n")
        self.kernel_log.write_text(
            f"Nov 29 22:37:19 host kernel: Out of memory: Killed process {worker.pid} "
            "(aarnn_rust) total-vm:63438108kB, anon-rss:31516568kB\n"
        )
        # Not reaped: the worker stays a zombie, which must count as exited.
        os.kill(worker.pid, signal.SIGKILL)
        out, err = run.communicate(timeout=30)
        elapsed = time.monotonic() - started

        self.assertIn("status=1", out)
        self.assertLess(elapsed, 20, "the exit must be noticed long before the Start deadline")
        self.assertIn(
            f"distributed worker 'fly' (pid {worker.pid}) exited while waiting for its Start acknowledgement",
            err,
        )
        self.assertIn("killed by the kernel OOM killer (scope memory.events oom_kill 0 -> 1)", err)
        self.assertIn("anon-rss:31516568kB", err)
        self.assertIn("UI RSS: 30282MB", err, "the report must show the worker's last log lines")
        self.assertNotIn("inventory accepted", err, "log tails drop the per-second chatter")
        self.assertIn("MemAvailable 32768 MB", err)
        self.assertIn("shutting down the simulation", err)

    def test_start_wait_has_a_deadline_and_retries_delivery(self) -> None:
        worker = self.spawn_sleeper()
        self.write_worker_log(worker.pid, "[info] Network fly worker started on node fly_ipc")
        started = time.monotonic()
        run = self.harness("wait_for_distributed_networks_armed", START_ACK_TIMEOUT="7")
        out, err = run.communicate(timeout=40)
        elapsed = time.monotonic() - started

        self.assertIn("status=1", out)
        self.assertGreaterEqual(elapsed, 6)
        self.assertLess(elapsed, 20)
        self.assertIn("retrying idempotent Start for 'fly'", out)
        self.assertIn("start fly", (self.dir / "start-calls").read_text())
        self.assertIn("no Start acknowledgement after 7s for: fly", err)
        self.assertIn("worker started on node fly_ipc", err)
        self.assertIsNone(worker.poll(), "a timeout must not kill or misreport a live worker")

    def test_acknowledged_start_returns_immediately(self) -> None:
        worker = self.spawn_sleeper()
        self.write_worker_log(worker.pid, "[distributed] simulator network fly armed (playing=true)")
        run = self.harness("wait_for_distributed_networks_armed", START_ACK_TIMEOUT="60")
        out, err = run.communicate(timeout=20)
        self.assertIn("status=0", out, err)
        self.assertIn("Start reached all 1 distributed worker(s)", out)

    def test_dead_bridge_is_reported_by_name(self) -> None:
        worker = self.spawn_sleeper()
        self.write_worker_log(worker.pid)
        bridge = self.spawn_sleeper()
        bridge.kill()
        bridge.wait()
        (self.dir / "bridge_fly.log").write_text("[tcp_aer_ipc_bridge] client connected\n")
        run = self.harness(
            "distributed_runtime_health_check", "before arming", FAKE_BRIDGE_PIDS=str(bridge.pid)
        )
        out, err = run.communicate(timeout=20)
        self.assertIn("status=1", out)
        self.assertIn(f"TCP bridge 'fly' (pid {bridge.pid}) exited before arming", err)
        self.assertIn("likely cause: unexpected exit; see its log", err)
        self.assertIn("client connected", err)

    def test_stale_session_logs_are_ignored(self) -> None:
        # A log left by an earlier launch names a long-dead PID; it must not
        # be reported as this launch's worker exiting.
        (self.dir / "webots_fly.log").write_text("[session] pid=999999 started_unix_seconds=1\n")
        run = self.harness("distributed_runtime_health_check", "now")
        out, err = run.communicate(timeout=20)
        self.assertIn("status=0", out, err)

    def test_healthy_runtime_passes(self) -> None:
        worker = self.spawn_sleeper()
        self.write_worker_log(worker.pid)
        run = self.harness("distributed_runtime_health_check", "now")
        out, err = run.communicate(timeout=20)
        self.assertIn("status=0", out, err)
        self.assertEqual(err, "")

    def test_memory_cap_accounts_for_mem_available(self) -> None:
        def cap(**extra: str) -> tuple[str, str]:
            result = subprocess.run(
                ["bash", "-c", 'source "$HEALTH"; nm_memory_guard_max'],
                env=self.env(**extra),
                text=True,
                capture_output=True,
                timeout=20,
                check=True,
            )
            return result.stdout.strip(), result.stderr

        # 60 GB host with 32 GB available (29 Nov 2026): 80 % would be 48 GB,
        # more than the host can give, so the cap follows MemAvailable - 2 GB.
        value, note = cap()
        self.assertEqual(value, "30720M")
        self.assertIn("capping the launch at 30720 MB", note)
        # Plenty available: the 80 % ceiling stays.
        self.meminfo.write_text("MemTotal: 62914560 kB\nMemAvailable: 61865984 kB\n")
        self.assertEqual(cap(), ("49152M", ""))
        # Operator override and unreadable meminfo.
        self.assertEqual(cap(NM_MEMORY_MAX="12G")[0], "12G")
        self.assertEqual(cap(NM_RUN_SIM_MEMINFO=str(self.dir / "missing"))[0], "80%")

    def test_launcher_uses_the_health_helpers(self) -> None:
        for script in ("scripts/run_sim.sh", "scripts/run_sim_health.sh"):
            result = subprocess.run(["bash", "-n", str(ROOT / script)], capture_output=True, text=True)
            self.assertEqual(result.returncode, 0, result.stderr)
        source = (ROOT / "scripts" / "run_sim.sh").read_text()
        self.assertIn('source "$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/run_sim_health.sh"', source)
        self.assertIn('-p "MemoryMax=${nm_memory_max}"', source)
        self.assertIn("wait_for_distributed_networks_armed || exit 1", source)
        self.assertEqual(source.count('wait_for_physics_owner "$MUJOCO_PID" || exit $?'), 3)
        # The physics owner is no longer waited on blindly (cleanup still reaps it).
        self.assertNotIn('\n    wait "$MUJOCO_PID"\n', source)


if __name__ == "__main__":
    unittest.main()
