#!/usr/bin/env python3
# SPDX-FileCopyrightText: masterkiga
# SPDX-License-Identifier: MIT
"""Copy probe outputs for the repository without the per-type voltage
histograms (kept as 5/25/50/75/95 % quantiles).

    slim.py SRC_DIR DST_DIR [--only-types=A,B]

With --only-types, the operating-point report keeps only those cell types.
"""
import json
import sys
from pathlib import Path


def quantiles(lo, hist):
    n = sum(hist)
    out, cum = {}, 0
    for i, c in enumerate(hist):
        cum += c
        for q in (5, 25, 50, 75, 95):
            if f"q{q}" not in out and n and cum >= q / 100 * n:
                out[f"q{q}"] = lo + i + 0.5
    return out


args = [a for a in sys.argv[1:] if not a.startswith("--")]
only = None
for a in sys.argv[1:]:
    if a.startswith("--only-types="):
        only = set(a.split("=", 1)[1].split(","))
src, dst = Path(args[0]), Path(args[1])
dst.mkdir(parents=True, exist_ok=True)
for f in sorted(src.glob("*.json")):
    d = json.loads(f.read_text())
    for p in d.get("patterns", []):
        op = p.get("nmda_operating_point") or {}
        if only is not None and "types" in op:
            op["types"] = [t for t in op["types"] if t.get("type") in only]
        for t in op.get("types", []):
            h = t.pop("v_hist", None)
            if h is not None:
                t["v_quantiles_mv"] = quantiles(t.get("v_hist_lo_mv", -200.0), h)
                t.pop("v_hist_lo_mv", None)
    (dst / f.name).write_text(json.dumps(d, separators=(",", ":")) + "\n")
    (dst / (f.name + ".license")).write_text("SPDX-FileCopyrightText: masterkiga\nSPDX-License-Identifier: MIT\n")
