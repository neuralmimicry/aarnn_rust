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
// Legs other than the left front reuse the left-front muscle geometry, with angles taken
// relative to each leg's neutral pose (the musculoskeletal model has no T2/T3 muscles; an
// estimate recorded in the ExecPlan).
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
#include <cmath>
#include <vector>

#include "fly_body.hpp"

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
// 35.4-51.8 uN mm. The middle and hind legs keep the uncalibrated unit (not measured; see
// the leg-muscle proposal).
inline constexpr double kFrontTibiaTipForceUN = 100.0;
inline constexpr double kFrontTibiaProbeLeverMm = 0.417;
inline constexpr double kFrontTibiaCalibrationRad = 1.5707963267948966;  // FTi 90 degrees
// This body's front tibia, FTi to TiTa (NeuroMechFly v2 rig: 4.144 mm model / S).
inline constexpr double kFrontTibiaLengthMm = 0.518;

// The flexor unit's force gain on the front legs (female geometry; the male's ratio follows).
inline double front_tibia_flexor_gain() {
  static const double gain = [] {
    const int m = muscle_index("LFTibia_flex_93434");
    if (m < 0)
      return 1.0;
    const MuscleGeometry &g = kMuscles[m];
    const MuscleDof &md = g.dofs[0];
    const double q = kFrontTibiaCalibrationRad;
    const double arm = sample(md.q_rad, md.r_mm, kMuscleSamples, q);
    const double length = sample(md.q_rad, md.length_mm, kMuscleSamples, q);
    const double norm = g.range[0] + (length - g.lengthrange_mm[0]) / g.optimal_length_mm;
    const double fl = force_length(norm, g.lmin, g.lmax);
    const double unit_torque = g.peak_force_uN * fl * arm;  // uN mm, all MNs fully active
    return unit_torque > 0.0 ? kFrontTibiaTipForceUN * kFrontTibiaProbeLeverMm / unit_torque : 1.0;
  }();
  return gain;
}

// The leg muscles' torque limit on DOF i (model N m): the DOF's motor rating, except front
// FTi, whose limit is raised to the top of the measured range (100 uN at the tip of the
// 0.518 mm tibia = 51.8 uN mm female, x r^4 male) so that the measured torque is not
// clipped. The rating itself (max_torque_model) still scales the joint campaniform
// sensilla and the test bench's posture drive, which this change leaves as they were.
inline double leg_muscle_torque_limit(int i, const MotorBody &body) {
  const double rating = body.dofs[i].max_torque_model;
  const std::string motor = kDofs[i].motor;
  if (motor != "lf_fti" && motor != "rf_fti")
    return rating;
  const double measured = kFrontTibiaTipForceUN * kFrontTibiaLengthMm * body.muscle_force_ratio *
                          body.muscle_length_ratio * 1e-9 * torque_scale();
  return std::max(rating, measured);
}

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
    double mirror[3] = {1.0, 1.0, 1.0};  // leg joint coordinate -> left-front convention
    double lf_offset[3] = {0, 0, 0};     // lf neutral - leg neutral (rad)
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
        const double unit = direct_muscle_unit(spec.direct_dof, spec.direct_sign, male);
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
        // front-leg tibia flexor MNs: the unit calibrated to the measured torque (above)
        if (spec.flexor_class >= 0)
          unit.share *= front_tibia_flexor_gain();
        const auto &geometry = kMuscles[m];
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
    activation_.assign(map.outputs.size(), 0.0);
    falling_.assign(map.outputs.size(), 0.0);
    limit_.assign(kDofCount, 0.0);
    for (int i = 0; i < kDofCount; ++i)
      limit_[static_cast<std::size_t>(i)] = leg_muscle_torque_limit(i, *body_);
    clamped_ = 0;
  }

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
  void step(const std::vector<double> &excitation, const double *q, const double *qdot,
            double dt_model_ms, double *torque) {
    for (std::size_t o = 0; o < activation_.size(); ++o)
      activation_[o] = activation_step(activation_[o],
                                       o < excitation.size() ? excitation[o] : 0.0,
                                       dt_model_ms, kinetics_[o], &falling_[o]);
    for (auto &unit : units_) {
      const auto &g = kMuscles[unit.muscle];
      const double a = activation_[static_cast<std::size_t>(unit.output)];
      double length = g.length_neutral_mm;
      double rate = 0.0;  // tendon lengthening rate, real mm/s
      double arm[3] = {0, 0, 0};
      for (int d = 0; d < unit.dof_count; ++d) {
        const int body = unit.dof[d];
        const auto &md = g.dofs[d];
        // the leg's angle in the left-front convention, relative to the neutral pose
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
        torque[unit.dof[d]] += unit.mirror[d] * unit.reading.force_uN * arm[d] *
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
  const MotorBody *body_ = &kMotorBodies[0];
  std::vector<Unit> units_;
  std::vector<Direct> direct_;
  std::vector<ActivationKinetics> kinetics_;
  std::vector<double> activation_;
  std::vector<double> falling_;  // model ms each output's drive has been below its activation
  std::vector<double> limit_;    // per DOF: the torque limit (model N m)
  std::size_t clamped_ = 0;
};

}  // namespace nm_webots::fly
