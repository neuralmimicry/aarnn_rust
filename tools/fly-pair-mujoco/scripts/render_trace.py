# SPDX-FileCopyrightText: masterkiga
# SPDX-License-Identifier: MIT
"""Render a fly_pair_world physics trace to an MP4 (CPU: Mesa llvmpipe through Xvfb GLX).

usage: render_trace.py ARENA.xml physics_trace.jsonl OUT.mp4 [--size 1920x1080] [--max-frames N]
                       [--start N] [--stills DIR] [--fps 50] [--blur-samples 12]
                       [--segments DIR] [--segment-frames 100]
The camera follows the midpoint of the two thoraxes (smoothed) at a fixed bearing and widens
with their separation, so both flies stay in view. Each fly carries a small name tag.

A trace written every frame (fly-pair-physics-v2, --trace-every 1) is sampled at --fps (the
pose at each video frame's time). While a fly beats its wings the trace carries the wing
pose of every physics step, and the wings are drawn as the camera would see them over a
1/fps shutter: --blur-samples translucent copies spread over the frame interval.

--segments makes the render resumable: DIR/seg_00000.mp4, ... hold --segment-frames video
frames each, a segment already there is not rendered again (the camera's smoothing still
follows its frames, so the later ones come out the same), and OUT.mp4 is their join. Every
file is written under a temporary name, synced and renamed: under its own name it is complete.
"""
from collections import deque
import json, math, os, subprocess, sys
import numpy as np
import mujoco
from OpenGL import GL

def arg(name, default=None, conv=str):
    a = sys.argv
    return conv(a[a.index(name) + 1]) if name in a else default

xml, trace, out = sys.argv[1:4]
W, H = (int(v) for v in arg("--size", "1920x1080").split("x"))
max_frames = arg("--max-frames", None, int)
start = arg("--start", 0, int)
stills = arg("--stills", None)
azimuth = arg("--azimuth", 100.0, float)
video_fps = arg("--fps", 50.0, float)
blur_n = arg("--blur-samples", 12, int)
elevation = arg("--elevation", -45.0, float)
seg_dir = arg("--segments", None)
seg_frames = arg("--segment-frames", 100, int)


def publish(tmp, path):
    """Give the finished file its name; after a crash it is there complete, or not at all."""
    with open(tmp, "rb") as f:
        os.fsync(f.fileno())
    os.replace(tmp, path)
    folder = os.open(os.path.dirname(os.path.abspath(path)), os.O_RDONLY)
    os.fsync(folder)
    os.close(folder)


def temporary(path):
    return os.path.join(os.path.dirname(os.path.abspath(path)), ".tmp_" + os.path.basename(path))


class Encoder:
    """One MP4 from raw frames."""

    def __init__(self, path):
        self.path, self.tmp = path, temporary(path)
        self.ff = subprocess.Popen(
            ["ffmpeg", "-loglevel", "error", "-y", "-f", "rawvideo", "-pix_fmt", "rgb24",
             "-s", f"{W}x{H}", "-r", f"{fps:g}", "-i", "-", "-c:v", "libx264", "-preset", "slow",
             "-crf", "18", "-pix_fmt", "yuv420p", self.tmp], stdin=subprocess.PIPE)

    def close(self):
        self.ff.stdin.close()
        if self.ff.wait() != 0:
            sys.exit(f"ffmpeg failed on {self.path}")
        publish(self.tmp, self.path)


def segment(i):
    return os.path.join(seg_dir, f"seg_{i:05d}.mp4")


if seg_dir:
    os.makedirs(seg_dir, exist_ok=True)

m = mujoco.MjModel.from_xml_path(xml)
d = mujoco.MjData(m)
r = mujoco.Renderer(m, H, W, font_scale=mujoco.mjtFontScale.mjFONTSCALE_250)
print("GL_RENDERER", GL.glGetString(GL.GL_RENDERER).decode(), flush=True)
opt = mujoco.MjvOption()
opt.geomgroup[:] = [1, 1, 1, 0, 0, 0]
opt.sitegroup[:] = [0] * 6
cam = mujoco.MjvCamera()
cam.type = mujoco.mjtCamera.mjCAMERA_FREE
cam.azimuth, cam.elevation = azimuth, elevation
tf = mujoco.mj_name2id(m, mujoco.mjtObj.mjOBJ_BODY, "f_thorax")
tm = mujoco.mj_name2id(m, mujoco.mjtObj.mjOBJ_BODY, "m_thorax")
chamber = mujoco.mj_name2id(m, mujoco.mjtObj.mjOBJ_BODY, "chamber")
cc = m.body_pos[chamber][:2].copy() if chamber >= 0 else np.zeros(2)

lines = open(trace)
header = json.loads(next(lines))
assert header["nq"] == m.nq, (header["nq"], m.nq)
trace_fps = 1000.0 / (header["frame_ms"] * header["trace_every_frames"])
every = max(1, int(round(trace_fps / video_fps)))
fps = trace_fps / every
wing_index = header.get("wing_qpos_index")
def body_name(g):
    return mujoco.mj_id2name(m, mujoco.mjtObj.mjOBJ_BODY, m.geom_bodyid[g]) or ""


wing_geoms = [g for g in range(m.ngeom) if body_name(g).endswith("w_blade")]
wing_fly = {g: 0 if body_name(g).startswith("f_") else 1 for g in wing_geoms}  # mesh geoms are unnamed
# wings in a group of their own, drawn separately (sharp at rest, integrated in flight)
for g in wing_geoms:
    m.geom_group[g] = 5
# The sucrose film is a thin clear liquid; MuJoCo draws any translucent geom as a grey
# disc whatever its alpha, so the render leaves it out. Only the render: the flies still
# taste it on contact and their eyes still see it as a faint film.
for name in ("sugar_drop",):
    g = mujoco.mj_name2id(m, mujoco.mjtObj.mjOBJ_GEOM, name)
    if g >= 0:
        m.geom_group[g] = 3
wing_opt = mujoco.MjvOption()
wing_opt.geomgroup[:] = [0, 0, 0, 0, 0, 1]
wing_opt.sitegroup[:] = [0] * 6
pert = mujoco.MjvPerturb()
shutter = deque(maxlen=every)
blurred_frames = 0
encoder = None
look = None
dist = None
k = 0
for line in lines:
    row = json.loads(line)
    shutter.append(row.get("wing_qpos") or [[], []])
    if row["frame"] < start or (row["frame"] // header["trace_every_frames"]) % every:
        continue
    d.qpos[:] = row["qpos"]
    finished = seg_dir and os.path.exists(segment(k // seg_frames))
    if finished:
        mujoco.mj_kinematics(m, d)
    else:
        mujoco.mj_forward(m, d)
    pf, pm = d.xpos[tf].copy(), d.xpos[tm].copy()
    mid = 0.5 * (pf + pm)
    sep = float(np.linalg.norm(pf[:2] - pm[:2]))
    # keep the target inside the chamber floor area
    v = mid[:2] - cc
    if np.linalg.norm(v) > 0.03:
        mid[:2] = cc + v / np.linalg.norm(v) * 0.03
    target = np.array([mid[0], mid[1], min(max(mid[2], 0.003), 0.02)])
    want = min(max(0.085 + 1.1 * sep, 0.095), 0.16)
    # bearing: the default, turning to look from the chamber's centre side when the pair is
    # near the wall, so the clear wall is not between the camera and the flies
    rr = float(np.linalg.norm(mid[:2] - cc))
    w = min(max((rr - 0.012) / 0.02, 0.0), 1.0)
    d0 = np.array([math.cos(math.radians(azimuth)), math.sin(math.radians(azimuth))])
    d1 = (mid[:2] - cc) / rr if rr > 1e-9 else d0
    want_dir = (1 - w) * d0 + w * d1
    want_dir /= max(np.linalg.norm(want_dir), 1e-9)
    a = 1.0 - math.exp(-(1.0 / fps) / 0.6)  # 0.6 s smoothing
    b = 1.0 - math.exp(-(1.0 / fps) / 2.0)  # slow bearing changes
    look = target if look is None else look + a * (target - look)
    dist = want if dist is None else dist + a * (want - dist)
    bear = want_dir if k == 0 else bear + b * (want_dir - bear)
    if finished:
        k += 1
        if max_frames and k >= max_frames:
            break
        continue
    if encoder is None:
        encoder = Encoder(segment(k // seg_frames) if seg_dir else out)
    cam.lookat[:] = look
    cam.distance = dist
    cam.azimuth = math.degrees(math.atan2(bear[1], bear[0]))
    r.update_scene(d, camera=cam, scene_option=opt)
    scn = r.scene
    # wings: per fly, the frame's pose, or over the shutter while the wings beat
    samples = [[], []]
    if wing_index:
        for wq in shutter:
            for f in range(2):
                v = wq[f]
                samples[f].extend(v[i:i + 6] for i in range(0, len(v) - 5, 6))
    base_q = d.qpos.copy()
    sharp = [f for f in range(2) if not samples[f]]
    if sharp:
        mujoco.mjv_addGeoms(m, d, wing_opt, pert, mujoco.mjtCatBit.mjCAT_DYNAMIC, scn)
        # keep only the sharp flies' wings from that pass
        for i in range(scn.ngeom):
            gi = scn.geoms[i]
            if gi.objtype == mujoco.mjtObj.mjOBJ_GEOM and gi.objid in wing_fly:
                if wing_fly[gi.objid] not in sharp:
                    gi.rgba[3] = 0.0
    if any(samples):
        blurred_frames += 1
        n = blur_n
        alpha = 1.0 - (1.0 - 0.75) ** (1.0 / n)
        for j in range(n):
            q = base_q.copy()
            for f in range(2):
                if samples[f]:
                    s6 = samples[f][int(j * len(samples[f]) / n)]
                    for idx, val in zip(wing_index[f], s6):
                        q[idx] = val
            d.qpos[:] = q
            mujoco.mj_kinematics(m, d)
            first = scn.ngeom
            mujoco.mjv_addGeoms(m, d, wing_opt, pert, mujoco.mjtCatBit.mjCAT_DYNAMIC, scn)
            for i in range(first, scn.ngeom):
                gi = scn.geoms[i]
                fly = wing_fly.get(gi.objid, 0)
                gi.rgba[3] = alpha if samples[fly] else 0.0
        d.qpos[:] = base_q
        mujoco.mj_kinematics(m, d)
    # name tags: a label beside each fly, on its own side of the pair as seen by the camera,
    # with a leader line down to its thorax (a fly lying under the other keeps its own tag).
    # The thorax body's origin is its front (the neck), so the line ends at the thorax's
    # centre of mass, on the fly's body.
    pf, pm = d.xipos[tf].copy(), d.xipos[tm].copy()
    gc = r.scene.camera[0]
    fwd, upv = np.array(gc.forward), np.array(gc.up)
    right = np.cross(fwd, upv)
    right /= max(np.linalg.norm(right), 1e-9)
    side_f = float(np.dot(pf - pm, right))
    for p, text, s in ((pf, "female", -1.0 if side_f <= 0 else 1.0),
                       (pm, "male", 1.0 if side_f <= 0 else -1.0)):
        # labels are drawn from their anchor to the right: push left-hand tags further out
        tag = p + right * s * (0.020 if s < 0 else 0.010) + np.array([0, 0, 0.010])
        scn = r.scene
        if scn.ngeom + 2 <= scn.maxgeom:
            g = scn.geoms[scn.ngeom]
            mujoco.mjv_initGeom(g, mujoco.mjtGeom.mjGEOM_SPHERE, np.array([1e-4, 0, 0]),
                                tag, np.eye(3).flatten(), np.array([1, 1, 1, 0], np.float32))
            g.label = text
            scn.ngeom += 1
            g = scn.geoms[scn.ngeom]
            mujoco.mjv_initGeom(g, mujoco.mjtGeom.mjGEOM_LINE, np.zeros(3), np.zeros(3),
                                np.eye(3).flatten(), np.array([1, 1, 1, 0.8], np.float32))
            mujoco.mjv_connector(g, mujoco.mjtGeom.mjGEOM_LINE, 2.0, tag, p)
            scn.ngeom += 1
    img = r.render()
    encoder.ff.stdin.write(np.ascontiguousarray(img).tobytes())
    if stills and k % 250 == 0:
        os.makedirs(stills, exist_ok=True)
        import zlib, struct
        h, w, _ = img.shape
        raw = b"".join(b"\x00" + img[y].tobytes() for y in range(h))
        def chunk(tag, data):
            c = struct.pack(">I", len(data)) + tag + data
            return c + struct.pack(">I", zlib.crc32(tag + data) & 0xFFFFFFFF)
        png = b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", struct.pack(">IIBBBBB", w, h, 8, 2, 0, 0, 0))
        png += chunk(b"IDAT", zlib.compress(raw, 6)) + chunk(b"IEND", b"")
        still = os.path.join(stills, f"robot_{row['time_s']:07.3f}s.png")
        with open(temporary(still), "wb") as f:
            f.write(png)
        publish(temporary(still), still)
    k += 1
    if seg_dir and k % seg_frames == 0:
        encoder.close()
        encoder = None
    if k % 250 == 0:
        print(f"rendered {k} frames (t {row['time_s']:.2f} s)", flush=True)
    if max_frames and k >= max_frames:
        break
if encoder is not None:
    encoder.close()
if seg_dir:
    parts = os.path.join(seg_dir, "list.txt")
    with open(parts, "w") as f:
        for i in range((k + seg_frames - 1) // seg_frames):
            f.write(f"file '{os.path.abspath(segment(i))}'\n")
    subprocess.run(["ffmpeg", "-loglevel", "error", "-y", "-f", "concat", "-safe", "0", "-i", parts,
                    "-c", "copy", "-movflags", "+faststart", temporary(out)], check=True)
    publish(temporary(out), out)
print(f"done: {k} frames at {fps:g} fps ({blurred_frames} with integrated wingbeat) -> {out}", flush=True)
