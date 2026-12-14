#!/usr/bin/env python3
"""summ.py SAMPLE.jsonl [FROM_S] [TO_S] [RSS.txt]: per-network step rate and mean
step compute (from the cumulative compute counter), node RSS; seconds are
counted from the first sample."""
import json, sys

path = sys.argv[1]
lo = float(sys.argv[2]) if len(sys.argv) > 2 else 0.0
hi = float(sys.argv[3]) if len(sys.argv) > 3 else 1e12
rows = []
for line in open(path):
    try:
        rows.append(json.loads(line))
    except ValueError:
        pass
rows = [r for r in rows if "nodes" in r]
t0 = rows[0]["t"] if rows else 0
rows = [r for r in rows if lo <= (r["t"] - t0) / 1000 <= hi]
series, rss = {}, {}
for r in rows:
    for node in r["nodes"]:
        rss.setdefault(node["node"], []).append(node.get("rss", 0) / 2**20)
        for n in node["networks"]:
            series.setdefault(n["network"], []).append((r["t"], n["steps"], n["compute_ms_total"], n["compute_ms"], node["node"]))
out = {"window_s": [lo, min(hi, (rows[-1]["t"] - t0) / 1000 if rows else 0)], "networks": {}, "node_rss_mb": {}}
for k, v in sorted(series.items()):
    a, b = v[0], v[-1]
    dt = (b[0] - a[0]) / 1000
    ds = b[1] - a[1]
    ew = sorted(x[3] for x in v)
    out["networks"][k] = {
        "node": b[4], "steps_per_s": round(ds / dt, 2) if dt > 0 else None,
        "mean_compute_ms": round((b[2] - a[2]) / ds, 2) if ds > 0 else None,
        "ewma_p50": round(ew[len(ew) // 2], 2), "ewma_p95": round(ew[int(0.95 * (len(ew) - 1))], 2),
    }
for k, v in sorted(rss.items()):
    out["node_rss_mb"][k] = {"median": round(sorted(v)[len(v) // 2], 1), "max": round(max(v), 1)}
if len(sys.argv) > 4:
    vals = [int(l.split()[1]) / 1024 for l in open(sys.argv[4]) if len(l.split()) >= 2 and l.split()[1].isdigit()]
    if vals:
        out["rss_file_mb"] = {"first": round(vals[0], 1), "min": round(min(vals), 1), "max": round(max(vals), 1), "last": round(vals[-1], 1)}
print(json.dumps(out))
