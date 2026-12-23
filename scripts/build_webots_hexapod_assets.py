#!/usr/bin/env python3
# SPDX-FileCopyrightText: masterkiga
# SPDX-License-Identifier: MIT
#
# Licensed under the MIT License. See LICENSE in the project root.
"""Webots HexapodRobot.proto for the legacy controller, on the Freenove twin.

The legacy-controller proto (``webots_world/protos/HexapodRobot.proto``, used
by ``hexapod_neuroworld.wbt``, ``multi_neuroworld_test.wbt`` and
``run_multi_robot_webots.sh``) is generated from the same constants as the
MuJoCo, Isaac and native Webots twins (``embodiment_legacy.HEX_*``): the
Freenove Big Hexapod's chassis, leg mounts, 33/90/110 mm links, link masses,
MG996R-class servos and head sensors.

Leg frames follow the twin's MJCF: each leg frame is yawed so the leg points
along +y (left) or -y (right); coxa about z, femur and tibia about the leg
frame's x. The built pose is the servos' 90 degree calibration pose (coxa
radial, femur horizontal, tibia vertical), joint position 0, with the
servos' 0..180 degree span as +-pi/2. So a joint angle means the same in
every engine and on the real robot, and the legacy DeviceMapper's linear map
onto [minPosition, maxPosition] matches the shared decoder's control range.

  python3 scripts/regenerate_simulator_assets.py          # writes it
  python3 scripts/regenerate_simulator_assets.py --check  # verifies it
"""
import math
from pathlib import Path
import sys

sys.path.insert(0, str(Path(__file__).resolve().parent))
from embodiment_legacy import (  # noqa: E402
    HEX_CHASSIS, HEX_HEAD, HEX_LINK_MASS, HEX_LINKS, HEX_MOUNTS, HEX_SERVO)
from webots_content_upgrade import WORLD_HEADER  # noqa: E402

ROWS = (('f', 'front'), ('m', 'mid'), ('r', 'rear'))
SIDES = (('l', 'Left', 1), ('r', 'Right', -1))
JOINTS = ('coxa', 'femur', 'tibia')
FOOT_RADIUS = 0.008
FOOT_MASS = 0.010
# Twin camera: Raspberry Pi camera, 41.4 deg vertical on a 32 x 24 retina;
# Webots' fieldOfView is horizontal.
CAMERA_SIZE = (32, 24)
CAMERA_VFOV = math.radians(41.4)
SONAR_REACH_M = 3.0


def f(v):
    """Fixed-point number, no negative zero."""
    text = f'{v:.4f}'
    return '0.0000' if text == '-0.0000' else text


def leg_frame(side_sign, row):
    """Mount position and frame yaw of one leg, as the MJCF twin builds it."""
    mx, my, yaw = HEX_MOUNTS[row]
    return mx, side_sign * my, side_sign * yaw - side_sign * math.pi / 2


def motor(name, sensor, pad):
    r = HEX_SERVO['range']
    return (f'{pad}device [\n'
            f'{pad}  RotationalMotor {{\n'
            f'{pad}    name "{name}"\n'
            f'{pad}    minPosition {f(-r)}\n'
            f'{pad}    maxPosition {f(r)}\n'
            f'{pad}    maxVelocity {f(HEX_SERVO["speed"])}\n'
            f'{pad}    maxTorque {f(HEX_SERVO["effort"])}\n'
            f'{pad}  }}\n'
            f'{pad}  PositionSensor {{\n'
            f'{pad}    name "{sensor}"\n'
            f'{pad}  }}\n'
            f'{pad}]\n')


def link_box(center, size, pad, appearance):
    return (f'{pad}Pose {{\n'
            f'{pad}  translation {" ".join(f(v) for v in center)}\n'
            f'{pad}  children [\n'
            f'{pad}    Shape {{\n'
            f'{pad}      appearance {appearance}\n'
            f'{pad}      geometry Box {{\n'
            f'{pad}        size {" ".join(f(v) for v in size)}\n'
            f'{pad}      }}\n'
            f'{pad}    }}\n'
            f'{pad}  ]\n'
            f'{pad}}}\n')


def bounds(center, size, mass, pad):
    # Collision boxes are thicker than the acrylic links: light, long and
    # thin boxes trip Webots' inertia warnings.
    return (f'{pad}boundingObject Pose {{\n'
            f'{pad}  translation {" ".join(f(v) for v in center)}\n'
            f'{pad}  children [\n'
            f'{pad}    Box {{\n'
            f'{pad}      size {" ".join(f(v) for v in size)}\n'
            f'{pad}    }}\n'
            f'{pad}  ]\n'
            f'{pad}}}\n'
            f'{pad}physics Physics {{\n'
            f'{pad}  density -1\n'
            f'{pad}  mass {f(mass)}\n'
            f'{pad}}}\n')


def leg(index, side, side_name, s, row, row_name, first):
    coxa, femur, tibia = HEX_LINKS
    mx, my, yaw = leg_frame(s, row)
    names = [f'hex_o_{3 * index + j:03d}_{side}{row}_{JOINTS[j]}' for j in range(3)]
    sensors = [f'hex_s_{3 * index + j:02d}_{side}{row}_{JOINTS[j]}' for j in range(3)]
    foot = f'hex_s_{18 + index:02d}_{side}{row}_foot'
    leg_app = ('DEF HEX_LEG_APP PBRAppearance {\n'
               '                        # Black acrylic leg links and servo brackets.\n'
               '                        baseColor 0.006 0.006 0.007\n'
               '                        roughness 0.34\n'
               '                        metalness 0.03\n'
               '                      }') if first else 'USE HEX_LEG_APP'
    foot_app = ('DEF HEX_FOOT_APP PBRAppearance {\n'
                '                                    baseColor 0.13 0.14 0.15\n'
                '                                    roughness 0.68\n'
                '                                    metalness 0.02\n'
                '                                  }') if first else 'USE HEX_FOOT_APP'
    p = ' ' * 6
    out = [f'{p}# {side_name}-{row_name} leg\n',
           f'{p}Pose {{\n',
           f'{p}  translation {f(mx)} {f(my)} 0.0000\n',
           f'{p}  rotation 0 0 1 {f(yaw)}\n',
           f'{p}  children [\n',
           f'{p}    HingeJoint {{\n',
           f'{p}      jointParameters HingeJointParameters {{\n',
           f'{p}        anchor 0 0 0\n',
           f'{p}        axis 0 0 1\n',
           f'{p}      }}\n',
           motor(names[0], sensors[0], p + '      '),
           f'{p}      endPoint Solid {{\n',
           f'{p}        name "hex_{side}{row}_coxa_link"\n',
           f'{p}        children [\n',
           link_box((0, s * coxa / 2, 0), (0.016, coxa, 0.016), p + '          ', leg_app),
           f'{p}          HingeJoint {{\n',
           f'{p}            jointParameters HingeJointParameters {{\n',
           f'{p}              anchor 0 {f(s * coxa)} 0\n',
           f'{p}              axis 1 0 0\n',
           f'{p}            }}\n',
           motor(names[1], sensors[1], p + '            '),
           f'{p}            endPoint Solid {{\n',
           f'{p}              translation 0 {f(s * coxa)} 0\n',
           f'{p}              name "hex_{side}{row}_femur_link"\n',
           f'{p}              children [\n',
           link_box((0, s * femur / 2, 0), (0.014, femur, 0.014), p + '                ', 'USE HEX_LEG_APP'),
           f'{p}                HingeJoint {{\n',
           f'{p}                  jointParameters HingeJointParameters {{\n',
           f'{p}                    anchor 0 {f(s * femur)} 0\n',
           f'{p}                    axis 1 0 0\n',
           f'{p}                  }}\n',
           motor(names[2], sensors[2], p + '                  '),
           f'{p}                  endPoint Solid {{\n',
           f'{p}                    translation 0 {f(s * femur)} 0\n',
           f'{p}                    name "hex_{side}{row}_tibia_link"\n',
           f'{p}                    children [\n',
           link_box((0, 0, -tibia / 2), (0.012, 0.012, tibia), p + '                      ', 'USE HEX_LEG_APP'),
           f'{p}                      TouchSensor {{\n',
           f'{p}                        translation 0 0 {f(-tibia)}\n',
           f'{p}                        name "{foot}"\n',
           f'{p}                        type "bumper"\n',
           f'{p}                        children [\n',
           f'{p}                          Shape {{\n',
           f'{p}                            appearance {foot_app}\n',
           f'{p}                            geometry Sphere {{\n',
           f'{p}                              radius {f(FOOT_RADIUS)}\n',
           f'{p}                            }}\n',
           f'{p}                          }}\n',
           f'{p}                        ]\n',
           f'{p}                        boundingObject Sphere {{\n',
           f'{p}                          radius {f(FOOT_RADIUS)}\n',
           f'{p}                        }}\n',
           f'{p}                        physics Physics {{\n',
           f'{p}                          density -1\n',
           f'{p}                          mass {f(FOOT_MASS)}\n',
           f'{p}                        }}\n',
           f'{p}                      }}\n',
           f'{p}                    ]\n',
           bounds((0, 0, -tibia / 2), (0.030, 0.030, tibia), HEX_LINK_MASS[2] - FOOT_MASS, p + '                    '),
           f'{p}                  }}\n',
           f'{p}                }}\n',
           f'{p}              ]\n',
           bounds((0, s * femur / 2, 0), (0.030, femur, 0.030), HEX_LINK_MASS[1], p + '              '),
           f'{p}            }}\n',
           f'{p}          }}\n',
           f'{p}        ]\n',
           bounds((0, s * coxa / 2, 0), (0.024, coxa, 0.030), HEX_LINK_MASS[0], p + '        '),
           f'{p}      }}\n',
           f'{p}    }}\n',
           f'{p}  ]\n',
           f'{p}}}\n']
    return ''.join(out)


def build_proto():
    half = HEX_CHASSIS['half']
    size = ' '.join(f(2 * v) for v in half)
    sx, sy, sz = HEX_HEAD['sonar']
    cx, cy, cz = HEX_HEAD['camera']
    w, h = CAMERA_SIZE
    hfov = 2 * math.atan(math.tan(CAMERA_VFOV / 2) * w / h)
    sonar_table = f'          0.0000 1000 0\n          {f(SONAR_REACH_M)} 0 0\n'
    sonars = ''.join(
        f'      DistanceSensor {{\n'
        f'        translation {f(sx)} {f(sign * sy)} {f(sz)}\n'
        f'        name "hex_s_{27 + i}_ultrasonic_{side}"\n'
        f'        type "sonar"\n'
        f'        numberOfRays 3\n'
        f'        aperture 0.2618\n'
        f'        lookupTable [\n{sonar_table}        ]\n'
        f'      }}\n'
        for i, (side, sign) in enumerate((('left', 1), ('right', -1))))
    legs = ''.join(leg(3 * si + ri, side, side_name, s, row, row_name, si == 0 and ri == 0) + '\n'
                   for si, (side, side_name, s) in enumerate(SIDES)
                   for ri, (row, row_name) in enumerate(ROWS))
    plates = ''.join(
        f'      Pose {{\n'
        f'        translation 0 0 {f(z)}\n'
        f'        children [\n'
        f'          Shape {{\n'
        f'            appearance USE HEX_BODY_APP\n'
        f'            geometry Cylinder {{\n'
        f'              radius 0.1100\n'
        f'              height 0.0060\n'
        f'            }}\n'
        f'          }}\n'
        f'        ]\n'
        f'      }}\n'
        for z in (half[2], -half[2]))
    sonar_app = ('DEF HEX_SONAR_APP PBRAppearance { baseColor 0.78 0.80 0.82 roughness 0.30 metalness 0.70 }',
                 'USE HEX_SONAR_APP')
    transducers = ''.join(
        f'      Pose {{ translation {f(sx + 0.001)} {f(sign * sy)} {f(sz)} rotation 0 1 0 1.5708 '
        f'children [ Shape {{ appearance {app} geometry Cylinder {{ radius 0.0080 height 0.0120 }} }} ] }}\n'
        for sign, app in zip((1, -1), sonar_app))
    return f'''{WORLD_HEADER}
# Generated by scripts/build_webots_hexapod_assets.py from the Freenove twin
# constants (scripts/embodiment_legacy.py HEX_*): do not edit by hand.
# Freenove Big Hexapod (FNK0052) for the legacy nao_nn_controller_uds path:
# chassis {size} m, legs mounted as on the kit, 33/90/110 mm links, joint
# position 0 = the servos' 90 degree calibration pose (coxa radial, femur
# horizontal, tibia vertical), +-pi/2 = the servos' 0..180 degree span.

PROTO HexapodRobot [
  field SFVec3f     translation 0 0 {f(HEX_CHASSIS["spawn"])}
  field SFRotation  rotation 0 0 1 0
  field SFString    name "hexapod_robot"
  field SFString    controller "nao_nn_controller_uds"
  field MFString    controllerArgs [
    "NM_BRAINS=default"
    "NM_SENSORS_default=^hex_s_[0-9]{{2}}_.*$"
    "NM_ACTUATORS_default=^hex_o_[0-9]{{3}}_.*$"
  ]
  field MFNode      extensionSlot [ ]
]
{{
  Robot {{
    translation IS translation
    rotation IS rotation
    name IS name
    controller IS controller
    controllerArgs IS controllerArgs
    customData "{{\\"network\\":\\"../../network_hexapod.json\\",\\"config\\":\\"../configs/config_hexapod_webots.json\\"}}"
    children [
      Shape {{
        appearance DEF HEX_BODY_APP PBRAppearance {{
          # Black acrylic chassis.
          baseColor 0.005 0.005 0.006
          roughness 0.32
          metalness 0.02
        }}
        geometry Box {{
          size {size}
        }}
      }}
{plates}      # Head: HC-SR04 (two transducers 26 mm apart) and the Pi camera.
      Pose {{
        translation {f(sx - 0.012)} 0 {f(sz)}
        children [
          Shape {{
            appearance PBRAppearance {{
              baseColor 0.10 0.20 0.45
              roughness 0.50
              metalness 0.05
            }}
            geometry Box {{
              size 0.0240 0.0480 0.0240
            }}
          }}
        ]
      }}
{transducers}      Camera {{
        translation {f(cx)} {f(cy)} {f(cz)}
        name "hex_s_26_head_camera"
        width {w}
        height {h}
        fieldOfView {f(hfov)}
      }}
{sonars}      Accelerometer {{
        name "hex_s_24_body_accel"
      }}
      Gyro {{
        name "hex_s_25_body_gyro"
      }}

{legs}      Group {{
        children IS extensionSlot
      }}
    ]
    boundingObject Box {{
      size {size}
    }}
    physics Physics {{
      density -1
      mass {f(HEX_CHASSIS["mass"])}
    }}
  }}
}}
'''


if __name__ == '__main__':
    sys.stdout.write(build_proto())
