#!/usr/bin/env python3
"""e1_analyse.py BASELINE RUN...: isolation metrics I1-I7 for network A (celegans)."""
import json, os, subprocess, sys

BASE = os.path.expanduser("~/aarnn-cluster-test/multinet")
PROBE = os.environ.get("PROBE", f"{BASE}/bin/aarnn-multinet-probe")
R = f"{BASE}/results/e1"


def step_range(run):
    steps = [x["s"] for x in jsonl(f"{R}/{run}/celegans.jsonl") if "hd" in x]
    return (min(steps), max(steps)) if steps else (0, 0)


def compare(a, b):
    lo, hi = step_range(b)
    out = subprocess.run([PROBE, "compare", f"{R}/{a}/celegans.jsonl", f"{R}/{b}/celegans.jsonl",
                          "--from", str(lo), "--to", str(hi)],
                         capture_output=True, text=True)
    return json.loads(out.stdout) if out.returncode == 0 else {"error": out.stderr.strip()}


def jsonl(path):
    if not os.path.exists(path):
        return []
    out = []
    for line in open(path):
        try:
            out.append(json.loads(line))
        except ValueError:
            pass
    return out


def pct(values, q):
    if not values:
        return None
    v = sorted(values)
    r = q * (len(v) - 1)
    lo, hi = int(r), min(int(r) + 1, len(v) - 1)
    return v[lo] + (v[hi] - v[lo]) * (r - lo)


def run_summary(run):
    d = f"{R}/{run}"
    samples = jsonl(f"{d}/sample.jsonl")
    events = jsonl(f"{d}/events.jsonl")
    rec = jsonl(f"{d}/celegans.jsonl")
    timing = [(x["t"], x["s"]) for x in rec if "t" in x and "s" in x and "hd" not in x]
    # compute p95 of A, per-network compute, RSS, accounting completeness
    a_compute, rss, complete, nsamples = [], [], 0, 0
    per_net = {}
    for s in samples:
        if "nodes" not in s:
            continue
        nsamples += 1
        registry = {n["network"] for n in s.get("networks", [])}
        listed = set()
        for node in s["nodes"]:
            rss.append(node.get("rss", 0))
            for n in node.get("networks", []):
                listed.add(n["network"])
                per_net.setdefault(n["network"], []).append(n.get("compute_ms", 0))
                if n["network"] == "celegans" and n.get("playing", True):
                    a_compute.append(n.get("compute_ms", 0))
                ok = all(k in n for k in ("steps", "compute_ms", "compute_ms_total", "depth"))
                complete += 0 if ok else 0
        if registry <= listed:
            complete += 1
    # A's longest stall inside each perturbation window
    windows = []
    names = [e for e in events if e["event"] not in ("submitted", "loaded", "recorded", "end")]
    for i, e in enumerate(names):
        t0 = e["t"]
        t1 = names[i + 1]["t"] if i + 1 < len(names) else t0 + 30000
        pts = [p for p in timing if t0 <= p[0] <= t1]
        longest, since = 0, None
        for t, s in pts:
            if since and s == since[1]:
                longest = max(longest, t - since[0])
            else:
                since = (t, s)
        steps = (pts[-1][1] - pts[0][1]) if len(pts) > 1 else 0
        windows.append({"event": e["event"], "window_s": round((t1 - t0) / 1000, 1),
                        "a_steps": steps, "a_max_stall_ms": longest})
    # B (nao) recovery after the crash
    recovery = None
    crash = next((e["t"] for e in events if e["event"] == "crash_b"), None)
    if crash:
        series = []
        for s in samples:
            for node in s.get("nodes", []):
                for n in node.get("networks", []):
                    if n["network"] == "nao":
                        series.append((s["t"], n.get("steps", 0)))
        after = [p for p in series if p[0] >= crash]
        drop = next((i for i in range(1, len(after)) if after[i][1] < after[i - 1][1]), None)
        if drop is not None:
            back = next((p for p in after[drop + 1:] if p[1] > after[drop][1]), None)
            recovery = {"reloaded_after_s": round((after[drop][0] - crash) / 1000, 1),
                        "stepping_again_after_s": round((back[0] - crash) / 1000, 1) if back else None}
    wlog = open(f"{d}/w1.log", errors="replace").read() if os.path.exists(f"{d}/w1.log") else ""
    return {
        "run": run,
        "samples": nsamples,
        "accounting_complete_samples": complete,
        "a_compute_ms_p50": pct(a_compute, 0.5), "a_compute_ms_p95": pct(a_compute, 0.95),
        "per_network_compute_ms_p50": {k: pct(v, 0.5) for k, v in sorted(per_net.items())},
        "worker_rss_mb_max": max(rss) / 2**20 if rss else None,
        "worker_pids": wlog.count("[worker] pid"),
        "worker_exits": wlog.count("[worker] ") - wlog.count("[worker] pid") - 1,
        "panic_contained": "unloaded that network only" in wlog,
        "worker_fatal_exit": "[fatal]" in wlog,
        "b_recovery": recovery,
        "perturbation_windows": windows,
    }


if __name__ == "__main__":
    base = sys.argv[1]
    report = {"baseline": base, "runs": []}
    for run in sys.argv[2:]:
        entry = run_summary(run)
        entry["vs_baseline"] = compare(base, run)
        report["runs"].append(entry)
    report["baseline_summary"] = run_summary(base)
    print(json.dumps(report, indent=1))
