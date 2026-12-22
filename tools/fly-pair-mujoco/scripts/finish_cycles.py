# SPDX-FileCopyrightText: masterkiga
# SPDX-License-Identifier: MIT
"""Name tags and the video of path-traced frames (render_cycles.py).

usage: python3 -I finish_cycles.py EXPORT_DIR FRAMES_DIR OUT.mp4 [--segment-frames 100]
                                   [--label TEXT] [--crf 18]

Each fly gets a small tag with a leader line to its thorax (export_cycles.py's image
positions, the camera being the same pinhole), and the corner says how the picture was made.
Tagged frames go to FRAMES_DIR/tagged/, video segments of --segment-frames frames to
FRAMES_DIR/segments/ (a finished one is not encoded again), and OUT.mp4 is their join, with
every file written under a temporary name and renamed when complete. Only frames that exist
are used: the segment that holds a missing frame waits for it.
"""
import json, os, subprocess, sys
from PIL import Image, ImageDraw, ImageFont


def arg(name, default=None, conv=str):
    a = sys.argv
    return conv(a[a.index(name) + 1]) if name in a else default


export, frames_dir, out = sys.argv[1:4]
seg_frames = arg("--segment-frames", 100, int)
label = arg("--label", "path-traced (Blender Cycles) from the MuJoCo physics")
crf = arg("--crf", 18, int)
scene = json.load(open(os.path.join(export, "scene.json")))
tags = json.load(open(os.path.join(export, "tags.json")))
fps = scene["fps"]
tagged = os.path.join(frames_dir, "tagged")
segs = os.path.join(frames_dir, "segments")
os.makedirs(tagged, exist_ok=True)
os.makedirs(segs, exist_ok=True)
font = ImageFont.truetype("/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf", 26)
small = ImageFont.truetype("/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf", 20)


def publish(tmp, path):
    with open(tmp, "rb") as f:
        os.fsync(f.fileno())
    os.replace(tmp, path)
    fd = os.open(os.path.dirname(os.path.abspath(path)), os.O_RDONLY)
    os.fsync(fd)
    os.close(fd)


def tag_frame(i):
    dst = os.path.join(tagged, f"frame_{i:06d}.png")
    if os.path.exists(dst):
        return True
    src = os.path.join(frames_dir, f"frame_{i:06d}.png")
    if not os.path.exists(src):
        return False
    im = Image.open(src).convert("RGB")
    dr = ImageDraw.Draw(im)
    t = tags[i]
    (fx, fy), (mx, my) = t["female"], t["male"]
    # each tag on its own side of the pair, above it
    for (x, y), text, side in (((fx, fy), "female", -1 if fx <= mx else 1), ((mx, my), "male", 1 if fx <= mx else -1)):
        tx, ty = x + side * 90, y - 110
        w = dr.textlength(text, font=font)
        box = (tx - w / 2 - 8, ty - 18, tx + w / 2 + 8, ty + 18)
        dr.line([(x, y), (tx, ty + 18)], fill=(255, 255, 255), width=2)
        dr.rectangle(box, fill=(0, 0, 0))
        dr.text((tx - w / 2, ty - 15), text, font=font, fill=(255, 255, 255))
    w = dr.textlength(label, font=small)
    dr.rectangle((im.width - w - 28, 12, im.width - 12, 44), fill=(0, 0, 0))
    dr.text((im.width - w - 20, 15), label, font=small, fill=(255, 255, 255))
    tmp = os.path.join(tagged, f".tmp_frame_{i:06d}.png")
    im.save(tmp, format="PNG")
    publish(tmp, dst)
    return True


n = scene["frames"]
parts = []
for s0 in range(0, n, seg_frames):
    k = min(seg_frames, n - s0)
    seg = os.path.join(segs, f"seg_{s0:06d}_{k:04d}.mp4")
    parts.append(seg)
    if os.path.exists(seg):
        continue
    if not all(tag_frame(i) for i in range(s0, s0 + k)):
        print(f"segment {s0}: frames missing, stopping", flush=True)
        sys.exit(3)
    tmp = os.path.join(segs, ".tmp_seg.mp4")
    subprocess.run(["ffmpeg", "-loglevel", "error", "-y", "-framerate", f"{fps:g}", "-start_number", str(s0),
                    "-i", os.path.join(tagged, "frame_%06d.png"), "-frames:v", str(k), "-c:v", "libx264",
                    "-preset", "slow", "-crf", str(crf), "-pix_fmt", "yuv420p", tmp], check=True)
    publish(tmp, seg)
lst = os.path.join(segs, "list.txt")
with open(lst, "w") as f:
    for p in parts:
        f.write(f"file '{os.path.abspath(p)}'\n")
tmp = os.path.join(os.path.dirname(os.path.abspath(out)), ".tmp_" + os.path.basename(out))
subprocess.run(["ffmpeg", "-loglevel", "error", "-y", "-f", "concat", "-safe", "0", "-i", lst, "-c", "copy",
                "-movflags", "+faststart", tmp], check=True)
publish(tmp, out)
print(f"{n} frames -> {out}", flush=True)
