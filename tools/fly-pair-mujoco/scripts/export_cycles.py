# SPDX-FileCopyrightText: masterkiga
# SPDX-License-Identifier: MIT
"""Export a fly_pair_world physics trace for the ray-traced render (render_cycles.py, Blender
Cycles). MuJoCo stays the physics: this writes what it computed, the render only draws it.

usage: export_cycles.py ARENA.xml physics_trace.jsonl OUT_DIR [--fps 50] [--start N]
                        [--max-frames N] [--azimuth 100] [--elevation -45] [--size 1920x1080]
                        [--blur-samples 12]

OUT_DIR/scene.json     geoms (mesh or primitive, material, static or moving), materials,
                       textures, lights, the camera's field of view and the frame list
OUT_DIR/meshes/*.obj   every mesh as MuJoCo uses it (vertices, normals, texture coordinates)
OUT_DIR/textures/*.png every 2D texture as MuJoCo holds it
OUT_DIR/frames.f32     per video frame: camera (position, forward, up, focus distance), then
                       position and quaternion (w x y z) of every moving geom; wing geoms of a
                       fly beating its wings get --blur-samples poses over the 1/fps shutter
                       (the trace's per-physics-step wing pose), else the frame's pose
                       repeated
OUT_DIR/tags.json      per frame the image position of each fly's thorax (name tags are
                       drawn on the finished pictures)

The camera is render_trace.py's: it follows the midpoint of the two thoraxes at a fixed bearing,
widens with their separation and turns to look from the chamber's centre near the wall, so the
ray-traced and the raster views show the same picture. Every file is written under a temporary
name and renamed when complete.
"""
import json, math, os, struct, sys, zlib
import numpy as np
import mujoco


def arg(name, default=None, conv=str):
    a = sys.argv
    return conv(a[a.index(name) + 1]) if name in a else default


xml, trace, out = sys.argv[1:4]
W, H = (int(v) for v in arg("--size", "1920x1080").split("x"))
video_fps = arg("--fps", 50.0, float)
start = arg("--start", 0, int)
max_frames = arg("--max-frames", None, int)
azimuth = arg("--azimuth", 100.0, float)
elevation = arg("--elevation", -45.0, float)
blur_n = arg("--blur-samples", 12, int)


def publish(tmp, path):
    with open(tmp, "rb") as f:
        os.fsync(f.fileno())
    os.replace(tmp, path)
    folder = os.open(os.path.dirname(os.path.abspath(path)), os.O_RDONLY)
    os.fsync(folder)
    os.close(folder)


def tmp_of(path):
    return os.path.join(os.path.dirname(os.path.abspath(path)), ".tmp_" + os.path.basename(path))


def write_text(path, text):
    with open(tmp_of(path), "w") as f:
        f.write(text)
    publish(tmp_of(path), path)


def write_png(path, img):
    h, w, c = img.shape
    raw = b"".join(b"\x00" + img[y].tobytes() for y in range(h))

    def chunk(tag, data):
        s = struct.pack(">I", len(data)) + tag + data
        return s + struct.pack(">I", zlib.crc32(tag + data) & 0xFFFFFFFF)

    colour = {1: 0, 3: 2, 4: 6}[c]
    png = b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", struct.pack(">IIBBBBB", w, h, 8, colour, 0, 0, 0))
    png += chunk(b"IDAT", zlib.compress(raw, 6)) + chunk(b"IEND", b"")
    with open(tmp_of(path), "wb") as f:
        f.write(png)
    publish(tmp_of(path), path)


m = mujoco.MjModel.from_xml_path(xml)
d = mujoco.MjData(m)
os.makedirs(os.path.join(out, "meshes"), exist_ok=True)
os.makedirs(os.path.join(out, "textures"), exist_ok=True)
name = lambda kind, i: mujoco.mj_id2name(m, kind, i) or ""
OBJ = mujoco.mjtObj


def body_name(g):
    return name(OBJ.mjOBJ_BODY, m.geom_bodyid[g])


# what the raster view draws (groups 0-2), the sucrose film included: Cycles can draw a clear
# liquid, MuJoCo's raster could not
visible = [g for g in range(m.ngeom) if m.geom_group[g] <= 2]
world_root = 0
moving = [g for g in visible if m.body_rootid[m.geom_bodyid[g]] != world_root]
static = [g for g in visible if g not in set(moving)]
wing = {g for g in moving if body_name(g).endswith("w_blade")}
fly_of = {g: 0 if body_name(g).startswith("f_") else 1 for g in moving}

# meshes, as MuJoCo holds them (texture v counted from the bottom, as OBJ and Blender do)
meshes = {}
for g in visible:
    if m.geom_type[g] != mujoco.mjtGeom.mjGEOM_MESH:
        continue
    k = int(m.geom_dataid[g])
    if k in meshes:
        continue
    file = f"mesh_{k:03d}.obj"
    meshes[k] = file
    path = os.path.join(out, "meshes", file)
    if os.path.exists(path):
        continue
    va, vn = m.mesh_vertadr[k], m.mesh_vertnum[k]
    fa, fn = m.mesh_faceadr[k], m.mesh_facenum[k]
    na, nn = m.mesh_normaladr[k], m.mesh_normalnum[k]
    ta, tn = m.mesh_texcoordadr[k], m.mesh_texcoordnum[k]
    lines = [f"# {name(OBJ.mjOBJ_MESH, k)} from {os.path.basename(xml)}"]
    lines += [f"v {x:.9g} {y:.9g} {z:.9g}" for x, y, z in m.mesh_vert[va:va + vn]]
    lines += [f"vn {x:.6g} {y:.6g} {z:.6g}" for x, y, z in m.mesh_normal[na:na + nn]]
    if tn > 0 and ta >= 0:
        lines += [f"vt {u:.6g} {1.0 - v:.6g}" for u, v in m.mesh_texcoord[ta:ta + tn]]
    for i in range(fn):
        v = m.mesh_face[fa + i] + 1
        n = m.mesh_facenormal[fa + i] + 1
        if tn > 0 and ta >= 0:
            t = m.mesh_facetexcoord[fa + i] + 1
            lines.append("f " + " ".join(f"{v[j]}/{t[j]}/{n[j]}" for j in range(3)))
        else:
            lines.append("f " + " ".join(f"{v[j]}//{n[j]}" for j in range(3)))
    write_text(path, "\n".join(lines) + "\n")

# materials and their 2D colour textures
textures, materials = {}, {}
for g in visible:
    k = int(m.geom_matid[g])
    if k < 0 or k in materials:
        continue
    t = int(m.mat_texid[k][mujoco.mjtTextureRole.mjTEXROLE_RGB])
    tex = None
    if t >= 0 and m.tex_type[t] == mujoco.mjtTexture.mjTEXTURE_2D:
        tex = f"{name(OBJ.mjOBJ_TEXTURE, t)}.png"
        p = os.path.join(out, "textures", tex)
        if not os.path.exists(p):
            w, h, c = m.tex_width[t], m.tex_height[t], m.tex_nchannel[t]
            write_png(p, m.tex_data[m.tex_adr[t]:m.tex_adr[t] + w * h * c].reshape(h, w, c))
        textures[t] = tex
    materials[k] = {
        "name": name(OBJ.mjOBJ_MATERIAL, k),
        "rgba": [float(x) for x in m.mat_rgba[k]],
        "texture": tex,
        "texrepeat": [float(x) for x in m.mat_texrepeat[k]],
        "texuniform": bool(m.mat_texuniform[k]),
        "specular": float(m.mat_specular[k]),
        "shininess": float(m.mat_shininess[k]),
        "reflectance": float(m.mat_reflectance[k]),
    }

mujoco.mj_forward(m, d)


def geom_entry(g):
    k = int(m.geom_matid[g])
    e = {
        "id": g,
        "name": name(OBJ.mjOBJ_GEOM, g),
        "body": body_name(g),
        "type": int(m.geom_type[g]),
        "size": [float(x) for x in m.geom_size[g]],
        "material": materials[k]["name"] if k >= 0 else None,
        "rgba": [float(x) for x in m.geom_rgba[g]],
    }
    if m.geom_type[g] == mujoco.mjtGeom.mjGEOM_MESH:
        e["mesh"] = meshes[int(m.geom_dataid[g])]
    return e


def pose_of(g):
    q = np.zeros(4)
    mujoco.mju_mat2Quat(q, d.geom_xmat[g])
    return list(d.geom_xpos[g]) + list(q)


scene = {
    "schema": "fly-pair-cycles-v1",
    "source": {"model": os.path.abspath(xml), "trace": os.path.abspath(trace)},
    "size": [W, H],
    "fovy_deg": float(m.vis.global_.fovy),
    "materials": list(materials.values()),
    "static": [dict(geom_entry(g), pose=pose_of(g)) for g in static],
    "moving": [dict(geom_entry(g), fly=fly_of[g], wing=g in wing) for g in moving],
    "blur_samples": blur_n,
    "lights": [{"dir": [float(x) for x in m.light_dir[i]], "diffuse": [float(x) for x in m.light_diffuse[i]],
                "directional": bool(m.light_type[i] == mujoco.mjtLightType.mjLIGHT_DIRECTIONAL)
                if hasattr(m, "light_type") else True,
                "castshadow": bool(m.light_castshadow[i])} for i in range(m.nlight)],
}

# frames: the raster view's camera, and the moving geoms' poses
opt = mujoco.MjvOption()
scn = mujoco.MjvScene(m, maxgeom=4000)
cam = mujoco.MjvCamera()
cam.type = mujoco.mjtCamera.mjCAMERA_FREE
cam.azimuth, cam.elevation = azimuth, elevation
pert = mujoco.MjvPerturb()
tf = mujoco.mj_name2id(m, OBJ.mjOBJ_BODY, "f_thorax")
tm = mujoco.mj_name2id(m, OBJ.mjOBJ_BODY, "m_thorax")
chamber = mujoco.mj_name2id(m, OBJ.mjOBJ_BODY, "chamber")
cc = m.body_pos[chamber][:2].copy() if chamber >= 0 else np.zeros(2)

lines = open(trace)
header = json.loads(next(lines))
assert header["nq"] == m.nq, (header["nq"], m.nq)
trace_fps = 1000.0 / (header["frame_ms"] * header["trace_every_frames"])
every = max(1, int(round(trace_fps / video_fps)))
fps = trace_fps / every
wing_index = header.get("wing_qpos_index")
scene["fps"] = fps
moving_ids = [e["id"] for e in scene["moving"]]
wing_slots = [i for i, g in enumerate(moving_ids) if g in wing]
per_frame = 10 + 7 * len(moving_ids) + 7 * len(wing_slots) * blur_n
scene["frame_floats"] = per_frame
scene["wing_slots"] = wing_slots

frames_path = os.path.join(out, "frames.f32")
fout = open(tmp_of(frames_path), "wb")
tags, times = [], []
shutter = []
look = dist = bear = None
k = 0
for line in lines:
    row = json.loads(line)
    shutter.append(row.get("wing_qpos") or [[], []])
    shutter = shutter[-every:]
    if row["frame"] < start or (row["frame"] // header["trace_every_frames"]) % every:
        continue
    d.qpos[:] = row["qpos"]
    mujoco.mj_kinematics(m, d)
    pf, pm = d.xpos[tf].copy(), d.xpos[tm].copy()
    mid = 0.5 * (pf + pm)
    sep = float(np.linalg.norm(pf[:2] - pm[:2]))
    v = mid[:2] - cc
    if np.linalg.norm(v) > 0.03:
        mid[:2] = cc + v / np.linalg.norm(v) * 0.03
    target = np.array([mid[0], mid[1], min(max(mid[2], 0.003), 0.02)])
    want = min(max(0.085 + 1.1 * sep, 0.095), 0.16)
    rr = float(np.linalg.norm(mid[:2] - cc))
    w = min(max((rr - 0.012) / 0.02, 0.0), 1.0)
    d0 = np.array([math.cos(math.radians(azimuth)), math.sin(math.radians(azimuth))])
    d1 = (mid[:2] - cc) / rr if rr > 1e-9 else d0
    want_dir = (1 - w) * d0 + w * d1
    want_dir /= max(np.linalg.norm(want_dir), 1e-9)
    a = 1.0 - math.exp(-(1.0 / fps) / 0.6)
    b = 1.0 - math.exp(-(1.0 / fps) / 2.0)
    look = target if look is None else look + a * (target - look)
    dist = want if dist is None else dist + a * (want - dist)
    bear = want_dir if bear is None else bear + b * (want_dir - bear)
    cam.lookat[:] = look
    cam.distance = dist
    cam.azimuth = math.degrees(math.atan2(bear[1], bear[0]))
    mujoco.mjv_updateScene(m, d, opt, pert, cam, mujoco.mjtCatBit.mjCAT_ALL, scn)
    c0, c1 = scn.camera[0], scn.camera[1]
    cpos = 0.5 * (np.array(c0.pos) + np.array(c1.pos))
    fwd = np.array(c0.forward)
    up = np.array(c0.up)
    vals = list(cpos) + list(fwd) + list(up) + [float(np.dot(look - cpos, fwd))]
    for g in moving_ids:
        vals += pose_of(g)
    # wing poses over the shutter
    samples = [[], []]
    if wing_index:
        for wq in shutter:
            for f in range(2):
                s = wq[f]
                samples[f].extend(s[i:i + 6] for i in range(0, len(s) - 5, 6))
    base = d.qpos.copy()
    blur = []
    for j in range(blur_n):
        q = base.copy()
        for f in range(2):
            if samples[f]:
                s6 = samples[f][int(j * len(samples[f]) / blur_n)]
                for idx, val in zip(wing_index[f], s6):
                    q[idx] = val
        d.qpos[:] = q
        mujoco.mj_kinematics(m, d)
        blur.append([pose_of(moving_ids[i]) for i in wing_slots])
    d.qpos[:] = base
    mujoco.mj_kinematics(m, d)
    for j in range(blur_n):
        for p in blur[j]:
            vals += p
    assert len(vals) == per_frame
    fout.write(np.asarray(vals, np.float32).tobytes())
    # image positions of the thoraxes (pinhole camera of the same field of view)
    right = np.cross(fwd, up)
    fy = 0.5 * H / math.tan(math.radians(scene["fovy_deg"]) / 2)
    tag = {"frame": k, "time_s": row["time_s"], "beating": [bool(samples[0]), bool(samples[1])]}
    for nm, p in (("female", d.xipos[tf]), ("male", d.xipos[tm])):
        rel = p - cpos
        z = float(np.dot(rel, fwd))
        tag[nm] = [W / 2 + fy * float(np.dot(rel, right)) / z, H / 2 - fy * float(np.dot(rel, up)) / z]
    tags.append(tag)
    k += 1
    if max_frames and k >= max_frames:
        break
fout.close()
publish(tmp_of(frames_path), frames_path)
scene["frames"] = k
write_text(os.path.join(out, "tags.json"), json.dumps(tags))
write_text(os.path.join(out, "scene.json"), json.dumps(scene, indent=1))
print(f"exported {k} frames at {fps:g} fps, {len(moving_ids)} moving and {len(static)} static geoms, "
      f"{len(meshes)} meshes, {len(textures)} textures -> {out}", flush=True)
