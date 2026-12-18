# SPDX-FileCopyrightText: masterkiga
# SPDX-License-Identifier: MIT
"""Load the fly-pair arena, report sizes, check initial overlap, run a passive stand."""
import sys, math, time
import numpy as np
import mujoco

xml = sys.argv[1]
xm, ym, yawm = (float(v) for v in sys.argv[2:5]) if len(sys.argv) > 4 else (-0.0215, 0.002, 0.0)
secs = float(sys.argv[5]) if len(sys.argv) > 5 else 0.5
m = mujoco.MjModel.from_xml_path(xml)
d = mujoco.MjData(m)
print(f"nbody {m.nbody} njnt {m.njnt} nu {m.nu} ngeom {m.ngeom} nmesh {m.nmesh} ntex {m.ntex} nmat {m.nmat} ntext {m.ntext}")
def place(prefix, x, y, yaw):
    j = mujoco.mj_name2id(m, mujoco.mjtObj.mjOBJ_JOINT, prefix + "root")
    a = m.jnt_qposadr[j]
    d.qpos[a] = x; d.qpos[a + 1] = y
    d.qpos[a + 3:a + 7] = [math.cos(yaw / 2), 0, 0, math.sin(yaw / 2)]
place("f_", 0.0, 0.0, 0.0)
place("m_", xm, ym, yawm)
mujoco.mj_forward(m, d)
for pre in ("f_", "m_"):
    b = mujoco.mj_name2id(m, mujoco.mjtObj.mjOBJ_BODY, pre + "thorax")
    sub = [i for i in range(m.nbody) if i == b or any(True for _ in [0]) and _is_desc(i, b)] if False else None
def desc(b):
    out = []
    for i in range(m.nbody):
        p = i
        while p > 0 and p != b:
            p = m.body_parentid[p]
        if p == b:
            out.append(i)
    return out
mass = {}
for pre in ("f_", "m_"):
    b = mujoco.mj_name2id(m, mujoco.mjtObj.mjOBJ_BODY, pre + "thorax")
    bs = set(desc(b))
    mass[pre] = sum(m.body_mass[i] for i in bs)
    # visual extents (mesh geoms, world frame, using vertex data)
    pts = []
    for g in range(m.ngeom):
        if m.geom_bodyid[g] in bs and m.geom_type[g] == mujoco.mjtGeom.mjGEOM_MESH:
            mid = m.geom_dataid[g]
            v = m.mesh_vert[m.mesh_vertadr[mid]:m.mesh_vertadr[mid] + m.mesh_vertnum[mid]]
            R = d.geom_xmat[g].reshape(3, 3)
            pts.append(v @ R.T + d.geom_xpos[g])
    P = np.concatenate(pts)
    print(f"{pre} mass {mass[pre]*1e3:.4f} g(model)  vis x[{P[:,0].min():.4f},{P[:,0].max():.4f}] y[{P[:,1].min():.4f},{P[:,1].max():.4f}] z[{P[:,2].min():.4f},{P[:,2].max():.4f}]  thorax z {d.xpos[b][2]:.5f}")
def fly_contacts():
    n = {"ff": 0, "mm": 0, "fm": 0, "fw": 0, "mw": 0}
    for i in range(d.ncon):
        c = d.contact[i]
        a = m.names[m.name_bodyadr[m.geom_bodyid[c.geom1]]:].split(b"\0", 1)[0].decode()
        b2 = m.names[m.name_bodyadr[m.geom_bodyid[c.geom2]]:].split(b"\0", 1)[0].decode()
        ka = "f" if a.startswith("f_") else "m" if a.startswith("m_") else "w"
        kb = "f" if b2.startswith("f_") else "m" if b2.startswith("m_") else "w"
        k = "".join(sorted(ka + kb))
        k = {"ff": "ff", "mm": "mm", "fm": "fm", "fw": "fw", "mw": "mw"}.get(k, k)
        n[k] = n.get(k, 0) + 1
    return n
print("initial contacts", fly_contacts())
wing = [j for j in range(m.njnt) if m.jnt_limited[j] == 0 and m.jnt_type[j] == mujoco.mjtJoint.mjJNT_HINGE]
wq = [m.jnt_qposadr[j] for j in wing]; wv = [m.jnt_dofadr[j] for j in wing]
print("kinematic (wing) joints", len(wing))
steps = int(secs / m.opt.timestep)
t0 = time.time()
tb = {p: mujoco.mj_name2id(m, mujoco.mjtObj.mjOBJ_BODY, p + "thorax") for p in ("f_", "m_")}
for k in range(steps):
    d.qpos[wq] = 0.0; d.qvel[wv] = 0.0
    mujoco.mj_step(m, d)
    if (k + 1) % (steps // 5) == 0:
        if not np.all(np.isfinite(d.qpos)):
            print("NON-FINITE at", k); break
        s = " ".join(f"{p}z {d.xpos[tb[p]][2]:.5f} up {d.xmat[tb[p]][8]:.3f}" for p in tb)
        print(f"t {d.time:.3f}s {s} contacts {fly_contacts()} ncon {d.ncon}")
dt = time.time() - t0
print(f"{steps} steps in {dt:.1f}s = {dt/steps*1e3:.3f} ms/step ({dt/secs:.1f}x real)")
