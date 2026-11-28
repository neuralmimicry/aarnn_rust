# SPDX-FileCopyrightText: masterkiga
# SPDX-License-Identifier: MIT
#
# Licensed under the MIT License. See LICENSE in the project root.
"""Ciona intestinalis tadpole larva (``ciona_tadpole``, v1) in a water column.

An engineering body for the Ryan, Lu and Meinertzhagen (2016) connectome
(docs/connectome-explorer/ciona-tadpole.md). No maintained Ciona body model
exists; every value below is a declared approximation, not a measurement of
the specimen.

Scale (Reynolds similarity). A ~1 mm larva cannot be simulated in SI metres:
segment inertias fall below MuJoCo's mjMINVAL (1e-15). Lengths are multiplied
by ``SCALE`` = 50 (1 mm larva -> 0.05 m body) while time is not scaled, so the
tail-beat frequency and the network's 1 ms tick stay real. Velocities then
scale by 50, and the water viscosity is raised by 50^2 (1.07e-3 -> 2.7 Pa s)
so that the Reynolds number Re = rho U L / mu of the real larva is kept
(Re ~ 1-30 for a 1 mm larva swimming a few body lengths per second; the
regime of ascidian larvae, McHenry et al. 2003, J Exp Biol 206:327). The
viscous time constant m / (6 pi mu a) is scale-invariant (~2 ms), so the
integrator is implicit (MuJoCo includes fluid-force velocity derivatives); one
step per 2 ms frame, as every engine adapter assumes.

Mechanics (all values are design assumptions):

* trunk: one ellipsoid (real 0.30 x 0.17 x 0.20 mm, x anterior, y left,
  z dorsal) and the free root;
* tail: ``TAIL_SEGMENTS`` rigid segments (real 0.72 mm in all) joined by yaw
  hinges ``tail_NN`` bending the tail left/right about the dorsoventral
  axis, with passive stiffness (notochord) and damping. Each segment is an
  ellipsoid whose height includes the dorsal/ventral fin, tapering to the
  tip, and is twisted by ``FIN_TWIST_RAD`` about the body axis so that
  undulation produces a roll torque (helical swimming of ascidian larvae,
  McHenry and Strother 2003);
* density 1050 kg/m^3 against sea water 1025 kg/m^3 (a slightly negatively
  buoyant larva), centre of mass of the trunk 10 % of its height ventral of
  its centre (a passive dorsal-up righting moment);
* fluid: MuJoCo's ellipsoid fluid model (``fluidshape="ellipsoid"``: viscous
  drag, quadratic drag, added mass, Kutta lift and Magnus forces) on every
  segment, with ``option density`` 1025 and the scaled viscosity;
* muscles: one torque motor per tail joint (ctrl -1..1, gear ``MUSCLE_NM``,
  scaled units), driven by the left and right muscle bands. The connectome
  pools the tail muscle into four columns (``mul``, ``mulm`` left; ``mur``,
  ``murm`` right; Figure 16 of Ryan et al.) that receive the motor neurons'
  neuromuscular contacts. A joint's command is 0.5 (mul + mulm) - 0.5 (mur +
  murm) scaled by ``MUSCLE_PROFILE`` (anterior joints stronger): the muscle
  cells of each side are electrically coupled and excitation spreads from
  the innervated anterior cells along the tail (Bone 1992, cited by Ryan et
  al. 2016), so one band drives every joint of its side.

Sensors (one per receptor cell of the connectome, in the network's
transducer order; ``neural_sensory_names`` binds them):

* ocellus photoreceptors (``legacy-light``): irradiance from the scene light
  through a pigment-cup acceptance cone on the right of the brain vesicle.
  PR-I (directional circuit, Kourakis et al. 2019) report sustained dark
  activity (ciliary photoreceptors hyperpolarise to light), PR-II (dimming
  circuit) an OFF transient of ambient light, PR-III sustained darkness;
* otolith antenna cells Ant1/Ant2 (``legacy-gravity``): the gravity
  direction in trunk axes projected on each cell's axis (``ANTENNA_AXES``).
  The otolith rests on both cells' processes; a cell is pressed when the
  otolith's weight shifts toward it. The axes point from the otolith
  towards each soma (Figure 3: Ant1 ventral midline, Z 2.1 um; Ant2
  ventral right, Z 13.9 um, i.e. 12 um posterior), so pitch (head up or
  down) and roll (left or right) both change the two readings;
* coronet cells (``legacy-depth``): water depth (hydrostatic pressure, the
  function once proposed for them; Ryan et al. 2016);
* epidermal touch neurons (``legacy-contact`` regions): RTENs on the rostral
  trunk (left/right by side), apical trunk ATENs on the dorsal trunk, caudal
  DCENs and the bipolar tail neurons on tail segments.
"""
import math

PROFILE = 'ciona_tadpole'
ALIASES = (PROFILE, 'ciona')
VERSION = 'ciona-tadpole-v1'
SCALE = 50.0
WATER_DENSITY = 1025.0
VISCOSITY = 1.07e-3 * SCALE ** 2
BODY_DENSITY = 1050.0
# Real dimensions (m) before scaling.
TRUNK_HALF = (0.15e-3, 0.085e-3, 0.10e-3)
TAIL_LENGTH = 0.72e-3
TAIL_SEGMENTS = 8
TAIL_HALF_WIDTH = 0.025e-3
TAIL_HALF_HEIGHT = (0.06e-3, 0.025e-3)   # with fins: base -> tip
FIN_TWIST_RAD = 0.12
TAIL_RANGE = 0.9                          # joint range (rad)
# Scaled units throughout. Calibrated with a programmed 30 Hz beat (target:
# a travelling wave, tail-tip excursion ~0.2-0.4 body lengths, a few body
# lengths per second): see the calibration table in the study document.
NOTOCHORD_STIFFNESS = 2.0e-3              # N m / rad
JOINT_DAMPING = 2.0e-8
# Joint armature stands in for the water's added rotational inertia about
# each joint (rho pi h^2 l^3 / 3 ~ 1e-9 kg m^2 per segment); without it the
# stiff notochord springs on ~4e-11 kg m^2 segments outrun the time step.
ARMATURE = 2.0e-9
MUSCLE_NM = 2.4e-3                        # N m at ctrl 1
MUSCLE_PROFILE = (1.0, 0.95, 0.9, 0.8, 0.7, 0.6, 0.5, 0.4)
# Muscle excitation spreads posteriorly through the gap-junction-coupled
# muscle cells (Bone 1992): joint k receives the band command k x this
# delay later (14 ms tip-to-base, 0.4 of a 30 Hz beat). Applied by the
# ciona-sim closed loop (actuator field `conduction_delay_s`).
CONDUCTION_DELAY_S = 0.002
# Water column (scaled): an 8 x 8 x 8 mm real tank (0.4 m), larva released
# mid-way. The surface is at z = 0.4 m, the depth reference of `legacy-depth`.
TANK_HALF = 0.20
SPAWN = (0.0, 0.0, 0.20)
OUTPUTS = ('mul', 'mulm', 'mur', 'murm')
# Otolith receptor axes (trunk frame: x anterior, y left, z dorsal), unit:
# Ant1 ventral and anterior (35 degrees), Ant2 ventral, right and posterior.
ANTENNA_AXES = {
    'Ant1': [round(math.sin(math.radians(35)), 6), 0.0, round(-math.cos(math.radians(35)), 6)],
    'Ant2': [round(-math.sin(math.radians(35)), 6), round(-math.cos(math.radians(35)) * math.sqrt(.5), 6),
             round(-math.cos(math.radians(35)) * math.sqrt(.5), 6)],
}

SKIN = [.86, .84, .72, .55]
TRUNK_RGBA = [.82, .78, .62, .9]
PIGMENT = [.05, .04, .03, 1]


def s(x):
    return x * SCALE


def segment_dims():
    length = s(TAIL_LENGTH) / TAIL_SEGMENTS
    dims = []
    for k in range(TAIL_SEGMENTS):
        f = k / max(1, TAIL_SEGMENTS - 1)
        h = TAIL_HALF_HEIGHT[0] + f * (TAIL_HALF_HEIGHT[1] - TAIL_HALF_HEIGHT[0])
        w = TAIL_HALF_WIDTH * (1.0 - 0.4 * f)
        dims.append((length / 2, s(w), s(h)))
    return length, dims


def ellipsoid_mass(half):
    return BODY_DENSITY * 4.0 / 3.0 * math.pi * half[0] * half[1] * half[2]


def build(element, base_world):
    """MJCF root of the larva in its water column."""
    root, world = base_world(PROFILE)
    option = root.find('option')
    option.set('timestep', '0.002')
    option.set('integrator', 'implicit')
    option.set('density', str(WATER_DENSITY))
    option.set('viscosity', str(VISCOSITY))
    # Water column: glass walls and a floor tile; the default plane stays
    # the floor (z = 0); the surface is the top of the tank.
    for i, (x, y, sx, sy) in enumerate(((TANK_HALF, 0, .004, TANK_HALF), (-TANK_HALF, 0, .004, TANK_HALF),
                                        (0, TANK_HALF, TANK_HALF, .004), (0, -TANK_HALF, TANK_HALF, .004))):
        element(world, 'geom', name=f'tank_wall_{i}', type='box', pos=[x, y, TANK_HALF], size=[sx, sy, TANK_HALF],
                rgba=[.7, .85, .9, .12], contype=1, conaffinity=1, group=0)
    element(world, 'geom', name='tank_water', type='box', pos=[0, 0, TANK_HALF], size=[TANK_HALF, TANK_HALF, TANK_HALF],
            rgba=[.35, .55, .65, .06], contype=0, conaffinity=0, group=2)
    # The directional lamp of the phototaxis/shadow trials (scene `light`).
    element(world, 'geom', name='lamp', type='cylinder', pos=[TANK_HALF + .05, 0, TANK_HALF],
            zaxis=[1, 0, 0], size=[.08, .01], rgba=[1, .98, .85, 1], contype=0, conaffinity=0, group=2)
    element(world, 'light', name='lamp_light', pos=[TANK_HALF + .05, 0, TANK_HALF], dir=[-1, 0, 0],
            diffuse=[.9, .88, .75], directional='false', castshadow='false')
    actuators = element(root, 'actuator')
    th = tuple(s(v) for v in TRUNK_HALF)
    trunk = element(world, 'body', name='trunk', pos=list(SPAWN))
    element(trunk, 'freejoint', name='root')
    # Ventral ballast: the trunk's mass sits below its geometric centre.
    m_trunk = ellipsoid_mass(th)
    element(trunk, 'inertial', pos=[0, 0, -0.10 * th[2]], mass=m_trunk,
            diaginertia=[m_trunk / 5 * (th[1] ** 2 + th[2] ** 2), m_trunk / 5 * (th[0] ** 2 + th[2] ** 2),
                         m_trunk / 5 * (th[0] ** 2 + th[1] ** 2)])
    element(trunk, 'geom', name='trunk_collision', type='ellipsoid', size=list(th), mass=0, rgba=TRUNK_RGBA,
            contype=2, conaffinity=1, fluidshape='ellipsoid')
    # Visual: adhesive papillae, otolith (left-ventral) and ocellus (right).
    for k, (dy, dz) in enumerate(((0, .45), (.4, -.3), (-.4, -.3))):
        element(trunk, 'geom', name=f'papilla_{k}', type='sphere', pos=[.95 * th[0], dy * th[1], dz * th[2]],
                size=[.12 * th[1]], rgba=SKIN, mass=0, contype=0, conaffinity=0, group=2)
    element(trunk, 'geom', name='otolith', type='sphere', pos=[-.15 * th[0], .15 * th[1], .05 * th[2]],
            size=[.12 * th[1]], rgba=PIGMENT, mass=0, contype=0, conaffinity=0, group=2)
    element(trunk, 'geom', name='ocellus', type='sphere', pos=[-.35 * th[0], -.30 * th[1], .35 * th[2]],
            size=[.15 * th[1]], rgba=PIGMENT, mass=0, contype=0, conaffinity=0, group=2)
    length, dims = segment_dims()
    parent, x0 = trunk, -th[0]
    for k, half in enumerate(dims):
        body = element(parent, 'body', name=f'tail_seg_{k:02}', pos=[x0, 0, 0])
        joint = f'tail_{k:02}'
        element(body, 'joint', name=joint, type='hinge', axis=[0, 0, 1], range=[-TAIL_RANGE, TAIL_RANGE],
                stiffness=NOTOCHORD_STIFFNESS, damping=JOINT_DAMPING, armature=ARMATURE)
        q = [math.cos(FIN_TWIST_RAD / 2), math.sin(FIN_TWIST_RAD / 2), 0, 0]
        element(body, 'geom', name=f'tail_seg_{k:02}_collision', type='ellipsoid', pos=[-half[0], 0, 0], quat=q,
                size=list(half), mass=ellipsoid_mass(half), rgba=SKIN, contype=2, conaffinity=1,
                fluidshape='ellipsoid')
        element(actuators, 'motor', name=joint, joint=joint, ctrlrange=[-1, 1], gear=[MUSCLE_NM * MUSCLE_PROFILE[k]])
        parent, x0 = body, -length
    order = [a.get('joint') for a in actuators]
    if order != [f'tail_{k:02}' for k in range(TAIL_SEGMENTS)]:
        raise ValueError(f'ciona actuator order {order}')
    return root


def readout(k):
    """Joint k: +0.5 (mul + mulm) - 0.5 (mur + murm); +ctrl bends left."""
    return [dict(channel=i, coefficient=0.5 if OUTPUTS[i].startswith('mul') else -0.5) for i in range(len(OUTPUTS))]


def transducer():
    return dict(version=VERSION, tau_s=.02, stale_s=.1,
                readout='muscle bands: every tail joint torque = gear x profile x (0.5 (mul + mulm) - 0.5 (mur + murm)); '
                        'activation is the graded output density low-passed with tau_s',
                neutral='no muscle activity: passive notochord stiffness and fluid only',
                fidelity='engineering body under Reynolds-similar scaling; no biological calibration or learned task claim')


def _v(values):
    return [round(float(v), 6) + 0. for v in values]


def light_axis(cilium):
    """Pigment-cup acceptance axis of a photoreceptor (trunk frame).

    The ocellus opens to the right and dorsally; outer segments projecting
    anteriorly / posteriorly / dorsally (Figure 3 'osa' / 'osp' / 'osd') tilt
    the cone by 25 degrees (an assumption on the cup optics)."""
    base = [0., -math.sqrt(.5), math.sqrt(.5)]
    t = math.radians(25)
    if 'osa' in cilium:
        v = [math.sin(t), base[1] * math.cos(t), base[2] * math.cos(t)]
    elif 'osp' in cilium:
        v = [-math.sin(t), base[1] * math.cos(t), base[2] * math.cos(t)]
    elif 'osd' in cilium:
        v = [0., -math.sin(math.radians(45 - 25)), math.cos(math.radians(45 - 25))]
    else:
        v = base
    n = math.sqrt(sum(x * x for x in v))
    return _v([x / n for x in v])


def sensors(receptors):
    """One sensor per receptor cell, in the network's transducer order.

    ``receptors``: list of dicts with ``id``, ``class``, ``side`` and
    ``cilium`` (from the converted connectome)."""
    out = []
    th = tuple(s(v) for v in TRUNK_HALF)
    length, dims = segment_dims()
    tail_rr = {'DCEN': 0, 'PNS': 0, 'BTN': 0}

    def add(cell, kind, body, **kw):
        out.append(dict(name=f'ciona_s_{len(out):02}_{cell["id"]}', kind=kind, body=body, units='normalised',
                        range=[0, 1], rate_hz=500, missing='fault-disarm', receptor=cell['id'], cell_class=cell['class'],
                        side=cell.get('side'), **kw))
    ocellus = [-.35 * th[0], -.30 * th[1], .35 * th[2]]
    for c in receptors:
        cls = c['class']
        if cls == 'PR-I':
            add(c, 'legacy-light', 'trunk', position_m=_v(ocellus), direction=light_axis(c.get('cilium', '')),
                angle_rad=math.radians(70), mode='dark')
        elif cls == 'PR-II':
            add(c, 'legacy-light', 'trunk', position_m=_v(ocellus), direction=light_axis(c.get('cilium', '')),
                angle_rad=math.radians(170), mode='off', tau_s=0.15)
        elif cls == 'PR-III':
            add(c, 'legacy-light', 'trunk', position_m=_v(ocellus), direction=[0., 0., -1.],
                angle_rad=math.radians(170), mode='dark')
        elif cls == 'Ant':
            axis = ANTENNA_AXES[c['id']]
            add(c, 'legacy-gravity', 'trunk', direction=_v(axis))
        elif cls == 'Cor':
            add(c, 'legacy-depth', 'trunk')
        elif cls == 'RTEN':
            y = th[1] if c.get('side') == 'L' else -th[1]
            lo = [.55 * th[0], min(0, y) - .01, -th[2] - .01]
            hi = [th[0] + .01, max(0, y) + .01, th[2] + .01]
            add(c, 'legacy-contact', 'trunk', region_m=[_v(lo), _v(hi)])
        elif cls in ('aATEN', 'pATEN'):
            x = (.2, .8) if cls == 'aATEN' else (-.8, .2)
            add(c, 'legacy-contact', 'trunk',
                region_m=[_v([x[0] * th[0], -th[1] - .01, .3 * th[2]]), _v([x[1] * th[0], th[1] + .01, th[2] + .01])])
        else:  # DCEN, PNS, BTN: caudal epidermis / tail, spread along the tail
            k = (2 + 2 * tail_rr[cls]) % TAIL_SEGMENTS if cls != 'BTN' else (1 + 2 * tail_rr[cls]) % TAIL_SEGMENTS
            tail_rr[cls] += 1
            hx, hy, hz = dims[k]
            add(c, 'legacy-contact', f'tail_seg_{k:02}',
                region_m=[_v([-2 * hx - .01, -hy - .01, -hz - .01]), _v([.01, hy + .01, hz + .01])])
    return out


def scene():
    """Water column, directional lamp and the trial schedule fields."""
    return dict(version=VERSION, habitat_id='water-column', title='Sea-water column with a directional lamp',
                half_extent_m=TANK_HALF,
                substrate=[.62, .66, .64],
                objects=[],
                cues=['directional light', 'gravity', 'touch', 'depth'],
                scientific_status='engineering water column under Reynolds-similar scaling (lengths x50, viscosity x2500); '
                                  'MuJoCo ellipsoid fluid model (not CFD); ideal light and gravity transducers',
                # The lamp: a point source at the +x wall, mid-height.
                spawn_m=list(SPAWN),
                light=dict(version='point-lamp-v1', position_m=[TANK_HALF + .05, 0., TANK_HALF], intensity=1.0,
                           ambient=0.15, schedule=[]),
                water=dict(surface_z_m=2 * TANK_HALF, density_kg_m3=WATER_DENSITY, viscosity_pa_s=VISCOSITY,
                           scale=SCALE))


def compile_record(receptors):
    """(xml, record, config) of the body, compiled with the pinned MuJoCo."""
    import hashlib
    import tempfile
    import xml.etree.ElementTree as ET
    from pathlib import Path

    import mujoco
    from embodiment import OUT, POLICY, ROOT, base_world, digest, element, sha

    root = build(element, base_world)
    xml = ET.tostring(root, encoding='unicode')
    OUT.mkdir(parents=True, exist_ok=True)
    with tempfile.NamedTemporaryFile(mode='w', suffix='.xml', dir=OUT) as temp:
        temp.write(xml)
        temp.flush()
        model = mujoco.MjModel.from_xml_path(temp.name)
    data = mujoco.MjData(model)
    mujoco.mj_forward(model, data)
    motors = []
    for aid in range(model.nu):
        jid = int(model.actuator_trnid[aid, 0])
        joint = mujoco.mj_id2name(model, mujoco.mjtObj.mjOBJ_JOINT, jid)
        k = int(joint.rsplit('_', 1)[1])
        motors.append(dict(name=mujoco.mj_id2name(model, mujoco.mjtObj.mjOBJ_ACTUATOR, aid), joint=joint,
                           control_range=model.actuator_ctrlrange[aid].tolist(),
                           effort_range=[-float(model.actuator_gear[aid, 0]), float(model.actuator_gear[aid, 0])],
                           gear=model.actuator_gear[aid].tolist(), neutral=0, fault='zero-active-effort',
                           encoding=VERSION, readout=readout(k), position_readout=False, decode_tau_s=.02,
                           conduction_delay_s=round(k * CONDUCTION_DELAY_S, 6)))
    sensor_list = sensors(receptors)
    io = dict(schema_version=1, digest_encoding='embodiment-binary-v1', mapping_version=VERSION,
              sensors=sensor_list, output_names=list(OUTPUTS), sensory_base=4096, output_base=16384, dt_us=2000,
              transducer=transducer(),
              neural_sensory_names=['in.' + c['id'] for c in receptors], neural_output_names=list(OUTPUTS))
    io['digest'] = digest(io)
    me = Path(__file__)
    record = dict(schema_version=1, digest_encoding='embodiment-binary-v1', compiler='embodiment-ciona-v1',
                  profile_id=PROFILE, variant_id='ryan2016-larva-v1', fidelity='functional-surrogate',
                  exact_replica='designed body; not a measured animal',
                  controller_transfer=VERSION + '; Ryan et al. 2016 connectome network; native MuJoCo engineering body, '
                                                'calibration unvalidated',
                  source='scripts/embodiment_ciona.py:build',
                  source_digest=digest([sha(ROOT / 'scripts/embodiment.py'), sha(me)]),
                  policy_digest=sha(POLICY), io=io, actuators=motors,
                  native_mjcf_sha256=hashlib.sha256((xml + '\n').encode()).hexdigest(),
                  source_licence='repository-original', assumptions='scripts/embodiment_ciona.py (module docstring)',
                  timestep_s=float(model.opt.timestep), scale=SCALE, body_length_m=s(2 * TRUNK_HALF[0] + TAIL_LENGTH),
                  total_mass_kg=float(sum(model.body_mass)), scene=scene(), bodies=[], joints=[], geoms=[],
                  constraints=[])
    for bid in range(1, model.nbody):
        record['bodies'].append(dict(name=mujoco.mj_id2name(model, mujoco.mjtObj.mjOBJ_BODY, bid),
                                     parent=int(model.body_parentid[bid]), position=model.body_pos[bid].tolist(),
                                     quaternion_wxyz=model.body_quat[bid].tolist(),
                                     world_position=data.xpos[bid].tolist(), mass_kg=float(model.body_mass[bid]),
                                     com_m=model.body_ipos[bid].tolist(),
                                     diagonal_inertia_kgm2=model.body_inertia[bid].tolist()))
    for jid in range(model.njnt):
        record['joints'].append(dict(name=mujoco.mj_id2name(model, mujoco.mjtObj.mjOBJ_JOINT, jid),
                                     body=int(model.jnt_bodyid[jid]), type=int(model.jnt_type[jid]),
                                     position=model.jnt_pos[jid].tolist(), axis=model.jnt_axis[jid].tolist(),
                                     range=model.jnt_range[jid].tolist(), limited=bool(model.jnt_limited[jid]),
                                     stiffness=float(model.jnt_stiffness[jid])))
    for gid in range(model.ngeom):
        record['geoms'].append(dict(name=mujoco.mj_id2name(model, mujoco.mjtObj.mjOBJ_GEOM, gid),
                                    body=int(model.geom_bodyid[gid]), type=int(model.geom_type[gid]),
                                    position=model.geom_pos[gid].tolist(), quaternion_wxyz=model.geom_quat[gid].tolist(),
                                    half_size_m=model.geom_size[gid].tolist(), rgba=model.geom_rgba[gid].tolist(),
                                    collision=bool(model.geom_contype[gid] or model.geom_conaffinity[gid])))
    record['digest'] = digest(record)
    config = dict(num_sensory_neurons=len(sensor_list), num_output_neurons=len(OUTPUTS), num_hidden_layers=1,
                  num_hidden_per_layer_initial=len(receptors), max_total_neurons=4096, growth_enabled=False)
    return xml, record, config


def receptors_from(network_path):
    """Receptor cells, in transducer order, from a converted sparse document."""
    import json
    with open(network_path) as f:
        doc = json.load(f)
    cells = {n['id']: n for n in doc['neurons']}
    out = []
    for n in doc['neurons']:
        if n.get('role') == 'sensory':
            c = cells[n['drives']]
            out.append({'id': c['id'], 'class': c['class'], 'side': c.get('side'), 'cilium': c.get('cilium', '')})
    return out


def main():
    import argparse
    import json
    from embodiment import OUT, ROOT
    parser = argparse.ArgumentParser(description='Generate the ciona_tadpole embodiment (pinned MuJoCo env).')
    parser.add_argument('--network', required=True, help='converted sparse document (ciona-connectome convert)')
    parser.add_argument('--check', action='store_true')
    args = parser.parse_args()
    xml, record, config = compile_record(receptors_from(args.network))
    products = {OUT / f'{PROFILE}.xml': xml + '\n',
                OUT / f'{PROFILE}.json': json.dumps(record, indent=2, allow_nan=False) + '\n',
                OUT / f'{PROFILE}.config.json': json.dumps(config, indent=2) + '\n'}
    stale = []
    for path, text in products.items():
        if args.check:
            if not path.exists() or path.read_text() != text:
                stale.append(str(path.relative_to(ROOT)))
        else:
            path.write_text(text)
    if stale:
        raise SystemExit('stale ciona embodiment: ' + ', '.join(stale))
    print(json.dumps(dict(profile=PROFILE, sensors=len(record['io']['sensors']), actuators=len(record['actuators']),
                          total_mass_kg=record['total_mass_kg'], io_digest=record['io']['digest'],
                          digest=record['digest'], verified=args.check)))


if __name__ == '__main__':
    main()
