#!/usr/bin/env python3
# SPDX-FileCopyrightText: masterkiga
# SPDX-License-Identifier: MIT
"""Legacy run-to-run spread and synaptic composition per network
(amendment 4, evidence on the shared brain's construction; report only).

    construction_evidence.py NAME=DIR[,DIR...] [NAME=DIR[,DIR...] ...]

Each DIR holds legacy*_s<seed>.json (every file is one legacy replicate,
first pattern only). Prints markdown tables:
- per layer and output: mean rate, the coefficient of variation across the
  replicates of one seed (mean over seeds), silent fraction of cells;
- output: seeds where the replicates disagree on silent vs firing;
- per population: cell-weighted AMPA, NMDA and GABA state means, and the
  GABA share of the synaptic state, with the net drive per cell.
"""
import json
import statistics as st
import sys
from pathlib import Path


def load(dirs):
    reps = {}
    for d in dirs:
        for f in sorted(Path(d).glob("legacy*_s*.json")):
            seed = int(f.stem.rsplit("_s", 1)[1])
            reps.setdefault(seed, []).append(json.loads(f.read_text())["patterns"][0])
    return reps


def cv(vals):
    m = st.mean(vals)
    return st.pstdev(vals) / m if m > 0 else (0.0 if max(vals) == 0 else float("inf"))


nets = {}
for a in sys.argv[1:]:
    name, dirs = a.split("=", 1)
    nets[name] = load(dirs.split(","))

print("| network | replicates per seed | layer sizes | rate per layer (Hz) | CV within seed per layer | silent cells per layer | output rate (Hz) | output CV within seed | seeds silent/firing mixed | output drive per cell |")
print("|---|---|---|---|---|---|---|---|---|---|")
for name, reps in nets.items():
    seeds = sorted(reps)
    allr = [r for s in seeds for r in reps[s]]
    nl = len(allr[0]["hidden_rate_hz"])
    rate = [st.mean(r["hidden_rate_hz"][k] for r in allr) for k in range(nl)]
    cvs = [st.mean(cv([r["hidden_rate_hz"][k] for r in reps[s]]) for s in seeds) for k in range(nl)]
    sil = [st.mean(r["hidden_silent_fraction"][k] for r in allr) for k in range(nl)]
    outm = st.mean(r["output_rate_hz_mean"] for r in allr)
    outcv = [cv([r["output_rate_hz_mean"] for r in reps[s]]) for s in seeds]
    mixed = sum(1 for s in seeds if len({r["output_rate_hz_mean"] > 0 for r in reps[s]}) > 1)
    drive = st.mean(r["i_out_mean"] for r in allr)
    print(f"| {name} | {', '.join(str(len(reps[s])) for s in seeds)} | {allr[0]['layer_sizes']} | "
          f"{', '.join(f'{x:.2f}' for x in rate)} | {', '.join(f'{x:.3f}' for x in cvs)} | "
          f"{', '.join(f'{x:.2f}' for x in sil)} | {outm:.3f} | "
          f"{', '.join('inf' if x == float('inf') else f'{x:.2f}' for x in outcv)} | {mixed} of {len(seeds)} | {drive:.3f} |")

print("\n| network | population | cells | AMPA state | NMDA state | GABA state | GABA share | rate (Hz) |")
print("|---|---|---|---|---|---|---|---|")
for name, reps in nets.items():
    acc = {}
    for s in reps:
        for r in reps[s]:
            op = r.get("nmda_operating_point")
            if not op:
                continue
            for t in op["types"]:
                if "ampa_state_mean" not in t or "spikes" not in t:
                    continue  # older probe output without the state means
                a = acc.setdefault(t["population"], {"cells": 0.0, "ampa": 0.0, "nmda": 0.0, "gaba": 0.0, "spk": 0.0, "samp": 0.0, "reps": set()})
                a["reps"].add(id(r))
                c = t["cells"]
                a["cells"] += c
                a["ampa"] += c * t["ampa_state_mean"]
                a["nmda"] += c * t["nmda_state_mean"]
                a["gaba"] += c * t["gaba_state_mean"]
                a["spk"] += t["spikes"]
                a["samp"] += t["samples"]
    for pop, a in acc.items():
        c = a["cells"] or 1.0
        am, nm, gm = a["ampa"] / c, a["nmda"] / c, a["gaba"] / c
        tot = am + nm + gm
        share = gm / tot if tot > 0 else float("nan")
        rate = 1000 * a["spk"] / a["samp"] if a["samp"] else 0.0
        print(f"| {name} | {pop} | {a['cells'] / len(a['reps']):.0f} | {am:.3f} | {nm:.3f} | {gm:.3f} | {share:.2f} | {rate:.2f} |")
