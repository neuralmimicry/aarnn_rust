#!/usr/bin/env python3
"""e3_analyse.py: strong and weak scaling with 95 % CIs over repeats."""
import glob, json, math, os, sys

R = os.path.expanduser(sys.argv[1] if len(sys.argv) > 1 else "~/aarnn-cluster-test/multinet/results/e3")
T975 = {1: 12.706, 2: 4.303, 3: 3.182, 4: 2.776, 5: 2.571}


def load(cfg):
    out = []
    for f in sorted(glob.glob(f"{R}/{cfg}-r*/rates.json")):
        try:
            d = json.loads(open(f).read().strip().splitlines()[-1])
            if d.get("networks"):
                out.append(d)
        except (ValueError, IndexError):
            pass
    return out


def ms(v):
    n = len(v)
    m = sum(v) / n
    sd = math.sqrt(sum((x - m) ** 2 for x in v) / (n - 1)) if n > 1 else 0.0
    return m, sd, n


def ci(v):
    m, sd, n = ms(v)
    h = T975.get(n - 1, 2.0) * sd / math.sqrt(n) if n > 1 else float("nan")
    return m, m - h, m + h, n


def ratio(a, b, k=1.0):
    """(mean(a)/mean(b))/k with a delta-method 95 % CI."""
    ma, sa, na = ms(a)
    mb, sb, nb = ms(b)
    r = ma / mb
    se = r * math.sqrt((sa / ma) ** 2 / na + (sb / mb) ** 2 / nb) if na > 1 and nb > 1 else float("nan")
    t = T975.get(min(na, nb) - 1, 2.0)
    return r / k, (r - t * se) / k, (r + t * se) / k


rows = {}
for cfg in ("s1", "s2", "s4", "w1", "w2", "w4"):
    runs = load(cfg)
    if not runs:
        continue
    agg = [r["aggregate_steps_per_s"] for r in runs]
    per = [r["mean_network_steps_per_s"] for r in runs]
    comp = [sum(v["compute_ms"] for v in r["per_network"].values()) / len(r["per_network"]) for r in runs]
    moved = [r["networks_that_moved"] for r in runs]
    nodes = [len(r["per_node_steps_per_s"]) for r in runs]
    rows[cfg] = {"agg": agg, "per": per}
    print(cfg, "runs", len(runs), "nodes", nodes, "moved", moved,
          "aggregate X %.1f [%.1f, %.1f]" % ci(agg)[:3],
          "per-network %.2f [%.2f, %.2f]" % ci(per)[:3],
          "mean compute ms %.1f" % (sum(comp) / len(comp)))
print()
for n, cfg in ((2, "s2"), (4, "s4")):
    if cfg in rows and "s1" in rows:
        s = ratio(rows[cfg]["agg"], rows["s1"]["agg"])
        e = ratio(rows[cfg]["agg"], rows["s1"]["agg"], n)
        print(f"strong n={n}: speedup {s[0]:.2f} [{s[1]:.2f}, {s[2]:.2f}]  efficiency {e[0]:.2f} [{e[1]:.2f}, {e[2]:.2f}]")
for n, cfg in ((2, "w2"), (4, "w4")):
    if cfg in rows and "w1" in rows:
        w = ratio(rows[cfg]["per"], rows["w1"]["per"])
        print(f"weak n={n}: efficiency {w[0]:.2f} [{w[1]:.2f}, {w[2]:.2f}]")
