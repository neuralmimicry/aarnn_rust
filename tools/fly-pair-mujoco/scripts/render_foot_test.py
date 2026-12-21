# SPDX-FileCopyrightText: masterkiga
# SPDX-License-Identifier: MIT
"""Clip and stills of the foot physics test (tests/foot_adhesion_tests.cpp, `hold`).

usage: render_foot_test.py ARENA.xml FEET_DIR SEX OUT.mp4 [--slow 4] [--stills DIR]
FEET_DIR holds one <sex>_<pose>_<case>/physics_trace.jsonl per case. Upper row: a fly set
on the wall and under the lid with its feet's adhesion; lower row: the same without it.
Labelled as a physics test: no brain, no behaviour. Needs a GL display as render_trace.py.
"""
import json
import math
import os
import subprocess
import sys

import mujoco
import numpy as np


def arg(name, default, conv=str):
    a = sys.argv
    return conv(a[a.index(name) + 1]) if name in a else default


xml, feet, sex, out = sys.argv[1:5]
slow, stills = arg("--slow", 4.0, float), arg("--stills", None)
W, H = 640, 480
poses = [("wall_head_up", "wall, head up"), ("wall_sideways", "wall, sideways"), ("lid_inverted", "under the lid")]
cases = [("passive", "foot adhesion on"), ("adhesion_off", "adhesion off (control)")]
m = mujoco.MjModel.from_xml_path(xml)
d = mujoco.MjData(m)
r = mujoco.Renderer(m, H, W)
opt = mujoco.MjvOption()
opt.geomgroup[:] = [1, 1, 1, 0, 0, 1]
opt.sitegroup[:] = [0] * 6
thorax = mujoco.mj_name2id(m, mujoco.mjtObj.mjOBJ_BODY, f"{sex[0]}_thorax")
centre = m.body_pos[mujoco.mj_name2id(m, mujoco.mjtObj.mjOBJ_BODY, "chamber")][:2]


def load(pose, case):
    with open(f"{feet}/{sex}_{pose}_{case}/physics_trace.jsonl") as f:
        head = json.loads(next(f))
        rows = [json.loads(line)["qpos"] for line in f]
    return 1000.0 / head["frame_ms"], np.array(rows)


tiles = [[load(p, c) for p, _ in poses] for c, _ in cases]
trace_fps = tiles[0][0][0]
n = int(max(len(q) for row in tiles for _, q in row) / trace_fps * slow * 50)
cams = []
for (pose, _), (_, q) in zip(poses, tiles[0]):
    d.qpos[:] = q[0]
    mujoco.mj_kinematics(m, d)
    at = d.xpos[thorax].copy()
    cam = mujoco.MjvCamera()
    cam.type = mujoco.mjtCamera.mjCAMERA_FREE
    cam.lookat[:] = at - (0, 0, 0.006)
    cam.distance = 0.075
    out_dir = at[:2] - centre
    # the wall seen from inside the chamber, a little from the side; the lid from below
    cam.azimuth = 60.0 if pose == "lid_inverted" else math.degrees(math.atan2(out_dir[1], out_dir[0])) + 40.0
    cam.elevation = 12.0 if pose == "lid_inverted" else -8.0
    cams.append(cam)
font = "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf"
box = "fontcolor=white:box=1:boxcolor=black@0.55:boxborderw=6"
draw = [f"drawtext=fontfile={font}:text='{pl}, {cl}':x={c * W + 12}:y={k * H + 12}:fontsize=20:{box}"
        for k, (_, cl) in enumerate(cases) for c, (_, pl) in enumerate(poses)]
draw.append(f"drawtext=fontfile={font}:text='PHYSICS TEST of the feet ({sex} body, {slow:g}x slowed)"
            f" - no brain, not behaviour':x=(w-tw)/2:y=h-34:fontsize=22:{box}")
tmp = os.path.join(os.path.dirname(os.path.abspath(out)), ".tmp_" + os.path.basename(out))
ff = subprocess.Popen(["ffmpeg", "-loglevel", "error", "-y", "-f", "rawvideo", "-pix_fmt", "rgb24", "-s",
                       f"{W * len(poses)}x{H * len(cases)}", "-r", "50", "-i", "-", "-vf", ",".join(draw), "-c:v",
                       "libx264", "-preset", "slow", "-crf", "18", "-pix_fmt", "yuv420p", tmp], stdin=subprocess.PIPE)
for k in range(n):
    rows = []
    for row in tiles:
        images = []
        for cam, (fps, q) in zip(cams, row):
            d.qpos[:] = q[min(int(k / 50 / slow * fps), len(q) - 1)]
            mujoco.mj_forward(m, d)
            r.update_scene(d, camera=cam, scene_option=opt)
            images.append(r.render().copy())
        rows.append(np.concatenate(images, axis=1))
    ff.stdin.write(np.concatenate(rows, axis=0).tobytes())
ff.stdin.close()
if ff.wait() != 0:
    sys.exit("ffmpeg failed")
os.replace(tmp, out)
if stills:
    os.makedirs(stills, exist_ok=True)
    for t in (0.0, 0.5, 1.0):
        subprocess.run(["ffmpeg", "-loglevel", "error", "-y", "-ss", f"{max(0.0, t * n / 50 - 0.05):.2f}", "-i", out,
                        "-frames:v", "1", f"{stills}/foot_test_{sex}_{int(t * 100):03d}.png"], check=True)
print(f"{n} frames -> {out}")
