# SPDX-FileCopyrightText: masterkiga
# SPDX-License-Identifier: MIT
"""Oscilloscope cells for the UI capture of a closed-loop run.

usage: pick_probes.py FLY_cells.jsonl TYPE[,TYPE...] [LANES]
From the run's per-cell rates (fly_pair_brains --cell-log) takes, for each named cell type
(`KC*` = prefix), the cell whose rate varied most over the run. Types with an active cell come
first, then silent ones, so no lane is left empty; prints LANES (5) whole cell labels
(region:type:side:id), comma-separated, for NM_UI_REPLAY_PROBES.
"""
import fnmatch
import json
import sys

path, types = sys.argv[1], [t for t in sys.argv[2].split(",") if t]
lanes = int(sys.argv[3]) if len(sys.argv) > 3 else 5
with open(path) as f:
    cells = json.loads(next(f))["cells"]
    n, total, square = 0, [0.0] * len(cells), [0.0] * len(cells)
    for line in f:
        for i, x in enumerate(json.loads(line)["hz"]):
            total[i] += x
            square[i] += x * x
        n += 1
active, silent = [], []
for t in types:
    best = None
    for i, label in enumerate(cells):
        # the separator of the list may occur in a cell type's name
        if "," in label or not fnmatch.fnmatchcase(label.split(":")[1], t):
            continue
        variance = square[i] / n - (total[i] / n) ** 2 if n else 0.0
        if best is None or variance > best[0]:
            best = (variance, i)
    if best:
        (active if total[best[1]] > 0 else silent).append((cells[best[1]], total[best[1]] / max(n, 1)))
chosen = (active + silent)[:lanes]
for label, hz in chosen:
    print(f"{label}: {hz:.2f} Hz", file=sys.stderr)
print(",".join(label for label, _ in chosen))
