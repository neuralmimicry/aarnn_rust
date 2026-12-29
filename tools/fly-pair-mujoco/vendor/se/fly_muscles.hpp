// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
#pragma once

// Leg muscles of the DrosophilaMelanogaster body: one Hill-type motor-unit pool per leg MN
// (its share of the muscle it innervates).
//
//   excitation u (MN drive, 0..1)
//     -> activation a: first order, rise and decay constants by motor-unit class,
//        stretched by sqrt(S) for the Froude-scaled body (decision D3)
//     -> force F = share * F0 * a * FL(L~) * FV(V~)   (uN, real fly)
//        F0, the length range, vmax and the FL/FV curve shapes are those of the
//        musculoskeletal front-leg model (Ozdil et al. 2026); L~ and V~ come from the
//        tendon length and its rate of change at the current joint angles
//     -> joint torques tau_j = F * r_j(q) on every DOF the tendon spans (uN mm), Froude
//        scaled by S^4 to the model, applied with the motor in torque mode.
//
// Only active force is applied: the PROTO joints carry the passive stiffness and damping
// (springConstant / dampingConstant, flybody values Froude-scaled; decision D9), so the
// muscle's parallel-elastic term is not added again. Agonists add and antagonists subtract
// because every unit's torque is summed per DOF with the sign of its moment arm. A DOF with
// no MN gets no torque: it moves only passively. There is no resting tone (decision D15).
//
// The musculoskeletal model has muscles on the left front leg only. The middle and hind legs
// use the same muscle-tendon units mounted on their own leg geometry (local change,
// LOCAL_CHANGES.md "Middle and hind leg muscles on their own leg geometry";
// fly_leg_muscle_tables.hpp): each site keeps its place relative to its own segment and coxa,
// the moment arms are taken about the leg's own joints at its own pose. Until 23 Dec 2026 they
// reused the left-front arm curves moved by each leg's neutral offset, so the hind sternal
// anterior rotator (a swing muscle) retracted the hind leg.
//
// Sex (D58): the male's legs are the female model Froude-scaled (D30): tendon lengths and
// moment arms x the length ratio r, peak forces x r^3, so the normalised length and
// velocity are the female's and every torque is x r^4; the clamps are the male motors'.
//
// Population code (D58): an M4 network has several MNs per muscle. Each MN's motor units
// give its share of the muscle's peak force (FlyMotorMap: equal shares, FETi 9 : SETi 1),
// each with its own activation, so the muscle's force is the sum over the MNs recruited and
// reaches F0 only when every MN of the pool is fully active.
//
// Tarsal muscles (long tendon, tarsus depressor and levator) have no musculoskeletal unit:
// each MN gives its share (1 / pool) of the muscle's full drive (direct_muscle_unit) on its
// one DOF, times its activation; no length or velocity term.
//
// Activation constants (real fly, before the sqrt(S) stretch):
//   fast and intermediate units: tau_act = 8.5 ms / ln 2 = 12.3 ms (half-maximal force
//     8.5 ms after a spike, Azevedo et al. 2020 eLife 9:e56754 Fig. 4H; in vivo tibia
//     force, which gives the rise only). Relaxation is "derived: in vitro jump-muscle
//     myofibril ratio (Fenwick 2026) applied to the in vivo tau_act": the in vitro ratios of
//     Drosophila jump muscle (TDT, a thoracic leg muscle) myofibrils (Fenwick et al. 2026,
//     Biophys Rep 6:100268, PMID 42235795, doi:10.1016/j.bpr.2026.100268; 17 C) applied
//     to the in vivo tau_act. Those myofibrils activate at 8.2 s^-1 and relax in two
//     phases, a slow linear one of 75.6 ms (tension nearly flat) and then an exponential
//     at 19.7 s^-1, so the exponential's time constant is 8.2 / 19.7 = 0.42 of the
//     activation's and the slow phase 0.0756 s x 8.2 s^-1 = 0.62 of it: tau_deact = 5.1 ms
//     after a hold of 7.6 ms (deact_delay_ms) once the drive falls below the activation.
//     The absolute in vitro times (122 ms to activate) are ten times a living fly's, so
//     only the ratios are taken. This replaces 4 x tau_act = 49 ms (no Drosophila value;
//     the 1:4 ratio of Millard 2013 / MuJoCo's default), about 4-10 times too slow.
//     Units stepped without a hold timer (the wing steering muscles, fly_wings.hpp) get
//     the time constant without the hold.
//   slow units (SETi-like, tonic): tau_act = 170 ms (force rises with no peak within
//     500 ms when firing is raised, Azevedo et al. 2020; locust SETi reaches tetanus after
//     ~600 ms, Harischandra et al. 2019); tau_deact = 35 ms (hyperpolarising a slow MN
//     takes ~100 ms to reach full effect, Azevedo et al. 2020).
// The musculoskeletal model's own dynprm (0.1 / 0.4 ms) is 100x MuJoCo's default and not
// a physiological value, so it is not used.

#include <algorithm>
#include <array>
#include <cmath>
#include <cstdlib>
#include <cstring>
#include <vector>

#include "fly_body.hpp"
#include "fly_leg_muscle_tables.hpp"

namespace nm_webots::fly {

struct ActivationKinetics {
  double tau_act_ms;            // real fly
  double tau_deact_ms;          // real fly
  double deact_delay_ms = 0.0;  // real fly: hold before relaxing (the slow phase)
};

// Fenwick et al. 2026 (above): activation 8.2 s^-1, slow phase 75.6 ms, then 19.7 s^-1.
inline constexpr double kRelaxOverActivation = 8.2 / 19.7;
inline constexpr double kHoldOverActivation = 0.0756 * 8.2;

inline ActivationKinetics activation_kinetics(MnKinetics k) {
  switch (k) {
    case MnKinetics::slow: return {170.0, 35.0};
    case MnKinetics::intermediate:
    case MnKinetics::fast: {
      const double act = 8.5 / std::log(2.0);
      return {act, kRelaxOverActivation * act, kHoldOverActivation * act};
    }
  }
  return {12.3, kRelaxOverActivation * 12.3, kHoldOverActivation * 12.3};
}

// One activation step of dt_model_ms (model time). Exact for piecewise-constant u.
// `falling_ms` (model ms the drive has been below the activation; null: no hold) carries
// the hold before relaxation from step to step.
inline double activation_step(double a, double u, double dt_model_ms, ActivationKinetics k,
                              double *falling_ms = nullptr) {
  u = std::isfinite(u) ? std::clamp(u, 0.0, 1.0) : 0.0;
  double dt = std::max(0.0, dt_model_ms);
  if (u > a) {
    if (falling_ms)
      *falling_ms = 0.0;
    return u + (a - u) * std::exp(-dt / std::max(1e-6, k.tau_act_ms * time_stretch()));
  }
  if (falling_ms && k.deact_delay_ms > 0.0) {
    const double hold = k.deact_delay_ms * time_stretch();
    *falling_ms += dt;
    if (*falling_ms <= hold)
      return a;
    dt = std::min(dt, *falling_ms - hold);
  }
  return u + (a - u) * std::exp(-dt / std::max(1e-6, k.tau_deact_ms * time_stretch()));
}

// Slow-unit excitation-contraction coupling (owner decision 29 Dec 2026, item 2: make the slow
// leg muscles' coupling biological). NM_FLY_SLOW_EC=wilson selects it; unset or "linear" keeps
// activation_step above for every unit, bit for bit.
//
// Why. With the linear form a slow spike gives a 3.5 ms real excitation pulse (fly_mn_rate_drive)
// and the activation relaxes (tau_deact 35 ms) faster than it rises (tau_act 170 ms), so almost
// nothing carries over the 33 ms between spikes at the slow units' resting 30 Hz: twitches sum
// only ~1.7x, and the slow pool's resting force is 0.20-0.22 uN at the front tibia tip, against
// the ~1.5 uN that bath MLA removed (Azevedo et al. 2020, eLife 9:e56754, doi:10.7554/eLife.56754,
// Results / Fig 4C). Slow (tonic) insect leg muscle sums strongly: locust SETi reaches ~0.80 of
// its 50 Hz force at 30 Hz from a twitch of ~0.09 (about 9x; Harischandra et al. 2019, PLoS
// Comput Biol 15:e1007437, doi:10.1371/journal.pcbi.1007437, Fig 3A; stick insect extensor
// twitch / 50 Hz about 1 / 11, Guschlbauer et al. 2007, J Exp Biol 210:1092,
// doi:10.1242/jeb.02729), and "linear first-order models ... cannot account for appropriate
// force time courses at low spike rates" (Harischandra 2019).
//
// What. The non-linear Wilson model of Harischandra et al. 2019 (Eq 7-10), verbatim:
//   dC/dt + C / tau_c = sum_i delta(t - t_i)        (each spike adds 1; a calcium-like state)
//   x = C^m / (C^m + k^m)
//   dF/dt + F / (tau_1 + tau_2 x) = A x
// with their locust SETi fit of animal D (Table 2; the lowest fit error, 0.0400, of the three
// SETi fits; animal B's tau_1 + tau_2 x turns negative above x 0.886): tau_c 0.152 s, tau_1
// 0.005 s, tau_2 0.103 s, k 1.57, A 25.59 /s, m 1.59. Their force is normalised to the largest
// measured force, the fused 50 Hz train, so the activation here is F over the model's steady
// 50 Hz force (computed once from the same equations), capped at 1. No Drosophila slow-fibre
// kinetics are published (Azevedo 2020: single slow twitches "<0.1 uN", too small for EMG; the
// rise "did not reach its peak within 500 ms", hyperpolarisation "~100 ms to reach its maximal
// effect"); the locust slow unit builds up over a similar ~600 ms (Harischandra 2019), so its
// constants are taken as the fly's real-time constants, stretched by sqrt(S) like every other
// muscle time (decision D3). Checks (tests/slow_ec_tests.cpp): twitch / 30 Hz about 1 / 12,
// 30 Hz at 0.84 of 50 Hz, twitch time to peak ~49 ms and half relaxation ~68 ms after it (locust
// 67 +- 9 ms and ~60-65 ms); the front tibia slow pool at 29.5 Hz real gives ~5 uN at the tip
// (>= the 1.5 uN MLA removed). Spike timing comes from the MN spikes themselves (spike()), not
// from the excitation trace. The paper's fixed 10 ms stimulus shift is not modelled (no delay
// is modelled for any unit here).
enum class SlowCoupling { linear, wilson };

inline SlowCoupling slow_coupling_from_env() {
  const char *v = std::getenv("NM_FLY_SLOW_EC");
  return v && std::strcmp(v, "wilson") == 0 ? SlowCoupling::wilson : SlowCoupling::linear;
}

struct WilsonSlowUnit {
  double tau_c_s, tau_1_s, tau_2_s, k, a_per_s, m;
};
// Harischandra et al. 2019 Table 2, locust SETi, animal D.
inline constexpr WilsonSlowUnit kSetiWilsonD = {0.152, 0.005, 0.103, 1.57, 25.59, 1.59};

struct WilsonState {
  double c = 0.0;  // spikes (calcium-like state)
  double f = 0.0;  // force, the paper's units
};

// One step of dt_real_s (real seconds) after `spikes` arrived at its start. Exact for C; the
// force is exact for x held over the step (x evaluated at the step's mid C).
inline void wilson_step(WilsonState &s, double spikes, double dt_real_s,
                        const WilsonSlowUnit &p = kSetiWilsonD) {
  const double dt = std::max(0.0, dt_real_s);
  s.c += std::max(0.0, spikes);
  const double c_mid = s.c * std::exp(-0.5 * dt / p.tau_c_s);
  s.c *= std::exp(-dt / p.tau_c_s);
  const double cm = std::pow(std::max(0.0, c_mid), p.m);
  const double x = cm / (cm + std::pow(p.k, p.m));
  const double tau_f = std::max(1e-6, p.tau_1_s + p.tau_2_s * x);
  const double f_inf = p.a_per_s * x * tau_f;
  s.f = f_inf + (s.f - f_inf) * std::exp(-dt / tau_f);
}

// The model's steady force for a regular 50 Hz train (the mean over 1.5-2.0 s at a 0.1 ms
// step): the normalisation of the paper's data (largest measured force = the fused 50 Hz train).
inline double wilson_force_50hz(const WilsonSlowUnit &p = kSetiWilsonD) {
  WilsonState s;
  const double dt = 1e-4;
  double acc = 0.0;
  int n = 0;
  for (int i = 0; i < 20000; ++i) {
    wilson_step(s, i % 200 == 0 ? 1.0 : 0.0, dt, p);
    if (i >= 15000) {
      acc += s.f;
      ++n;
    }
  }
  return acc / std::max(1, n);
}

inline double wilson_activation(const WilsonState &s) {
  static const double ref = wilson_force_50hz();
  return std::clamp(s.f / ref, 0.0, 1.0);
}

// Active force-length curve (MuJoCo mju_muscleGainLength: piecewise quadratic, 1 at L~ = 1).
inline double force_length(double length, double lmin, double lmax) {
  if (!(length >= lmin && length <= lmax))
    return 0.0;
  const double a = 0.5 * (lmin + 1.0);
  const double b = 0.5 * (1.0 + lmax);
  if (length <= a) {
    const double x = (length - lmin) / std::max(1e-12, a - lmin);
    return 0.5 * x * x;
  }
  if (length <= 1.0) {
    const double x = (1.0 - length) / std::max(1e-12, 1.0 - a);
    return 1.0 - 0.5 * x * x;
  }
  if (length <= b) {
    const double x = (length - 1.0) / std::max(1e-12, b - 1.0);
    return 1.0 - 0.5 * x * x;
  }
  const double x = (lmax - length) / std::max(1e-12, lmax - b);
  return 0.5 * x * x;
}

// Force-velocity curve (MuJoCo): V~ < 0 shortening, > 0 lengthening, in L0*vmax units.
inline double force_velocity(double velocity, double fvmax) {
  const double y = fvmax - 1.0;
  if (velocity <= -1.0)
    return 0.0;
  if (velocity <= 0.0)
    return (velocity + 1.0) * (velocity + 1.0);
  if (velocity <= y)
    return fvmax - (y - velocity) * (y - velocity) / std::max(1e-12, y);
  return fvmax;
}

inline double sample(const double *xs, const double *ys, int n, double x) {
  if (x <= xs[0])
    return ys[0];
  if (x >= xs[n - 1])
    return ys[n - 1];
  for (int i = 1; i < n; ++i)
    if (x <= xs[i]) {
      const double t = (x - xs[i - 1]) / std::max(1e-12, xs[i] - xs[i - 1]);
      return ys[i - 1] + t * (ys[i] - ys[i - 1]);
    }
  return ys[n - 1];
}

// Front-leg tibia flexion calibrated to a measurement (local change, vendor/se/LOCAL_CHANGES.md
// "Front-leg tibia flexion calibrated to Azevedo 2020"). The musculoskeletal flexor unit
// (68 uN peak, a 0.014-0.015 mm arm) gives about 1 uN mm, while Azevedo et al. 2020 (eLife
// 9:e56754, PMID 32490810, doi:10.7554/eLife.56754) measured "close to 100 uN of force at
// the tip of the tibia" (Results; Fig. 1F: one pull of ~85 uN) with a probe "near the end
// of the tibia, giving a lever arm of 417 +- 7 (s.d.) um" (Methods, mechanical stimulation,
// with the tibia at about 90 degrees to the femur; the active pulls of Fig. 1 do not state
// their lever or angle, and the text notes that force "may be slightly underestimated").
// On the front legs the unit's peak force is scaled so that every flexor MN fully active,
// at FTi 90 degrees, isometric, gives 100 uN x 0.417 mm = 41.7 uN mm (female; the male's
// is Froude-scaled, x r^4). The tendon path and arm curve stay the musculoskeletal model's:
// the measurement fixes the torque, not how it divides into force and arm. Implied range:
// 85-100 uN at 0.417-0.518 mm (the probe at the tip of this body's 0.518 mm front tibia),
// 35.4-51.8 uN mm.
inline constexpr double kFrontTibiaTipForceUN = 100.0;
inline constexpr double kFrontTibiaProbeLeverMm = 0.417;
inline constexpr double kFrontTibiaCalibrationRad = 1.5707963267948966;  // FTi 90 degrees
// This body's front tibia, FTi to TiTa (NeuroMechFly v2 rig: 4.144 mm model / S).
inline constexpr double kFrontTibiaLengthMm = 0.518;
// The FTi torque limit over the calibrated torque: the top of the measured range (100 uN at
// the tip of the 0.518 mm tibia) over the calibration (at 0.417 mm), 1.242.
inline constexpr double kTibiaFlexorLimitHeadroom = kFrontTibiaLengthMm / kFrontTibiaProbeLeverMm;

// Middle- and hind-leg tibia flexion scaled by femur geometry (local change, LOCAL_CHANGES.md
// "Middle- and hind-leg tibia flexion scaled by femur geometry"; flagged [S/E]: scaled and
// estimated, not measured). No middle- or hind-leg tibia force measurement was found, and
// every leg reuses the front leg's musculoskeletal unit, so without this they would keep
// the uncalibrated ~1 uN mm. The flexor fills the femur: its force goes as the femur's
// cross-section (r^2) and, for the same fibre architecture, its volume and thus its torque
// capacity as femur length x r^2 (L r^2). This body's femora, CTr to FTi and collider
// radius (NeuroMechFly v2 rig, model / S): front 0.705 x 0.0597 mm, middle 0.784 x 0.0584 mm,
// hind 0.836 x 0.0734 mm, so L r^2 is x1.064 (middle) and x1.793 (hind) the front leg's:
// 44.4 and 74.7 uN mm. Range bound (an alternative rule: the front leg's 100 uN at the tip
// of each leg's own tibia, 0.667 and 0.684 mm): 66.7 and 68.4 uN mm. The limit keeps the
// front leg's headroom (x1.242): 55.1 and 92.9 uN mm. The calibration angle is the unit's:
// the left-front FTi at 90 degrees, moved to the leg by its neutral offset like every unit,
// not a measured femur-tibia angle of that leg.
inline constexpr double kFemurLengthMm[3] = {0.705, 0.784, 0.836};  // front, middle, hind
inline constexpr double kFemurRadiusMm[3] = {0.0597, 0.0584, 0.0734};

inline int leg_segment(Leg leg) {
  return leg == Leg::count ? 0 : static_cast<int>(leg) % 3;  // 0 front, 1 middle, 2 hind
}

// Unit m on a leg's own geometry: the front legs the musculoskeletal model's (kMuscles), the
// middle and hind legs the unit mounted on their own chain (fly_leg_muscle_tables.hpp).
inline const MuscleGeometry &muscle_geometry(int m, int segment) {
  return segment <= 0 ? kMuscles[m] : kLegMuscles[std::min(segment, 2) - 1][m];
}
inline const MuscleGeometry &muscle_geometry(int m, Leg leg) {
  return muscle_geometry(m, leg_segment(leg));
}

// Unit g's tendon force at the neutral pose, isometric, full activation, per unit share
// (female, uN): F0 x FL at the unit's neutral length.
inline double unit_force_at_neutral(const MuscleGeometry &g) {
  const double norm = g.range[0] + (g.length_neutral_mm - g.lengthrange_mm[0]) / g.optimal_length_mm;
  return g.peak_force_uN * force_length(norm, g.lmin, g.lmax);
}

// The arm of unit g at neutral on the DOF named `joint` (thc_yaw, ctr_roll, ...), mm.
inline double unit_arm_at_neutral(const MuscleGeometry &g, const char *joint) {
  for (int d = 0; d < g.dof_count && d < 3; ++d)
    if (g.dofs[d].dof && std::strcmp(g.dofs[d].dof + 3, joint) == 0)
      return g.dofs[d].r_neutral_mm;
  return 0.0;
}

// The flexor's full torque at the calibration (female, uN mm real): front measured, middle
// and hind scaled by femur L r^2.
inline double tibia_flexor_target_uNmm(Leg leg) {
  const auto lr2 = [](int k) { return kFemurLengthMm[k] * kFemurRadiusMm[k] * kFemurRadiusMm[k]; };
  return kFrontTibiaTipForceUN * kFrontTibiaProbeLeverMm * lr2(leg_segment(leg)) / lr2(0);
}

// The flexor unit's torque at the calibration angle, isometric, every MN fully active, before
// any gain (female, uN mm real), on the leg's own geometry. The angle is the left-front FTi at
// 90 degrees moved to the leg by its neutral offset.
inline double tibia_flexor_unit_torque_uNmm(Leg leg = Leg::lf) {
  static const std::array<double, 3> torque = [] {
    std::array<double, 3> t{0.0, 0.0, 0.0};
    const int m = muscle_index("LFTibia_flex_93434");
    const int lf = dof_index("lf_fti");
    if (m < 0 || lf < 0)
      return t;
    for (int s = 0; s < 3; ++s) {
      const MuscleGeometry &g = muscle_geometry(m, s);
      const MuscleDof &md = g.dofs[0];
      const int i = dof_index(md.dof);
      if (i < 0)
        continue;
      const double q = kDofs[i].neutral_rad + (kFrontTibiaCalibrationRad - kDofs[lf].neutral_rad);
      const double arm = sample(md.q_rad, md.r_mm, kMuscleSamples, q);
      const double length = sample(md.q_rad, md.length_mm, kMuscleSamples, q);
      const double norm = g.range[0] + (length - g.lengthrange_mm[0]) / g.optimal_length_mm;
      t[static_cast<std::size_t>(s)] = g.peak_force_uN * force_length(norm, g.lmin, g.lmax) * arm;
    }
    return t;
  }();
  return torque[static_cast<std::size_t>(leg_segment(leg))];
}

// The flexor unit's force gain on a leg (female geometry; the male's ratio follows).
inline double tibia_flexor_gain(Leg leg) {
  const double unit = tibia_flexor_unit_torque_uNmm(leg);
  return unit > 0.0 ? tibia_flexor_target_uNmm(leg) / unit : 1.0;
}

// Middle-leg trochanter depression calibrated to Zumstein 2004 (local change, LOCAL_CHANGES.md
// "Middle-leg trochanter depression calibrated to Zumstein 2004"). Zumstein et al. 2004
// (J Exp Biol 207:3515-3522, PMID 15339947, doi:10.1242/jeb.01181) measured "the forces
// produced by tethered flies through their mesothoracic legs": "The peak force produced by
// the main jumping muscle of female flies" (the TTM) is 101 +- 4.4 uN, 8.2 ms to the peak,
// "not affected significantly by altering the leg angle (femur-tibia joint angle) in the
// range of 75-120 degrees", against a take-off model of 274 uN (137 uN per leg). "The
// measured and calculated forces agree to within 40 %" holds only for 101 uN against
// 137 uN per leg, so 101 uN is taken per leg [M]. That reading is from the abstract: per leg
// versus both legs is not verified from the full text (journal page abstract-only, not in
// PMC; checked 23 Dec 2026). Range bound 50.5 uN if both legs pressed the gauge. The lever is this
// body's (tdt_takeoff.py): in the rest pose with the pad held on the rest floor plane
// (0.548 mm below the CTr), the femur-tibia angle swept over Zumstein's 75-120 degrees and
// the CTr pitch solved to keep the pad down, a vertical pad force has a lever about the CTr
// pitch hinge of 1.37 mm (75) to 1.83 mm (120); at the middle of the range (97.5 degrees,
// CTr pitch +0.177 rad from neutral) 1.63 mm. The tergotrochanter MNs of the middle leg
// (the TTM's pool: TTMn and the other MNs the tables send to tergotrochanter_extensor_muscle
// on lm/rm), fully active together, give 101 uN x 1.63 mm = 164 uN mm on the CTr pitch at
// that posture, isometric (female; male x r^4); the unit's own force-length and arm curves
// set it at other postures. Range: 138-185 uN mm (75-120 degrees), 69-92 at 50.5 uN. The
// sternotrochanter MNs that share the unit keep their uncalibrated share.
inline constexpr double kJumpForcePerLegUN = 101.0;
inline constexpr double kJumpLeverMm = 1.628;
inline constexpr double kJumpCtrPitchRad = 0.177;  // CTr pitch from neutral at take-off
inline constexpr double kJumpFtiRad = -0.292;      // FTi from neutral (97.5 degrees)

// The TTM pool's units on the CTr at the take-off posture, every unit at full share and full
// activation, isometric, before any gain (female, uN mm real): pitch and roll, on the middle
// leg's own geometry.
struct CtrTorque {
  double pitch = 0.0;
  double roll = 0.0;
};
inline CtrTorque jump_unit_torque_uNmm() {
  static const CtrTorque torque = [] {
    CtrTorque t;
    const int pitch = dof_index("lm_ctr_pitch");
    const int roll = dof_index("lm_ctr_roll");
    for (const char *name :
         {"LFF_sterno-tergo-trochanter_extensor_a", "LFF_sterno-tergo-trochanter_extensor_b"}) {
      const int m = muscle_index(name);
      if (m < 0 || pitch < 0 || roll < 0)
        continue;
      const MuscleGeometry &g = muscle_geometry(m, 1);
      double length = g.length_neutral_mm;
      double arm[3] = {0, 0, 0};
      for (int d = 0; d < g.dof_count && d < 3; ++d) {
        const int i = dof_index(g.dofs[d].dof);
        const double q = kDofs[i].neutral_rad + (i == pitch ? kJumpCtrPitchRad : 0.0);
        const auto &md = g.dofs[d];
        length += sample(md.q_rad, md.length_mm, kMuscleSamples, q) - g.length_neutral_mm;
        arm[d] = sample(md.q_rad, md.r_mm, kMuscleSamples, q);
      }
      const double norm = g.range[0] + (length - g.lengthrange_mm[0]) / g.optimal_length_mm;
      const double force = g.peak_force_uN * force_length(norm, g.lmin, g.lmax);
      for (int d = 0; d < g.dof_count && d < 3; ++d) {
        const int i = dof_index(g.dofs[d].dof);
        if (i == pitch)
          t.pitch += force * arm[d];
        else if (i == roll)
          t.roll += force * arm[d];
      }
    }
    return t;
  }();
  return torque;
}

inline double jump_target_uNmm() { return kJumpForcePerLegUN * kJumpLeverMm; }

// The TTM pool's force gain (female geometry; the male's ratio follows).
inline double jump_gain() {
  const double unit = jump_unit_torque_uNmm().pitch;
  return unit > 0.0 ? jump_target_uNmm() / unit : 1.0;
}

// The leg muscles' torque limit on DOF i (model N m): the DOF's motor rating, raised where a
// calibrated muscle would pass it, by the headroom of the front FTi's measured range (x1.242)
// so that the calibrated torque is not clipped: FTi on every leg (the flexor targets above;
// 51.8 / 55.1 / 92.9 uN mm female, x r^4 male), and the middle legs' CTr pitch and roll (the
// TTM pool's calibrated torque on each at take-off). The rating itself (max_torque_model)
// still scales the joint campaniform sensilla and the test bench's posture drive, which this
// change leaves as they were.
inline double leg_muscle_torque_limit(int i, const MotorBody &body) {
  const double rating = body.dofs[i].max_torque_model;
  const std::string motor = kDofs[i].motor;
  const Leg leg = leg_of_motor(motor);
  if (leg == Leg::count)
    return rating;
  const std::string joint = motor.substr(3);
  double uNmm = 0.0;  // female, real
  if (joint == "fti") {
    uNmm = kTibiaFlexorLimitHeadroom * tibia_flexor_target_uNmm(leg);
  } else if (leg_is_middle(leg) && (joint == "ctr_pitch" || joint == "ctr_roll")) {
    const CtrTorque unit = jump_unit_torque_uNmm();
    const double t = joint == "ctr_pitch" ? unit.pitch : unit.roll;
    uNmm = kTibiaFlexorLimitHeadroom * std::fabs(t) * jump_gain();
  }
  const double model = uNmm * body.muscle_force_ratio * body.muscle_length_ratio * 1e-9 * torque_scale();
  return std::max(rating, model);
}

// female uN mm real -> the body's model N m (male: x r^4, Froude-similar)
inline double uNmm_to_model(double uNmm, const MotorBody &body) {
  return uNmm * body.muscle_force_ratio * body.muscle_length_ratio * 1e-9 * torque_scale();
}

// ThC protraction and retraction scaled from Owaki 2023 (local change, LOCAL_CHANGES.md "ThC
// protraction and retraction, tarsal depression and levation, CTr roll: capacities"; [M]
// scaled, so [E]). No ThC torque has been measured in Drosophila. Owaki, Duerr & Schmitz 2023
// (eLife, PMID 37703327, doi:10.7554/eLife.85275) stimulated the ThC muscles of the
// stick insect Carausius morosus (middle leg, adult female) with a force probe on the femur:
// protractor up to about 58 uN m and retractor up to about 117 uN m (Fig. 2A,B, read off the
// plots, about +-20 %; 2 V, 50 Hz bursts, possibly submaximal) [M]. Dallmann et al. 2017 (Proc R
// Soc B, PMID 29187626, doi:10.1098/rspb.2017.1755): "an average trochanter-femur
// length, 11.7 mm". Scaled to each leg of this body by femur length cubed (geometric similarity,
// force ~ cross-section, torque ~ L^3, the rule of the tibia flexor's T2/T3 scaling): front
// (0.705 mm) 12.7 / 25.6, middle (0.784) 17.5 / 35.2, hind (0.836) 21.2 / 42.7 uN mm, female.
// Each leg's ThC units are grouped by Azevedo et al. 2024 (Nature, PMID 38926570,
// doi:10.1038/s41586-024-07389-x) Fig. 4c: swing (reach) = tergopleural/pleural promotors,
// sternal anterior rotator, sternal adductor; stance (power) = sternal posterior rotator,
// pleural remotor/abductor. Each group's units get one force gain so that the group, every MN
// of it on that leg fully active, at the neutral pose, isometric, gives the target torque
// about the leg's fore-aft axis (kThcForeAftW). The units' relative strengths (the model's F0)
// and arm curves are kept.
inline constexpr double kOwakiProtractionUNm = 58.0;
inline constexpr double kOwakiRetractionUNm = 117.0;
inline constexpr double kCarausiusFemurMm = 11.7;

enum class ThcGroup : int { none = 0, swing = 1, stance = 2 };

inline ThcGroup thc_group(const char *muscle) {
  const std::string n = muscle ? muscle : "";
  if (n.rfind("LFC_", 0) != 0)
    return ThcGroup::none;
  for (const char *s : {"sternal_posterior_rotator", "pleural_remotor_and_abductor"})
    if (n.find(s) != std::string::npos)
      return ThcGroup::stance;
  return ThcGroup::swing;
}

// Target protraction (swing) or retraction (stance) torque magnitude (female, uN mm real).
inline double thc_target_uNmm(Leg leg, ThcGroup group) {
  const double l = kFemurLengthMm[leg_segment(leg)] / kCarausiusFemurMm;
  const double unm = group == ThcGroup::swing ? kOwakiProtractionUNm : kOwakiRetractionUNm;
  return group == ThcGroup::none ? 0.0 : unm * 1000.0 * l * l * l;
}

// Tarsal depression and levation (same section). No TiTa torque has been measured in any
// insect. Azevedo et al. 2024 Fig. 4a,c (XNH fibre counts, T1): tarsus depressor 14 fibres
// (5 MNs), tarsus levator 8 fibres (1 MN); tibia flexor 26 + accessory tibia flexor 29 = 55
// fibres. With the same force per fibre as the front tibia flexor's 41.7 uN mm (Azevedo 2020,
// above) and a lever in proportion to the segment's radius (this body's front tibia over
// femur collider radius, 0.0437 / 0.0597 = 0.732): T1 depression 41.7 x 14/55 x 0.732 =
// 7.77 uN mm, levation 41.7 x 8/55 x 0.732 = 4.44 uN mm [E]. The middle and hind legs scale by
// their tibia's length x r^2, the rule of the tibia flexor (the tarsal muscles fill the
// tibia): this body's tibiae, FTi to TiTa and collider radius (NeuroMechFly v2 rig, model /
// S), front 0.518 x 0.0437, middle 0.667 x 0.0450, hind 0.684 x 0.0516 mm: x1.365 and x1.841,
// so 10.6 / 6.06 and 14.3 / 8.17 uN mm. Each MN of a pool gives 1/pool of it (as before).
inline constexpr double kTarsusDepressorFibres = 14.0;
inline constexpr double kTarsusLevatorFibres = 8.0;
inline constexpr double kTibiaFlexorFibres = 55.0;
inline constexpr double kTibiaLengthMm[3] = {0.518, 0.667, 0.684};
inline constexpr double kTibiaRadiusMm[3] = {0.0437, 0.0450, 0.0516};

inline double tita_target_uNmm(Leg leg, bool depression) {
  const auto lr2 = [](int k) { return kTibiaLengthMm[k] * kTibiaRadiusMm[k] * kTibiaRadiusMm[k]; };
  const double lever = kTibiaRadiusMm[0] / kFemurRadiusMm[0];
  const double fibres = depression ? kTarsusDepressorFibres : kTarsusLevatorFibres;
  return kFrontTibiaTipForceUN * kFrontTibiaProbeLeverMm * fibres / kTibiaFlexorFibres * lever *
         lr2(leg_segment(leg)) / lr2(0);
}

// The tarsal muscle of a direct (no musculoskeletal unit) leg MN: +1 depressor, -1 levator,
// 0 another (the long tendon muscle keeps the D27 drive).
inline int tarsal_muscle(const std::string &peripheral_target) {
  if (peripheral_target == "tarsus_depressor_muscle")
    return 1;
  if (peripheral_target == "tarsus_levator_muscle")
    return -1;
  return 0;
}

// CTr roll (same section): the weakest estimate. The femur's roll is driven by the
// trochanter units in the musculoskeletal model ("coxa-trochanter yaw, pitch, and roll",
// Ozdil et al. 2026); no roll torque has been measured, and the femur reductor (Azevedo 2024:
// 29 fibres, 6 MNs, function unknown) has no tabled direction, so its MNs stay inert. Each
// roll direction's capacity (the trochanter units with that roll arm at neutral, every MN
// fully active, isometric) is raised to a target by a roll-only gain on those units' roll
// torque (their pitch torque and tendon length are the model's), never lowered:
//   low     the inverse-dynamics requirement with a x2 margin: Drosophibot II's to-scale
//           Drosophila model, quasi-static, no joint stiffness (Goldsmith et al. 2024 Bioinspir
//           Biomim, PMID 39332442, doi:10.1088/1748-3190/ad80ec, Fig. 5A readout,
//           trochanter-femur rotation TrF1): front up to about 1.3, middle and hind about 0.06
//           uN mm [D], so 2.6 / 0.12 / 0.12 uN mm. (NeuroMechFly's front-leg replay, Lobato-Rios
//           et al. 2022, PMID 35545713, reaches about +-10 uN mm, gain-dependent.)
//   high    the femur reductor's fibre share of the front tibia flexor's torque, 41.7 x 29/55
//           = 22.0 uN mm (T1) [E, speculative: its axis is unknown], middle and hind by femur
//           L r^2 (x1.064, x1.793): 23.4 / 39.4 uN mm.
//   central the geometric mean (the bounds span two orders of magnitude): 7.56 / 1.68 / 2.17
//           uN mm.
//   model   no gain (the musculoskeletal model's own roll arms).
// NM_FLY_CTR_ROLL=model|low|central|high selects one (default central).
enum class CtrRollLevel : int { model = 0, low = 1, central = 2, high = 3 };
inline constexpr double kCtrRollLowUNmm[3] = {2.6, 0.12, 0.12};
inline constexpr double kFemurReductorFibres = 29.0;

inline CtrRollLevel ctr_roll_level() {
  const char *v = std::getenv("NM_FLY_CTR_ROLL");
  const std::string s = v ? v : "central";
  if (s == "model")
    return CtrRollLevel::model;
  if (s == "low")
    return CtrRollLevel::low;
  if (s == "high")
    return CtrRollLevel::high;
  return CtrRollLevel::central;
}

inline const char *ctr_roll_level_name(CtrRollLevel level) {
  switch (level) {
    case CtrRollLevel::model: return "model";
    case CtrRollLevel::low: return "low";
    case CtrRollLevel::high: return "high";
    case CtrRollLevel::central: break;
  }
  return "central";
}

inline double ctr_roll_target_uNmm(Leg leg, CtrRollLevel level) {
  const int s = leg_segment(leg);
  const auto lr2 = [](int k) { return kFemurLengthMm[k] * kFemurRadiusMm[k] * kFemurRadiusMm[k]; };
  const double high = kFrontTibiaTipForceUN * kFrontTibiaProbeLeverMm * kFemurReductorFibres /
                      kTibiaFlexorFibres * lr2(s) / lr2(0);
  const double low = kCtrRollLowUNmm[s];
  switch (level) {
    case CtrRollLevel::model: return 0.0;
    case CtrRollLevel::low: return low;
    case CtrRollLevel::high: return high;
    case CtrRollLevel::central: break;
  }
  return std::sqrt(low * high);
}

// One leg's capacity calibration, for logs and tests (female, uN mm real, at neutral).
struct LegCalibration {
  double thc_target[3] = {0, 0, 0};    // by ThcGroup (swing: protraction, stance: retraction)
  double thc_capacity[3] = {0, 0, 0};  // before the gain (signed protraction torque)
  double thc_gain[3] = {1, 1, 1};
  double roll_target = 0.0;
  double roll_capacity[2] = {0, 0};    // + and - roll, before the gain
  double roll_gain[2] = {1, 1};
  double tita_target[2] = {0, 0};      // depression, levation
};

// The state of one muscle unit after a step (real-fly units).
struct MuscleReading {
  double length_norm = 0.0;
  double velocity_norm = 0.0;
  double force_uN = 0.0;
};

class FlyLegMuscles {
 public:
  struct Unit {
    int output = -1;  // network output (MnSpec index)
    int muscle = -1;  // kMuscles index
    Leg leg = Leg::count;
    double share = 0.0;
    int dof_count = 0;
    int dof[3] = {-1, -1, -1};          // body DOF (kDofs index) on the MN's own leg
    double mirror[3] = {1.0, 1.0, 1.0};  // leg joint coordinate -> the left leg's convention
    double lf_offset[3] = {0, 0, 0};     // geometry DOF neutral - leg neutral (rad; 0: own leg)
    double dof_gain[3] = {1.0, 1.0, 1.0};  // torque gain per DOF (CTr roll capacity, above)
    MuscleReading reading;
  };

  // A tarsal muscle MN: torque per_unit x activation on one DOF.
  struct Direct {
    int output = -1;
    int dof = -1;
    double per_unit = 0.0;  // model N m at full activation (signed)
  };

  FlyLegMuscles() = default;

  explicit FlyLegMuscles(const FlyMotorMap &map, bool male = false) { configure(map, male); }

  // The summed share of the TTM pool's MNs on one leg's unit m (their part of the pool).
  static double tdt_share_sum(const FlyMotorMap &map, Leg leg, int m) {
    double sum = 0.0;
    for (const auto &spec : map.outputs) {
      if (!spec.tdt || spec.leg != leg || spec.effector != Effector::leg_muscle)
        continue;
      for (std::size_t k = 0; k < spec.muscles.size(); ++k)
        if (spec.muscles[k] == m)
          sum += k < spec.shares.size() ? spec.shares[k] : spec.force_share;
    }
    return sum;
  }

  void configure(const FlyMotorMap &map, bool male = false) {
    body_ = &motor_body(male);
    units_.clear();
    direct_.clear();
    kinetics_.clear();
    for (std::size_t o = 0; o < map.outputs.size(); ++o) {
      const auto &spec = map.outputs[o];
      kinetics_.push_back(activation_kinetics(spec.kinetics));
      if (spec.effector != Effector::leg_muscle)
        continue;
      if (spec.direct_dof >= 0) {
        // tarsal depressor and levator: the leg's TiTa target (above); others the D27 drive
        const int tarsal = tarsal_muscle(spec.peripheral_target);
        const double unit =
            tarsal != 0 && spec.leg != Leg::count
                ? uNmm_to_model(tita_target_uNmm(spec.leg, tarsal > 0), *body_)
                : direct_muscle_unit(spec.direct_dof, spec.direct_sign, male);
        direct_.push_back({static_cast<int>(o), spec.direct_dof,
                           (spec.direct_sign > 0.0 ? 1.0 : -1.0) * unit /
                               std::max(1, spec.pool)});
        continue;
      }
      for (std::size_t k = 0; k < spec.muscles.size(); ++k) {
        const int m = spec.muscles[k];
        Unit unit;
        unit.output = static_cast<int>(o);
        unit.muscle = m;
        unit.leg = spec.leg;
        unit.share = k < spec.shares.size() ? spec.shares[k] : spec.force_share;
        // tibia flexor MNs: the unit calibrated to its leg's torque (above)
        if (spec.flexor_class >= 0)
          unit.share *= tibia_flexor_gain(spec.leg);
        // middle-leg TTM pool: its MNs together give the measured jump torque (above)
        if (spec.tdt) {
          const double sum = tdt_share_sum(map, spec.leg, m);
          unit.share *= sum > 0.0 ? jump_gain() / sum : 0.0;
        }
        const auto &geometry = muscle_geometry(m, spec.leg);
        for (int d = 0; d < geometry.dof_count && d < 3; ++d) {
          const std::string motor = leg_dof(spec.leg, geometry.dofs[d].dof);
          const int body = dof_index(motor);
          const int lf = dof_index(geometry.dofs[d].dof);
          if (body < 0 || lf < 0)
            continue;
          unit.dof[unit.dof_count] = body;
          unit.mirror[unit.dof_count] = mirror_sign(motor);
          unit.lf_offset[unit.dof_count] = kDofs[lf].neutral_rad - kDofs[body].neutral_rad;
          ++unit.dof_count;
        }
        units_.push_back(unit);
      }
    }
    calibrate_thc();
    calibrate_ctr_roll(ctr_roll_level());
    for (int l = 0; l < 6; ++l)
      for (int dep = 0; dep < 2; ++dep)
        calibration_[static_cast<std::size_t>(l)].tita_target[dep] =
            tita_target_uNmm(static_cast<Leg>(l), dep == 0);
    activation_.assign(map.outputs.size(), 0.0);
    falling_.assign(map.outputs.size(), 0.0);
    slow_coupling_ = slow_coupling_from_env();
    slow_.assign(map.outputs.size(), 0);
    for (std::size_t o = 0; o < map.outputs.size(); ++o)
      slow_[o] = map.outputs[o].kinetics == MnKinetics::slow &&
                 map.outputs[o].effector == Effector::leg_muscle;
    wilson_.assign(map.outputs.size(), WilsonState{});
    pending_.assign(map.outputs.size(), 0.0);
    set_limits();
    clamped_ = 0;
  }

  // The unit's geometry (its leg's own).
  const MuscleGeometry &geometry(std::size_t u) const {
    const Unit &unit = units_.at(u);
    return muscle_geometry(unit.muscle, unit.leg);
  }
  // The unit's signed lever on its d-th DOF at the body joint angle q (anatomical, model
  // rad): mirror x arm (mm) x the DOF's torque gain; torque = force (uN) x lever.
  double lever_mm(std::size_t u, int d, double q) const {
    const Unit &unit = units_.at(u);
    if (d < 0 || d >= unit.dof_count)
      return 0.0;
    const MuscleGeometry &g = geometry(u);
    const int body = unit.dof[d];
    const double ql = kDofs[body].neutral_rad + unit.lf_offset[d] + unit.mirror[d] * (q - kDofs[body].neutral_rad);
    return unit.mirror[d] * sample(g.dofs[d].q_rad, g.dofs[d].r_mm, kMuscleSamples, ql) * unit.dof_gain[d];
  }
  const LegCalibration &calibration(Leg leg) const {
    return calibration_[static_cast<std::size_t>(std::min(static_cast<int>(leg), 5))];
  }
  CtrRollLevel roll_level() const { return roll_level_; }

  std::size_t units() const { return units_.size(); }
  const Unit &unit(std::size_t i) const { return units_.at(i); }
  const std::vector<Direct> &direct() const { return direct_; }
  bool male() const { return body_ == &kMotorBodies[1]; }
  double activation(std::size_t output) const {
    return output < activation_.size() ? activation_[output] : 0.0;
  }
  std::size_t clamped_steps() const { return clamped_; }
  // The muscles' torque limit on DOF i (model N m; leg_muscle_torque_limit).
  double torque_limit(int i) const {
    if (i < 0 || i >= kDofCount)
      return 0.0;
    return static_cast<std::size_t>(i) < limit_.size() ? limit_[static_cast<std::size_t>(i)]
                                                       : body_->dofs[i].max_torque_model;
  }

  // excitation: one value per network output (0..1). q, qdot: per body DOF (kDofs order),
  // model rad and rad/s. torque: per body DOF, model N m; this adds to it.
  // One MN spike of `output` (model time now): the slow units' Wilson coupling counts spikes
  // (SlowCoupling::wilson); every other unit reads its excitation trace in step().
  void spike(std::size_t output) {
    if (output < pending_.size())
      pending_[output] += 1.0;
  }
  SlowCoupling slow_coupling() const { return slow_coupling_; }

  void step(const std::vector<double> &excitation, const double *q, const double *qdot,
            double dt_model_ms, double *torque) {
    const bool wilson = slow_coupling_ == SlowCoupling::wilson;
    const double dt_real_s = std::max(0.0, dt_model_ms) * 1e-3 / time_stretch();
    for (std::size_t o = 0; o < activation_.size(); ++o) {
      if (wilson && slow_[o]) {
        wilson_step(wilson_[o], pending_[o], dt_real_s);
        pending_[o] = 0.0;
        activation_[o] = wilson_activation(wilson_[o]);
        continue;
      }
      activation_[o] = activation_step(activation_[o],
                                       o < excitation.size() ? excitation[o] : 0.0,
                                       dt_model_ms, kinetics_[o], &falling_[o]);
    }
    for (auto &unit : units_) {
      const auto &g = muscle_geometry(unit.muscle, unit.leg);
      const double a = activation_[static_cast<std::size_t>(unit.output)];
      double length = g.length_neutral_mm;
      double rate = 0.0;  // tendon lengthening rate, real mm/s
      double arm[3] = {0, 0, 0};
      for (int d = 0; d < unit.dof_count; ++d) {
        const int body = unit.dof[d];
        const auto &md = g.dofs[d];
        // the leg's angle in its geometry's (left leg's) convention
        const double ql = kDofs[body].neutral_rad + unit.lf_offset[d] +
                          unit.mirror[d] * (q[body] - kDofs[body].neutral_rad);
        length += sample(md.q_rad, md.length_mm, kMuscleSamples, ql) - g.length_neutral_mm;
        arm[d] = sample(md.q_rad, md.r_mm, kMuscleSamples, ql);
        const double real_rate = unit.mirror[d] * (std::isfinite(qdot[body]) ? qdot[body] : 0.0) *
                                 time_stretch();
        rate += -arm[d] * real_rate;
      }
      const double l0 = g.optimal_length_mm;
      unit.reading.length_norm = g.range[0] + (length - g.lengthrange_mm[0]) / l0;
      unit.reading.velocity_norm = rate / std::max(1e-12, l0 * g.vmax_L0_per_s);
      // Froude-similar sexes: L~ and V~ are the female model's; force x r^3, arm x r
      unit.reading.force_uN = unit.share * g.peak_force_uN * body_->muscle_force_ratio * a *
                              force_length(unit.reading.length_norm, g.lmin, g.lmax) *
                              force_velocity(unit.reading.velocity_norm, g.fvmax);
      for (int d = 0; d < unit.dof_count; ++d)
        torque[unit.dof[d]] += unit.mirror[d] * unit.reading.force_uN * arm[d] * unit.dof_gain[d] *
                               body_->muscle_length_ratio * 1e-9 * torque_scale();
    }
    for (const auto &d : direct_)
      torque[d.dof] += d.per_unit * activation_[static_cast<std::size_t>(d.output)];
    bool any = false;
    for (int i = 0; i < kDofCount; ++i) {
      const double limit = torque_limit(i);
      if (std::fabs(torque[i]) > limit) {
        torque[i] = std::clamp(torque[i], -limit, limit);
        any = true;
      }
    }
    if (any)
      ++clamped_;
  }

 private:
  // The unit's torque on its d-th DOF at neutral, isometric, full activation, its share and
  // gains included (female, uN mm real).
  double unit_torque_at_neutral(const Unit &unit, int d) const {
    const MuscleGeometry &g = muscle_geometry(unit.muscle, unit.leg);
    return unit.share * unit_force_at_neutral(g) * unit.mirror[d] * g.dofs[d].r_neutral_mm * unit.dof_gain[d];
  }

  // ThC protraction / retraction per leg and group (above): one force gain per group.
  void calibrate_thc() {
    for (int l = 0; l < 6; ++l) {
      const Leg leg = static_cast<Leg>(l);
      LegCalibration &cal = calibration_[static_cast<std::size_t>(l)];
      const double *w = kThcForeAftW[leg_segment(leg)];
      double cap[3] = {0.0, 0.0, 0.0};
      for (const auto &unit : units_) {
        if (unit.leg != leg)
          continue;
        const MuscleGeometry &g = muscle_geometry(unit.muscle, unit.leg);
        const ThcGroup grp = thc_group(g.name);
        if (grp == ThcGroup::none)
          continue;
        const double arm = w[0] * unit_arm_at_neutral(g, "thc_yaw") + w[1] * unit_arm_at_neutral(g, "thc_pitch") +
                           w[2] * unit_arm_at_neutral(g, "thc_roll");
        cap[static_cast<int>(grp)] += unit.share * unit_force_at_neutral(g) * arm;
      }
      for (ThcGroup grp : {ThcGroup::swing, ThcGroup::stance}) {
        const int k = static_cast<int>(grp);
        cal.thc_target[k] = thc_target_uNmm(leg, grp);
        cal.thc_capacity[k] = cap[k];
        // swing protracts (+), stance retracts (-); a group with no MN, or acting the other
        // way, keeps its model force (logged by the caller from the calibration)
        const double signed_cap = grp == ThcGroup::swing ? cap[k] : -cap[k];
        cal.thc_gain[k] = signed_cap > 0.0 ? cal.thc_target[k] / signed_cap : 1.0;
      }
      for (auto &unit : units_) {
        if (unit.leg != leg)
          continue;
        const ThcGroup grp = thc_group(muscle_geometry(unit.muscle, unit.leg).name);
        if (grp != ThcGroup::none)
          unit.share *= cal.thc_gain[static_cast<int>(grp)];
      }
    }
  }

  // CTr roll capacity per leg and direction (above): a roll-only gain, never below 1.
  void calibrate_ctr_roll(CtrRollLevel level) {
    roll_level_ = level;
    for (int l = 0; l < 6; ++l) {
      const Leg leg = static_cast<Leg>(l);
      LegCalibration &cal = calibration_[static_cast<std::size_t>(l)];
      const int roll = dof_index(std::string(kLegPrefix[l]) + "_ctr_roll");
      double cap[2] = {0.0, 0.0};
      for (const auto &unit : units_)
        for (int d = 0; d < unit.dof_count; ++d)
          if (unit.leg == leg && unit.dof[d] == roll) {
            const double t = unit_torque_at_neutral(unit, d);
            cap[t >= 0.0 ? 0 : 1] += std::fabs(t);
          }
      cal.roll_target = ctr_roll_target_uNmm(leg, level);
      for (int k = 0; k < 2; ++k) {
        cal.roll_capacity[k] = cap[k];
        cal.roll_gain[k] = level != CtrRollLevel::model && cap[k] > 0.0 ? std::max(1.0, cal.roll_target / cap[k]) : 1.0;
      }
      for (auto &unit : units_)
        for (int d = 0; d < unit.dof_count; ++d)
          if (unit.leg == leg && unit.dof[d] == roll)
            unit.dof_gain[d] = cal.roll_gain[unit_torque_at_neutral(unit, d) >= 0.0 ? 0 : 1];
    }
  }

  // Torque limits: the motor rating and leg_muscle_torque_limit (FTi; the middle legs' CTr),
  // raised on the ThC DOFs, TiTa and CTr roll to the front FTi's headroom (x1.242) over what
  // every MN of each direction gives at neutral, isometric, after the calibrations above, so
  // the calibrated torque is not clipped.
  void set_limits() {
    limit_.assign(kDofCount, 0.0);
    std::vector<double> pos(kDofCount, 0.0), neg(kDofCount, 0.0);
    for (const auto &unit : units_)
      for (int d = 0; d < unit.dof_count; ++d) {
        const double t = unit_torque_at_neutral(unit, d);
        (t >= 0.0 ? pos : neg)[static_cast<std::size_t>(unit.dof[d])] += std::fabs(t);
      }
    for (const auto &dm : direct_) {
      // direct units are already in model N m: back to female uN mm real
      const double t = dm.per_unit / std::max(1e-30, uNmm_to_model(1.0, *body_));
      (t >= 0.0 ? pos : neg)[static_cast<std::size_t>(dm.dof)] += std::fabs(t);
    }
    for (int i = 0; i < kDofCount; ++i) {
      double lim = leg_muscle_torque_limit(i, *body_);
      const std::string motor = kDofs[i].motor;
      if (leg_of_motor(motor) != Leg::count) {
        const std::string joint = motor.substr(3);
        if (joint.rfind("thc_", 0) == 0 || joint == "tita" || joint == "ctr_roll") {
          const double full = std::max(pos[static_cast<std::size_t>(i)], neg[static_cast<std::size_t>(i)]);
          lim = std::max(lim, uNmm_to_model(kTibiaFlexorLimitHeadroom * full, *body_));
        }
      }
      limit_[static_cast<std::size_t>(i)] = lim;
    }
  }

  const MotorBody *body_ = &kMotorBodies[0];
  std::array<LegCalibration, 6> calibration_{};
  CtrRollLevel roll_level_ = CtrRollLevel::central;
  std::vector<Unit> units_;
  std::vector<Direct> direct_;
  std::vector<ActivationKinetics> kinetics_;
  std::vector<double> activation_;
  std::vector<double> falling_;  // model ms each output's drive has been below its activation
  SlowCoupling slow_coupling_ = SlowCoupling::linear;
  std::vector<char> slow_;           // per output: a slow leg-muscle unit
  std::vector<WilsonState> wilson_;  // per output: the slow units' Wilson state
  std::vector<double> pending_;      // per output: spikes since the last step
  std::vector<double> limit_;    // per DOF: the torque limit (model N m)
  std::size_t clamped_ = 0;
};

}  // namespace nm_webots::fly
