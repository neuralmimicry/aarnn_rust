#!/usr/bin/env python3
# SPDX-FileCopyrightText: masterkiga
# SPDX-License-Identifier: MIT
"""Amendment 4 design: candidate ratio files and probe job lines.

Usage: network_design.py FAMILY BASE_RATIOS NETWORK OUT_RATIO_DIR OUT_DIR > jobs.txt
FAMILY is shared or zf. BASE_RATIOS is amendment 3's open-loop completed
ratio file (r_0 for every type name). The design JSON goes to
OUT_RATIO_DIR/design.json.

Pre-registered design (docs/qa/nmda-mg-block-retune.md, amendment 4): a full
factorial over the group factors; each point runs on two of the three fit
conditions, point i getting conditions i mod 3 and (i + 1) mod 3. The point
index i used for the rotation is the sum of the point's level indices
(a + b + c, or a + b). A lexicographic point number would confound the
condition with the last factor in the 3 x 3 x 3 design (9a + 3b + c = c mod
3); the level-index sum balances the conditions across every factor.
"""
import itertools
import json
import os
import sys

FAMILIES = {
    "shared": {
        "groups": {
            "E": ["L2_3_Pyramidal", "L5_Pyramidal", "L6_Corticothalamic", "Pyramidal"],
            "I": ["PV_Interneuron", "SOM_Interneuron", "VIP_Interneuron", "Interneuron"],
            "D": ["<default>"],
        },
        "levels": {"E": [0.80, 0.90, 1.00], "I": [0.85, 1.00, 1.15], "D": [0.75, 1.00, 1.25]},
        "box": {"E": [0.80, 1.00], "I": [0.85, 1.15], "D": [0.75, 1.25]},
        "conditions": [(101, "uniform"), (102, "uniform"), (103, "sparse_a")],
        "warmup": 1200,
        "steps": 300,
    },
    "zf": {
        "groups": {"E": ["Sensory", "Motor"], "I": ["Interneuron"]},
        "levels": {"E": [1.00, 1.10, 1.20, 1.30], "I": [0.85, 0.95, 1.05, 1.15]},
        "box": {"E": [1.00, 1.30], "I": [0.85, 1.15]},
        "conditions": [(101, "uniform"), (102, "uniform"), (103, "uniform")],
        "warmup": 1000,
        "steps": 250,
    },
}
RATIO_BOUNDS = (0.10, 0.40)


def point_name(factors):
    return "_".join(f"{k}{v:.2f}" for k, v in factors.items())


def candidate_ratios(base, fam, factors):
    out = dict(base)
    for g, types in fam["groups"].items():
        for t in types:
            r = round(base[t] * factors[g], 6)
            assert RATIO_BOUNDS[0] <= r <= RATIO_BOUNDS[1], (t, r)
            out[t] = r
    return out


def main():
    family, base_path, network, ratio_dir, out_dir = sys.argv[1:6]
    fam = FAMILIES[family]
    base = json.load(open(base_path))
    os.makedirs(ratio_dir, exist_ok=True)
    keys = list(fam["levels"])
    points = []
    for idx in itertools.product(*(range(len(fam["levels"][k])) for k in keys)):
        factors = {k: fam["levels"][k][i] for k, i in zip(keys, idx)}
        rot = sum(idx) % 3
        conds = [fam["conditions"][rot], fam["conditions"][(rot + 1) % 3]]
        name = point_name(factors)
        path = os.path.join(ratio_dir, f"{family}_{name}.json")
        with open(path, "w") as f:
            json.dump(candidate_ratios(base, fam, factors), f, indent=1, sort_keys=True)
        for seed, pat in conds:
            tag = f"c_{family}_{name}_s{seed}"
            points.append({"tag": tag, "factors": factors, "seed": seed, "pattern": pat, "ratios": path})
            print(f"{out_dir} {tag} ratios:{path} {network} {pat} {fam['warmup']} {fam['steps']} {seed}")
    with open(os.path.join(ratio_dir, f"design_{family}.json"), "w") as f:
        json.dump({"family": family, "base": base_path, "points": points}, f, indent=1)


if __name__ == "__main__":
    main()
