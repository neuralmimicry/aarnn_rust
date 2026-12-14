#!/usr/bin/env python3
# SPDX-FileCopyrightText: masterkiga
# SPDX-License-Identifier: MIT
"""Check A analysis: output-silence probe results, legacy vs mg_block, against
the pre-registered criteria in docs/qa/nmda-mg-block-recheck.md."""
import json
import statistics as st
import sys
from pathlib import Path

dirs = [Path(a) for a in sys.argv[1:]]
out = dirs[0].parent
res = {}  # (arm, seed) -> {pattern: row}
for dd in dirs:
    for f in sorted(dd.glob("*_s*.json")):
        arm, seed = f.stem.split("_s")
        d = json.loads(f.read_text())
        res.setdefault((arm, int(seed)), {}).update({p["pattern"]: p for p in d["patterns"]})
patterns = []
for v in res.values():
    patterns += [p for p in v if p not in patterns]
# a pattern counts only for the seeds that have both arms for it
def seeds_for(p):
    return sorted(s for (a, s) in res if a == "legacy" and p in res[(a, s)] and p in res.get(("mg", s), {}))
seeds = seeds_for(patterns[0])
print({p: seeds_for(p) for p in patterns})


def pct(a, b):
    return 100.0 * (a - b) / b if b else (0.0 if a == 0 else float("inf"))


rows, fails = [], {1: [], 2: [], 3: [], "4": []}
for p in patterns:
    seeds = seeds_for(p)
    if not seeds:
        continue
    L = [res[("legacy", s)][p] for s in seeds]
    M = [res[("mg", s)][p] for s in seeds]
    nl = len(L[0]["hidden_rate_hz"])
    # 1. output silent where legacy fires
    for s, l, m in zip(seeds, L, M):
        if l["output_rate_hz_mean"] > 0 and m["output_rate_hz_mean"] == 0:
            fails[1].append(f"{p} s{s}")
    # 2. rates
    series = [(f"L{k}", lambda r, k=k: r["hidden_rate_hz"][k]) for k in range(nl)]
    series.append(("out", lambda r: r["output_rate_hz_mean"]))
    for name, g in series:
        lv = [g(r) for r in L]
        mv = [g(r) for r in M]
        lm, mm = st.mean(lv), st.mean(mv)
        d = pct(mm, lm)
        inside = min(lv) <= mm <= max(lv)
        ok = (lm == 0 and mm == 0) or abs(d) <= 15.0 or inside
        rows.append(dict(pattern=p, series=name, legacy=lv, mg=mv, legacy_mean=lm, mg_mean=mm,
                         delta_pct=d, inside_range=inside, ok=ok))
        if not ok:
            fails[2].append(f"{p} {name} {d:+.1f}%")
    # 3. health
    for s, m in zip(seeds, M):
        if m.get("nonfinite_steps", 0) > 0:
            fails[3].append(f"{p} s{s} nonfinite {m['nonfinite_steps']}")
        if any(r >= 200 for r in m["hidden_rate_hz"]):
            fails[3].append(f"{p} s{s} layer mean >= 200 Hz")
    for k in range(nl):
        ls_ = st.mean(r["hidden_saturated_fraction"][k] for r in L)
        ms_ = st.mean(r["hidden_saturated_fraction"][k] for r in M)
        if ms_ - ls_ > 0.02:
            fails[3].append(f"{p} L{k} saturated {ls_:.3f} -> {ms_:.3f}")

print("\n| pattern | series | legacy per seed | mg_block per seed | legacy mean | mg mean | delta | in legacy range | ok |")
print("|---|---|---|---|---|---|---|---|---|")
for r in rows:
    print(f"| {r['pattern']} | {r['series']} | {', '.join(f'{x:.3f}' for x in r['legacy'])} | "
          f"{', '.join(f'{x:.3f}' for x in r['mg'])} | {r['legacy_mean']:.3f} | {r['mg_mean']:.3f} | "
          f"{r['delta_pct']:+.1f} % | {'yes' if r['inside_range'] else 'no'} | {'yes' if r['ok'] else 'NO'} |")

print("\nhealth per run (pattern, arm, seed): nonfinite, |V|max, silent frac per layer, saturated frac per layer, out sat")
for p in patterns:
    for arm in ("legacy", "mg"):
        for s in seeds_for(p):
            r = res[(arm, s)][p]
            print(f"  {p:9s} {arm:6s} s{s}: nf={r.get('nonfinite_steps')} vmax={r.get('v_abs_max', 0):.1f} "
                  f"silent={[round(x, 3) for x in r.get('hidden_silent_fraction', [])]} "
                  f"sat={[round(x, 4) for x in r.get('hidden_saturated_fraction', [])]} out_sat={r.get('output_saturated')} "
                  f"out_active={r.get('output_active')} layers={r.get('layer_sizes')}")
# 4. growth balance: newborns per layer and per hemisphere (uniform pattern only)
if seeds_for("uniform") if "uniform" in patterns else False:
    seeds = seeds_for("uniform")

    def nb(arm):
        return [res[(arm, s)]["uniform"]["newborns"] for s in seeds]
    L, M = nb("legacy"), nb("mg")
    nl = len(L[0]["per_layer"])
    print("\ngrowth (uniform): newborns per seed")
    for name, g in [(f"L{k}", lambda n, k=k: n["per_layer"][k]) for k in range(nl)] + [
            ("left", lambda n: n["left"]), ("right", lambda n: n["right"])]:
        lv, mv = [g(n) for n in L], [g(n) for n in M]
        mm = st.mean(mv)
        ok = min(lv) <= mm <= max(lv)
        print(f"| {name} | {lv} | {mv} | {st.mean(lv):.2f} | {mm:.2f} | [{min(lv)}, {max(lv)}] | {'yes' if ok else 'NO'} |")
        if not ok:
            fails["4"].append(f"{name} mg mean {mm:.2f} outside legacy [{min(lv)}, {max(lv)}]")
    print(f"criterion 4: {'PASS' if not fails['4'] else 'FAIL'} {fails['4']}")
for k in (1, 2, 3):
    print(f"criterion {k}: {'PASS' if not fails[k] else 'FAIL'} {fails[k]}")
json.dump(dict(seeds={p: seeds_for(p) for p in patterns}, rows=rows, fails={str(k): v for k, v in fails.items()}),
          open(out / "analysis.json", "w"), indent=1)
