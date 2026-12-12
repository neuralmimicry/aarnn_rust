#!/usr/bin/env python3
# SPDX-FileCopyrightText: masterkiga
# SPDX-License-Identifier: MIT
"""Occupancy-weighted NMDA retune fit (amendment 2 of the NMDA Mg-block retune).

Reads legacy-arm runs of `examples/output_silence_probe` (fit seed only) and,
for every cell type, pools the probe's replay sums over all populations and
runs:

- u            ungated excitatory input (one unit per deposit),
- u_g_legacy   the same input times the legacy gate at its arrival potential,
- ampa_*       the replayed AMPA current per unit (1 - ratio),
- legacy_*     the replayed legacy NMDA current per unit ratio,
- mg_*         the Mg2+-block NMDA current per unit ratio on the same
               (legacy) voltage trajectory,

where `*` is `felt` (steps whose current reaches the membrane: all but the
steps that start on a spike upstroke at or above the NMDA reversal potential
and cross the spike peak) or `all`. Per unit of excitatory input the type's
glutamatergic charge is `(1 - r) a + r n_legacy` under the legacy gate and
`(1 - r') a + r' n_mg` under the block, so the ratio that keeps it is

    r' = r (n_legacy - a) / (n_mg - a).

Form `pre:TAU` (TAU one of the probe's spike-triggered window time constants,
in ms) uses instead the charge that led up to the type's spikes: the felt
currents of every step weighted by `sum over the cell's later spikes of
exp(-(t_spike - t) / TAU)`. The values printed are per spike.

`--match total` (the default) keeps the glutamatergic charge with the formula
above. `--match nmda` keeps the NMDA charge alone, `r' = r n_legacy / n_mg`
(the gate change acts on the NMDA conductance only). Over a short
spike-triggered window the AMPA and NMDA charges are of the same size, so a
change of the ratio barely changes their sum and `total` is ill-conditioned
there; `nmda` is not.

A type with less than --min-deposits of pooled input (felt/all) or less than
--min-spikes spikes (pre:TAU) gets no entry of its own; the family-wide entry
`*` (all types and populations pooled) stands in for it.

Usage: occupancy_fit.py [--form felt|all|pre:TAU] [--ratio 0.25] --out-ratios F
                        [--out-table F] RUN.json...
"""
import argparse
import json
import math
import sys


# Family-wide entry: every type and population pooled. The conversion uses it
# for the family's types that have no entry of their own (too little input in
# the fit run, or no cells).
FAMILY = "*"


def load_types(path):
    d = json.load(open(path))
    rows = []
    for p in d["patterns"]:
        op = p.get("nmda_operating_point") or {}
        if op.get("run_gate") != "legacy_input_sigmoid":
            sys.exit(f"{path}: not a legacy-gate run ({op.get('run_gate')})")
        for t in op["types"]:
            rows.append(t)
    return rows


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--form", default="felt",
                    help="felt, all, or pre:TAU (spike-triggered window, ms)")
    ap.add_argument("--ratio", type=float, default=0.25,
                    help="stored (legacy) NMDA ratio of the types")
    ap.add_argument("--min-deposits", type=float, default=10.0,
                    help="types with less pooled input get no entry of their own")
    ap.add_argument("--match", choices=["total", "nmda"], default="total",
                    help="keep the glutamatergic (total) or the NMDA charge")
    ap.add_argument("--min-spikes", type=float, default=20.0,
                    help="pre:TAU form: types with fewer spikes get no entry of their own")
    ap.add_argument("--rust-family", metavar="DESIGN:SENSITIVITY",
                    help="print the entries for MEASURED_OPERATING_POINTS "
                         "(src/aarnn/nmda_retune.rs), e.g. HumanBrain:0.04")
    ap.add_argument("--out-ratios")
    ap.add_argument("--out-table")
    ap.add_argument("runs", nargs="+")
    a = ap.parse_args()

    keys = ["u", "u_g_legacy", "ampa_all", "legacy_all", "mg_all",
            "ampa_felt", "legacy_felt", "mg_felt", "ampa_pre", "legacy_pre", "mg_pre"]
    pre_tau = None
    if a.form.startswith("pre:"):
        pre_tau = float(a.form.split(":", 1)[1])
    elif a.form not in ("felt", "all"):
        sys.exit(f"unknown form {a.form}")
    pooled = {}
    per_pop = {}
    for path in a.runs:
        for t in load_types(path):
            fs = dict(t.get("fit_sums") or {})
            if not fs:
                sys.exit(f"{path}: probe output without fit_sums")
            ps = t.get("pre_spike")
            if pre_tau is not None:
                if ps is None:
                    sys.exit(f"{path}: probe output without pre_spike sums")
                taus = [float(x) for x in ps["tau_ms"]]
                if pre_tau not in taus:
                    sys.exit(f"{path}: no pre-spike window of {pre_tau} ms (have {taus})")
                i = taus.index(pre_tau)
                fs["ampa_pre"] = ps["ampa"][i]
                fs["legacy_pre"] = ps["legacy"][i]
                fs["mg_pre"] = ps["mg"][i]
            else:
                fs["ampa_pre"] = fs["legacy_pre"] = fs["mg_pre"] = 0.0
            name = t["type"]
            if name == "<untyped>":
                name = "<default>"
            for target, key in ((pooled, name), (pooled, FAMILY), (per_pop, (t["population"], name))):
                acc = target.setdefault(key, {k: 0.0 for k in keys + ["samples", "spikes", "up", "up_fired", "up_not_fired"]})
                for k in keys:
                    acc[k] += fs[k]
                acc["samples"] += t.get("samples", 0)
                acc["spikes"] += t.get("spikes", 0)
                up = t.get("upstroke", {})
                acc["up"] += up.get("steps", 0)
                acc["up_fired"] += up.get("fired", 0)
                acc["up_not_fired"] += up.get("not_fired", 0)

    def fit(acc):
        u = acc["u"]
        if pre_tau is not None:
            if acc["spikes"] < a.min_spikes:
                return None
            sfx = "pre"
            # Per spike: the window sums are spike-triggered.
            u = acc["spikes"]
        elif u < a.min_deposits:
            return None
        else:
            sfx = a.form
        av = acc["ampa_" + sfx] / u
        nl = acc["legacy_" + sfx] / u
        nm = acc["mg_" + sfx] / u
        if a.match == "nmda":
            r_new = a.ratio * nl / nm if nm > 0 else float("nan")
        else:
            den = nm - av
            r_new = a.ratio * (nl - av) / den if den > 0 else float("nan")
        return {
            "deposits": acc["u"],
            "spikes": acc["spikes"],
            "g_legacy_per_deposit": acc["u_g_legacy"] / max(acc["u"], 1e-12),
            "ampa_charge": av,
            "legacy_nmda_charge": nl,
            "mg_nmda_charge": nm,
            "ratio": r_new,
            "upstroke_fraction": acc["up"] / max(acc["samples"], 1),
            "upstroke_fired_fraction": acc["up_fired"] / max(acc["up"], 1),
        }

    print(f"form={a.form} match={a.match} legacy ratio={a.ratio} runs={len(a.runs)}")
    print(f"{'population':<6} {'type':<26} {'deposits':>10} {'gL/dep':>7} {'a':>6} {'nL':>7} {'nM':>7} {'up%':>6} {'upfire':>6} {'ratio':>7}")
    for key in sorted(per_pop):
        f = fit(per_pop[key])
        if f is None:
            continue
        print(f"{key[0]:<6} {key[1][:26]:<26} {f['deposits']:>10.1f} {f['g_legacy_per_deposit']:>7.3f} {f['ampa_charge']:>6.2f} {f['legacy_nmda_charge']:>7.2f} {f['mg_nmda_charge']:>7.2f} {100*f['upstroke_fraction']:>6.2f} {f['upstroke_fired_fraction']:>6.3f} {f['ratio']:>7.4f}")
    print("pooled per type:")
    ratios = {}
    table = {}
    for name in sorted(pooled):
        f = fit(pooled[name])
        if f is None:
            print(f"  {name:<26} not fitted (pooled input {pooled[name]['u']:.2f}, spikes {pooled[name]['spikes']:.0f})")
            continue
        print(f"  {name:<26} deposits {f['deposits']:>10.1f} spikes {f['spikes']:>7.0f} gL/dep {f['g_legacy_per_deposit']:.3f} a {f['ampa_charge']:.3f} nL {f['legacy_nmda_charge']:.3f} nM {f['mg_nmda_charge']:.3f} -> ratio {f['ratio']:.4f}")
        if math.isfinite(f["ratio"]):
            ratios[name] = round(min(max(f["ratio"], 0.0), 1.0), 6)
            table[name] = f
    if a.rust_family:
        if pre_tau is None or a.match != "nmda":
            sys.exit("--rust-family prints the table's form: --form pre:TAU --match nmda")
        design, sens = a.rust_family.split(":")
        print("// --- MEASURED_OPERATING_POINTS entries ---")
        for name in sorted(table):
            f = table[name]
            print("    MeasuredOperatingPoint {")
            print(f"        design: ClumpingDesign::{design},")
            print(f"        sensitivity: {sens},")
            print(f"        cell_type: {json.dumps(name)},")
            print(f"        legacy_nmda_charge: {f['legacy_nmda_charge']:.4f},")
            print(f"        mg_nmda_charge: {f['mg_nmda_charge']:.4f},")
            print("    },")
    if a.out_ratios:
        json.dump(ratios, open(a.out_ratios, "w"), indent=2, sort_keys=True)
    if a.out_table:
        json.dump({"form": a.form, "match": a.match, "legacy_ratio": a.ratio, "runs": a.runs, "types": table},
                  open(a.out_table, "w"), indent=2, sort_keys=True)


if __name__ == "__main__":
    main()
