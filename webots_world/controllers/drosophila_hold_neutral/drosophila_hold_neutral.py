#!/usr/bin/env python3
# SPDX-FileCopyrightText: masterkiga
# SPDX-License-Identifier: MIT
#
# Licensed under the MIT License. See LICENSE in the project root.
"""Hold-neutral test controller for the DrosophilaMelanogaster PROTO.

Holds every motor at its initial (neutral) joint angle and reports joint drift. It
produces no gait or behaviour: it only keeps the pose, for body stability and physics
cost tests.

controllerArgs (all optional):
  mode=hold        position control at the neutral angle (default)
  mode=pd          torque control, as muscles will drive the joints (motors in force mode,
                   no motor constraint rows): tau = -pd_gain * maxTorque * (q - q0), capped
                   at torque_frac * maxTorque; the joint dampers supply the damping
  mode=passive     leg, neck and abdomen motors off (setTorque(0)); only the passive
                   joint springs and dampers act
  The kinematic wings are always held folded by position control.
  torque_frac=0.25 available torque as a fraction of each motor's maxTorque
  pd_gain=2        proportional gain per radian, as a fraction of maxTorque (pd mode)
  step_ms=32       controller step (pd mode uses the basic time step)
  report_s=30      period of the HOLD_JSON drift report
"""

import json
import math
import sys

from controller import Node, Robot

ARGS = dict(a.split("=", 1) for a in sys.argv[1:] if "=" in a)
MODE = ARGS.get("mode", "hold")
FRAC = float(ARGS.get("torque_frac", "0.25"))
STEP = int(ARGS.get("step_ms", "32"))
GAIN = float(ARGS.get("pd_gain", "2"))
REPORT = float(ARGS.get("report_s", "30"))
WING = ("lw_", "rw_")


def main():
    robot = Robot()
    base = int(robot.getBasicTimeStep())
    motors = {}
    sensors = {}
    for i in range(robot.getNumberOfDevices()):
        dev = robot.getDeviceByIndex(i)
        kind = dev.getNodeType()
        name = dev.getName()
        if kind == Node.ROTATIONAL_MOTOR:
            motors[name] = robot.getDevice(name)
        elif kind == Node.POSITION_SENSOR:
            s = robot.getDevice(name)
            s.enable(base)
            sensors[name] = s
    # Webots starts every motor in position control at the joint's initial position,
    # so one basic step leaves the pose unchanged; the sensors then give the neutral angles.
    robot.step(base)
    neutral = {n: s.getValue() for n, s in sensors.items()}
    pd = []
    for name, m in motors.items():
        q0 = neutral.get(name + "_sensor", m.getTargetPosition())
        if MODE in ("passive", "pd") and not name.startswith(WING):
            m.setTorque(0.0)
            if MODE == "pd" and name + "_sensor" in sensors:
                tmax = FRAC * m.getMaxTorque()
                pd.append((m, sensors[name + "_sensor"], q0, GAIN * m.getMaxTorque(), tmax))
        else:
            m.setAvailableTorque(FRAC * m.getMaxTorque())
            m.setPosition(q0)
    step = base if pd else STEP
    next_report = REPORT
    while robot.step(step) != -1:
        for m, s, q0, kp, tmax in pd:
            m.setTorque(max(-tmax, min(tmax, -kp * (s.getValue() - q0))))
        t = robot.getTime()
        if t + 1e-9 < next_report:
            continue
        next_report += REPORT
        drift = {}
        for n, s in sensors.items():
            v = s.getValue()
            if not math.isnan(v) and not n.startswith(WING):
                drift[n.replace("_sensor", "")] = abs(v - neutral[n])
        vals = sorted(drift.values())
        worst = sorted(drift.items(), key=lambda kv: -kv[1])[:5]
        print(
            "HOLD_JSON "
            + json.dumps(
                {
                    "t": round(t, 2),
                    "mode": MODE,
                    "torque_frac": FRAC,
                    "joints": len(vals),
                    "drift_max_rad": round(vals[-1], 4) if vals else None,
                    "drift_mean_rad": round(sum(vals) / len(vals), 4) if vals else None,
                    "drift_median_rad": round(vals[len(vals) // 2], 4) if vals else None,
                    "worst": {k: round(v, 4) for k, v in worst},
                }
            ),
            flush=True,
        )


if __name__ == "__main__":
    main()
