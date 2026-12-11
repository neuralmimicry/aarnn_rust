#!/usr/bin/env python3
# SPDX-FileCopyrightText: masterkiga
# SPDX-License-Identifier: MIT
"""Shared-brain Check A scored against legacy's own run-to-run spread
(amendment 4, noise-calibrated criteria; docs/qa/nmda-mg-block-retune.md).

    noise_calibrated.py PATTERN RETUNED_DIR LEGACY_DIR [LEGACY_DIR ...] [--out FILE]

Legacy replicates are DIR/legacy*_s<seed>.json in every LEGACY_DIR (one
file is one replicate); the retune is RETUNED_DIR/retuned_s<seed>.json.
Only the PATTERN entry of each file counts. Every seed with a retuned run
needs at least three legacy replicates, or the pattern is not scored.

Per series o (layer and output rates, newborns per layer and hemisphere):
  m_o      = mean over seeds of the mean over that seed's legacy replicates
  y_o      = mean over seeds of the retune
  spread_o = mean over seeds of (max - min) over that seed's replicates,
             i.e. the largest difference between the seed means of two
             legacy arms assembled from the replicates (one per seed).
Criteria (pass if every item passes):
  1  no seed where every legacy replicate fires (>= 1 output spike) and the
     retune is silent (0 output spikes);
  2  |y_o - m_o| <= max(0.15 m_o, spread_o) for L0, L1 and the output rate
     (absolute Hz, so silent runs need no special case);
  3  unchanged: no non-finite step, no layer mean >= 200 Hz, saturated
     fraction per layer not more than 0.02 above the pooled legacy mean;
  4  |y_o - m_o| <= max(spread_o, 1/3) for newborns in L0, L1, left, right
     (1/3 = one newborn at one of three seeds).
Also scores every complete legacy arm against the remaining replicates
(leave one out, report only).
"""
import json
import statistics as st
import sys
from pathlib import Path

argv = [a for a in sys.argv[1:] if not a.startswith("--")]
out_path = None
for a in sys.argv[1:]:
    if a.startswith("--out="):
        out_path = a.split("=", 1)[1]
pattern, retuned_dir, legacy_dirs = argv[0], Path(argv[1]), [Path(a) for a in argv[2:]]


def entry(f):
    d = json.loads(Path(f).read_text())
    for p in d["patterns"]:
        if p["pattern"] == pattern:
            return p
    return None


def series(p):
    nb = p["newborns"]
    r = {f"L{k}": v for k, v in enumerate(p["hidden_rate_hz"])}
    r["out"] = p["output_rate_hz_mean"]
    r |= {f"nb_L{k}": v for k, v in enumerate(nb["per_layer"])}
    r["nb_left"], r["nb_right"] = nb["left"], nb["right"]
    return r


# legacy[seed] = list of (label, entry)
legacy = {}
for dd in legacy_dirs:
    for f in sorted(dd.glob("legacy*_s*.json")):
        arm, seed = f.stem.rsplit("_s", 1)
        p = entry(f)
        if p is not None:
            legacy.setdefault(int(seed), []).append((f"{dd.name}/{arm}@{dd.parent.name}", p))
retuned = {}
for f in sorted(retuned_dir.glob("retuned_s*.json")):
    p = entry(f)
    if p is not None:
        retuned[int(f.stem.rsplit("_s", 1)[1])] = p


def score(test, refs):
    """test: {seed: entry}; refs: {seed: [entry, ...]} -> (fails, rows)."""
    seeds = sorted(test)
    fails = {"1": [], "2": [], "3": [], "4": []}
    rows = []
    if not seeds or any(len(refs.get(s, [])) < 3 for s in seeds):
        return None, {"seeds": seeds, "replicates": {s: len(refs.get(s, [])) for s in seeds}}
    for s in seeds:
        if all(r["output_rate_hz_mean"] > 0 for r in refs[s]) and test[s]["output_rate_hz_mean"] == 0:
            fails["1"].append(f"s{s}")
    keys = list(series(test[seeds[0]]))
    for o in keys:
        m = st.mean(st.mean(series(r)[o] for r in refs[s]) for s in seeds)
        y = st.mean(series(test[s])[o] for s in seeds)
        spread = st.mean(max(series(r)[o] for r in refs[s]) - min(series(r)[o] for r in refs[s]) for s in seeds)
        if o.startswith("nb_"):
            crit, tol = "4", max(spread, 1 / 3)
            ok = abs(y - m) <= tol + 1e-12
        else:
            crit, tol = "2", max(0.15 * m, spread)
            ok = (m == 0 and y == 0) or abs(y - m) <= tol + 1e-12
        rows.append(dict(series=o, criterion=crit, legacy_mean=m, retune_mean=y, deviation=y - m,
                         spread=spread, tolerance=tol, ok=ok,
                         legacy_per_seed={s: [series(r)[o] for r in refs[s]] for s in seeds},
                         retune_per_seed={s: series(test[s])[o] for s in seeds}))
        if not ok:
            fails[crit].append(f"{o} {y - m:+.3f} (tol {tol:.3f})")
    nl = len(test[seeds[0]]["hidden_rate_hz"])
    for s in seeds:
        t = test[s]
        if t.get("nonfinite_steps", 0) > 0:
            fails["3"].append(f"s{s} nonfinite {t['nonfinite_steps']}")
        if any(r >= 200 for r in t["hidden_rate_hz"]):
            fails["3"].append(f"s{s} layer mean >= 200 Hz")
    for k in range(nl):
        ls_ = st.mean(r["hidden_saturated_fraction"][k] for s in seeds for r in refs[s])
        ms_ = st.mean(test[s]["hidden_saturated_fraction"][k] for s in seeds)
        if ms_ - ls_ > 0.02:
            fails["3"].append(f"L{k} saturated {ls_:.3f} -> {ms_:.3f}")
    return fails, rows


result = {"pattern": pattern, "replicates": {s: [lab for lab, _ in v] for s, v in sorted(legacy.items())}}
fails, rows = score(retuned, {s: [p for _, p in v] for s, v in legacy.items()})
result["retune"] = {"fails": fails, "rows": rows}
labels = sorted({lab for v in legacy.values() for lab, _ in v})
loo = {}
for lab in labels:
    test = {s: p for s, v in legacy.items() for l2, p in v if l2 == lab}
    if set(test) != set(retuned or test):
        continue
    refs = {s: [p for l2, p in v if l2 != lab] for s, v in legacy.items()}
    f, _ = score(test, refs)
    loo[lab] = f
result["legacy_leave_one_out"] = loo
print(f"pattern {pattern}; legacy replicates per seed: "
      + ", ".join(f"s{s}: {len(v)}" for s, v in sorted(legacy.items())))
if fails is None:
    print("NOT SCORED (fewer than three legacy replicates at a seed):", rows)
else:
    print("| series | legacy per seed (replicates) | retune per seed | legacy mean | retune mean | deviation | spread | tolerance | ok |")
    print("|---|---|---|---|---|---|---|---|---|")
    for r in rows:
        lp = "; ".join(", ".join(f"{x:.3g}" for x in v) for v in r["legacy_per_seed"].values())
        rp = ", ".join(f"{x:.3g}" for x in r["retune_per_seed"].values())
        print(f"| {r['series']} | {lp} | {rp} | {r['legacy_mean']:.3f} | {r['retune_mean']:.3f} | "
              f"{r['deviation']:+.3f} | {r['spread']:.3f} | {r['tolerance']:.3f} | {'yes' if r['ok'] else '**no**'} |")
    for k in ("1", "2", "3", "4"):
        print(f"criterion {k} (noise-calibrated): {'PASS' if not fails[k] else 'FAIL'} {fails[k]}")
for lab, f in loo.items():
    print(f"leave-one-out {lab}: " + ("not scored" if f is None else
          ", ".join(f"{k}:{'PASS' if not v else 'FAIL ' + str(v)}" for k, v in f.items())))
if out_path:
    json.dump(result, open(out_path, "w"), indent=1)
