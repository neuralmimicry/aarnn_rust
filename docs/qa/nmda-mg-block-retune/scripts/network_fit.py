#!/usr/bin/env python3
# SPDX-FileCopyrightText: masterkiga
# SPDX-License-Identifier: MIT
"""Amendment 4 network-level fit (pre-registered objective and selection).

Usage: network_fit.py FAMILY DESIGN_JSON REF_DIR CAND_DIR OUT_JSON
FAMILY is shared or zf; DESIGN_JSON comes from network_design.py; REF_DIR
holds the legacy references leg_<family>_s<seed>_r<k>.json; CAND_DIR the
candidate runs named by the design tags.

Per observable o and run, y_o is the candidate value against the mean of
its condition's two legacy references (log ratio or difference). y_o is
fitted by ordinary least squares on condition fixed effects plus linear and
pure quadratic terms in x_k = ln s_k. The prediction at theta averages the
condition effects. J(theta) = sum_o w_o (yhat_o(theta) / scale_o)^2 on a
0.01 grid inside the box, minus the health exclusions; theta* is the grid
point with the smallest sum (ln s_k)^2 among those with
J <= 1.05 J_min + 0.05.
"""
import glob
import itertools
import json
import math
import os
import re
import statistics as st
import sys

import numpy as np

BOX = {
    "shared": {"E": (0.80, 1.00), "I": (0.85, 1.15), "D": (0.75, 1.25)},
    "zf": {"E": (1.00, 1.30), "I": (0.85, 1.15)},
}
STEP = {"shared": {"E": 0.10, "I": 0.15, "D": 0.25}, "zf": {"E": 0.10, "I": 0.10}}
OUT_TYPE = {"shared": "<untyped>", "zf": "Motor"}
LN115 = math.log(1.15)
LN15 = math.log(1.5)
TINY = 1e-12


def observe(path, family):
    """Raw per-run observables from one probe JSON (single pattern)."""
    d = json.load(open(path))
    (p,) = d["patterns"]
    out = [t for t in p["nmda_operating_point"]["types"] if t["population"] == "out"]
    (o,) = [t for t in out if t["type"] == OUT_TYPE[family]]
    block = p["nmda_gate"] == "MgBlock"
    r = {
        "L0": p["hidden_rate_hz"][0],
        "out_rate": p["output_rate_hz_mean"],
        "out_drive": p["i_out_mean"],
        "out_ampa": o["ampa_state_mean"],
        "out_gaba": o["gaba_state_mean"],
        "out_nmda_eff": o["nmda_state_mean"] * (o["g_mg_time_mean"] if block else 1.0),
        "nonfinite": p["nonfinite_steps"],
        "sat": p["hidden_saturated_fraction"],
        "block": block,
    }
    if len(p["hidden_rate_hz"]) > 1:
        r["L1"] = p["hidden_rate_hz"][1]
    nb = p["newborns"]
    r["nb_L0"] = nb["per_layer"][0]
    if len(nb["per_layer"]) > 1:
        r["nb_L1"] = nb["per_layer"][1]
    r["nb_left"] = nb["left"]
    r["nb_right"] = nb["right"]
    return r


def spec(family, legacy_runs):
    """(observable, kind, scale, weight) per the pre-registration."""
    sd = lambda k: st.pstdev([r[k] for r in legacy_runs]) if len(legacy_runs) > 1 else 0.0
    if family == "shared":
        return [
            ("L0", "log", LN115, 1.0),
            ("L1", "log", LN115, 1.0),
            ("out_rate", "diff", max(0.5, sd("out_rate")), 1.0),
            ("out_drive", "diff", max(0.1, sd("out_drive")), 1.0),
            ("out_ampa", "log", LN15, 0.5),
            ("out_nmda_eff", "log", LN15, 0.5),
            ("out_gaba", "log", LN15, 0.5),
            ("nb_L0", "diff", 1.0, 0.25),
            ("nb_L1", "diff", 1.0, 0.25),
            ("nb_left", "diff", 1.0, 0.25),
            ("nb_right", "diff", 1.0, 0.25),
        ]
    return [
        ("L0", "log", LN115, 1.0),
        ("out_rate", "logfloor", LN115, 1.0),
        ("out_drive", "diff", max(0.1, sd("out_drive")), 0.5),
    ]


def y_of(kind, cand, ref):
    if kind == "diff":
        return cand - ref
    if kind == "logfloor":
        return math.log(max(cand, 0.125) / max(ref, 0.125))
    if cand <= TINY or ref <= TINY:
        return None  # log ratio undefined: observation left out
    return math.log(cand / ref)


def main():
    family, design_path, ref_dir, cand_dir, out_path = sys.argv[1:6]
    design = json.load(open(design_path))
    keys = list(BOX[family])
    refs = {}
    for f in sorted(glob.glob(os.path.join(ref_dir, f"leg_{family}_s*_r*.json"))):
        seed = int(re.search(r"_s(\d+)_r", f).group(1))
        refs.setdefault(seed, []).append(observe(f, family))
    legacy_runs = [r for v in refs.values() for r in v]
    specs = spec(family, legacy_runs)
    ref_mean = {
        s: {k: st.mean(r[k] for r in v) for k, *_ in specs} | {"sat": np.mean([r["sat"] for r in v], axis=0)}
        for s, v in refs.items()
    }
    seeds = sorted(refs)
    runs, missing, unhealthy = [], [], []
    for pt in design["points"]:
        f = os.path.join(cand_dir, pt["tag"] + ".json")
        if not os.path.exists(f):
            missing.append(pt["tag"])
            continue
        r = observe(f, family)
        rm = ref_mean[pt["seed"]]
        bad = r["nonfinite"] > 0 or any(c > m + 0.02 for c, m in zip(r["sat"], rm["sat"]))
        if bad:
            unhealthy.append({"tag": pt["tag"], "factors": pt["factors"]})
        runs.append((pt, r))
    models = {}
    for name, kind, scale, w in specs:
        X, Y = [], []
        for pt, r in runs:
            y = y_of(kind, r[name], ref_mean[pt["seed"]][name])
            if y is None:
                continue
            x = [math.log(pt["factors"][k]) for k in keys]
            X.append([1.0 if pt["seed"] == s else 0.0 for s in seeds] + x + [v * v for v in x])
            Y.append(y)
        X, Y = np.array(X), np.array(Y)
        beta, *_ = np.linalg.lstsq(X, Y, rcond=None)
        res = Y - X @ beta
        dof = max(1, len(Y) - X.shape[1])
        ss_tot = float(((Y - Y.mean()) ** 2).sum()) or 1e-30
        models[name] = {
            "kind": kind, "scale": scale, "weight": w, "n": len(Y),
            "cond": beta[: len(seeds)].tolist(),
            "lin": dict(zip(keys, beta[len(seeds): len(seeds) + len(keys)].tolist())),
            "quad": dict(zip(keys, beta[len(seeds) + len(keys):].tolist())),
            "r2": 1 - float((res ** 2).sum()) / ss_tot,
            "resid_sd": math.sqrt(float((res ** 2).sum()) / dof),
            "y_mean_by_seed": {s: float(np.mean([y for y, row in zip(Y, X) if row[i] == 1.0]))
                               for i, s in enumerate(seeds)},
        }

    def predict(m, th):
        x = [math.log(th[k]) for k in keys]
        return float(np.mean(m["cond"]) + sum(m["lin"][k] * v + m["quad"][k] * v * v for k, v in zip(keys, x)))

    def J(th):
        return sum(m["weight"] * (predict(m, th) / m["scale"]) ** 2 for m in models.values())

    grids = [np.round(np.arange(BOX[family][k][0], BOX[family][k][1] + 1e-9, 0.01), 2) for k in keys]
    excl = lambda th: any(all(abs(th[k] - u["factors"][k]) <= STEP[family][k] / 2 + 1e-9 for k in keys)
                          for u in unhealthy)
    cands = []
    for vals in itertools.product(*grids):
        th = dict(zip(keys, map(float, vals)))
        if excl(th):
            continue
        cands.append((J(th), sum(math.log(v) ** 2 for v in th.values()), th))
    jmin = min(c[0] for c in cands)
    argmin = min(cands, key=lambda c: c[0])[2]
    tied = [c for c in cands if c[0] <= 1.05 * jmin + 0.05]
    star = min(tied, key=lambda c: c[1])[2]
    result = {
        "family": family,
        "keys": keys,
        "legacy_refs": {s: len(v) for s, v in refs.items()},
        "legacy_ref_means": {s: {k: v for k, v in m.items() if k != "sat"} | {"sat": m["sat"].tolist()}
                             for s, m in ref_mean.items()},
        "n_candidate_runs": len(runs),
        "missing": missing,
        "unhealthy": unhealthy,
        "models": models,
        "J_min": jmin,
        "theta_argmin": argmin,
        "n_tied": len(tied),
        "theta_star": star,
        "J_star": J(star),
        "predicted_at_star": {k: predict(m, star) for k, m in models.items()},
        "predicted_at_base": {k: predict(m, {kk: 1.0 for kk in keys}) for k, m in models.items()},
        "J_at_base": J({kk: 1.0 for kk in keys}),
        "J_by_design_point": {},
    }
    for pt, _ in runs:
        nm = "_".join(f"{k}{pt['factors'][k]:.2f}" for k in keys)
        result["J_by_design_point"][nm] = J(pt["factors"])
    json.dump(result, open(out_path, "w"), indent=1, default=float)
    print(json.dumps({k: result[k] for k in ("J_min", "theta_argmin", "n_tied", "theta_star", "J_star",
                                              "J_at_base", "missing", "unhealthy")}, default=float))
    for k, m in models.items():
        print(f"{k:<13} n={m['n']:<3} r2={m['r2']:.2f} sd={m['resid_sd']:.3f} "
              f"yhat*={result['predicted_at_star'][k]:+.3f} scale={m['scale']:.3f}")


if __name__ == "__main__":
    main()
