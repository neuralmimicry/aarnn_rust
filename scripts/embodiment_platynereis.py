# SPDX-FileCopyrightText: masterkiga
# SPDX-License-Identifier: MIT
#
# Licensed under the MIT License. See LICENSE in the project root.
"""Platynereis dumerilii 72 hpf larva (``platynereis_larva``, v1).

A designed engineering body for the larva's whole-body connectome
(docs/connectome-explorer/platynereis-larva.md); not a measured animal or a
calibrated hydrodynamic model.

Scale (dynamic similarity). The larva is ~190 um long, so its real masses
(~1e-9 kg) and inertias (~1e-17 kg m^2) are below MuJoCo's minimum. The model
is the larva at 1000:1 in a dynamically similar fluid: one model metre is one
real millimetre, time is not scaled, viscosity is x 1e6 (1e-3 -> 1e3 Pa s)
and gravity x 1e3 (9.81e3 m/s^2). Then the Reynolds number (~0.1), the
inertial-to-viscous time ratios and the settling-to-swimming speed ratio are
the real larva's, model speeds in m/s read as real mm/s, and forces are
x 1e12 (torques x 1e15) the real ones. Real time constants are kept: the
inertial relaxation m / (6 pi mu R) is ~2 ms, so the body is overdamped at
the 2 ms frame, as a low-Reynolds-number swimmer is.

Fluid: MuJoCo's ellipsoid fluid model (``fluidshape="ellipsoid"``), whose
viscous terms reproduce Stokes translational (6 pi mu R v) and rotational
(8 pi mu R^3 w) drag of a sphere within 0.5 % at this scale and the 2 ms
implicitfast step (check in the doc). The engine applies no buoyancy, so each
body's ``gravcomp`` is the sea-water/body density ratio: its net weight is the
buoyant weight (rho_body - rho_water) V g at its centre of mass. The trunk
(yolk) is denser than the episphere, so the larva is bottom-heavy.

Mechanics (design values, real units in brackets):

* episphere (head, free root): ellipsoid, half axes 0.058 x 0.056 x 0.062 m
  [58 x 56 x 62 um], density 1030 kg/m^3; the prototroch ring at its
  posterior edge (x = 0);
* trunk (three segments and pygidium): ellipsoid 0.068 x 0.050 x 0.056 m
  [68 x 50 x 56 um], density 1060 kg/m^3, on two hinges at the prototroch
  plane: ``trunk_pitch`` (about y; +q lifts the trunk dorsally: dorsal
  longitudinal muscles) and ``trunk_yaw`` (about z; +q swings the trunk to
  the right: right longitudinal muscles), each with a passive restoring
  stiffness; the longitudinal muscles act as torque motors;
* six parapodial chaetal bundles (segments 1-3, left/right), capsules
  0.080 m [80 um] long on ``chaeta_<seg><side>`` hinges, folded backwards at
  rest; the parapodial muscles extend them (startle posture), which raises
  drag;
* ciliary bands are body-fixed force generators (scene ``larva.cilia``):
  prototroch (12 sectors), metatroch, akrotroch, crescent cell and paratrochs
  I-III (8 sectors each). Each sector pushes the body forward (the effective
  stroke runs posteriorly) with a circumferential component that spins the
  larva about its long axis; the prototroch thrust is tilted 15 degrees
  dorsally, so the velocity is off the spin axis and the path is a helix.
  Nominal values give ~0.6 mm/s and one turn per ~0.75 s (Jékely et al. 2008:
  one turn every 0.6-0.9 s; swimming speed is an engineering target).

Ciliated cells are graded outputs whose release is closure (arrest) drive:
``beat = aarnn_embodiment::larva::beat_factor(release)`` multiplies the sector
force (1 at rest, 0 when arrested, up to ``max_beat`` under serotonergic
drive). Muscles drive the joints from their mean activation.

IO contract (``platynereis-larva-v1``): ten transducer channels whose names
the connectome conversion binds onto sensory neurons
(configs/connectomes/platynereis_72hpf.toml), and body output channels
(muscle drives and ciliary sectors) filled by the closed-loop trials from the
effector cells (tools/platynereis, ``platynereis-trials``).
"""
import math

PROFILE = 'platynereis_larva'
ALIASES = (PROFILE, 'platynereis', 'platynereis_dumerilii', 'nereid_larva')
VERSION = 'platynereis-larva-v1'

# Dynamic similarity, model per real.
LENGTH = 1000.0
VISCOSITY_PA_S = 1.0e-3 * LENGTH ** 2
GRAVITY = 9.81 * LENGTH
WATER_DENSITY = 1025.0

HEAD = dict(centre=(.032, 0., .004), half=(.058, .056, .062), density=1030.0)
TRUNK = dict(centre=(-.060, 0., -.004), half=(.068, .050, .056), density=1060.0)
# Joint stiffness (N m/rad) and muscle torque (N m) of the trunk hinges; the
# trunk's rotational drag about the hinge is ~10 N m s, so tau ~ 0.1 s.
BEND = dict(range=.6, stiffness=60., damping=.5, torque=30.)
# Parapodia: (segment, x of the base) and the lateral offset of the base.
PARAPODIA = (('sg1', -.030), ('sg2', -.060), ('sg3', -.090))
PARAPOD_Y = .044
CHAETA = dict(length=.080, radius=.004, density=1060.0, range=1.3, stiffness=4., damping=.05, torque=6.)
JOINTS = ('trunk_pitch', 'trunk_yaw') + tuple(f'chaeta_{s}{side}' for s, _ in PARAPODIA for side in 'lr')

# Ciliary bands: (band, body, x, radius, sectors, axial force N, tangential N).
# Totals give ~0.6 m/s (model) = 0.6 mm/s (real) and ~8.4 rad/s spin; the
# calibration is in the doc (scripts/qa/platynereis_body_calibration.py).
SPIN = -1.0          # rotation about -x (clockwise viewed from the front)
THRUST_TILT = math.radians(15.0)
BANDS = (
    ('prototroch', 'head', -.004, .060, 12, 1700.0, 1700.0),
    ('akrotroch', 'head', .080, .030, 4, 60.0, 12.0),
    ('crescent', 'head', .060, .045, 1, 25.0, 0.0),
    ('metatroch', 'trunk', -.010, .054, 4, 95.0, 70.0),
    ('paratroch_I', 'trunk', -.045, .052, 8, 350.0, 190.0),
    ('paratroch_II', 'trunk', -.075, .046, 8, 350.0, 190.0),
    ('paratroch_III', 'trunk', -.110, .030, 8, 190.0, 70.0),
)
CILIA = dict(max_beat=1.5, rest_release=.30, arrest_release=.80)

# Eyes: (channel, axis in the head frame, cos exponent). Adult-eye cups open
# dorsolaterally (anterior pair forward, posterior pair backward); the
# eyespots, one pigment cell each, look laterally and are narrower.
EYES = (
    ('platy_s_00_eye_al', (.45, .70, .55), 2.0),
    ('platy_s_01_eye_ar', (.45, -.70, .55), 2.0),
    ('platy_s_02_eye_pl', (-.35, .70, .62), 2.0),
    ('platy_s_03_eye_pr', (-.35, -.70, .62), 2.0),
    ('platy_s_04_eyespot_l', (.35, .94, 0.), 4.0),
    ('platy_s_05_eyespot_r', (.35, -.94, 0.), 4.0),
)
COLUMN = dict(height=40.0, half_width=12.0, spawn_z=20.0)

SKIN = [.86, .80, .62, .55]
YOLK = [.93, .70, .35, .9]
CILIA_RGBA = [.75, .85, .95, .6]
PIGMENT = [.12, .06, .04, 1]


def _unit(v):
    n = math.sqrt(sum(x * x for x in v))
    return [round(x / n, 6) + 0. for x in v]


def generators():
    """Body-fixed ciliary force generators (body frames, model units)."""
    out = []
    for band, body, x, r, n, fa, ft in BANDS:
        for k in range(n):
            phi = 2 * math.pi * k / n if n > 1 else 0.
            # Azimuth from dorsal (+z) towards left (+y).
            y, z = r * math.sin(phi), r * math.cos(phi)
            # The prototroch's thrust is tilted dorsally by THRUST_TILT, so the
            # swimming velocity is off the spin axis and the path is a helix.
            tilt = THRUST_TILT if band == 'prototroch' else 0.
            axial = fa / n
            tangent = (0., -math.cos(phi), math.sin(phi))
            tang = SPIN * ft / n
            force = [axial * math.cos(tilt), tang * tangent[1], tang * tangent[2] + axial * math.sin(tilt)]
            out.append(dict(id=f'{band}_s{k:02}', band=band, body=body,
                            point_m=[round(x, 6), round(y, 6) + 0., round(z, 6) + 0.],
                            force_n=[round(v, 6) + 0. for v in force],
                            azimuth_rad=round(phi, 6)))
    return out


def output_names():
    """Body output channels: muscle drives, then ciliary sectors."""
    # +q first in each antagonist pair (see the joint conventions above).
    names = ['platy_o_00_trunk_pitch_dorsal', 'platy_o_01_trunk_pitch_ventral',
             'platy_o_02_trunk_yaw_right', 'platy_o_03_trunk_yaw_left']
    for s, _ in PARAPODIA:
        for side in 'lr':
            names.append(f'platy_o_{len(names):02}_chaeta_{s}{side}')
    for g in generators():
        names.append(f'platy_o_{len(names):02}_{g["id"]}')
    return names


def readout(joint):
    """Muscle readouts on the body output channels (antagonistic bends)."""
    if joint == 'trunk_pitch':
        return [dict(channel=0, coefficient=1.0), dict(channel=1, coefficient=-1.0)]
    if joint == 'trunk_yaw':
        return [dict(channel=2, coefficient=1.0), dict(channel=3, coefficient=-1.0)]
    i = JOINTS.index(joint) - 2
    return [dict(channel=4 + i, coefficient=1.0)]


def sensors():
    common = dict(units='normalised', range=[0, 1], rate_hz=500, missing='fault-disarm')
    out = []
    for name, axis, exponent in EYES:
        out.append(dict(name=name, kind='legacy-larva-eye', body='head', direction=_unit(axis), directivity=exponent,
                        mode='rhabdomeric', **common))
    out.append(dict(name='platy_s_06_cprc_uv', kind='legacy-larva-uv', body='head', mode='ciliary', **common))
    out.append(dict(name='platy_s_07_cprc_pressure', kind='legacy-larva-pressure', body='head', mode='on', **common))
    out.append(dict(name='platy_s_08_vibration_l', kind='legacy-larva-vibration', body='head', mode='left', **common))
    out.append(dict(name='platy_s_09_vibration_r', kind='legacy-larva-vibration', body='head', mode='right', **common))
    return out


def transducer():
    return dict(version=VERSION, tau_s=.02, stale_s=.1,
                readout='muscles: torque from mean effector activation (antagonist pairs); cilia: '
                        'force x beat_factor(mean ciliated-cell release) per band sector',
                neutral='no effector activity: resting ciliary beating, relaxed muscles; a disarmed body sinks passively',
                fidelity='designed engineering body; dynamically similar 1000:1; no biological calibration claim')


def habitat():
    """Scene record ``larva`` (aarnn_embodiment::larva::Habitat)."""
    return dict(version=VERSION, surface_z_m=COLUMN['height'],
                light=dict(direction=[0., 0., -1.], cyan=.8, uv=0., schedule=[]),
                pressure=dict(threshold_mbar=10., saturation_mbar=110., adaptation_tau_s=30.),
                pressure_steps=[], vibration=[], uv_tau_s=5., transducer_tau_s=.02,
                cilia=dict(generators=generators(), **CILIA))


def scene():
    """Water column: a 40 x 24 x 24 mm (real) sea-water cuvette seen at 1000:1."""
    h, w = COLUMN['height'], COLUMN['half_width']
    objects = []
    for k, (x, y, sx, sy) in enumerate(((w, 0, .2, 2 * w), (-w, 0, .2, 2 * w), (0, w, 2 * w, .2), (0, -w, 2 * w, .2))):
        objects.append(dict(id=f'cuvette_wall_{k}', shape='box', position=[x, y, h / 2], size=[sx, sy, h],
                            colour=[.80, .90, .95], material='glass', collision=False, cue='none', radius=0., strength=0.,
                            yaw=0.))
    objects.append(dict(id='water_volume', shape='box', position=[0, 0, h / 2], size=[2 * w, 2 * w, h],
                        colour=[.05, .25, .45], material='water', collision=False, cue='none', radius=0., strength=0., yaw=0.))
    return dict(habitat_id='sea_water_column', title='Sea-water column (cuvette) for the Platynereis larva',
                substrate=[.55, .52, .45], cues=['directional light', 'UV', 'hydrostatic pressure', 'water vibration'],
                objects=objects, half_extent_m=w,
                scientific_status=('engineering proxies of laboratory assays: directional light, non-directional UV, '
                                   'pressure steps and vibration; Stokes-regime fluid at 1000:1 dynamic similarity'),
                larva=habitat())


def build(element, base_world):
    """MJCF root of the larva in its water column."""
    root, world = base_world(PROFILE)
    option = root.find('option')
    option.set('gravity', f'0 0 -{GRAVITY}')
    option.set('density', str(WATER_DENSITY))
    option.set('viscosity', str(VISCOSITY_PA_S))
    world.find("geom[@name='ground']").set('size', f'{COLUMN["half_width"] * 2} {COLUMN["half_width"] * 2} .1')
    light = world.find('light')
    light.set('pos', f'0 0 {COLUMN["height"] + 10}')
    light.set('directional', 'true')
    actuators = element(root, 'actuator')

    def collide(geom):
        geom.set('contype', '2')
        geom.set('conaffinity', '1')
        geom.set('fluidshape', 'ellipsoid')
        return geom

    def decor(body, name, shape, pos, size, rgba, **kw):
        # Massless, non-colliding illustration (group 2).
        if pos is not None:
            kw['pos'] = pos
        return element(body, 'geom', name=name, type=shape, size=size, rgba=rgba, mass=0, contype=0,
                       conaffinity=0, group=2, **kw)

    def motor(joint, torque):
        element(actuators, 'motor', name=joint, joint=joint, ctrlrange=[-1, 1], gear=[torque])

    head = element(world, 'body', name='head', pos=[0, 0, COLUMN['spawn_z']],
                   gravcomp=round(WATER_DENSITY / HEAD['density'], 6))
    element(head, 'freejoint', name='root')
    collide(element(head, 'geom', name='head_collision', type='ellipsoid', pos=list(HEAD['centre']),
                    size=list(HEAD['half']), density=HEAD['density'], rgba=SKIN))
    for side, sign in (('left', 1), ('right', -1)):
        for k, (x, z) in enumerate(((.055, .040), (.030, .046))):
            decor(head, f'eye_{side}_{k}', 'sphere', [x, sign * .030, z], [.006], PIGMENT)
        decor(head, f'eyespot_{side}', 'sphere', [.020, sign * .052, .002], [.004], [.6, .1, .05, 1])
    decor(head, 'apical_tuft', 'capsule', None, [.002], CILIA_RGBA, fromto=[.088, 0, .004, .110, 0, .004])
    for band, body, x, r, *_ in BANDS:
        if body == 'head' and band != 'crescent':
            decor(head, f'band_{band}', 'cylinder', [x, 0, .002], [r + .004, .003], CILIA_RGBA, zaxis=[1, 0, 0])
    # Both bending hinges sit at the prototroch plane on the trunk body.
    trunk = element(head, 'body', name='trunk', pos=[0, 0, 0], gravcomp=round(WATER_DENSITY / TRUNK['density'], 6))
    for joint, axis in (('trunk_pitch', [0, 1, 0]), ('trunk_yaw', [0, 0, 1])):
        element(trunk, 'joint', name=joint, axis=axis, range=[-BEND['range'], BEND['range']],
                stiffness=BEND['stiffness'], damping=BEND['damping'], armature=1e-4)
    collide(element(trunk, 'geom', name='trunk_collision', type='ellipsoid', pos=list(TRUNK['centre']),
                    size=list(TRUNK['half']), density=TRUNK['density'], rgba=SKIN))
    decor(trunk, 'yolk', 'ellipsoid', [-.050, 0, -.004], [.040, .032, .036], YOLK)
    for band, body, x, r, *_ in BANDS:
        if body == 'trunk':
            decor(trunk, f'band_{band}', 'cylinder', [x, 0, -.004], [r + .003, .003], CILIA_RGBA, zaxis=[1, 0, 0])
    motor('trunk_pitch', BEND['torque'])
    motor('trunk_yaw', BEND['torque'])
    c = CHAETA
    for seg, x in PARAPODIA:
        for side, sign in (('l', 1), ('r', -1)):
            link = element(trunk, 'body', name=f'chaeta_{seg}{side}_link', pos=[x, sign * PARAPOD_Y, -.004],
                           gravcomp=round(WATER_DENSITY / c['density'], 6))
            # +q extends the bundle from folded backwards to lateral on both sides.
            element(link, 'joint', name=f'chaeta_{seg}{side}', axis=[0, 0, sign], range=[0, c['range']],
                    stiffness=c['stiffness'], damping=c['damping'], armature=1e-5)
            collide(element(link, 'geom', name=f'chaeta_{seg}{side}_collision', type='capsule',
                            fromto=[0, 0, 0, -c['length'], 0, 0], size=[c['radius']], density=c['density'],
                            rgba=[.9, .9, .85, .9]))
            motor(f'chaeta_{seg}{side}', c['torque'])
    order = [a.get('joint') for a in actuators]
    if tuple(order) != JOINTS:
        raise ValueError(f'platynereis actuator order {order} differs from the IO contract')
    return root
