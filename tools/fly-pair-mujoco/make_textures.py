# SPDX-FileCopyrightText: masterkiga
# SPDX-License-Identifier: MIT
"""Procedural textures for the fly-pair arena (original work, no external assets).

wood.png     weathered oak tabletop (the surface the flies stand on)
banana.png   peeled banana slice: flesh with the seed ring and a fibrous cut edge
banana_slice.obj  unit cylinder with UVs for the slice
chamber_ring.obj  open thin-walled tube (outer radius 1, inner 0.96, z 0..1) for the chamber wall
usage: python make_textures.py OUT_DIR
"""
import struct
import sys
import zlib

import numpy as np


def write_png(path, rgb):
    h, w, _ = rgb.shape
    raw = b"".join(b"\x00" + rgb[y].astype(np.uint8).tobytes() for y in range(h))

    def chunk(tag, data):
        c = struct.pack(">I", len(data)) + tag + data
        return c + struct.pack(">I", zlib.crc32(tag + data) & 0xFFFFFFFF)

    png = b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", struct.pack(">IIBBBBB", w, h, 8, 2, 0, 0, 0))
    png += chunk(b"IDAT", zlib.compress(raw, 9)) + chunk(b"IEND", b"")
    open(path, "wb").write(png)


def fbm(shape, rng, octaves=6, base=4):
    """Tileable fractal value noise in [0, 1]."""
    h, w = shape
    out = np.zeros(shape)
    amp, total = 1.0, 0.0
    for o in range(octaves):
        n = base * 2**o
        grid = rng.random((n, n))
        ys = np.linspace(0, n, h, endpoint=False)
        xs = np.linspace(0, n, w, endpoint=False)
        y0 = np.floor(ys).astype(int)
        x0 = np.floor(xs).astype(int)
        fy = (ys - y0)[:, None]
        fx = (xs - x0)[None, :]
        fy = fy * fy * (3 - 2 * fy)
        fx = fx * fx * (3 - 2 * fx)
        a = grid[y0 % n][:, x0 % n]
        b = grid[y0 % n][:, (x0 + 1) % n]
        c = grid[(y0 + 1) % n][:, x0 % n]
        d = grid[(y0 + 1) % n][:, (x0 + 1) % n]
        out += amp * ((a * (1 - fx) + b * fx) * (1 - fy) + (c * (1 - fx) + d * fx) * fy)
        total += amp
        amp *= 0.5
    return out / total


def wood(n=2048, seed=3):
    rng = np.random.default_rng(seed)
    y, x = np.mgrid[0:n, 0:n] / n
    warp = fbm((n, n), rng, 5, 3)
    rings = np.sin((y * 38.0 + warp * 6.0) * np.pi) * 0.5 + 0.5
    fine = fbm((n, n), rng, 7, 16)
    streak = fbm((n, n), np.random.default_rng(seed + 1), 4, 2)
    t = 0.55 * rings + 0.3 * fine + 0.15 * streak
    light = np.array([196, 160, 118], float)
    dark = np.array([128, 92, 60], float)
    rgb = dark + (light - dark) * t[..., None]
    # pores: thin dark flecks drawn out along the grain (x), softened by a box blur
    g = np.random.default_rng(seed + 2).random((n // 4, n // 32)) > 0.94
    p = np.repeat(np.repeat(g.astype(float), 4, axis=0), 32, axis=1)
    p = sum(np.roll(p, s, axis=1) for s in range(-24, 24)) / 48
    p = (np.roll(p, 1, axis=0) + p + np.roll(p, -1, axis=0)) / 3
    rgb *= (1.0 - 0.22 * p)[..., None]
    return np.clip(rgb, 0, 255)


def banana(n=1024, seed=5):
    rng = np.random.default_rng(seed)
    y, x = (np.mgrid[0:n, 0:n] + 0.5) / n * 2 - 1
    r = np.hypot(x, y)
    th = np.arctan2(y, x)
    flesh = np.array([244, 230, 182], float)
    core = np.array([226, 205, 150], float)
    seed_c = np.array([92, 70, 50], float)
    noise = fbm((n, n), rng, 6, 6)
    t = np.clip(1.0 - r / 0.32, 0, 1)
    rgb = flesh * (1 - t[..., None] * 0.6) + core * (t[..., None] * 0.6)
    # three-lobed seed ring of the core
    lobe = 0.2 + 0.035 * np.cos(3 * th)
    ring = np.exp(-((r - lobe) / 0.03) ** 2) * (np.cos(th * 11) * 0.5 + 0.5) ** 4
    rgb = rgb * (1 - ring[..., None] * 0.85) + seed_c * (ring[..., None] * 0.85)
    rgb *= (0.93 + 0.12 * noise)[..., None]
    # peeled slice: the cut edge is a slightly darker, fibrous flesh band (no peel)
    edge = np.array([222, 204, 150], float)
    rim = np.clip((r - 0.86) / 0.1, 0, 1)
    fib = 0.96 + 0.08 * (np.cos(th * 140 + noise * 9) * 0.5 + 0.5)
    rgb = rgb * (1 - rim[..., None]) + (edge * fib[..., None]) * rim[..., None]
    rgb[r > 1.0] = edge
    return np.clip(rgb, 0, 255)


def slice_obj(path, n=96):
    """Unit cylinder (radius 1, z 0..1): caps map the banana texture; the wall maps the
    fibrous edge band of the flesh."""
    v, vt, f = [], [], []
    for z in (0.0, 1.0):
        v.append((0.0, 0.0, z))
        vt.append((0.5, 0.5))
        for i in range(n):
            a = 2 * np.pi * i / n
            v.append((np.cos(a), np.sin(a), z))
            vt.append((0.5 + 0.5 * np.cos(a), 0.5 + 0.5 * np.sin(a)))
    top, bot = n + 1, 0
    for i in range(n):
        j = (i + 1) % n
        f.append((top, top + 1 + i, top + 1 + j))
        f.append((bot, bot + 1 + j, bot + 1 + i))
    # wall: its own vertices on the edge band (r 0.90-0.96 in texture space)
    base = len(v)
    for i in range(n + 1):
        a = 2 * np.pi * i / n
        for z in (0.0, 1.0):
            v.append((np.cos(a), np.sin(a), z))
            r = 0.90 if z > 0.5 else 0.96
            vt.append((0.5 + 0.5 * r * np.cos(a), 0.5 + 0.5 * r * np.sin(a)))
    for i in range(n):
        a0, a1 = base + 2 * i, base + 2 * (i + 1)
        f.append((a0, a1, a1 + 1))
        f.append((a0, a1 + 1, a0 + 1))
    with open(path, "w") as fh:
        fh.write("# banana slice (unit cylinder), procedural, MIT\n")
        for p in v:
            fh.write("v %.6f %.6f %.6f\n" % p)
        for t in vt:
            fh.write("vt %.6f %.6f\n" % t)
        for a, b, c in f:
            fh.write(f"f {a+1}/{a+1} {b+1}/{b+1} {c+1}/{c+1}\n")


def ring_obj(path, inner=0.96, n=160):
    """Open tube: outer and inner walls plus the top and bottom rims (no UVs)."""
    v, f = [], []
    for r in (1.0, inner):
        for z in (0.0, 1.0):
            for i in range(n):
                a = 2 * np.pi * i / n
                v.append((r * np.cos(a), r * np.sin(a), z))
    o0, o1, i0, i1 = 0, n, 2 * n, 3 * n  # outer bottom/top, inner bottom/top
    for i in range(n):
        j = (i + 1) % n
        f += [(o0 + i, o0 + j, o1 + j), (o0 + i, o1 + j, o1 + i)]  # outer, facing out
        f += [(i0 + i, i1 + j, i0 + j), (i0 + i, i1 + i, i1 + j)]  # inner, facing in
        f += [(o1 + i, o1 + j, i1 + j), (o1 + i, i1 + j, i1 + i)]  # top rim
        f += [(o0 + i, i0 + j, o0 + j), (o0 + i, i0 + i, i0 + j)]  # bottom rim
    with open(path, "w") as fh:
        fh.write("# courtship chamber wall (open tube), procedural, MIT\n")
        for p in v:
            fh.write("v %.6f %.6f %.6f\n" % p)
        for a, b, c in f:
            fh.write(f"f {a+1} {b+1} {c+1}\n")


if __name__ == "__main__":
    out = sys.argv[1]
    write_png(f"{out}/wood.png", wood())
    write_png(f"{out}/banana.png", banana())
    slice_obj(f"{out}/banana_slice.obj")
    ring_obj(f"{out}/chamber_ring.obj")
    print("textures written to", out)
