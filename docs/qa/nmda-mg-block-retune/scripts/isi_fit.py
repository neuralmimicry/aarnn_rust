#!/usr/bin/env python3
# SPDX-FileCopyrightText: masterkiga
# SPDX-License-Identifier: MIT
"""Amendment 3 of the NMDA Mg-block retune: per-type NMDA ratios from the
legacy fit runs, with windows tied to each type's interspike interval, the
own all-step charge for rarely firing types, and the two-step closed loop.

    isi_fit.py --legacy RUN... [--block0 RUN...] [--block1 RUN...]
               [--out-ratios FILE] [--out-table FILE] [--rust-family D:S]

RUN files are `examples/output_silence_probe` JSON outputs of one family
(several networks are pooled). Without block runs the ratios are the open
loop r_0; with --block0 (runs at r_0) they are r_1; with --block1 too (runs
at r_1) they are r_2, the final ratios. The method is fixed in
docs/qa/nmda-mg-block-retune.md, amendment 3.
"""
import argparse
import collections
import json
import math
import sys

FAMILY = "*"
DEFAULT = "<default>"
TAUS = (2.0, 5.0, 10.0, 20.0, 50.0)
TAU_MIN, TAU_MAX = TAUS[0], TAUS[-1]
DT_MS = 1.0


def rows(path, want_gate):
    d = json.load(open(path))
    for p in d["patterns"]:
        op = p.get("nmda_operating_point") or {}
        if op.get("run_gate") != want_gate:
            sys.exit(f"{path}: run gate {op.get('run_gate')}, expected {want_gate}")
        taus = tuple(float(x) for x in op["types"][0]["pre_spike"]["tau_ms"]) if op["types"] else TAUS
        if taus != TAUS:
            sys.exit(f"{path}: pre-spike windows {taus}, expected {TAUS}")
        for t in op["types"]:
            yield t


def pool(paths, gate):
    """Per entry (type name, and FAMILY): sums over every (run, population)
    group of the type."""
    acc = collections.defaultdict(lambda: collections.defaultdict(float))
    for path in paths:
        for t in rows(path, gate):
            name = DEFAULT if t["type"] == "<untyped>" else t["type"]
            fs = t["fit_sums"]
            ps = t["pre_spike"]
            s = float(t["spikes"])
            n = float(t["samples"])
            for key in (name, FAMILY):
                a = acc[key]
                a["samples"] += n
                a["spikes"] += s
                a["u"] += fs["u"]
                for k in ("ampa_felt", "legacy_felt", "mg_felt"):
                    a[k] += fs[k]
                for i in range(len(TAUS)):
                    a[f"ampa{i}"] += ps["ampa"][i]
                    a[f"legacy{i}"] += ps["legacy"][i]
                    a[f"mg{i}"] += ps["mg"][i]
                if s > 0 and n > 0:
                    rate_hz = s / (n * DT_MS) * 1000.0
                    a["isi_log_sum"] += s * math.log(1000.0 / rate_hz)
    return acc


def window(a):
    """Spike-weighted geometric mean of the groups' mean intervals (ms),
    clamped to the recorded windows."""
    tau = math.exp(a["isi_log_sum"] / a["spikes"])
    return min(max(tau, TAU_MIN), TAU_MAX)


def at_window(a, kind, tau):
    """Window sum of `kind` at `tau`, linear in ln(tau) between the two
    recorded windows that bracket it."""
    for i in range(len(TAUS) - 1):
        lo, hi = TAUS[i], TAUS[i + 1]
        if lo <= tau <= hi:
            lam = math.log(tau / lo) / math.log(hi / lo)
            return (1.0 - lam) * a[f"{kind}{i}"] + lam * a[f"{kind}{i + 1}"]
    raise ValueError(tau)


def charges(a, basis, tau):
    """(q_legacy, q_mg) per unit ratio: per spike in the window, or per
    cell-step over all steps."""
    if basis == "spike":
        s = a["spikes"]
        return at_window(a, "legacy", tau) / s, at_window(a, "mg", tau) / s
    n = a["samples"]
    return a["legacy_felt"] / n, a["mg_felt"] / n


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--legacy", nargs="+", required=True)
    ap.add_argument("--block0", nargs="+", default=[])
    ap.add_argument("--block1", nargs="+", default=[])
    ap.add_argument("--ratio", type=float, default=0.25, help="legacy NMDA ratio of the types")
    ap.add_argument("--min-spikes", type=float, default=20.0)
    ap.add_argument("--min-deposits", type=float, default=10.0)
    ap.add_argument("--out-ratios")
    ap.add_argument("--out-table")
    ap.add_argument("--rust-family", metavar="DESIGN:SENSITIVITY")
    a = ap.parse_args()
    if a.block1 and not a.block0:
        sys.exit("--block1 needs --block0")

    leg = pool(a.legacy, "legacy_input_sigmoid")
    entries = {}
    for name in sorted(leg):
        p = leg[name]
        if p["spikes"] >= a.min_spikes:
            basis, tau = "spike", window(p)
        elif p["u"] >= a.min_deposits:
            basis, tau = "all_steps", None
        else:
            continue
        q_l, q_m = charges(p, basis, tau)
        if not (q_m > 0 and math.isfinite(q_l)):
            continue
        r0 = min(max(a.ratio * q_l / q_m, 0.0), 1.0)
        entries[name] = {
            "basis": basis,
            "window_ms": tau,
            "spikes": p["spikes"],
            "samples": p["samples"],
            "legacy_nmda_charge": q_l,
            "mg_nmda_charge": q_m,
            "r0": r0,
            "steps": [],
        }
    if FAMILY not in entries:
        sys.exit("no family-wide entry")

    r = {k: e["r0"] for k, e in entries.items()}
    for stage, runs in (("block0", a.block0), ("block1", a.block1)):
        if not runs:
            break
        blk = pool(runs, "mg_block")
        nxt = {}
        for name, e in entries.items():
            b = blk.get(name)
            rk = r[name]
            step = {"stage": stage, "r_k": rk}
            if b is None or b["samples"] <= 0:
                step["note"] = "no cells in the block run: kept"
                nxt[name] = rk
                e["steps"].append(step)
                continue
            basis = e["basis"]
            if basis == "spike" and b["spikes"] < a.min_spikes:
                basis = "all_steps"
                step["note"] = f"{b['spikes']:.0f} spikes in the block run: all-step charges"
            if basis == "spike":
                q_l = e["legacy_nmda_charge"]
                q_mk = at_window(b, "mg", e["window_ms"]) / b["spikes"]
            else:
                p = leg[name]
                q_l = p["legacy_felt"] / p["samples"]
                q_mk = b["mg_felt"] / b["samples"]
            big_q_l = a.ratio * q_l
            big_q_m = rk * q_mk
            step.update({
                "basis": basis,
                "Q_legacy": big_q_l,
                "Q_mg_k": big_q_m,
                "block_spikes": b["spikes"],
                "block_samples": b["samples"],
                "block_rate_hz": b["spikes"] / (b["samples"] * DT_MS) * 1000.0,
            })
            if not (big_q_m > 0 and math.isfinite(big_q_m)):
                step["note"] = "no NMDA charge in the block run: kept"
                nxt[name] = rk
            else:
                nxt[name] = min(max(rk * math.sqrt(big_q_l / big_q_m), 0.0), 1.0)
            step["r_next"] = nxt[name]
            e["steps"].append(step)
        r = nxt
    for name, e in entries.items():
        e["ratio"] = r[name]
        e["closed_loop"] = r[name] / e["r0"] if e["r0"] > 0 else 1.0
        rate = e["spikes"] / (e["samples"] * DT_MS) * 1000.0 if e["samples"] else 0.0
        steps = " ".join(f"{s['stage']}:{s.get('Q_mg_k', float('nan')) / s.get('Q_legacy', float('nan')) if s.get('Q_legacy') else float('nan'):.3f}" for s in e["steps"])
        win = f"{e['window_ms']:5.1f} ms" if e["window_ms"] else "all-step"
        print(f"{name[:28]:<28} spikes {e['spikes']:>7.0f} rate {rate:7.2f} Hz {win:>9} "
              f"r0 {e['r0']:.4f} -> {e['ratio']:.4f} (c {e['closed_loop']:.4f}) Q_mg/Q_legacy {steps}")

    if a.rust_family:
        design, sens = a.rust_family.split(":")
        print("// --- MEASURED_OPERATING_POINTS entries ---")
        for name in sorted(entries):
            e = entries[name]
            basis = "SpikeTriggered" if e["basis"] == "spike" else "AllSteps"
            win = e["window_ms"] if e["window_ms"] else 0.0
            print(f"    point(ClumpingDesign::{design}, {sens}, {json.dumps(name)}, "
                  f"{basis}, {win:.3f}, {e['legacy_nmda_charge']:.6g}, {e['mg_nmda_charge']:.6g}, "
                  f"{e['closed_loop']:.6f}),")
    if a.out_ratios:
        json.dump({k: round(v, 6) for k, v in r.items()}, open(a.out_ratios, "w"), indent=2, sort_keys=True)
    if a.out_table:
        json.dump({"legacy_ratio": a.ratio, "legacy_runs": a.legacy, "block0_runs": a.block0,
                   "block1_runs": a.block1, "entries": entries},
                  open(a.out_table, "w"), indent=2, sort_keys=True)


if __name__ == "__main__":
    main()
