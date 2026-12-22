// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
#pragma once

// Proboscis muscles of the DrosophilaMelanogaster body (M1c). Each proboscis MN class drives
// the proboscis joints with its documented action:
//
//   excitation u (MN drive, 0..1)
//     -> activation a: first order, intermediate motor-unit kinetics (fly_muscles.hpp),
//        stretched by sqrt(S) for the Froude-scaled body (D3)
//     -> torque on each DOF the class moves: unit / MNs per side x gain x a, where `unit`
//        is one side's full drive (body_spec*.json "proboscis": 0.55 x stiffness x the
//        largest excursion from neutral, so a bilateral pair holds the far end of the range;
//        decision D27; the male's from his own spec, D58). Torques add per DOF and are
//        clamped to the motor's maxTorque. MNs per side: the network's own count of that
//        class on that side (M4 networks, D58), else the BANC count below.
//
// There is no musculoskeletal model of the proboscis, so no force-length or force-velocity
// term and no moment-arm geometry: the gains below encode the joint actions measured by
// single-MN activation (McKellar et al. 2020 eLife 9:e54978, Fig. 2 and Table 3; where
// Schwarz et al. 2017 eLife 6:e19892 differs, McKellar is followed and the class keeps its
// PROBOSCIS_SOURCE_CONFLICT flag from fly_body.hpp). The joints carry the passive stiffness
// and damping (flybody), so there is no resting tone. Pharyngeal, cibarial and salivary
// classes (MN5, MN10-MN13, MNx, CEM) and MN8 move no joint: their activations are exposed
// for the M3b body model (pump, ingestion), never acted on here. Nothing here reads a
// sensor or a need: the proboscis moves only when the network's MNs fire.

#include <algorithm>
#include <array>
#include <cstring>
#include <string>
#include <vector>

#include "fly_muscles.hpp"

namespace nm_webots::fly {

// One class's joint actions. Gains are fractions of the DOF's one-side unit for the whole
// class; signs follow the joint axes (+ protraction, leftward yaw, extension, opening).
struct ProboscisAction {
  const char *motor;  // "labellum_open" = the MN's own-side lobe ("labellum_l_open"/"_r_")
  double gain;
};

struct ProboscisClassEffect {
  const char *name;      // kProboscisMuscles name
  int mns_per_side;      // BANC v888 left-side count (proboscis_mn.csv)
  ProboscisAction actions[3];
  double ipsilateral_yaw;  // haustellum yaw gain toward the MN's own side
  const char *source;
};

inline constexpr std::array<ProboscisClassEffect, 9> kProboscisEffects{{
    {"MN1", 2, {{"rostrum_pitch", -1.0}, {"haustellum_pitch", -0.3}, {nullptr, 0.0}}, 0.0,
     "McKellar 2020: from feeding, rostrum -18 deg and haustellum -13 deg"},
    {"MN2D", 2, {{"rostrum_pitch", -0.5}, {nullptr, 0.0}, {nullptr, 0.0}}, 0.0,
     "McKellar 2020: accessory rostrum retraction from the extended position"},
    {"MN2V", 1, {{"rostrum_pitch", -0.5}, {nullptr, 0.0}, {nullptr, 0.0}}, 0.0,
     "McKellar 2020: rostrum -5 deg from rest"},
    {"MN3", 2, {{"haustellum_pitch", -1.0}, {nullptr, 0.0}, {nullptr, 0.0}}, 0.0,
     "McKellar 2020: haustellum flexion, -15 to -27 deg from feeding"},
    {"MN4", 3, {{"haustellum_pitch", 1.0}, {nullptr, 0.0}, {nullptr, 0.0}}, 1.0,
     "McKellar 2020: haustellum +17 deg from rest; ipsilateral yaw from Schwarz 2017 "
     "(unilateral 'MN2' = this extensor, inferred)"},
    {"MN6", 1, {{"labellum_pitch", 1.0}, {nullptr, 0.0}, {nullptr, 0.0}}, 0.0,
     "McKellar 2020 / Schwarz 2017: labellar extension (binary; range estimated, D27)"},
    {"MN7", 2, {{"labellum_open", 1.0}, {nullptr, 0.0}, {nullptr, 0.0}}, 0.0,
     "McKellar 2020: labellar abduction (lobes open; binary)"},
    {"MN8", 1, {{nullptr, 0.0}, {nullptr, 0.0}, {nullptr, 0.0}}, 0.0,
     "McKellar 2020: not a positioning muscle (Schwarz: spreading; conflict flagged)"},
    {"MN9", 1, {{"rostrum_pitch", 1.0}, {"haustellum_pitch", 0.3}, {nullptr, 0.0}}, 0.0,
     "McKellar 2020: rostrum +87 deg and haustellum +23 deg from rest"},
}};

// Index into kProboscisEffects of a kProboscisMuscles class, or -1 (no joint action).
inline int proboscis_effect_of(int proboscis_class) {
  if (proboscis_class < 0 || proboscis_class >= static_cast<int>(kProboscisMuscles.size()))
    return -1;
  const char *name = kProboscisMuscles[proboscis_class].name;
  for (std::size_t i = 0; i < kProboscisEffects.size(); ++i)
    if (std::strcmp(kProboscisEffects[i].name, name) == 0)
      return static_cast<int>(i);
  return -1;
}

// One side's full drive on a proboscis DOF (model N m), or 0 for a non-proboscis DOF.
inline double proboscis_unit(const std::string &motor, bool male = false) {
  for (int i = 0; i < kProboscisDofCount; ++i)
    if (motor == kProboscisDofs[i].motor)
      return motor_body(male).proboscis_unit_model[i];
  return 0.0;
}

class FlyProboscisMuscles {
 public:
  struct Term {
    int dof = -1;          // kDofs index
    double per_unit = 0.0;  // model N m at full activation
  };
  struct Unit {
    int output = -1;
    int cls = -1;  // kProboscisMuscles index
    bool right = false;
    std::vector<Term> terms;
  };

  FlyProboscisMuscles() = default;
  explicit FlyProboscisMuscles(const FlyMotorMap &map, bool male = false) {
    configure(map, male);
  }

  void configure(const FlyMotorMap &map, bool male = false) {
    male_ = male;
    units_.clear();
    activation_.assign(map.outputs.size(), 0.0);
    falling_.assign(map.outputs.size(), 0.0);
    for (std::size_t o = 0; o < map.outputs.size(); ++o) {
      const auto &spec = map.outputs[o];
      if (spec.effector != Effector::proboscis)
        continue;
      Unit unit;
      unit.output = static_cast<int>(o);
      unit.cls = spec.proboscis_class;
      unit.right = spec.side == "right";
      const int e = proboscis_effect_of(spec.proboscis_class);
      if (e >= 0) {
        const auto &effect = kProboscisEffects[e];
        const double n = std::max(1, spec.pool > 0 ? spec.pool : effect.mns_per_side);
        for (const auto &action : effect.actions) {
          if (!action.motor)
            continue;
          std::string motor = action.motor;
          if (motor == "labellum_open")
            motor = unit.right ? "labellum_r_open" : "labellum_l_open";
          add_term(unit, motor, action.gain / n);
        }
        if (effect.ipsilateral_yaw != 0.0)
          add_term(unit, "haustellum_yaw", (unit.right ? -1.0 : 1.0) * effect.ipsilateral_yaw / n);
      }
      units_.push_back(unit);
    }
  }

  const std::vector<Unit> &units() const { return units_; }
  // Activation of a network output (0 for outputs that are not proboscis MNs).
  double activation(std::size_t output) const {
    return output < activation_.size() ? activation_[output] : 0.0;
  }
  std::size_t clamped_steps() const { return clamped_; }

  // Adds the proboscis torques (model N m, kDofs order) for one step of dt_model_ms.
  void step(const std::vector<double> &excitation, double dt_model_ms, double *torque) {
    const ActivationKinetics kinetics = activation_kinetics(MnKinetics::intermediate);
    bool touched[kDofCount] = {};
    for (const auto &unit : units_) {
      const auto o = static_cast<std::size_t>(unit.output);
      const double u = o < excitation.size() ? excitation[o] : 0.0;
      activation_[o] = activation_step(activation_[o], u, dt_model_ms, kinetics, &falling_[o]);
      for (const auto &term : unit.terms) {
        torque[term.dof] += term.per_unit * activation_[o];
        touched[term.dof] = true;
      }
    }
    for (int i = 0; i < kDofCount; ++i) {
      if (!touched[i])
        continue;
      const double limit = motor_body(male_).dofs[i].max_torque_model;
      if (std::abs(torque[i]) > limit) {
        torque[i] = std::clamp(torque[i], -limit, limit);
        ++clamped_;
      }
    }
  }

 private:
  void add_term(Unit &unit, const std::string &motor, double gain) const {
    const int dof = dof_index(motor);
    const double per_unit = proboscis_unit(motor, male_) * gain;
    if (dof >= 0 && per_unit != 0.0)
      unit.terms.push_back({dof, per_unit});
  }

  bool male_ = false;
  std::vector<Unit> units_;
  std::vector<double> activation_;
  std::vector<double> falling_;  // model ms each output's drive has been below its activation
  std::size_t clamped_ = 0;
};

}  // namespace nm_webots::fly
