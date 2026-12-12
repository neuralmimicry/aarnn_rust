#!/usr/bin/env python3
# SPDX-FileCopyrightText: masterkiga
# SPDX-License-Identifier: MIT
"""Python replica of src/aarnn/nmda_retune.rs (closed-form retune) for the
fit phase, plus helpers that read the probe's per-type operating points.

    nmda_retune_model.py [--form=A|C] candidates SNAPSHOT_NET_HEADER.json D [D ...]
        write ratios_[C]D<d>.json next to the header for each band depth D
        (form A: band [rest - D, threshold]; form C: [rest - D, rest])
    nmda_retune_model.py fit LEGACY_RUN.json [LEGACY_RATIOS.json]
        per type: measured voltage quantiles, time-mean gate factors, replay
        ratio, the Mg-equivalent ratio from the measured gates (r_emp) and the
        band depth D that the closed form needs to give it (D_emp)
"""
import json
import math
import sys
from pathlib import Path

KD = 3.57
PEAK_DRIVE = 10.826154443360835
PRESETS = {"RS": 0.2, "IB": 0.2, "CH": 0.2, "FS": 0.2, "LTS": 0.25, "RZ": 0.26, "TC": 0.25, "P": 1.0}


def g_mg(v, mg=1.0, k=0.062, e=0.0):
    v = max(-200.0, min(200.0, v))
    b = 1.0 / (1.0 + mg / KD * math.exp(-k * v))
    return b * (e - v) / PEAK_DRIVE


def g_legacy(v, s):
    if s <= 0:
        return 1.0
    x = max(-60.0, min(60.0, s * (v + 40.0)))
    return 1.0 / (1.0 + math.exp(-x))


FORM = "A"  # A: [rest - D, threshold] (pre-registered); C: [rest - D, rest] (fit-phase revision)


def band(bio, depth, form=None):
    lo, hi = band_a(bio, depth)
    if (form or FORM) == "C":
        return lo, lo + depth
    return lo, hi


def band_a(bio, depth):
    if bio.get("graded_enabled", False):
        lo, hi = bio.get("graded_v_rest_mv", -70.0), bio.get("graded_release_v_half_mv", -50.0)
        if not hi > lo:
            lo, hi = -70.0, -50.0
    else:
        b = PRESETS.get(str(bio.get("izh_preset", "RS")).upper(), 0.2)
        k = 5.0 - b
        i = bio.get("tonic_current", 0.0) or 0.0
        disc = k * k - 4 * 0.04 * (140.0 + i)
        if disc > 1e-9:
            r = math.sqrt(disc)
            lo, hi = (-k - r) / 0.08, (-k + r) / 0.08
        else:
            hi = -k / 0.08
            lo = hi - 20.0
    return lo - depth, hi


def mean_gates(bio, s, depth, n=401):
    lo, hi = band(bio, depth)
    if hi <= lo:
        return g_legacy(lo, s), g_mg(lo)
    gl = gm = 0.0
    for i in range(n):
        v = lo + (hi - lo) * i / (n - 1)
        gl += g_legacy(v, s)
        gm += g_mg(v)
    return gl / n, gm / n


def retuned_ratio(bio, s, depth):
    r = bio.get("nmda_ratio", 0.25)
    if not r > 0:
        return r
    gl, gm = mean_gates(bio, s, depth)
    ta, tn = bio.get("ampa_tau_ms", 5.0), bio.get("nmda_tau_ms", 100.0)
    q = (1 - r) * ta + r * gl * tn
    den = gm * tn - ta
    if not den > 0:
        return r
    return min(1.0, max(0.0, (q - ta) / den))


def charge_ratio(r_new, r_old, gl, gm, ta=5.0, tn=100.0):
    """Glutamatergic charge per event under the block with r_new over the
    legacy charge with r_old, at mean gate factors gl, gm."""
    return ((1 - r_new) * ta + r_new * gm * tn) / ((1 - r_old) * ta + r_old * gl * tn)


def read_net_header(path):
    size = 1 << 20
    with open(path, "rb") as h:
        while True:
            raw = h.read(size)
            h.seek(0)
            text = raw.decode("utf-8", errors="surrogateescape")
            i = text.find('"net"')
            j = text.find(":", i) + 1
            while text[j] in " \t\r\n":
                j += 1
            try:
                return json.JSONDecoder().raw_decode(text, j)[0]
            except json.JSONDecodeError:
                if len(raw) < size:
                    raise
                size *= 4


def cmd_candidates(header, depths):
    net = json.loads(Path(header).read_text()) if header.endswith(".net.json") else read_net_header(header)
    s = float(net.get("aarnn_nmda_voltage_sensitivity", 0.0))
    for d in depths:
        m = {"<default>": retuned_ratio(net.get("aarnn_bio", {}), s, d)}
        for t in net.get("neuron_types", []):
            m[t["name"]] = retuned_ratio(t.get("bio_params", {}), s, d)
        out = Path(header).with_name(f"ratios_{'' if FORM == 'A' else FORM}D{d:g}.json")
        out.write_text(json.dumps(m, indent=1, sort_keys=True) + "\n")
        print(out, json.dumps({k: round(v, 4) for k, v in m.items()}))


def retuned_from_gates(r, gl, gm, ta=5.0, tn=100.0):
    q = (1 - r) * ta + r * gl * tn
    den = gm * tn - ta
    if not den > 0:
        return r
    return min(1.0, max(0.0, (q - ta) / den))


def depth_matching(r_target, s, bio=None):
    """Band depth D (0..60 mV, 0.5 mV steps) whose closed-form ratio is
    closest to r_target for a regular-spiking cell at sensitivity s."""
    best = None
    for i in range(121):
        dd = i * 0.5
        err = abs(retuned_ratio(bio or {}, s, dd) - r_target)
        if best is None or err < best[0]:
            best = (err, dd)
    return best[1]


def cmd_fit(run, depths, ratios_path=None):
    d = json.loads(Path(run).read_text())
    ratios = json.loads(Path(ratios_path).read_text()) if ratios_path else {}
    for p in d["patterns"]:
        op = p["nmda_operating_point"]
        s = op["sensitivity"]
        print(f"pattern {p['pattern']} gate {op['run_gate']} s={s} layers {p['hidden_rate_hz']}")
        for row in op["types"]:
            h = row["v_hist"]
            n = sum(h)
            if n == 0:
                continue
            lo = row["v_hist_lo_mv"]
            cum, q = 0, {}
            for i, c in enumerate(h):
                cum += c
                for qq in (0.05, 0.25, 0.5, 0.75, 0.95):
                    if qq not in q and cum >= qq * n:
                        q[qq] = lo + i + 0.5
            gl, gm = row["g_legacy_time_mean"], row["g_mg_time_mean"]
            rep = row["replay_legacy_over_mg"]
            r = ratios.get(row["type"], ratios.get("<default>", 0.25))
            # Mg-equivalent ratio with the measured time-mean gate factors in
            # place of the band means, and the band depth D that gives it.
            r_emp = retuned_from_gates(r, gl, gm)
            d_emp = depth_matching(r_emp, s)
            print(f"  {row['population']:4s} {row['type'][:22]:22s} cells {row['cells']:7.1f} rate {row['rate_hz']:6.2f} "
                  f"V q05/25/50/75/95 {q[0.05]:6.1f} {q[0.25]:6.1f} {q[0.5]:6.1f} {q[0.75]:6.1f} {q[0.95]:6.1f} "
                  f"time gL/gM {gl:.3f}/{gm:.3f}={gl / gm if gm else float('nan'):.3f} replay {rep:.3f} "
                  f"r_emp {r_emp:.4f} D_emp {d_emp}")


if __name__ == "__main__":
    for a in list(sys.argv):
        if a.startswith("--form="):
            FORM = a.split("=", 1)[1]
            sys.argv.remove(a)
    cmd = sys.argv[1]
    if cmd == "candidates":
        cmd_candidates(sys.argv[2], [float(x) for x in sys.argv[3:]])
    elif cmd == "fit":
        # fit RUN.json [LEGACY_RATIOS.json]: per-type operating point of a
        # legacy run (ratios default to 0.25 when no file is given)
        cmd_fit(sys.argv[2], [], sys.argv[3] if len(sys.argv) > 3 else None)
    elif cmd == "table":
        for s in (0.0, 0.02, 0.025, 0.028, 0.03, 0.04, 0.06, 0.2):
            for dd in (0, 5, 10, 15, 20, 30):
                bio = {}
                gl, gm = mean_gates(bio, s, dd)
                print(f"s={s:5.3f} D={dd:2d} gL={gl:.3f} gM={gm:.3f} r'={retuned_ratio(bio, s, dd):.4f}")
