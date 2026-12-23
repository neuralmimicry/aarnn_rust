# SPDX-FileCopyrightText: masterkiga
# SPDX-License-Identifier: MIT
"""Path-traced pictures of an exported fly_pair_world run (export_cycles.py), in Blender Cycles.

usage: blender -b --factory-startup -P render_cycles.py -- EXPORT_DIR OUT_DIR
           [--start N] [--end N] [--samples 64] [--size 1920x1080] [--device auto|gpu|cpu]
           [--threads 4] [--dof-mm 1.5] [--shutter 0.5] [--denoiser oidn|optix]
           [--gpu-kind auto|optix|cuda] [--tile N] [--denoise-device auto|cpu|gpu]
           [--save-blend PATH]

GPU memory: --gpu-kind picks the backend (auto: OptiX first), --tile renders in N x N tiles
(0: Cycles' default), --denoise-device cpu keeps OIDN off the GPU. Persistent data is off. Each
frame's line gives Cycles' own peak memory (from the render stats) when it reports one.

Writes OUT_DIR/frame_%06d.png for video frames [start, end). A frame already there is not
rendered again, and each one is written under a temporary name and renamed when complete, so
an interrupted run goes on where it stopped.

What the picture is made of: MuJoCo's own meshes, textures and poses (export_cycles.py), lit by
the model's three lights as soft suns under a light-tent sky, through a camera with the raster
view's field of view and path. Physically based materials:
  cuticle   chitin with an epicuticular wax coat (clear coat), microtrichia (sheen), slight
            translucency of thin cuticle (subsurface) and a fine microsculpture bump
  eyes      the pigment texture under a glossy corneal coat with thin-film interference (the
            corneal nipple array and lens layers), faceted by a Voronoi bump at the real
            ommatidial pitch (about 16 um, x8 in the model)
  wings     a chitin membrane (IOR 1.56) that transmits light, with thin-film colours of a
            membrane a few hundred nm thick (Shevtsova et al. 2011, PNAS 108:668,
            doi:10.1073/pnas.1014393108) and opaque veins from the wing texture
  arena     varnished oak, clear acrylic (IOR 1.49), a sucrose film (IOR 1.40), banana with
            subsurface scattering
Depth of field: a thin lens focused on the camera's look-at point, its aperture set so the
sharp zone is --dof-mm deep in real fly millimetres (8 model mm per real mm). Motion blur: an
--shutter of the frame interval ending at the frame's time; the wings are keyed at every
physics sample inside it, so a wingbeat is integrated by the renderer itself.
"""
import json, math, os, sys
import bpy
import numpy as np
from mathutils import Matrix, Quaternion, Vector

argv = sys.argv[sys.argv.index("--") + 1:] if "--" in sys.argv else []


def arg(name, default=None, conv=str):
    return conv(argv[argv.index(name) + 1]) if name in argv else default


export, out = argv[0], argv[1]
scene_info = json.load(open(os.path.join(export, "scene.json")))
nframes = scene_info["frames"]
start = arg("--start", 0, int)
end = min(arg("--end", nframes, int), nframes)
samples = arg("--samples", 64, int)
W, H = (int(v) for v in arg("--size", "x".join(map(str, scene_info["size"]))).split("x"))
device = arg("--device", "auto")
threads = arg("--threads", 4, int)
dof_mm = arg("--dof-mm", 1.5, float)
shutter = arg("--shutter", 0.5, float)
save_blend = arg("--save-blend", None)
denoiser = arg("--denoiser", "oidn")
gpu_kind = arg("--gpu-kind", "auto").upper()
tile = arg("--tile", 0, int)
denoise_device = arg("--denoise-device", "auto")
SCALE = 8.0  # model length per real length
os.makedirs(out, exist_ok=True)

frames = np.fromfile(os.path.join(export, "frames.f32"), dtype=np.float32)
frames = frames.reshape(nframes, scene_info["frame_floats"])
moving = scene_info["moving"]
blur_n = scene_info["blur_samples"]
wing_slots = scene_info["wing_slots"]

bpy.ops.wm.read_factory_settings(use_empty=True)
sc = bpy.context.scene
sc.unit_settings.system = "METRIC"
sc.unit_settings.scale_length = 1.0

# ---------------------------------------------------------------- render settings
sc.render.engine = "CYCLES"
cy = sc.cycles
if device != "cpu":
    prefs = bpy.context.preferences.addons["cycles"].preferences
    chosen = None
    kinds = ("OPTIX", "CUDA", "HIP", "ONEAPI", "METAL") if gpu_kind == "AUTO" else (gpu_kind,)
    for kind in kinds:
        try:
            prefs.compute_device_type = kind
            prefs.get_devices()
        except TypeError:
            continue
        gpus = [dv for dv in prefs.devices if dv.type == kind]
        if gpus:
            for dv in prefs.devices:
                dv.use = dv.type == kind
            chosen = kind
            break
    if chosen:
        cy.device = "GPU"
        print(f"[cycles] device {chosen}: {[dv.name for dv in prefs.devices if dv.use]}", flush=True)
    elif device == "gpu":
        sys.exit("[cycles] no GPU device")
    else:
        cy.device = "CPU"
else:
    cy.device = "CPU"
if cy.device == "CPU":
    print("[cycles] device CPU", flush=True)
sc.render.threads_mode = "FIXED"
sc.render.threads = threads
cy.samples = samples
cy.use_adaptive_sampling = True
cy.adaptive_threshold = 0.02
cy.use_denoising = True
cy.denoiser = "OPTIX" if denoiser == "optix" and cy.device == "GPU" else "OPENIMAGEDENOISE"
if tile > 0:
    cy.use_auto_tile = True
    cy.tile_size = tile
if denoise_device != "auto":
    try:
        cy.denoising_use_gpu = denoise_device == "gpu"
    except (AttributeError, TypeError):
        pass
sc.render.use_persistent_data = False
# Blender's own peak render memory (for a GPU render, Cycles' device allocations) goes into each
# PNG's metadata (the "Memory" text chunk); nothing is drawn on the image (use_stamp off).
sc.render.use_stamp = False
sc.render.use_stamp_memory = True
dn_where = ("GPU (OptiX)" if cy.denoiser == "OPTIX" else
            "GPU" if getattr(cy, "denoising_use_gpu", False) else "CPU")
print(f"[cycles] {samples} samples, denoiser {cy.denoiser}, {W}x{H}, tile "
      f"{cy.tile_size if cy.use_auto_tile else 'off'}, denoise on {dn_where}", flush=True)
cy.max_bounces = 12
cy.transmission_bounces = 12
cy.transparent_max_bounces = 16
cy.caustics_reflective = False
cy.caustics_refractive = False
cy.blur_glossy = 0.5
sc.render.resolution_x, sc.render.resolution_y = W, H
sc.render.resolution_percentage = 100
sc.render.image_settings.file_format = "PNG"
sc.render.image_settings.color_mode = "RGB"
sc.render.image_settings.color_depth = "8"
sc.render.use_motion_blur = True
sc.render.motion_blur_shutter = shutter
try:
    cy.motion_blur_position = "END"
except (AttributeError, TypeError):
    sc.render.motion_blur_position = "END"
try:
    sc.view_settings.view_transform = "AgX"
    sc.view_settings.look = "AgX - Medium High Contrast"
except TypeError:
    pass
sc.render.fps = int(round(scene_info["fps"]))


# ---------------------------------------------------------------- materials
def principled(mat):
    mat.use_nodes = True
    nt = mat.node_tree
    for n in list(nt.nodes):
        nt.nodes.remove(n)
    bsdf = nt.nodes.new("ShaderNodeBsdfPrincipled")
    outn = nt.nodes.new("ShaderNodeOutputMaterial")
    nt.links.new(bsdf.outputs["BSDF"], outn.inputs["Surface"])
    return nt, bsdf


def setin(bsdf, name, value):
    if name in bsdf.inputs:
        bsdf.inputs[name].default_value = value


def image_node(nt, tex, repeat=None, uniform=False):
    img = bpy.data.images.load(os.path.join(export, "textures", tex), check_existing=True)
    n = nt.nodes.new("ShaderNodeTexImage")
    n.image = img
    if uniform:
        # MuJoCo's texuniform: repeats per model metre, on the object's own coordinates
        tc = nt.nodes.new("ShaderNodeTexCoord")
        mp = nt.nodes.new("ShaderNodeMapping")
        mp.inputs["Scale"].default_value = (repeat[0], repeat[1], 1.0)
        nt.links.new(tc.outputs["Object"], mp.inputs["Vector"])
        nt.links.new(mp.outputs["Vector"], n.inputs["Vector"])
        n.extension = "REPEAT"
    return n


def bump(nt, bsdf, height_socket, strength, distance):
    b = nt.nodes.new("ShaderNodeBump")
    b.inputs["Strength"].default_value = strength
    b.inputs["Distance"].default_value = distance
    nt.links.new(height_socket, b.inputs["Height"])
    nt.links.new(b.outputs["Normal"], bsdf.inputs["Normal"])
    return b


def noise(nt, scale, detail=4.0):
    tc = nt.nodes.new("ShaderNodeTexCoord")
    n = nt.nodes.new("ShaderNodeTexNoise")
    n.inputs["Scale"].default_value = scale
    n.inputs["Detail"].default_value = detail
    nt.links.new(tc.outputs["Object"], n.inputs["Vector"])
    return n


def colour_in(nt, bsdf, info):
    if info["texture"]:
        img = image_node(nt, info["texture"], info["texrepeat"], info["texuniform"])
        nt.links.new(img.outputs["Color"], bsdf.inputs["Base Color"])
        return img
    r, g, b, _ = info["rgba"]
    setin(bsdf, "Base Color", (r, g, b, 1.0))
    return None


def kind_of(name):
    k = name.split("_mat_", 1)[1] if "_mat_" in name else name
    if k in ("eye",):
        return "eye"
    if k in ("wing",):
        return "wing"
    if k in ("ocellus", "ocellar_triangle"):
        return "ocellus"
    if k in ("bristle", "leg_hair", "arista", "sex_comb", "claw"):
        return "hair"
    if k in ("pulvillus",):
        return "pulvillus"
    if name in ("wood", "banana", "acrylic", "print", "syrup"):
        return name
    return "cuticle"


def make_material(info):
    mat = bpy.data.materials.new(info["name"])
    nt, bsdf = principled(mat)
    kind = kind_of(info["name"])
    model_um = SCALE * 1e-6  # one real micrometre in model metres
    if kind in ("cuticle", "hair", "pulvillus"):
        colour_in(nt, bsdf, info)
        setin(bsdf, "Roughness", {"cuticle": 0.32, "hair": 0.3, "pulvillus": 0.55}[kind])
        setin(bsdf, "Coat Weight", {"cuticle": 0.5, "hair": 0.5, "pulvillus": 0.1}[kind])
        setin(bsdf, "Coat Roughness", 0.12)
        setin(bsdf, "Sheen Weight", 0.25 if kind == "cuticle" else 0.05)
        setin(bsdf, "Sheen Roughness", 0.4)
        setin(bsdf, "Subsurface Weight", {"cuticle": 0.08, "hair": 0.0, "pulvillus": 0.35}[kind])
        setin(bsdf, "Subsurface Scale", 20 * model_um)
        setin(bsdf, "IOR", 1.56)
        # microsculpture of a few micrometres, below a pixel at this framing: a faint bump
        # (stronger read as lumps on the 2-4 px wide legs)
        bump(nt, bsdf, noise(nt, 1.0 / (2 * model_um)).outputs["Fac"], 0.02, 0.5 * model_um)
    elif kind == "eye":
        colour_in(nt, bsdf, info)
        setin(bsdf, "Roughness", 0.35)
        setin(bsdf, "Coat Weight", 1.0)
        setin(bsdf, "Coat Roughness", 0.04)
        setin(bsdf, "Coat IOR", 1.5)
        setin(bsdf, "Thin Film Thickness", 260.0)
        setin(bsdf, "Thin Film IOR", 1.5)
        # one facet per ommatidium (about 16 um across, real)
        tc = nt.nodes.new("ShaderNodeTexCoord")
        vo = nt.nodes.new("ShaderNodeTexVoronoi")
        vo.feature = "F1"
        vo.inputs["Scale"].default_value = 1.0 / (16 * model_um)
        nt.links.new(tc.outputs["Object"], vo.inputs["Vector"])
        bump(nt, bsdf, vo.outputs["Distance"], 0.35, 4 * model_um)
    elif kind == "wing":
        img = colour_in(nt, bsdf, info)
        setin(bsdf, "Roughness", 0.06)
        setin(bsdf, "IOR", 1.56)
        setin(bsdf, "Thin Film Thickness", 420.0)
        setin(bsdf, "Thin Film IOR", 1.56)
        # A membrane a few micrometres thick bends no light through it (refraction through
        # a single-sided sheet rendered it as grey glass): it is see-through by alpha, the
        # dark veins opaque, and keeps its specular thin-film colours.
        if img is not None:
            bw = nt.nodes.new("ShaderNodeRGBToBW")
            mr = nt.nodes.new("ShaderNodeMapRange")
            mr.inputs["From Min"].default_value = 0.25
            mr.inputs["From Max"].default_value = 0.6
            mr.inputs["To Min"].default_value = 1.0
            mr.inputs["To Max"].default_value = 0.1
            nt.links.new(img.outputs["Color"], bw.inputs["Color"])
            nt.links.new(bw.outputs["Val"], mr.inputs["Value"])
            nt.links.new(mr.outputs["Result"], bsdf.inputs["Alpha"])
        else:
            setin(bsdf, "Alpha", 0.1)
    elif kind == "ocellus":
        colour_in(nt, bsdf, info)
        setin(bsdf, "Roughness", 0.15)
        setin(bsdf, "Coat Weight", 1.0)
        setin(bsdf, "Coat Roughness", 0.02)
    elif kind == "wood":
        # Oak at its real size (the MuJoCo texture is a smeared 25 mm tile): growth rings
        # about 3 mm apart and pores about 0.1 x 0.6 mm drawn out along the grain, on the
        # table's own coordinates.
        model_mm = SCALE * 1e-3
        tc = nt.nodes.new("ShaderNodeTexCoord")
        rings = nt.nodes.new("ShaderNodeTexWave")
        rings.wave_type = "BANDS"
        rings.inputs["Scale"].default_value = 1.0 / (3.0 * model_mm)
        rings.inputs["Distortion"].default_value = 4.0
        rings.inputs["Detail"].default_value = 3.0
        nt.links.new(tc.outputs["Object"], rings.inputs["Vector"])
        mp = nt.nodes.new("ShaderNodeMapping")
        mp.inputs["Scale"].default_value = (1.0 / (0.6 * model_mm), 1.0 / (0.1 * model_mm), 1.0)
        nt.links.new(tc.outputs["Object"], mp.inputs["Vector"])
        pores = noise(nt, 1.0, 2.0)
        nt.links.new(mp.outputs["Vector"], pores.inputs["Vector"])
        ramp = nt.nodes.new("ShaderNodeValToRGB")
        ramp.color_ramp.elements[0].color = (0.36, 0.22, 0.12, 1.0)
        ramp.color_ramp.elements[1].color = (0.62, 0.45, 0.29, 1.0)
        mix = nt.nodes.new("ShaderNodeMath")
        mix.operation = "MULTIPLY"
        nt.links.new(rings.outputs["Fac"], mix.inputs[0])
        pm = nt.nodes.new("ShaderNodeMapRange")
        pm.inputs["From Min"].default_value = 0.3
        pm.inputs["From Max"].default_value = 0.55
        pm.inputs["To Min"].default_value = 0.7
        pm.inputs["To Max"].default_value = 1.0
        nt.links.new(pores.outputs["Fac"], pm.inputs["Value"])
        nt.links.new(pm.outputs["Result"], mix.inputs[1])
        nt.links.new(mix.outputs["Value"], ramp.inputs["Fac"])
        nt.links.new(ramp.outputs["Color"], bsdf.inputs["Base Color"])
        setin(bsdf, "Roughness", 0.45)
        setin(bsdf, "Coat Weight", 0.3)
        setin(bsdf, "Coat Roughness", 0.2)
        bump(nt, bsdf, pm.outputs["Result"], 0.15, 0.05 * model_mm)
    elif kind == "banana":
        colour_in(nt, bsdf, info)
        setin(bsdf, "Roughness", 0.45)
        setin(bsdf, "Subsurface Weight", 0.4)
        setin(bsdf, "Subsurface Scale", 0.004)
    elif kind == "acrylic":
        setin(bsdf, "Base Color", (0.97, 0.99, 1.0, 1.0))
        setin(bsdf, "Roughness", 0.01)
        setin(bsdf, "IOR", 1.49)
        setin(bsdf, "Transmission Weight", 1.0)
    elif kind == "print":
        r, g, b, a = info["rgba"]
        setin(bsdf, "Base Color", (r, g, b, 1.0))
        setin(bsdf, "Roughness", 0.8)
        # out of focus above the flies, MuJoCo's 0.75 alpha read as grey blobs
        setin(bsdf, "Alpha", 0.35 * a)
    elif kind == "syrup":
        setin(bsdf, "Base Color", (1.0, 0.98, 0.92, 1.0))
        setin(bsdf, "Roughness", 0.0)
        setin(bsdf, "IOR", 1.40)
        setin(bsdf, "Transmission Weight", 1.0)
    if kind in ("print",):
        try:
            mat.surface_render_method = "BLENDED"
        except AttributeError:
            pass
    return mat


materials = {info["name"]: make_material(info) for info in scene_info["materials"]}


def fallback_material(rgba):
    key = "rgba_" + "_".join(f"{x:.3f}" for x in rgba)
    if key not in materials:
        mat = bpy.data.materials.new(key)
        _, bsdf = principled(mat)
        setin(bsdf, "Base Color", (rgba[0], rgba[1], rgba[2], 1.0))
        setin(bsdf, "Roughness", 0.5)
        materials[key] = mat
    return materials[key]


# ---------------------------------------------------------------- geometry
mesh_cache = {}


def load_obj(file):
    if file in mesh_cache:
        return mesh_cache[file]
    v, vt, vn, faces, ft, fn = [], [], [], [], [], []
    for line in open(os.path.join(export, "meshes", file)):
        if line.startswith("v "):
            v.append(tuple(map(float, line.split()[1:4])))
        elif line.startswith("vt "):
            vt.append(tuple(map(float, line.split()[1:3])))
        elif line.startswith("vn "):
            vn.append(tuple(map(float, line.split()[1:4])))
        elif line.startswith("f "):
            idx = [c.split("/") for c in line.split()[1:4]]
            faces.append([int(c[0]) - 1 for c in idx])
            ft.append([int(c[1]) - 1 if c[1] else -1 for c in idx])
            fn.append([int(c[2]) - 1 if len(c) > 2 and c[2] else -1 for c in idx])
    me = bpy.data.meshes.new(file)
    me.from_pydata(v, [], faces)
    me.update()
    if vt:
        uv = me.uv_layers.new(name="UVMap")
        uvs = [vt[t] if t >= 0 else (0.0, 0.0) for tri in ft for t in tri]
        uv.data.foreach_set("uv", [c for p in uvs for c in p])
    me.polygons.foreach_set("use_smooth", [True] * len(me.polygons))
    if vn:
        try:
            me.normals_split_custom_set([vn[n] if n >= 0 else (0.0, 0.0, 1.0) for tri in fn for n in tri])
        except RuntimeError:
            pass
    me.validate(clean_customdata=False)
    mesh_cache[file] = me
    return me


def primitive(e):
    t, s = e["type"], e["size"]
    if t == 0:  # plane
        bpy.ops.mesh.primitive_plane_add(size=2.0)
        o = bpy.context.active_object
        o.scale = (s[0] if s[0] > 0 else 5.0, s[1] if s[1] > 0 else 5.0, 1.0)
    elif t == 2:  # sphere
        bpy.ops.mesh.primitive_uv_sphere_add(radius=1.0, segments=48, ring_count=24)
        o = bpy.context.active_object
        o.scale = (s[0], s[0], s[0])
    elif t == 3:  # capsule: a cylinder with two spheres
        bpy.ops.mesh.primitive_cylinder_add(radius=s[0], depth=2 * s[1], vertices=32)
        o = bpy.context.active_object
        for z in (-s[1], s[1]):
            bpy.ops.mesh.primitive_uv_sphere_add(radius=s[0], location=(0, 0, z))
            bpy.context.active_object.select_set(True)
        o.select_set(True)
        bpy.context.view_layer.objects.active = o
        bpy.ops.object.join()
    elif t == 4:  # ellipsoid
        bpy.ops.mesh.primitive_uv_sphere_add(radius=1.0, segments=64, ring_count=32)
        o = bpy.context.active_object
        o.scale = (s[0], s[1], s[2])
    elif t == 5:  # cylinder
        bpy.ops.mesh.primitive_cylinder_add(radius=1.0, depth=2.0, vertices=48)
        o = bpy.context.active_object
        o.scale = (s[0], s[0], s[1])
    elif t == 6:  # box
        bpy.ops.mesh.primitive_cube_add(size=2.0)
        o = bpy.context.active_object
        o.scale = (s[0], s[1], s[2])
    else:
        return None
    bpy.ops.object.shade_smooth()
    # the scale goes into the mesh, the object keeps a pure rigid transform
    bpy.ops.object.transform_apply(location=False, rotation=False, scale=True)
    return o


def make_object(e):
    if "mesh" in e:
        o = bpy.data.objects.new(e["name"] or f"geom_{e['id']}", load_obj(e["mesh"]))
        bpy.context.collection.objects.link(o)
    else:
        o = primitive(e)
        if o is None:
            return None
        o.name = e["name"] or f"geom_{e['id']}"
    mat = materials.get(e["material"]) if e["material"] else None
    o.data.materials.clear()
    o.data.materials.append(mat or fallback_material(e["rgba"]))
    o.rotation_mode = "QUATERNION"
    return o


def place(o, pose):
    o.location = Vector(pose[0:3])
    o.rotation_quaternion = Quaternion(pose[3:7])


for e in scene_info["static"]:
    o = make_object(e)
    if o is not None:
        place(o, e["pose"])

objs = [make_object(e) for e in moving]


def fcurves_of(owner):
    """The F-curves of an ID's action: legacy, or the slotted actions of Blender 4.4+."""
    ad = owner.animation_data
    act = ad.action
    try:
        from bpy_extras import anim_utils

        bag = anim_utils.action_get_channelbag_for_slot(act, ad.action_slot)
        if bag is not None:
            return list(bag.fcurves)
    except (ImportError, AttributeError):
        pass
    return list(getattr(act, "fcurves", []))


# poses as keyframes over [start - 1, end] (one frame before for the motion blur)
def key(o, path, n, times, values):
    o.animation_data_create()
    if o.animation_data.action is None:
        o.animation_data.action = bpy.data.actions.new(o.name + "_act")
    for i in range(n):
        o.keyframe_insert(data_path=path, index=i, frame=float(times[0]))
    fcs = [fc for fc in fcurves_of(o) if fc.data_path == path]
    assert len(fcs) == n, (o.name, path, len(fcs))
    fcs.sort(key=lambda fc: fc.array_index)
    for fc in fcs:
        i = fc.array_index
        fc.keyframe_points.clear()
        fc.keyframe_points.add(len(times))
        co = np.empty(2 * len(times), np.float32)
        co[0::2] = times
        co[1::2] = values[:, i]
        fc.keyframe_points.foreach_set("co", co)
        fc.keyframe_points.foreach_set("interpolation", [1] * len(times))  # LINEAR
        fc.update()


lo, hi = max(0, start - 1), end
span = frames[lo:hi]
n_moving = len(moving)
base = 10
wing_index = {slot: j for j, slot in enumerate(wing_slots)}
for slot, o in enumerate(objs):
    if o is None:
        continue
    p = span[:, base + 7 * slot: base + 7 * slot + 7]
    if slot in wing_index:
        # the wing at each physics sample over the frame interval ending at the frame
        j = wing_index[slot]
        off = base + 7 * n_moving
        times, vals = [], []
        for fi in range(len(span)):
            for s in range(blur_n):
                q = span[fi, off + 7 * (s * len(wing_slots) + j): off + 7 * (s * len(wing_slots) + j) + 7]
                times.append(lo + fi - 1.0 + (s + 1.0) / blur_n)
                vals.append(q)
        times = np.asarray(times, np.float32)
        vals = np.asarray(vals, np.float32)
        o.cycles.motion_steps = 5 if hasattr(o, "cycles") else 1
    else:
        times = np.arange(lo, hi, dtype=np.float32)
        vals = p
    # keep each quaternion on the same hemisphere as the last, so interpolation is short
    q = vals[:, 3:7].copy()
    for i in range(1, len(q)):
        if np.dot(q[i], q[i - 1]) < 0:
            q[i] = -q[i]
    vals = np.concatenate([vals[:, 0:3], q], axis=1)
    key(o, "location", 3, times, vals[:, 0:3])
    key(o, "rotation_quaternion", 4, times, vals[:, 3:7])

# ---------------------------------------------------------------- camera
cam_data = bpy.data.cameras.new("camera")
cam_data.sensor_fit = "VERTICAL"
cam_data.sensor_height = 24.0
cam_data.angle_y = math.radians(scene_info["fovy_deg"])
cam_data.clip_start = 0.001
cam_data.clip_end = 5.0
cam_data.dof.use_dof = True
cam = bpy.data.objects.new("camera", cam_data)
sc.collection.objects.link(cam)
sc.camera = cam
cam.rotation_mode = "QUATERNION"
f_m = 0.5 * cam_data.sensor_height * 1e-3 / math.tan(cam_data.angle_y / 2)  # focal length, m
coc = 2.0 * cam_data.sensor_height * 1e-3 / H  # two pixels
times = np.arange(lo, hi, dtype=np.float32)
loc, rot, focus, fstop = [], [], [], []
for fr in span:
    pos, fwd, up = Vector(fr[0:3]), Vector(fr[3:6]), Vector(fr[6:9])
    right = fwd.cross(up)
    # Blender's camera looks down its -Z with +Y up
    m3 = Matrix((right, up, -fwd)).transposed()
    loc.append(tuple(pos))
    rot.append(tuple(m3.to_quaternion()))
    u = max(float(fr[9]), 0.01)
    focus.append(u)
    # total sharp depth 2 N c u^2 / f^2 = dof (model m)
    fstop.append(max(0.5, dof_mm * SCALE * 1e-3 * f_m * f_m / (2.0 * coc * u * u)))
q = np.asarray(rot, np.float32)
for i in range(1, len(q)):
    if np.dot(q[i], q[i - 1]) < 0:
        q[i] = -q[i]
key(cam, "location", 3, times, np.asarray(loc, np.float32))
key(cam, "rotation_quaternion", 4, times, q)
for i, t in enumerate(times):
    cam_data.dof.focus_distance = focus[i]
    cam_data.dof.aperture_fstop = fstop[i]
    cam_data.dof.keyframe_insert("focus_distance", frame=float(t))
    cam_data.dof.keyframe_insert("aperture_fstop", frame=float(t))

# ---------------------------------------------------------------- light
world = bpy.data.worlds.new("lab")
sc.world = world
world.use_nodes = True
wn = world.node_tree
bg = wn.nodes["Background"]
# the model's light-tent sky: a soft grey gradient from the horizon up
tc = wn.nodes.new("ShaderNodeTexCoord")
sep = wn.nodes.new("ShaderNodeSeparateXYZ")
ramp = wn.nodes.new("ShaderNodeValToRGB")
ramp.color_ramp.elements[0].color = (0.62, 0.64, 0.67, 1.0)
ramp.color_ramp.elements[1].color = (0.9, 0.91, 0.92, 1.0)
wn.links.new(tc.outputs["Generated"], sep.inputs["Vector"])
wn.links.new(sep.outputs["Z"], ramp.inputs["Fac"])
wn.links.new(ramp.outputs["Color"], bg.inputs["Color"])
bg.inputs["Strength"].default_value = 0.6
for i, li in enumerate(scene_info["lights"]):
    ld = bpy.data.lights.new(f"light_{i}", "SUN")
    ld.energy = 3.2 * max(li["diffuse"])
    ld.angle = math.radians(4.0 if li["castshadow"] else 12.0)
    ld.color = tuple(c / max(max(li["diffuse"]), 1e-6) for c in li["diffuse"])
    lo_ = bpy.data.objects.new(f"light_{i}", ld)
    sc.collection.objects.link(lo_)
    lo_.rotation_mode = "QUATERNION"
    lo_.rotation_quaternion = Vector(li["dir"]).to_track_quat("-Z", "Y")

if save_blend:
    bpy.ops.wm.save_as_mainfile(filepath=os.path.abspath(save_blend))

# ---------------------------------------------------------------- frames
import re
import time

peak_mib = [0.0]


def _stats(*args):  # Cycles' render stats: "... Mem:12.3M, Peak:45.6M ..."
    for a in args:
        if isinstance(a, str):
            for m in re.finditer(r"Peak:?\s*([0-9.]+)\s*([MG])", a):
                v = float(m.group(1)) * (1024.0 if m.group(2) == "G" else 1.0)
                peak_mib[0] = max(peak_mib[0], v)


bpy.app.handlers.render_stats.append(_stats)


def _png_memory(path):  # the "Memory" tEXt chunk Blender writes with use_stamp_memory, or ""
    import struct
    import zlib
    try:
        with open(path, "rb") as fh:
            data = fh.read()
    except OSError:
        return ""
    i = 8
    while i + 8 <= len(data):
        n, kind = struct.unpack(">I4s", data[i:i + 8])
        body = data[i + 8:i + 8 + n]
        if kind in (b"tEXt", b"zTXt", b"iTXt") and body.split(b"\0", 1)[0] == b"Memory":
            rest = body.split(b"\0", 1)[1]
            if kind == b"zTXt":
                rest = zlib.decompress(rest[1:])
            elif kind == b"iTXt":
                rest = rest[2:].split(b"\0", 2)[-1]
            return rest.decode("utf-8", "replace")
        if kind == b"IEND":
            break
        i += 12 + n
    return ""

for f in range(start, end):
    path = os.path.join(out, f"frame_{f:06d}.png")
    if os.path.exists(path) and os.path.getsize(path) > 0:
        continue
    tmp = os.path.join(out, f".tmp_frame_{f:06d}.png")
    sc.frame_set(f)
    sc.render.filepath = tmp
    t0 = time.time()
    bpy.ops.render.render(write_still=True)
    with open(tmp, "rb") as fh:
        os.fsync(fh.fileno())
    mem = _png_memory(tmp)
    for m in re.finditer(r"([0-9.]+)\s*([MG])", mem.replace(",", "")):
        v = float(m.group(1)) * (1024.0 if m.group(2) == "G" else 1.0)
        peak_mib[0] = max(peak_mib[0], v)
    os.replace(tmp, path)
    dfd = os.open(out, os.O_RDONLY)
    os.fsync(dfd)
    os.close(dfd)
    print(f"[cycles] frame {f} {time.time() - t0:.1f} s, Cycles peak {peak_mib[0]:.0f} MiB"
          f" (Blender memory stamp: {mem or 'none'})", flush=True)
print(f"[cycles] done {start}..{end} -> {out}", flush=True)
