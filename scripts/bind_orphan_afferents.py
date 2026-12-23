#!/usr/bin/env python3
# SPDX-FileCopyrightText: masterkiga
# SPDX-License-Identifier: MIT
# bind_orphan_afferents.py META.feather EDGES.feather CONTRACT.csv SENSORY_INPUTS.csv OUT_DIR
# Read only on the data; writes OUT_DIR/afferent_bindings_banc.csv and binding_report_banc.json.
#
# BANC leg-nerve SNta (tactile) afferents that the import left on type channels (no contract
# channel: their sub-class is a leg "orphan" class or missing) are bound to a contract channel
# pool BY DATA:
#   - leg and side from the annotated nerve of entry;
#   - modality from the annotated cell_function (tactile -> the leg's bristle pool;
#     proprioception, which conflicts with the SNta name, -> one of the leg's proprioceptive
#     pools only if the connectivity says which);
#   - validated by output connectivity: each cell's vector of synapse counts onto its
#     postsynaptic partners (L2-normalised), cosine to each pool's centroid (the sum of its
#     bound members' vectors). Leave-one-out over the already bound leg-nerve afferents gives
#     the accuracy of the pool the centroid picks, by leg/side and by modality, and sets one
#     confidence floor per kind of pick (bristle pools; proprioceptive pools): the lowest
#     cosine bin (0.05 wide, >= 20 LOO picks) from which the picks in every populated bin are
#     right (the annotated pool) in >= 95 % of cases. A kind that never reaches 95 % binds
#     nothing.
# An orphan is bound only if the centroid pick IS the annotated pool (same leg, side and
# modality) at or above the threshold; every other orphan stays unbound and is recorded.
# Within a pool the import deals afferents round-robin to its channels (cx/fe/ti/ta for the
# bristles), so the segment has no data basis; the segment-level LOO below measures that.
import csv
import json
import os
import sys
from collections import Counter, defaultdict

import numpy as np
import pyarrow as pa
import pyarrow.compute as pc
import pyarrow.feather as pf
import pyarrow.ipc as ipc

LEG_NERVE = {
    "left_prothoracic_leg_nerve": "lf", "left_mesothoracic_leg_nerve": "lm",
    "left_metathoracic_leg_nerve": "lh", "right_prothoracic_leg_nerve": "rf",
    "right_mesothoracic_leg_nerve": "rm", "right_metathoracic_leg_nerve": "rh",
}
PROPRIO = ("cs_", "hp_", "co_", "feco_")
TARGET_ACC = 0.95


def main():
    meta_p, edges_p, contract_p, sens_p, out = sys.argv[1:6]
    os.makedirs(out, exist_ok=True)
    csv.field_size_limit(1 << 30)
    meta = pf.read_table(meta_p, columns=["banc_888_id", "side", "nerve", "super_class", "cell_class",
                                          "cell_sub_class", "cell_type", "cell_function"]).to_pylist()
    by_id = {r["banc_888_id"]: r for r in meta}
    # contract pools: groups with the same BANC selector share one pool
    pool_of_group = {}
    with open(contract_p, newline="") as f:
        for r in csv.DictReader(f):
            key = (r["banc_field"], r["banc_value"], r["banc_filter"])
            pool_of_group[r["group"]] = key
    pools = defaultdict(list)
    for g, k in pool_of_group.items():
        pools[k].append(g)
    pool_name = {k: "|".join(sorted(gs)) for k, gs in pools.items()}
    # afferents per channel from the import
    member_pool, member_group = {}, {}
    orphans = []
    with open(sens_p, newline="") as f:
        for r in csv.DictReader(f):
            ids = (r["afferent_ids"] or "").split()
            if r["group"] and r["group"] in pool_of_group:
                for i in ids:
                    member_pool[i] = pool_name[pool_of_group[r["group"]]]
                    member_group[i] = r["group"]
            elif r["label"].startswith("dros_s_type_"):
                orphans.extend(ids)
    orphans = sorted(set(orphans))
    leg_of = lambda i: LEG_NERVE.get((by_id.get(i) or {}).get("nerve") or "")
    ref = [i for i in member_pool if leg_of(i)]
    cand = [i for i in orphans if leg_of(i) and ((by_id[i]["cell_type"] or "").startswith("SNta"))]
    other_orphan_snta = Counter((by_id[i]["cell_sub_class"] or "none") for i in orphans
                                if (by_id[i]["cell_type"] or "").startswith("SNta") and not leg_of(i))
    print(f"reference (bound, leg nerve) {len(ref)}; candidates (orphan SNta, leg nerve) {len(cand)}",
          flush=True)
    cells = sorted(set(ref) | set(cand))
    # output vectors
    src = pa.memory_map(edges_p)
    rd = ipc.open_file(src)
    want = pa.array(cells)
    pre_l, post_l, cnt_l = [], [], []
    for b in range(rd.num_record_batches):
        t = rd.get_batch(b)
        m = pc.is_in(t.column(0), value_set=want)
        if pc.any(m).as_py():
            t = t.filter(m)
            pre_l.extend(t.column(0).to_pylist())
            post_l.extend(t.column(1).to_pylist())
            cnt_l.extend(t.column(2).to_pylist())
    posts = {p: k for k, p in enumerate(sorted(set(post_l)))}
    row = {c: k for k, c in enumerate(cells)}
    acc_v = defaultdict(lambda: defaultdict(float))
    for a, b, c in zip(pre_l, post_l, cnt_l):
        acc_v[row[a]][posts[b]] += c
    del pre_l, post_l, cnt_l
    # sparse unit vectors: (indices, values) per cell
    SV = []
    norm = np.zeros(len(cells))
    for k in range(len(cells)):
        d = acc_v.get(k, {})
        idx = np.fromiter(d.keys(), dtype=np.int64, count=len(d))
        val = np.fromiter(d.values(), dtype=np.float64, count=len(d))
        norm[k] = float(np.sqrt((val * val).sum())) if len(val) else 0.0
        SV.append((idx, val / norm[k] if norm[k] > 0 else val))
    del acc_v
    NP = len(posts)
    print(f"{len(SV)} cells onto {NP} partners; {int((norm == 0).sum())} cells without output",
          flush=True)

    def add(dense_row, k, sign=1.0):
        idx, val = SV[k]
        np.add.at(dense_row, idx, sign * val)
    # pool centroids
    plist = sorted(set(member_pool[i] for i in ref))
    pidx = {p: k for k, p in enumerate(plist)}
    C = np.zeros((len(plist), NP), dtype=np.float64)
    for i in ref:
        add(C[pidx[member_pool[i]]], row[i])
    cnorm = np.linalg.norm(C, axis=1)

    def cos_all(k, cent, cn):
        idx, val = SV[k]
        n = cn.copy()
        n[n == 0] = 1.0
        return (cent[:, idx] @ val) / n

    # leave-one-out over the reference cells
    loo = []
    for i in ref:
        if norm[row[i]] == 0:
            continue
        p = pidx[member_pool[i]]
        k = row[i]
        idx, val = SV[k]
        # the pool's centroid without this cell: |c - v|^2 = |c|^2 - 2 c.v + 1
        cv = float(C[p, idx] @ val)
        cn = cnorm.copy()
        cn[p] = np.sqrt(max(0.0, cnorm[p] ** 2 - 2.0 * cv + 1.0))
        s = (C[:, idx] @ val)
        s[p] = cv - 1.0
        s = s / np.where(cn == 0, 1.0, cn)
        o = np.argsort(-s)
        loo.append((float(s[o[0]]), plist[o[0]], member_pool[i], float(s[o[1]]) if len(o) > 1 else 0.0))

    def leg(pname):
        g = pname.split("|")[0]
        parts = g.split("_")
        return next((x for x in parts if x in LEG_NERVE.values()), "?")

    def modality(pname):
        g = pname.split("|")[0]
        return g.split("_")[0]

    n = len(loo)
    acc_pool = sum(a == b for _, a, b, _ in loo) / max(1, n)
    acc_leg = sum(leg(a) == leg(b) for _, a, b, _ in loo) / max(1, n)
    acc_mod = sum(modality(a) == modality(b) for _, a, b, _ in loo) / max(1, n)
    curve = []
    for t in [x / 100 for x in range(0, 100, 2)]:
        sel = [(a == b) for s, a, b, _ in loo if s >= t]
        if sel:
            curve.append({"cos_min": t, "n": len(sel), "coverage": round(len(sel) / n, 3),
                          "accuracy": round(sum(sel) / len(sel), 4)})

    def precision_threshold(is_kind, width=0.05, min_n=20):
        # The confidence floor for centroid picks of one kind (bristle pools, or proprioceptive
        # pools): the lowest cosine t such that, in every LOO bin [u, u + width) from t up that
        # holds at least min_n picks, the picks are right in >= TARGET_ACC of cases, and the
        # bin at t itself holds min_n picks (so the floor rests on evidence, not on a few cases).
        rows_k = [(s, a == b) for s, a, b, _ in loo if is_kind(a)]
        true_k = sum(1 for _, a, b, _ in loo if is_kind(b))
        cur, bins = [], []
        for k in range(int(1 / width)):
            u = k * width
            sel = [ok for s, ok in rows_k if u <= s < u + width]
            above = [ok for s, ok in rows_k if s >= u]
            prec = sum(sel) / len(sel) if sel else None
            bins.append((u, len(sel), prec))
            cur.append({"cos_bin": round(u, 3), "picks_in_bin": len(sel),
                        "precision_in_bin": None if prec is None else round(prec, 4),
                        "picks_at_or_above": len(above),
                        "recall_at_or_above": round(sum(above) / max(1, true_k), 4)})
        chosen = None
        for j, (u, n_b, prec) in enumerate(bins):
            if n_b < min_n or prec < TARGET_ACC:
                continue
            if all(p is None or nb < min_n or p >= TARGET_ACC for _, nb, p in bins[j:]):
                chosen = round(u, 3)
                break
        return chosen, cur

    thr_brs, curve_brs = precision_threshold(lambda p: p.startswith("brs_"))
    thr_pro, curve_pro = precision_threshold(lambda p: p.startswith(PROPRIO))
    thr = thr_brs
    per_leg = {}
    for lg in sorted(set(LEG_NERVE.values())):
        mine = [(s, a, b) for s, a, b, _ in loo if leg(b) == lg]
        picks = [(a == b) for s, a, b, _ in loo
                 if a.startswith(f"brs_{lg}_") and thr_brs is not None and s >= thr_brs]
        per_leg[lg] = {"n": len(mine),
                       "leg_side_accuracy": round(sum(leg(a) == lg for _, a, _ in mine) / max(1, len(mine)), 4),
                       "pool_accuracy": round(sum(a == b for _, a, b in mine) / max(1, len(mine)), 4),
                       "bristle_picks_above_thr": len(picks),
                       "bristle_precision_above_thr": round(sum(picks) / max(1, len(picks)), 4)}
    per_mod = {}
    for md in sorted(set(modality(b) for _, _, b, _ in loo)):
        sel = [(a == b) for s, a, b, _ in loo if modality(b) == md]
        per_mod[md] = {"n": len(sel), "accuracy": round(sum(sel) / max(1, len(sel)), 4)}
    print(f"LOO pool accuracy {acc_pool:.3f} (leg/side {acc_leg:.3f}, modality {acc_mod:.3f}) over {n}; "
          f"thresholds bristle {thr_brs} proprioceptive {thr_pro}", flush=True)
    # segment-level LOO inside the bristle pools (the import's round-robin assignment)
    seg = []
    for pname in plist:
        if not pname.startswith("brs_"):
            continue
        mem = [i for i in ref if member_pool[i] == pname and norm[row[i]] > 0]
        groups = sorted(set(member_group[i] for i in mem))
        if len(groups) < 2:
            continue
        G = np.zeros((len(groups), NP))
        gi = {g: k for k, g in enumerate(groups)}
        for i in mem:
            add(G[gi[member_group[i]]], row[i])
        gnorm = np.linalg.norm(G, axis=1)
        ok = 0
        for i in mem:
            k, q = row[i], gi[member_group[i]]
            idx, val = SV[k]
            cv = float(G[q, idx] @ val)
            gn = gnorm.copy()
            gn[q] = np.sqrt(max(0.0, gnorm[q] ** 2 - 2.0 * cv + 1.0))
            sg = G[:, idx] @ val
            sg[q] = cv - 1.0
            sg = sg / np.where(gn == 0, 1.0, gn)
            ok += groups[int(np.argmax(sg))] == member_group[i]
        share = Counter(member_group[i] for i in mem)
        chance = max(share.values()) / len(mem)
        seg.append({"pool": pname, "n": len(mem), "accuracy": round(ok / len(mem), 4),
                    "majority_chance": round(chance, 4)})
    # the candidates
    rows, decided = [], Counter()
    for i in cand:
        r = by_id[i]
        lg = leg_of(i)
        fn = r["cell_function"] or ""
        if norm[row[i]] == 0:
            rows.append([i, "", r["cell_type"], fn, r["nerve"], "", "", "", "unbound: no output synapses"])
            decided["unbound: no output"] += 1
            continue
        s = cos_all(row[i], C, cnorm)
        o = np.argsort(-s)
        best, sc, sc2 = plist[o[0]], float(s[o[0]]), float(s[o[1]])
        if fn == "tactile":
            ok_pool, t_use = best.startswith(f"brs_{lg}_"), thr_brs
        elif fn == "proprioception":
            ok_pool, t_use = leg(best) == lg and best.startswith(PROPRIO), thr_pro
        else:
            ok_pool, t_use = False, None
        if ok_pool and t_use is not None and sc >= t_use:
            group, why, cat = best.split("|")[0], "bound", "bound"
        elif not ok_pool:
            group = ""
            why = f"unbound: centroid pick {best} is not a {fn or 'annotated'} pool of {lg}"
            cat = "unbound: the pick is not the annotated modality/leg"
        else:
            group, why = "", f"unbound: cosine {sc:.3f} below the threshold {t_use}"
            cat = "unbound: below the threshold"
        decided[cat] += 1
        rows.append([i, group, r["cell_type"], fn, r["nerve"], best, f"{sc:.4f}", f"{sc2:.4f}", why])
    with open(os.path.join(out, "afferent_bindings_banc.csv"), "w", newline="") as f:
        w = csv.writer(f)
        w.writerow(["cell_id", "group", "cell_type", "cell_function", "nerve", "centroid_pick",
                    "cosine", "second_cosine", "decision"])
        w.writerows(rows)
    bound = [x for x in rows if x[1]]
    with open(os.path.join(out, "afferent_bindings_banc.import.csv"), "w", newline="") as f:
        w = csv.writer(f)
        w.writerow(["cell_id", "group", "cosine"])
        w.writerows([x[0], x[1], x[6]] for x in bound)
    four = {"SNta20", "SNta21", "SNta29", "SNta37"}
    rep = {
        "reference_cells": len(ref), "loo_cells_with_output": n,
        "loo_accuracy": {"pool": round(acc_pool, 4), "leg_side": round(acc_leg, 4),
                         "modality": round(acc_mod, 4)},
        "loo_per_leg": per_leg, "loo_per_modality": per_mod,
        "threshold_rule": f"lowest cosine bin (width 0.05, >= 20 LOO picks) from which every populated bin's picks of that kind are right in >= {TARGET_ACC} of cases",
        "threshold_bristle": thr_brs, "threshold_proprioceptive": thr_pro,
        "loo_curve_all": curve, "loo_precision_bristle": curve_brs,
        "loo_precision_proprioceptive": curve_pro,
        "segment_loo_in_bristle_pools": seg,
        "candidates": len(cand), "bound": len(bound),
        "bound_by_type": dict(Counter(x[2] for x in bound)),
        "bound_by_group": dict(Counter(x[1] for x in bound)),
        "bound_of_SNta20_21_29_37": sum(1 for x in bound if x[2] in four),
        "candidates_of_SNta20_21_29_37": sum(1 for x in rows if x[2] in four),
        "decisions": dict(decided),
        "orphan_SNta_not_on_a_leg_nerve_by_sub_class": dict(other_orphan_snta),
    }
    with open(os.path.join(out, "binding_report_banc.json"), "w") as f:
        json.dump(rep, f, indent=1)
    print(json.dumps({k: v for k, v in rep.items() if not k.startswith("loo_curve")
                      and not k.startswith("loo_precision")}, indent=1))
    for k in ("loo_precision_bristle", "loo_precision_proprioceptive"):
        print(k, [c for c in rep[k] if c["picks_in_bin"]])


if __name__ == "__main__":
    main()
