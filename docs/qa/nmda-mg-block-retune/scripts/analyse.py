#!/usr/bin/env python3
# SPDX-FileCopyrightText: masterkiga
# SPDX-License-Identifier: MIT
"""Output-silence probe results, legacy vs retuned, against the pre-registered
criteria of docs/qa/nmda-mg-block-retune.md (#123's four criteria).

    analyse.py DIR [DIR ...] [--arms legacy,retuned] [--no-hemispheres]

Files are DIR/<arm>_s<seed>.json; every pattern inside counts. Writes
DIR0/analysis_<arms>.json and prints markdown tables.
"""
import json
import statistics as st
import sys
from pathlib import Path

args = [a for a in sys.argv[1:] if not a.startswith("--")]
opts = [a for a in sys.argv[1:] if a.startswith("--")]
ref, test = "legacy", "retuned"
for o in opts:
    if o.startswith("--arms="):
        ref, test = o.split("=", 1)[1].split(",")
hemispheres = "--no-hemispheres" not in opts
dirs = [Path(a) for a in args]
res = {}
for dd in dirs:
    for f in sorted(dd.glob("*_s*.json")):
        if f.name.startswith("analysis"):
            continue
        arm, seed = f.stem.rsplit("_s", 1)
        d = json.loads(f.read_text())
        res.setdefault((arm, int(seed)), {}).update({p["pattern"]: p for p in d["patterns"]})
patterns = []
for v in res.values():
    patterns += [p for p in v if p not in patterns]


def seeds_for(p):
    return sorted(s for (a, s) in res if a == ref and p in res[(a, s)] and p in res.get((test, s), {}))


def pct(a, b):
    return 100.0 * (a - b) / b if b else (0.0 if a == 0 else float("inf"))


rows, fails = [], {"1": [], "2": [], "3": [], "4": []}
growth_rows = []
for p in patterns:
    seeds = seeds_for(p)
    if not seeds:
        continue
    L = [res[(ref, s)][p] for s in seeds]
    M = [res[(test, s)][p] for s in seeds]
    nl = len(L[0]["hidden_rate_hz"])
    for s, l, m in zip(seeds, L, M):
        if l["output_rate_hz_mean"] > 0 and m["output_rate_hz_mean"] == 0:
            fails["1"].append(f"{p} s{s}")
    series = [(f"L{k}", lambda r, k=k: r["hidden_rate_hz"][k]) for k in range(nl)]
    series.append(("out", lambda r: r["output_rate_hz_mean"]))
    for name, g in series:
        lv = [g(r) for r in L]
        mv = [g(r) for r in M]
        lm, mm = st.mean(lv), st.mean(mv)
        d = pct(mm, lm)
        inside = min(lv) <= mm <= max(lv)
        ok = (lm == 0 and mm == 0) or abs(d) <= 15.0 or inside
        rows.append(dict(pattern=p, series=name, ref=lv, test=mv, ref_mean=lm, test_mean=mm,
                         delta_pct=d, inside_range=inside, ok=ok))
        if not ok:
            fails["2"].append(f"{p} {name} {d:+.1f}%")
    for s, m in zip(seeds, M):
        if m.get("nonfinite_steps", 0) > 0:
            fails["3"].append(f"{p} s{s} nonfinite {m['nonfinite_steps']}")
        if any(r >= 200 for r in m["hidden_rate_hz"]):
            fails["3"].append(f"{p} s{s} layer mean >= 200 Hz")
    for k in range(nl):
        ls_ = st.mean(r["hidden_saturated_fraction"][k] for r in L)
        ms_ = st.mean(r["hidden_saturated_fraction"][k] for r in M)
        if ms_ - ls_ > 0.02:
            fails["3"].append(f"{p} L{k} saturated {ls_:.3f} -> {ms_:.3f}")
    nb_l = [r["newborns"] for r in L]
    nb_m = [r["newborns"] for r in M]
    if nb_l[0] is None:
        continue
    gseries = [(f"L{k}", lambda n, k=k: n["per_layer"][k]) for k in range(len(nb_l[0]["per_layer"]))]
    if hemispheres:
        gseries += [("left", lambda n: n["left"]), ("right", lambda n: n["right"])]
    for name, g in gseries:
        lv, mv = [g(n) for n in nb_l], [g(n) for n in nb_m]
        mm = st.mean(mv)
        ok = min(lv) <= mm <= max(lv)
        growth_rows.append(dict(pattern=p, series=name, ref=lv, test=mv, test_mean=mm, ok=ok))
        if not ok:
            fails["4"].append(f"{p} {name} {test} mean {mm:.2f} outside {ref} [{min(lv)}, {max(lv)}]")

print(f"| pattern | series | {ref} per seed | {test} per seed | {ref} mean | {test} mean | change | in {ref} range | ok |")
print("|---|---|---|---|---|---|---|---|---|")
for r in rows:
    print(f"| {r['pattern']} | {r['series']} | {', '.join(f'{x:.3f}' for x in r['ref'])} | "
          f"{', '.join(f'{x:.3f}' for x in r['test'])} | {r['ref_mean']:.3f} | {r['test_mean']:.3f} | "
          f"{r['delta_pct']:+.1f} % | {'yes' if r['inside_range'] else 'no'} | {'yes' if r['ok'] else '**no**'} |")
if growth_rows:
    print(f"\n| pattern | newborns | {ref} per seed | {test} per seed | {test} mean | inside {ref} range |")
    print("|---|---|---|---|---|---|")
    for r in growth_rows:
        print(f"| {r['pattern']} | {r['series']} | {r['ref']} | {r['test']} | {r['test_mean']:.2f} | "
              f"{'yes' if r['ok'] else '**no**'} |")
print("\nper run: nonfinite, |V|max, silent and saturated fraction per layer, output active cells, layer sizes")
for p in patterns:
    for arm in (ref, test):
        for s in seeds_for(p):
            r = res[(arm, s)][p]
            print(f"  {p:9s} {arm:8s} s{s}: nf={r.get('nonfinite_steps')} vmax={r.get('v_abs_max', 0):.1f} "
                  f"silent={[round(x, 3) for x in r.get('hidden_silent_fraction', [])]} "
                  f"sat={[round(x, 4) for x in r.get('hidden_saturated_fraction', [])]} "
                  f"out_active={r.get('output_active')} i_hidden={[round(x, 3) for x in r.get('i_hidden_mean', [])]} "
                  f"i_out={r.get('i_out_mean', 0):.3f} layers={r.get('layer_sizes')} nb={r.get('newborns')}")
for k in ("1", "2", "3", "4"):
    print(f"criterion {k}: {'PASS' if not fails[k] else 'FAIL'} {fails[k]}")
out = dirs[0] / f"analysis_{ref}_vs_{test}.json"
json.dump(dict(seeds={p: seeds_for(p) for p in patterns}, rows=rows, growth=growth_rows, fails=fails),
          open(out, "w"), indent=1)
