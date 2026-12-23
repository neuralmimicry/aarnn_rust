#!/usr/bin/env python3
# SPDX-FileCopyrightText: masterkiga
# SPDX-License-Identifier: MIT
#
# Licensed under the MIT License. See LICENSE in the project root.
"""Writes vendor/se/fly_leg_muscle_tables.hpp: the leg muscles of the middle and hind legs on
their own leg geometry (local change, vendor/se/LOCAL_CHANGES.md "Middle and hind leg muscles on
their own leg geometry").

  python3 -I gen_leg_muscle_tables.py MSK_XML BODY_SPEC_JSON OUT.hpp [REPORT.json]

MSK_XML is the NeuroMechFly musculoskeletal front-leg model (Ozdil et al. 2026, flygym
src/flygym/assets/model/musculoskeletal/best_combined_arm_damping_stiff_cvt3.xml, Apache-2.0),
read as data. BODY_SPEC_JSON is the female body_spec.json (tools/drosophila-body): its DOF
neutral angles and ranges, and its `muscles` block (the left front leg, which this script
recomputes first and must reproduce, so the forward kinematics are the generator's own:
tools/drosophila-body/src/muscle.rs).

The model has muscles on the left front leg only. Until now the other legs reused the front
leg's moment-arm curves, moved by each leg's neutral offset, so a T3 muscle acted on the hind
leg's DOFs with the front leg's arms. Here each front-leg muscle-tendon unit is mounted on the
middle and hind legs' own chains (the model file's own LM/LH bodies, which carry no joints, with
the NeuroMechFly joint convention of its LF leg: coxa yaw x, pitch y, roll z; CTr pitch y, roll
z at the femur; FTi pitch y at the tibia; neutral angles and ranges from body_spec.json):
  - a site on a leg segment keeps its place in that segment's own frame: the front segment's
    axis is turned onto the leg's own (coxa: ThC to CTr; trochanter and femur: CTr to FTi) and
    the axial coordinate is stretched to the leg's own segment length (tibia sites unchanged);
  - a site on the thorax (an origin) keeps its place relative to its own coxa: it is carried
    about the ThC socket by the rotation from the front coxa's neutral orientation to the leg's
    own (R_leg(neutral) R_lf(neutral)^T) and moved to the leg's own socket;
  - lengthrange and optimal fibre length scale with the tendon path at neutral (L0_leg /
    L0_lf), so the normalised length at the leg's own neutral is the front unit's at its own;
    peak force, the length range in L0 units, vmax and the curve shapes are the front unit's.
The moment arms r = -dL/dq, the samples (13 over each spanned DOF's own range, the others at
neutral) and the action at neutral follow muscle.rs exactly.

Checks (the script exits non-zero if one fails):
  - the left front leg is reproduced from the model file within 1e-9 mm (arms and lengths);
  - function (Azevedo et al. 2024 Nature, PMID 38926570, doi:10.1038/s41586-024-07389-x,
    Fig. 4c classes; Cheong et al. 2026 eLife, PMID 42474298, doi:10.7554/eLife.96084, Fig. 7C:
    the T2/T3 coxal MN sets are the pleural remotor/abductor, sternal posterior rotator,
    sternal anterior rotator and sternal adductor): on the middle and hind legs each of these
    swing muscles protracts and each stance muscle retracts the leg, as torque about the leg's
    fore-aft axis (below). With the front leg's arms reused, the hind sternal anterior rotator
    retracted the leg (the near-zero T3 protraction capacity).

The fore-aft axis of a leg: the axis through the ThC joint about which a rotation moves the
TiTa joint straight forward (+x), at neutral: n = (r x x) / |r x x|, r = TiTa - ThC. The
protraction torque of joint torques (tau_yaw, tau_pitch, tau_roll) is w . tau with w = A^-1 n,
A the ThC hinges' axes at neutral (yaw, then pitch, then roll). kThcForeAftW holds w per leg.
"""
import json
import math
import sys
import xml.etree.ElementTree as ET

import numpy as np

SAMPLES = 13
LEGS = ("lf", "lm", "lh")
DOF_JOINTS = ("thc_yaw", "thc_pitch", "thc_roll", "ctr_pitch", "ctr_roll", "fti")
X, Y, Z = np.array([1.0, 0, 0]), np.array([0, 1.0, 0]), np.array([0, 0, 1.0])
SWING = ("tergopleural_promotor_a", "tergopleural_promotor_b", "pleural_promotor",
         "sternal_anterior_rotator", "sternal_adductor")
STANCE = ("sternal_posterior_rotator", "pleural_remotor_and_abductor")
T23_COXAL = ("pleural_remotor_and_abductor", "sternal_posterior_rotator", "sternal_anterior_rotator",
             "sternal_adductor")


def rot(axis, a):
    axis = np.asarray(axis, float)
    axis = axis / np.linalg.norm(axis)
    k = np.array([[0, -axis[2], axis[1]], [axis[2], 0, -axis[0]], [-axis[1], axis[0], 0]])
    return np.eye(3) + math.sin(a) * k + (1 - math.cos(a)) * k @ k


def align(u, v):
    u = u / np.linalg.norm(u)
    v = v / np.linalg.norm(v)
    w = np.cross(u, v)
    s = np.linalg.norm(w)
    if s < 1e-12:
        return np.eye(3)
    return rot(w / s, math.atan2(s, float(np.dot(u, v))))


def floats(s):
    return np.array([float(v) for v in s.split()])


class Msk:
    def __init__(self, path):
        root = ET.parse(path).getroot()
        self.body_pos = {}
        self.sites = {}
        self.tendons = {}
        self.acts = []

        def walk(el, parent):
            for c in el:
                if c.tag == "body":
                    self.body_pos[c.get("name")] = floats(c.get("pos") or "0 0 0")
                    if c.get("quat") and c.get("name") not in ("Thorax",):
                        q = floats(c.get("quat"))
                        if np.linalg.norm(q - np.array([1, 0, 0, 0])) > 1e-9 and c.get("name", "").startswith("L"):
                            raise SystemExit(f"leg body {c.get('name')} has a rotation: not supported")
                    walk(c, c.get("name"))
                elif c.tag == "site" and c.get("name") and parent:
                    self.sites[c.get("name")] = (parent, floats(c.get("pos")))

        walk(root.find("worldbody"), None)
        for sp in root.iter("spatial"):
            self.tendons[sp.get("name")] = [s.get("site") for s in sp if s.tag == "site"]
        for g in root.iter("general"):
            if g.get("tendon") and g.get("lengthrange"):
                self.acts.append({"name": g.get("name"), "tendon": g.get("tendon")})


def chain(msk, leg):
    """[(segment, pos in parent, [(motor, axis)])] from the thorax: the leg's own bodies"""
    if leg == "lf":
        return [("coxa", msk.body_pos["LFCoxa"], [("lf_thc_yaw", X), ("lf_thc_pitch", Y), ("lf_thc_roll", Z)]),
                ("troch", msk.body_pos["LFTrochanter"], [("lf_ctr_pitch", Y), ("lf_ctr_roll", Z)]),
                ("femur", msk.body_pos["LFFemur"], []),
                ("tibia", msk.body_pos["LFTibia"], [("lf_fti", Y)]),
                ("tarsus", msk.body_pos["LFTarsus1"], [])]
    b = leg.upper()
    return [("coxa", msk.body_pos[b + "Coxa"], [(leg + "_thc_yaw", X), (leg + "_thc_pitch", Y), (leg + "_thc_roll", Z)]),
            ("troch", msk.body_pos[b + "Femur"], [(leg + "_ctr_pitch", Y), (leg + "_ctr_roll", Z)]),
            ("femur", np.zeros(3), []),
            ("tibia", msk.body_pos[b + "Tibia"], [(leg + "_fti", Y)]),
            ("tarsus", msk.body_pos[b + "Tarsus1"], [])]


def fk(ch, q):
    poses = {"thorax": (np.zeros(3), np.eye(3))}
    t, r = np.zeros(3), np.eye(3)
    for name, pos, joints in ch:
        t = t + r @ pos
        for m, ax in joints:
            r = r @ rot(ax, q.get(m, 0.0))
        poses[name] = (t.copy(), r.copy())
    return poses


def seg_vec(ch, a, b):
    names = [c[0] for c in ch]
    v = np.zeros(3)
    for c in ch[names.index(a) + 1: names.index(b) + 1]:
        v = v + c[1]
    return v


BODY_SEG = {"Thorax": "thorax", "LFCoxa": "coxa", "LFTrochanter": "troch", "LFFemur": "femur", "LFTibia": "tibia"}


class Mount:
    def __init__(self, msk, dof, leg):
        self.msk, self.leg = msk, leg
        self.lf, self.ch = chain(msk, "lf"), chain(msk, leg)
        self.q0lf = {m: dof[m]["neutral_rad"] for m in dof if m.startswith("lf_")}
        self.q0 = {m: dof[m]["neutral_rad"] for m in dof if m.startswith(leg + "_")}
        self.rot0 = fk(self.ch, self.q0)["coxa"][1] @ fk(self.lf, self.q0lf)["coxa"][1].T

    def site(self, name):
        body, p = self.msk.sites[name]
        seg = BODY_SEG[body]
        if self.leg == "lf":
            return seg, p
        if seg == "thorax":
            return "thorax", self.ch[0][1] + self.rot0 @ (p - self.lf[0][1])
        if seg == "tibia":
            return "tibia", p
        if seg == "coxa":
            d_f, d_x = seg_vec(self.lf, "coxa", "troch"), seg_vec(self.ch, "coxa", "troch")
            q = p
        else:  # trochanter and femur sites, in the CTr (trochanter) frame
            d_f, d_x = seg_vec(self.lf, "troch", "tibia"), seg_vec(self.ch, "troch", "tibia")
            q = p + (self.lf[2][1] if seg == "femur" else 0.0)
            seg = "troch"
        u = d_x / np.linalg.norm(d_x)
        q = align(d_f, d_x) @ q
        return seg, q + float(np.dot(q, u)) * (np.linalg.norm(d_x) / np.linalg.norm(d_f) - 1.0) * u

    def length(self, q, path):
        poses = fk(self.ch, q)
        pts = [poses[s][0] + poses[s][1] @ p for s, p in path]
        return sum(float(np.linalg.norm(pts[i + 1] - pts[i])) for i in range(len(pts) - 1))

    def arm(self, q, motor, path):
        h = 1e-5
        a = dict(q)
        base = a[motor]
        a[motor] = base + h
        lp = self.length(a, path)
        a[motor] = base - h
        lm = self.length(a, path)
        return -(lp - lm) / (2.0 * h)


def interior(poses, prox, joint, dist):
    j = poses[joint][0]
    a = poses[prox][0] - j
    b = poses[dist][0] - j
    c = float(np.dot(a, b) / (np.linalg.norm(a) * np.linalg.norm(b)))
    return math.acos(max(-1.0, min(1.0, c)))


def items_for(msk, dof, leg, lf_items):
    mt = Mount(msk, dof, leg)
    out = []
    for lf in lf_items:
        act = next(a for a in msk.acts if a["name"] == lf["name"])
        path = [mt.site(s) for s in msk.tendons[act["tendon"]]]
        q0 = dict(mt.q0)
        l0 = mt.length(q0, path)
        motors = [leg + "_" + j for j in DOF_JOINTS]
        arms = [(m, mt.arm(q0, m, path)) for m in motors]
        rmax = max(abs(a) for _, a in arms)
        spanned = [(m, a) for m, a in arms if abs(a) > 1e-3 * rmax]
        samples, r_neutral = {}, {}
        for m, a in spanned:
            d = dof[m]
            qs, ls, rs = [], [], []
            for k in range(SAMPLES):
                qk = d["min_rad"] + (d["max_rad"] - d["min_rad"]) * k / (SAMPLES - 1)
                q = dict(q0)
                q[m] = qk
                qs.append(qk)
                ls.append(mt.length(q, path))
                rs.append(mt.arm(q, m, path))
            samples[m] = {"q_rad": qs, "length_mm": ls, "r_mm": rs}
            r_neutral[m] = a
        q1 = dict(q0)
        for m, a in spanned:
            q1[m] += 0.01 * a / max(rmax, 1e-12)
        p0, p1 = fk(mt.ch, q0), fk(mt.ch, q1)
        tip = (p1["troch"][0] - p0["troch"][0]).tolist()
        ctr = interior(p1, "coxa", "troch", "tibia") - interior(p0, "coxa", "troch", "tibia")
        fti = interior(p1, "troch", "tibia", "tarsus") - interior(p0, "troch", "tibia", "tarsus")
        k = l0 / lf["length_neutral_mm"] if leg != "lf" else 1.0
        item = dict(lf)
        item.update({
            "dofs": [m for m, _ in spanned],
            "length_neutral_mm": l0,
            "lengthrange_mm": [lf["lengthrange_mm"][0] * k, lf["lengthrange_mm"][1] * k],
            "optimal_length_mm": lf["optimal_length_mm"] * k,
            "r_neutral_mm": r_neutral,
            "samples": samples,
            "action_at_neutral": {"coxa_tip_delta_mm": tip, "ctr_interior_delta_rad": ctr,
                                  "fti_interior_delta_rad": fti},
            "path_scale": k,
        })
        out.append(item)
    return out


def fore_aft_w(msk, dof, leg):
    ch = chain(msk, leg)
    q0 = {m: dof[m]["neutral_rad"] for m in dof if m.startswith(leg + "_")}
    poses = fk(ch, q0)
    axes, r = [], np.eye(3)
    for m, ax in ch[0][2]:
        axes.append(r @ ax)
        r = r @ rot(ax, q0[m])
    a = np.stack(axes, axis=1)
    rv = poses["tarsus"][0] - poses["coxa"][0]
    n = np.cross(rv, X)
    n /= np.linalg.norm(n)
    if float(np.dot(np.cross(n, rv), X)) < 0:
        n = -n
    return np.linalg.solve(a, n), n, rv


def num(v):
    return repr(float(v))


def arr(vs):
    return "{" + ", ".join(num(v) for v in vs) + "}"


def q(text):
    return json.dumps(text, ensure_ascii=True)


def row(m):
    a = m["action_at_neutral"]
    dofs = []
    for d in m["dofs"]:
        s = m["samples"][d]
        dofs.append(f"{{{q(d)}, {num(m['r_neutral_mm'][d])}, {arr(s['q_rad'])}, {arr(s['length_mm'])}, {arr(s['r_mm'])}}}")
    while len(dofs) < 3:
        dofs.append("{nullptr, 0.0, {}, {}, {}}")
    return (f"    {{{q(m['name'])}, {num(m['peak_force_uN'])}, {arr(m['range'])}, {arr(m['lengthrange_mm'])}, "
            f"{num(m['optimal_length_mm'])}, {num(m['length_neutral_mm'])}, {num(m['lmin'])}, {num(m['lmax'])}, "
            f"{num(m['vmax_L0_per_s'])}, {num(m['fpmax'])}, {num(m['fvmax'])}, {len(m['dofs'])}, "
            f"{{{', '.join(dofs)}}}, {arr(a['coxa_tip_delta_mm'])}, {num(a['ctr_interior_delta_rad'])}, "
            f"{num(a['fti_interior_delta_rad'])}}},")


def main():
    if len(sys.argv) not in (4, 5):
        sys.exit(__doc__)
    msk = Msk(sys.argv[1])
    spec = json.load(open(sys.argv[2]))
    dof = {d["motor"]: d for d in spec["dofs"] if d.get("motor")}
    lf_items = spec["muscles"]["items"]
    fails = []

    # 1. the left front leg, reproduced
    again = items_for(msk, dof, "lf", lf_items)
    worst = 0.0
    for a, b in zip(again, lf_items):
        if a["dofs"] != b["dofs"]:
            fails.append(f"lf {a['name']}: spanned DOFs {a['dofs']} != {b['dofs']}")
        for d in b["dofs"]:
            worst = max(worst, abs(a["r_neutral_mm"][d] - b["r_neutral_mm"][d]))
            for key in ("length_mm", "r_mm"):
                worst = max(worst, max(abs(x - y) for x, y in zip(a["samples"][d][key], b["samples"][d][key])))
    if worst > 1e-9:
        fails.append(f"left front leg not reproduced: worst difference {worst:.3g} mm")
    print(f"left front leg reproduced from the model file: worst difference {worst:.3g} mm")

    legs = {"lm": items_for(msk, dof, "lm", lf_items), "lh": items_for(msk, dof, "lh", lf_items)}
    w = {leg: fore_aft_w(msk, dof, leg) for leg in LEGS}
    report = {"rule": "own leg geometry (see the script's docstring)", "fore_aft": {}, "legs": {}}
    for leg in LEGS:
        wv, n, rv = w[leg]
        report["fore_aft"][leg] = {"w_yaw_pitch_roll": wv.tolist(), "axis_thorax": n.tolist(), "tita_from_thc_mm": rv.tolist()}

    # 2. function on the middle and hind legs (and, reported only, the front leg and the old reuse)
    for leg in LEGS:
        items = lf_items if leg == "lf" else legs[leg]
        wv = w[leg][0]
        rows_ = {}
        for m in items:
            short = m["name"][4:] if m["name"].startswith("LFC_") else None
            if short is None:
                continue
            r = [m["r_neutral_mm"].get(f"{leg}_{j}", 0.0) for j in ("thc_yaw", "thc_pitch", "thc_roll")]
            pro = float(wv @ np.array(r))
            # the old rule on this leg: the front unit's arms on this leg's DOFs
            r_old = [next(x for x in lf_items if x["name"] == m["name"])["r_neutral_mm"].get(f"lf_{j}", 0.0)
                     for j in ("thc_yaw", "thc_pitch", "thc_roll")]
            pro_old = float(wv @ np.array(r_old))
            cls = "swing" if short in SWING else "stance"
            ok = (pro > 0) == (cls == "swing")
            rows_[m["name"]] = {"class": cls, "protraction_arm_mm": pro, "reuse_protraction_arm_mm": pro_old,
                                "r_neutral_mm": dict(zip(("thc_yaw", "thc_pitch", "thc_roll"), r)),
                                "function_ok": ok, "t2_t3_mn_set": short in T23_COXAL,
                                "peak_force_uN": m["peak_force_uN"],
                                "path_scale": m.get("path_scale", 1.0)}
            if leg != "lf" and short in T23_COXAL and not ok:
                fails.append(f"{leg} {m['name']}: {cls} muscle has protraction arm {pro:+.4f} mm")
        report["legs"][leg] = rows_
        for name, r in rows_.items():
            print(f"{leg} {name:40s} {r['class']:6s} fore-aft arm {r['protraction_arm_mm']:+.4f} mm "
                  f"(front arms reused: {r['reuse_protraction_arm_mm']:+.4f}) {'ok' if r['function_ok'] else 'OPPOSITE'}"
                  f"{'' if r['t2_t3_mn_set'] else '  (no T2/T3 MN set)'}")

    with open(sys.argv[3], "w") as o:
        o.write("// SPDX-FileCopyrightText: masterkiga\n// SPDX-License-Identifier: MIT\n//\n"
                "// Licensed under the MIT License. See LICENSE in the project root.\n//\n"
                "// GENERATED by tools/fly-pair-mujoco/scripts/gen_leg_muscle_tables.py from the NeuroMechFly\n"
                "// musculoskeletal front-leg model (Ozdil et al. 2026, flygym best_combined_arm_damping_stiff_cvt3.xml,\n"
                "// Apache-2.0) and body_spec.json. Local change (LOCAL_CHANGES.md \"Middle and hind leg muscles on\n"
                "// their own leg geometry\"). Do not edit.\n#pragma once\n\n"
                "#include \"fly_body_tables.hpp\"\n\nnamespace nm_webots::fly {\n\n"
                "// The front-leg muscle-tendon units mounted on the middle ([0]) and hind ([1]) legs' own chains\n"
                "// (same order and fields as kMuscles; DOF names are the left leg's, lm_* / lh_*).\n"
                "inline const MuscleGeometry kLegMuscles[2][kMuscleCount] = {\n")
        for leg in ("lm", "lh"):
            o.write("  {\n")
            for m in legs[leg]:
                o.write("  " + row(m) + "\n")
            o.write("  },\n")
        o.write("};\n\n"
                "// Protraction torque of a leg's ThC joint torques at neutral: w . (tau_yaw, tau_pitch, tau_roll),\n"
                "// the torque about the axis through the ThC joint that moves the TiTa joint straight forward\n"
                "// (left legs; front, middle, hind).\n"
                "inline constexpr double kThcForeAftW[3][3] = {\n")
        for leg in LEGS:
            o.write(f"    {arr(w[leg][0])},\n")
        o.write("};\n\n}  // namespace nm_webots::fly\n")
    if len(sys.argv) == 5:
        json.dump(report, open(sys.argv[4], "w"), indent=1)
    if fails:
        print("FAILED:\n  " + "\n  ".join(fails))
        sys.exit(1)
    print(f"middle and hind leg muscles -> {sys.argv[3]}")


if __name__ == "__main__":
    main()
