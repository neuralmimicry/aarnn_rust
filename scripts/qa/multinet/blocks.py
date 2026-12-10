#!/usr/bin/env python3
"""blocks.py DIR BASE RUN...: A's hidden activity per 100-step block, only
blocks both runs cover (>= 50 recorded steps each), so the comparison is
over the same steps and the same input. Welch and paired 95 % CIs as % of
the baseline mean."""
import json, math, os, sys

T = {1: 12.706, 2: 4.303, 3: 3.182, 4: 2.776, 5: 2.571, 6: 2.447, 7: 2.365, 8: 2.306, 9: 2.262,
     10: 2.228, 15: 2.131, 20: 2.086, 30: 2.042, 60: 2.000, 120: 1.980}


def t975(df):
    df = max(1, int(df))
    k = max(x for x in T if x <= df)
    return T[k] if df < 200 else 1.96


def blocks(path):
    acc = {}
    for line in open(path):
        try:
            r = json.loads(line)
        except ValueError:
            continue
        if "hc" not in r:
            continue
        b = acc.setdefault(r["s"] // 100, {})
        b[r["s"]] = sum(r["hc"])
    return {k: sum(v.values()) / len(v) for k, v in acc.items() if len(v) >= 50}


def mv(x):
    m = sum(x) / len(x)
    return m, (sum((y - m) ** 2 for y in x) / (len(x) - 1)) if len(x) > 1 else 0.0


d, base = sys.argv[1], sys.argv[2]
A = blocks(f"{d}/{base}/celegans.jsonl")
for run in sys.argv[3:]:
    p = f"{d}/{run}/celegans.jsonl"
    if not os.path.exists(p):
        print(run, "missing")
        continue
    B = blocks(p)
    keys = sorted(set(A) & set(B))
    if len(keys) < 2:
        print(run, "matched blocks", len(keys))
        continue
    a, b = [A[k] for k in keys], [B[k] for k in keys]
    (ma, va), (mb, vb) = mv(a), mv(b)
    n = len(keys)
    se = math.sqrt(va / n + vb / n)
    df = (va / n + vb / n) ** 2 / ((va / n) ** 2 / (n - 1) + (vb / n) ** 2 / (n - 1)) if se > 0 else n - 1
    diff = mb - ma
    w = (diff - t975(df) * se, diff + t975(df) * se)
    dd = [y - x for x, y in zip(a, b)]
    md, vd = mv(dd)
    hp = t975(n - 1) * math.sqrt(vd / n)
    print(f"{run} vs {base}: matched blocks {n} (steps {keys[0]*100}-{keys[-1]*100+99}), mean {ma:.2f} -> {mb:.2f} "
          f"({100*diff/ma:+.1f} %), Welch CI [{100*w[0]/ma:+.1f}, {100*w[1]/ma:+.1f}] %, "
          f"paired CI [{100*(md-hp)/ma:+.1f}, {100*(md+hp)/ma:+.1f}] %")
