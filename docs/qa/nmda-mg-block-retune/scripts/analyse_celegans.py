#!/usr/bin/env python3
# SPDX-FileCopyrightText: masterkiga
# SPDX-License-Identifier: MIT
"""Check B: C. elegans depth probe, legacy vs retuned, against the
pre-registered criteria of docs/qa/nmda-mg-block-retune.md.

    analyse_celegans.py DIR

Files are DIR/<network>_d<depth>_<arm>_s<seed>.json (celegans_depth_probe).
Per network and depth: hidden and output seed-mean rates within +/-15 % of
legacy, no non-finite potential, no synchronous frames where legacy has none,
silent and saturated (>= 200 Hz) hidden fractions within +0.02 of legacy.
"""
import json
import statistics as st
import sys
from pathlib import Path

d = Path(sys.argv[1])
runs = {}
for f in sorted(d.glob("*_d*_*_s*.json")):
    net, rest = f.stem.split("_d", 1)
    depth, arm, seed = rest.split("_")
    r = json.loads(f.read_text())
    h = r["hidden_rate_hz"]
    runs.setdefault((net, int(depth)), {}).setdefault(arm, []).append({
        "seed": int(seed[1:]),
        "hidden": st.mean(h),
        "output": st.mean(r["output_frame_rate_hz"]),
        "silent": sum(1 for x in h if x == 0) / len(h),
        "saturated": sum(1 for x in h if x >= 200.0) / len(h),
        "sync": r["synchronous_frames"],
        "nonfinite": r["health"]["nonfinite"],
        "v": (r["health"]["v_min"], r["health"]["v_max"]),
    })


def pct(a, b):
    return 100.0 * (a - b) / b if b else (0.0 if a == 0 else float("inf"))


out = []
print("| network | depth | arm | seeds | hidden Hz | output Hz | silent / saturated | sync frames | non-finite | V range (mV) |")
print("|---|---|---|---|---|---|---|---|---|---|")
for (net, depth), arms in sorted(runs.items()):
    L, R = arms.get("legacy", []), arms.get("retuned", [])
    if not L or not R:
        continue
    m = lambda xs, k: st.mean(x[k] for x in xs)
    row = {"network": net, "depth": depth}
    fails = []
    for name, xs in (("legacy", L), ("retuned", R)):
        hid, outp = m(xs, "hidden"), m(xs, "output")
        extra = ""
        if name == "retuned":
            dh, do = pct(hid, m(L, "hidden")), pct(outp, m(L, "output"))
            extra = f" ({dh:+.1f} %)", f" ({do:+.1f} %)"
            if abs(dh) > 15:
                fails.append(f"hidden {dh:+.1f} %")
            if abs(do) > 15:
                fails.append(f"output {do:+.1f} %")
            if max(x["nonfinite"] for x in xs) > 0:
                fails.append("non-finite")
            if max(x["sync"] for x in xs) > 0 and max(x["sync"] for x in L) == 0:
                fails.append("synchronous frames")
            if m(xs, "silent") > m(L, "silent") + 0.02:
                fails.append("silent fraction")
            if m(xs, "saturated") > m(L, "saturated") + 0.02:
                fails.append("saturated fraction")
            row.update({"hidden_pct": dh, "output_pct": do})
        else:
            extra = ("", "")
        vmin = min(x["v"][0] for x in xs)
        vmax = max(x["v"][1] for x in xs)
        print(f"| {net} | {depth} | {name} | {len(xs)} | {hid:.2f}{extra[0]} | {outp:.2f}{extra[1]} | "
              f"{m(xs, 'silent'):.3f} / {m(xs, 'saturated'):.3f} | {max(x['sync'] for x in xs)} | "
              f"{max(x['nonfinite'] for x in xs)} | {vmin:.1f} to {vmax:.2f} |")
        row[name] = {"hidden": hid, "output": outp, "silent": m(xs, "silent"),
                     "saturated": m(xs, "saturated"), "seeds": [x["seed"] for x in xs],
                     "hidden_by_seed": [x["hidden"] for x in xs]}
    row["fails"] = fails
    out.append(row)
print()
for r in out:
    print(f"{r['network']} depth {r['depth']}: {'PASS' if not r['fails'] else 'FAIL: ' + ', '.join(r['fails'])}")
(d / "analysis_celegans.json").write_text(json.dumps(out, indent=1) + "\n")
