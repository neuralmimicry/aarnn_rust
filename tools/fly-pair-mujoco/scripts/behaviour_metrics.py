# SPDX-FileCopyrightText: masterkiga
# SPDX-License-Identifier: MIT
"""Behaviour measures of a fly-pair closed-loop run from its physics_trace.jsonl.

behaviour_metrics.py ARENA.xml RUN_DIR [--from S] [--to S]
Body scale S=8 (model lengths / 8 = real fly lengths).
"""
import json, math, sys
import numpy as np
import mujoco

arena, run = sys.argv[1], sys.argv[2]
t_from = float(sys.argv[sys.argv.index('--from') + 1]) if '--from' in sys.argv else 0.0
t_to = float(sys.argv[sys.argv.index('--to') + 1]) if '--to' in sys.argv else 1e9
S = 8.0
m = mujoco.MjModel.from_xml_path(arena)
free = [m.jnt_qposadr[j] for j in range(m.njnt) if m.jnt_type[j] == mujoco.mjtJoint.mjJNT_FREE]
names = [mujoco.mj_id2name(m, mujoco.mjtObj.mjOBJ_JOINT, j) for j in range(m.njnt) if m.jnt_type[j] == mujoco.mjtJoint.mjJNT_FREE]
order = {'f': None, 'm': None}
for a, n in zip(free, names):
    if n and n.startswith('f_'): order['f'] = a
    if n and n.startswith('m_'): order['m'] = a
rows = []
with open(f'{run}/physics_trace.jsonl') as fh:
    head = json.loads(fh.readline())
    for line in fh:
        try:
            r = json.loads(line)
        except json.JSONDecodeError:  # a run still writing its last line
            break
        if t_from <= r['time_s'] <= t_to:
            rows.append(r)
t = np.array([r['time_s'] for r in rows])
dt = np.median(np.diff(t)) if len(t) > 1 else 0.002

def pose(r, a):
    q = r['qpos']
    p = np.array(q[a:a + 3]); w, x, y, z = q[a + 3:a + 7]
    R = np.array([[1 - 2 * (y * y + z * z), 2 * (x * y - w * z), 2 * (x * z + w * y)],
                  [2 * (x * y + w * z), 1 - 2 * (x * x + z * z), 2 * (y * z - w * x)],
                  [2 * (x * z - w * y), 2 * (y * z + w * x), 1 - 2 * (x * x + y * y)]])
    return p, R

out = {'run': run, 'span_s': [float(t[0]), float(t[-1])] if len(t) else None, 'samples': len(t), 'sample_dt_s': float(dt)}
P = {}
for k, name in (('f', 'female'), ('m', 'male')):
    a = order[k]
    ps, ups, heads = [], [], []
    for r in rows:
        p, R = pose(r, a)
        ps.append(p); ups.append(R[2, 2]); heads.append(R[:, 0])
    ps = np.array(ps); ups = np.array(ups); heads = np.array(heads)
    P[k] = (ps, heads)
    fi = 0 if k == 'f' else 1
    legs = np.array([r.get('legs', [0, 0])[fi] for r in rows], dtype=int)
    fly = np.array([r.get('flying', [0, 0])[fi] for r in rows], dtype=int)
    bits = np.array([[(v >> b) & 1 for b in range(6)] for v in legs]) if len(legs) else np.zeros((0, 6))
    touchdowns = int(((bits[1:] == 1) & (bits[:-1] == 0)).sum()) if len(bits) > 1 else 0
    span = (t[-1] - t[0]) if len(t) > 1 else 1.0
    step = np.linalg.norm(np.diff(ps[:, :2], axis=0), axis=1)
    # path at 100 ms resolution: contact micro-motion at the 2 ms trace rate inflates the raw path
    k100 = max(1, int(round(0.1 / dt)))
    step100 = np.linalg.norm(np.diff(ps[::k100, :2], axis=0), axis=1)
    out[name] = {
        'thorax_height_real_mm': {'mean': float(ps[:, 2].mean() * 1e3 / S), 'min': float(ps[:, 2].min() * 1e3 / S), 'max': float(ps[:, 2].max() * 1e3 / S)},
        'up_z': {'mean': float(ups.mean()), 'min': float(ups.min()), 'final': float(ups[-1])},
        'upright_fraction(up_z>0.8)': float((ups > 0.8).mean()),
        'legs_in_contact_mean': float(bits.sum(1).mean()) if len(bits) else None,
        'all_six_down_fraction': float((bits.sum(1) == 6).mean()) if len(bits) else None,
        'touchdowns_per_leg_per_s': float(touchdowns / 6.0 / span),
        'path_real_mm': float(step.sum() * 1e3 / S),
        'path_100ms_real_mm': float(step100.sum() * 1e3 / S),
        'net_displacement_real_mm': float(np.linalg.norm(ps[-1, :2] - ps[0, :2]) * 1e3 / S),
        'mean_speed_real_mm_s': float(step.sum() * 1e3 / S / span),
        'takeoffs': int(((fly[1:] == 1) & (fly[:-1] == 0)).sum()) + int(fly[0] == 1 if len(fly) else 0),
        'flying_fraction': float(fly.mean()) if len(fly) else None,
        'airborne_fraction(no leg contact)': float((bits.sum(1) == 0).mean()) if len(bits) else None,
    }
pf, hf = P['f']; pm, hm = P['m']
d = np.linalg.norm(pf[:, :2] - pm[:, :2], axis=1) * 1e3 / S
v = pf[:, :2] - pm[:, :2]
hxy = hm[:, :2]
ang = np.degrees(np.arctan2(hxy[:, 0] * v[:, 1] - hxy[:, 1] * v[:, 0], (hxy * v).sum(1)))
out['pair'] = {
    'distance_real_mm': {'mean': float(d.mean()), 'min': float(d.min()), 'max': float(d.max()), 'start': float(d[0]), 'end': float(d[-1])},
    'male_heading_to_female_deg': {'mean_abs': float(np.abs(ang).mean()), 'start': float(ang[0]), 'end': float(ang[-1]),
                                   'fraction_within_30deg': float((np.abs(ang) < 30).mean())},
}
print(json.dumps(out, indent=1))
